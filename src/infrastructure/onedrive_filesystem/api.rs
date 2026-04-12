use super::OneDriveFileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType, ProgressInfo};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

/// OneDrive の種別（個人用 / Business 用）
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OneDriveType {
    /// 個人用 OneDrive (onedrive.live.com)
    Personal,
    /// OneDrive for Business (-my.sharepoint.com/personal/...)
    Business,
}

#[derive(Deserialize, Debug)]
pub(super) struct GraphResponse<T> {
    pub(super) value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub(super) next_link: Option<String>,
}

#[derive(Deserialize, Debug)]
pub(super) struct GraphItem {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) folder: Option<serde_json::Value>,
    #[serde(rename = "lastModifiedDateTime")]
    pub(super) last_modified: String,
    #[serde(rename = "webUrl")]
    pub(super) web_url: Option<String>,
}

#[derive(Deserialize, Debug)]
pub(super) struct GraphDriveItem {
    pub(super) id: String,
    #[serde(rename = "webUrl")]
    pub(super) web_url: Option<String>,
}

#[derive(Deserialize, Debug)]
pub(super) struct GraphMonitorResponse {
    #[serde(rename = "percentageComplete")]
    pub(super) percentage_complete: Option<f64>,
    pub(super) status: Option<String>,
    pub(super) error: Option<serde_json::Value>,
}

impl OneDriveFileSystem {
    /// 共有リンクを Graph API の shares エンドポイント用に base64url エンコードする。
    pub(super) fn encode_sharing_url(url: &str) -> String {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(url.as_bytes());
        let encoded = encoded
            .replace('+', "-")
            .replace('/', "_")
            .trim_end_matches('=')
            .to_string();
        format!("u!{}", encoded)
    }

    /// SharePoint 共有リンクを解決してフォルダ内容を一覧する。
    pub(super) async fn list_sharing_url_async(
        &self,
        sharing_url: &str,
    ) -> Result<Vec<FileItem>, AppError> {
        let share_id = Self::encode_sharing_url(sharing_url);
        let token = self.get_token()?;

        // 共有アイテムのメタデータ（webUrl 等）を取得する
        let item_url = format!("{}/shares/{}/driveItem", self.base_url, share_id);
        let response = self
            .client
            .get(&item_url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        let shared_item: GraphDriveItem = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        let item_id = shared_item.id.clone();

        // webUrl から url_prefix と item_path を導出してナビゲーション用パスを構築する
        let folder_web_url = shared_item
            .web_url
            .ok_or_else(|| AppError::OneDriveError("Shared item has no webUrl".to_string()))?;

        // 個人用 OneDrive (1drv.ms) の場合:
        // webUrl は様々な形式（?id={resid} 等）になりうるため、アイテム ID から正規パスを解決する。
        // /shares/{id}/driveItem/children は consumer OneDrive では空リストを返す場合があるため、
        // /me/drive/items/{id}/children を使用する。
        let (canonical_url, children_url) = if sharing_url.contains("1drv.ms") {
            let canonical = match self.resolve_item_id_to_canonical_path(&item_id).await {
                Ok(path) => {
                    // path = "Documents/SomeFolder" (ドライブルート相対)
                    if path.is_empty() {
                        "https://onedrive.live.com".to_string()
                    } else {
                        let encoded = path
                            .split('/')
                            .map(|s| urlencoding::encode(s).into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        format!("https://onedrive.live.com/{}", encoded)
                    }
                }
                Err(_) => {
                    // フォールバック: items/{id} 形式（BackSpace は機能しないが一覧は表示される）
                    format!("https://onedrive.live.com/items/{}", item_id)
                }
            };
            let children = format!("{}/me/drive/items/{}/children", self.base_url, item_id);
            (canonical, children)
        } else {
            let children = format!("{}/shares/{}/driveItem/children", self.base_url, share_id);
            (folder_web_url.clone(), children)
        };

        // 共有リンク → 正規 URL のマッピングをキャッシュする（BackSpace ナビゲーション用）
        if let Ok(mut cache) = self.sharing_url_cache.write() {
            cache.insert(sharing_url.to_string(), canonical_url.clone());
        }

        let (url_prefix, item_path) = {
            let p = PathBuf::from(&canonical_url);
            Self::parse_onedrive_path(&p)
        };

        let mut items = Vec::new();

        // 親ディレクトリ (..) エントリを追加する
        let parent_item_path = match item_path.rfind('/') {
            Some(pos) => item_path[..pos].to_string(),
            None => String::new(),
        };
        let parent_url = Self::build_onedrive_url(&url_prefix, &parent_item_path);
        items.push(FileItem::new(
            "..".to_string(),
            PathBuf::from(parent_url),
            FileType::ParentDir,
            0,
            None,
            0,
        ));

        // 子アイテムを取得する
        let mut next_url: Option<String> = Some(children_url);
        while let Some(url) = next_url.take() {
            let response = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| AppError::OneDriveError(e.to_string()))?;

            if !response.status().is_success() {
                let err_body = response
                    .text()
                    .await
                    .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
                return Err(AppError::OneDriveError(format!(
                    "Graph API error: {}",
                    err_body
                )));
            }

            let json: GraphResponse<GraphItem> = response
                .json()
                .await
                .map_err(|e| AppError::OneDriveError(e.to_string()))?;

            for gi in json.value {
                let file_type = if gi.folder.is_some() {
                    FileType::Directory
                } else {
                    FileType::File
                };

                let last_modified = chrono::DateTime::parse_from_rfc3339(&gi.last_modified)
                    .ok()
                    .map(SystemTime::from);

                // webUrl があればそれをパスとして使用し、なければ親パスから構築する
                let child_path = if let Some(web_url) = gi.web_url {
                    PathBuf::from(web_url)
                } else {
                    let new_item_path = format!("{}/{}", item_path, gi.name);
                    PathBuf::from(Self::build_onedrive_url(&url_prefix, &new_item_path))
                };

                items.push(FileItem::new(
                    gi.name,
                    child_path,
                    file_type,
                    gi.size,
                    last_modified,
                    0,
                ));
            }

            next_url = json.next_link;
        }

        Ok(items)
    }

    /// Graph API アイテム ID から OneDrive の正規 item_path (デコード済み) を解決する。
    ///
    /// `parentReference.path` の形式: "/drive/root:/Documents/Temp" または "/drive/root:" (ルート直下)
    /// → "Documents/Temp" または "FolderName" を返す。
    pub(super) async fn resolve_item_id_to_canonical_path(
        &self,
        item_id: &str,
    ) -> Result<String, AppError> {
        #[derive(serde::Deserialize)]
        struct ItemMeta {
            name: String,
            #[serde(rename = "parentReference")]
            parent_reference: Option<ParentRef>,
        }
        #[derive(serde::Deserialize)]
        struct ParentRef {
            path: Option<String>,
        }

        let token = self.get_token()?;
        let url = format!("{}/me/drive/items/{}", self.base_url, item_id);
        let response = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        let meta: ItemMeta = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        // "/drive/root:/Documents/Temp" → "Documents/Temp"
        // "/drive/root:" → "" (ルート直下)
        let parent_path = meta
            .parent_reference
            .and_then(|r| r.path)
            .unwrap_or_default();
        let relative_parent = parent_path
            .strip_prefix("/drive/root:")
            .unwrap_or("")
            .trim_start_matches('/')
            .to_string();

        // パーセントデコードしてデコード済み item_path を返す
        let decoded_parent = urlencoding::decode(&relative_parent)
            .map(|s| s.into_owned())
            .unwrap_or(relative_parent);
        let decoded_name = urlencoding::decode(&meta.name)
            .map(|s| s.into_owned())
            .unwrap_or(meta.name);

        if decoded_parent.is_empty() {
            Ok(decoded_name)
        } else {
            Ok(format!("{}/{}", decoded_parent, decoded_name))
        }
    }

    // ─── #54: list_directory ──────────────────────────────────────────────

    pub(super) async fn list_directory_async(
        &self,
        path: &Path,
    ) -> Result<Vec<FileItem>, AppError> {
        let url_str = path.to_string_lossy();
        if Self::is_sharing_url(url_str.as_ref()) {
            return self.list_sharing_url_async(url_str.as_ref()).await;
        }

        let (url_prefix, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        // items/{id} 形式: viewid ベースのアクセス
        // アイテム ID から正規パスを解決し、通常のパスベース処理に移行する
        let (url_prefix, item_path) = if let Some(item_id) = item_path.strip_prefix("items/") {
            let canonical = self.resolve_item_id_to_canonical_path(item_id).await?;
            ("https://onedrive.live.com".to_string(), canonical)
        } else {
            (url_prefix, item_path)
        };

        let initial_url = if item_path.is_empty() {
            format!("{}/me/drive/root/children", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}:/children",
                self.base_url,
                Self::encode_item_path_for_api(&item_path)
            )
        };

        let mut items = Vec::new();

        if !item_path.is_empty() {
            let parent_item_path = match item_path.rfind('/') {
                Some(pos) => item_path[..pos].to_string(),
                None => String::new(),
            };
            let parent_url = Self::build_onedrive_url(&url_prefix, &parent_item_path);
            items.push(FileItem::new(
                "..".to_string(),
                PathBuf::from(parent_url),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        let mut next_url: Option<String> = Some(initial_url);
        while let Some(url) = next_url.take() {
            let response = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| AppError::OneDriveError(e.to_string()))?;

            if !response.status().is_success() {
                let err_body = response
                    .text()
                    .await
                    .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
                return Err(AppError::OneDriveError(format!(
                    "Graph API error: {}",
                    err_body
                )));
            }

            let json: GraphResponse<GraphItem> = response
                .json()
                .await
                .map_err(|e| AppError::OneDriveError(e.to_string()))?;

            for gi in json.value {
                let file_type = if gi.folder.is_some() {
                    FileType::Directory
                } else {
                    FileType::File
                };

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
                    PathBuf::from(Self::build_onedrive_url(&url_prefix, &new_item_path)),
                    file_type,
                    gi.size,
                    last_modified,
                    0,
                ));
            }

            next_url = json.next_link;
        }

        Ok(items)
    }

    // ─── #55: get_item ────────────────────────────────────────────────────

    pub(super) async fn get_item_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let (url_prefix, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/me/drive/root", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}",
                self.base_url,
                Self::encode_item_path_for_api(&item_path)
            )
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        let gi: GraphItem = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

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
            PathBuf::from(Self::build_onedrive_url(&url_prefix, &item_path)),
            file_type,
            gi.size,
            last_modified,
            0,
        ))
    }

    // ─── #56: exists ──────────────────────────────────────────────────────

    pub(super) async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
        let (_, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/me/drive/root", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}",
                self.base_url,
                Self::encode_item_path_for_api(&item_path)
            )
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        Ok(true)
    }

    // ─── 書き込み系ヘルパー ───────────────────────────────────────────────

    /// パスからアイテムの Graph item id を解決する。
    pub(super) async fn resolve_item_id_async(&self, item_path: &str) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = if item_path.is_empty() {
            format!("{}/me/drive/root", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}",
                self.base_url,
                Self::encode_item_path_for_api(item_path)
            )
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Failed to resolve item ID: {}",
                err_body
            )));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        json["id"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| AppError::OneDriveError("Item ID not found in response".to_string()))
    }

    // ─── #59: create_dir ─────────────────────────────────────────────────

    pub(super) async fn create_dir_async(
        &self,
        parent_path: &Path,
        name: &str,
    ) -> Result<(), AppError> {
        let (_, item_path) = Self::parse_onedrive_path(parent_path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/me/drive/root/children", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}:/children",
                self.base_url,
                Self::encode_item_path_for_api(&item_path)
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
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Failed to create directory: {}",
                err_body
            )));
        }

        Ok(())
    }

    // ─── #60: create_file ────────────────────────────────────────────────

    pub(super) async fn create_file_async(
        &self,
        parent_path: &Path,
        name: &str,
    ) -> Result<PathBuf, AppError> {
        let (url_prefix, item_path) = Self::parse_onedrive_path(parent_path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!(
                "{}/me/drive/root:/{}:/content",
                self.base_url,
                urlencoding::encode(name)
            )
        } else {
            format!(
                "{}/me/drive/root:/{}/{}:/content",
                self.base_url,
                Self::encode_item_path_for_api(&item_path),
                urlencoding::encode(name)
            )
        };

        let response = self
            .client
            .put(&url)
            .bearer_auth(token)
            .body(vec![]) // 空ファイル
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Failed to create file: {}",
                err_body
            )));
        }

        let full_item_path = if item_path.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", item_path, name)
        };
        Ok(PathBuf::from(Self::build_onedrive_url(
            &url_prefix,
            &full_item_path,
        )))
    }

    // ─── #61: rename ─────────────────────────────────────────────────────

    pub(super) async fn rename_async(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        let (_, item_path) = Self::parse_onedrive_path(target);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/me/drive/root", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}",
                self.base_url,
                Self::encode_item_path_for_api(&item_path)
            )
        };

        let body = serde_json::json!({ "name": new_name });

        let response = self
            .client
            .patch(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Failed to rename: {}",
                err_body
            )));
        }

        Ok(())
    }

    // ─── #63: copy_item ──────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        total_items: usize,
        item_index: usize,
    ) -> Result<(), AppError> {
        let item_name = src
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        if let Some(callback) = progress_callback {
            callback(ProgressInfo {
                total_items,
                processed_items: item_index,
                total_bytes: 100,
                processed_bytes: 0,
                current_item_name: item_name.clone(),
            });
        }

        let (_, src_item_path) = Self::parse_onedrive_path(src);
        let (_, dest_item_path) = Self::parse_onedrive_path(dest_parent);
        let token = self.get_token()?;

        let copy_url = format!(
            "{}/me/drive/root:/{}:/copy?@microsoft.graph.conflictBehavior=replace",
            self.base_url,
            Self::encode_item_path_for_api(&src_item_path)
        );

        let dest_item_id = self.resolve_item_id_async(&dest_item_path).await?;

        let mut body = serde_json::json!({
            "parentReference": { "id": dest_item_id }
        });
        if let Some(name) = new_name {
            body["name"] = serde_json::json!(name);
        }

        let response = self
            .client
            .post(&copy_url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Failed to copy item: {}",
                err_body
            )));
        }

        if response.status() == reqwest::StatusCode::ACCEPTED {
            if let Some(location_url) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
            {
                let mut first_poll = true;
                loop {
                    if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }

                    if first_poll {
                        first_poll = false;
                    } else {
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                        if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                            return Err(AppError::OperationCancelled);
                        }
                    }

                    let monitor_resp = self
                        .client
                        .get(location_url)
                        .send()
                        .await
                        .map_err(|e| AppError::OneDriveError(e.to_string()))?;

                    if !monitor_resp.status().is_success() {
                        let err_body = monitor_resp
                            .text()
                            .await
                            .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
                        return Err(AppError::OneDriveError(format!(
                            "Monitor polling failed: {}",
                            err_body
                        )));
                    }

                    let monitor_data: GraphMonitorResponse = monitor_resp
                        .json()
                        .await
                        .map_err(|e| AppError::OneDriveError(e.to_string()))?;

                    let is_completed = if let Some(status) = monitor_data.status.as_deref() {
                        if status == "failed" {
                            return Err(AppError::OneDriveError(format!(
                                "Copy job failed: {:?}",
                                monitor_data.error
                            )));
                        }
                        status == "completed"
                    } else {
                        false
                    };

                    if let Some(callback) = progress_callback {
                        let mut progress = ProgressInfo {
                            total_items,
                            processed_items: if is_completed {
                                item_index + 1
                            } else {
                                item_index
                            },
                            total_bytes: 100,
                            processed_bytes: 0,
                            current_item_name: item_name.clone(),
                        };
                        if let Some(percent) = monitor_data.percentage_complete {
                            progress.processed_bytes = percent.round() as u64;
                        }
                        if is_completed {
                            progress.processed_bytes = 100;
                        }
                        callback(progress);
                    }

                    if is_completed {
                        break;
                    }
                }
            }
        } else if let Some(callback) = progress_callback {
            callback(ProgressInfo {
                total_items,
                processed_items: item_index + 1,
                total_bytes: 100,
                processed_bytes: 100,
                current_item_name: item_name.clone(),
            });
        }

        Ok(())
    }

    // ─── #64: move_item ──────────────────────────────────────────────────

    pub(super) async fn move_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
    ) -> Result<(), AppError> {
        let (_, src_item_path) = Self::parse_onedrive_path(src);
        let (_, dest_item_path) = Self::parse_onedrive_path(dest_parent);
        let token = self.get_token()?;

        let url = if src_item_path.is_empty() {
            format!("{}/me/drive/root", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}",
                self.base_url,
                Self::encode_item_path_for_api(&src_item_path)
            )
        };

        let dest_item_id = self.resolve_item_id_async(&dest_item_path).await?;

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
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            return Err(AppError::OneDriveError(format!(
                "Failed to move item: {}",
                err_body
            )));
        }

        Ok(())
    }
}
