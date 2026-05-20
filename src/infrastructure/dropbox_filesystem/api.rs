use super::DropboxFileSystem;
use super::models::{
    DropboxEntry, ListFolderContinueResponse, ListFolderResponse,
    path_display_to_url, url_to_api_path,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, ProgressInfo};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

pub async fn check_dropbox_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status.as_u16() == 401 {
        return Err(AppError::Unauthorized);
    }
    let body = response.text().await.unwrap_or_default();
    Err(AppError::DropboxError(format!(
        "{}: HTTP {} — {}",
        context, status, body
    )))
}

impl DropboxFileSystem {
    // ─── 読み取り操作 ─────────────────────────────────────────────────────

    pub async fn list_children_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let token = self.get_token()?;
        let api_path = url_to_api_path(&path.to_string_lossy());

        let body = serde_json::json!({
            "path": api_path,
            "recursive": false,
            "include_deleted": false,
            "limit": 2000,
        });

        let resp = self
            .client
            .post(format!("{}/files/list_folder", self.api_base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;

        let resp = check_dropbox_response(resp, "list_folder").await?;
        let mut result: ListFolderResponse = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;

        let mut entries: Vec<DropboxEntry> = result.entries;

        // ページネーション
        while result.has_more {
            let cont_body = serde_json::json!({ "cursor": result.cursor });
            let cont_resp = self
                .client
                .post(format!("{}/files/list_folder/continue", self.api_base_url))
                .bearer_auth(&token)
                .json(&cont_body)
                .send()
                .await
                .map_err(|e| AppError::DropboxError(e.to_string()))?;
            let cont_resp = check_dropbox_response(cont_resp, "list_folder/continue").await?;
            let cont: ListFolderContinueResponse = cont_resp
                .json()
                .await
                .map_err(|e| AppError::DropboxError(e.to_string()))?;
            result.has_more = cont.has_more;
            result.cursor = cont.cursor;
            entries.extend(cont.entries);
        }

        // フォルダー優先、次に名前順でソート
        entries.sort_by(|a, b| {
            let a_dir = a.tag == "folder";
            let b_dir = b.tag == "folder";
            b_dir.cmp(&a_dir).then_with(|| a.name.cmp(&b.name))
        });

        Ok(entries.iter().map(|e| e.to_file_item()).collect())
    }

    pub async fn get_metadata_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let token = self.get_token()?;
        let api_path = url_to_api_path(&path.to_string_lossy());

        let body = serde_json::json!({ "path": api_path });
        let resp = self
            .client
            .post(format!("{}/files/get_metadata", self.api_base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 409 {
            // path_not_found
            return Err(AppError::PathNotFound(
                path.to_string_lossy().to_string(),
            ));
        }
        let resp = check_dropbox_response(resp, "get_metadata").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        Ok(entry.to_file_item())
    }

    // ─── 書き込み操作 ─────────────────────────────────────────────────────

    pub async fn create_dir_async(&self, path: &Path) -> Result<(), AppError> {
        let token = self.get_token()?;
        let api_path = url_to_api_path(&path.to_string_lossy());

        let body = serde_json::json!({
            "path": api_path,
            "autorename": false,
        });
        let resp = self
            .client
            .post(format!("{}/files/create_folder_v2", self.api_base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        check_dropbox_response(resp, "create_folder_v2").await?;
        Ok(())
    }

    pub async fn create_file_async(
        &self,
        parent_path: &Path,
        base_name: &str,
    ) -> Result<std::path::PathBuf, AppError> {
        let token = self.get_token()?;
        let parent_api = url_to_api_path(&parent_path.to_string_lossy());
        let api_path = if parent_api.is_empty() {
            format!("/{}", base_name)
        } else {
            format!("{}/{}", parent_api, base_name)
        };

        let arg = serde_json::json!({
            "path": api_path,
            "mode": "add",
            "autorename": false,
            "mute": true,
        });
        let resp = self
            .client
            .post(format!("{}/files/upload", self.content_base_url))
            .bearer_auth(&token)
            .header("Dropbox-API-Arg", arg.to_string())
            .header("Content-Type", "application/octet-stream")
            .body(vec![])
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        let resp = check_dropbox_response(resp, "upload (create_file)").await?;
        let entry: DropboxEntry = resp
            .json()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        let url = entry
            .path_display
            .as_deref()
            .map(path_display_to_url)
            .unwrap_or_else(|| format!("https://www.dropbox.com/home{}", api_path));
        Ok(std::path::PathBuf::from(url))
    }

    pub async fn rename_async(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        let token = self.get_token()?;
        let from_api = url_to_api_path(&target.to_string_lossy());
        // 親ディレクトリパスを取得して新名前を結合
        let to_api = if let Some(pos) = from_api.rfind('/') {
            format!("{}/{}", &from_api[..pos], new_name)
        } else {
            format!("/{}", new_name)
        };

        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = self
            .client
            .post(format!("{}/files/move_v2", self.api_base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        check_dropbox_response(resp, "move_v2 (rename)").await?;
        Ok(())
    }

    pub async fn delete_items_async(
        &self,
        paths: &[std::path::PathBuf],
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let total = paths.len();
        for (i, path) in paths.iter().enumerate() {
            if cancellation_token
                .map(|t| t.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                return Err(AppError::OperationCancelled);
            }
            let api_path = url_to_api_path(&path.to_string_lossy());
            let body = serde_json::json!({ "path": api_path });
            let resp = self
                .client
                .post(format!("{}/files/delete_v2", self.api_base_url))
                .bearer_auth(&token)
                .json(&body)
                .send()
                .await
                .map_err(|e| AppError::DropboxError(e.to_string()))?;
            check_dropbox_response(resp, "delete_v2").await?;
            if let Some(cb) = &progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default(),
                });
            }
        }
        Ok(())
    }

    pub async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let from_api = url_to_api_path(&src.to_string_lossy());
        let dest_api = url_to_api_path(&dest_parent.to_string_lossy());
        let file_name = new_name.unwrap_or_else(|| {
            src.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("copy")
        });
        let to_api = if dest_api.is_empty() {
            format!("/{}", file_name)
        } else {
            format!("{}/{}", dest_api, file_name)
        };

        let body = serde_json::json!({
            "from_path": from_api,
            "to_path": to_api,
            "autorename": false,
        });
        let resp = self
            .client
            .post(format!("{}/files/copy_v2", self.api_base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::DropboxError(e.to_string()))?;
        check_dropbox_response(resp, "copy_v2").await?;
        Ok(())
    }

    pub async fn copy_items_async(
        &self,
        srcs: &[std::path::PathBuf],
        dest: &Path,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if cancellation_token
                .map(|t| t.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                return Err(AppError::OperationCancelled);
            }
            self.copy_item_async(src.as_path(), dest, None).await?;
            if let Some(cb) = &progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: src
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default(),
                });
            }
        }
        Ok(())
    }

    pub async fn move_items_async(
        &self,
        srcs: &[std::path::PathBuf],
        dest: &Path,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        let dest_api = url_to_api_path(&dest.to_string_lossy());
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if cancellation_token
                .map(|t| t.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                return Err(AppError::OperationCancelled);
            }
            let from_api = url_to_api_path(&src.to_string_lossy());
            let file_name = src
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            let to_api = if dest_api.is_empty() {
                format!("/{}", file_name)
            } else {
                format!("{}/{}", dest_api, file_name)
            };
            let body = serde_json::json!({
                "from_path": from_api,
                "to_path": to_api,
                "autorename": false,
            });
            let resp = self
                .client
                .post(format!("{}/files/move_v2", self.api_base_url))
                .bearer_auth(&token)
                .json(&body)
                .send()
                .await
                .map_err(|e| AppError::DropboxError(e.to_string()))?;
            check_dropbox_response(resp, "move_v2").await?;
            if let Some(cb) = &progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: file_name.to_string(),
                });
            }
        }
        Ok(())
    }

    pub async fn update_modified_time_async(
        &self,
        _path: &Path,
        _mtime: SystemTime,
    ) -> Result<(), AppError> {
        // Dropbox API v2 は修正時刻の直接設定をサポートしていない
        Ok(())
    }
}
