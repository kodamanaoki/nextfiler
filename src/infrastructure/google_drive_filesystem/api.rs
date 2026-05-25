use super::GoogleDriveFileSystem;
use super::models::{DriveFile, FOLDER_MIME, FileListResponse};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, ProgressInfo};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

const FIELDS: &str = "id,name,mimeType,size,modifiedTime";
const FIELDS_WITH_PARENTS: &str = "id,name,mimeType,size,modifiedTime,parents";

// ─── HTTP ユーティリティ ──────────────────────────────────────────────────────

/// Google Drive API レスポンスのステータスを確認し、エラーの場合はエラーを返す。
pub(super) async fn check_drive_response(
    response: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, AppError> {
    if !response.status().is_success() {
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(AppError::Unauthorized);
        }
        let body = response
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read body: {})", e));
        return Err(AppError::GoogleDriveError(format!(
            "{}: HTTP {} - {}",
            context, status, body
        )));
    }
    Ok(response)
}

/// 受け取ったパスから Google Drive の file_id を取り出す。
///
/// 一覧アイテムの `FileItem.path` は `gdrive://{id}` 形式（仮想パス）で生成されるため、
/// コピー元・削除・リネーム等でこの形式のまま渡ってくることがある。スキームを剥がして
/// 裸の file_id を返す。ナビゲーション経由（`VirtualPath::to_fs_path()`）の裸 id は
/// そのまま返す（no-op）。
pub(super) fn extract_file_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("gdrive://").unwrap_or(&s).to_string()
}

/// 進捗ダイアログ用の表示名を返す。`names[i]` があればそれを、無ければ `fallback`
/// （通常は file_id）を使う。GD は `gdrive://{id}` パスから実名を復元できないため、
/// 呼び出し元が引き回した実名を優先する（#467）。
fn display_name_at(names: Option<&[String]>, i: usize, fallback: &str) -> String {
    names
        .and_then(|n| n.get(i))
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

// ─── 読み取り操作 ─────────────────────────────────────────────────────────────

impl GoogleDriveFileSystem {
    /// `path` が示す file_id フォルダーの子アイテム一覧を取得する。
    pub(super) async fn list_children_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let file_id = extract_file_id(path);
        let token = self.get_token()?;
        let mut items: Vec<FileItem> = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let q = format!(
                "'{}'+in+parents+and+trashed+=+false",
                file_id.replace('\'', "\\'")
            );
            let fields = format!("nextPageToken,files({})", FIELDS);
            let mut url = format!(
                "{}/files?q={}&fields={}&pageSize=1000&orderBy=folder,name",
                self.base_url,
                urlencoding::encode(&q.replace('+', " ")),
                urlencoding::encode(&fields),
            );
            if let Some(pt) = &page_token {
                url.push_str(&format!("&pageToken={}", urlencoding::encode(pt)));
            }

            let resp = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
            let resp = check_drive_response(resp, "list_children").await?;
            let page: FileListResponse = resp.json().await.map_err(|e: reqwest::Error| {
                AppError::GoogleDriveError(format!("JSON parse error: {}", e))
            })?;

            items.extend(page.files.iter().map(|f| f.to_file_item()));

            match page.next_page_token {
                Some(pt) => page_token = Some(pt),
                None => break,
            }
        }

        Ok(items)
    }

    /// `path` が示す file_id のメタデータを取得する。
    pub(super) async fn get_file_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let file_id = extract_file_id(path);
        let token = self.get_token()?;

        let url = format!(
            "{}/files/{}?fields={}",
            self.base_url,
            file_id,
            urlencoding::encode(FIELDS),
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "get_file").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(file.to_file_item())
    }

    /// `file_id` の DriveFile メタデータを取得する（parents フィールドを含む）。
    /// resolve_virtual_path での親フォルダー情報解決に使用する。
    pub(super) async fn get_drive_file_async(&self, file_id: &str) -> Result<DriveFile, AppError> {
        let token = self.get_token()?;
        let url = format!(
            "{}/files/{}?fields={}",
            self.base_url,
            file_id,
            urlencoding::encode(FIELDS_WITH_PARENTS),
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "get_drive_file").await?;
        resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })
    }

    // ─── 書き込み操作 ──────────────────────────────────────────────────────

    /// フォルダーを作成し、新しく割り当てられた **実 id** を返す。
    /// クロス FS コピーでは入れ子の子アイテムの親としてこの id を使う。
    pub(super) async fn create_dir_async(&self, path: &Path) -> Result<PathBuf, AppError> {
        let dir_name = path
            .file_name()
            .ok_or_else(|| AppError::InvalidPath("フォルダー名がありません".to_string()))?
            .to_string_lossy()
            .to_string();
        let parent_id = path
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "root".to_string());

        let token = self.get_token()?;
        let body = serde_json::json!({
            "name": dir_name,
            "mimeType": FOLDER_MIME,
            "parents": [parent_id],
        });
        let resp = self
            .client
            .post(format!("{}/files", self.base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "create_dir").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(PathBuf::from(file.id))
    }

    /// `dir`（親フォルダー id）の直下に `name` と同名のアイテムがあれば、その **実 id** を返す。
    /// 合成パスは有効な id にならないため `exists` は常に false になる（重複生成の温床）。
    /// list クエリで名前一致を引くことで上書き対象の実体を特定する。
    pub(super) async fn resolve_existing_async(
        &self,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        // 実 Google Drive は fields=files(id) に対し {"files":[{"id":...}]} のみ返す。
        // DriveFile は name/mimeType が必須でこの最小応答を deserialize できないため、
        // id だけの DTO で受ける。
        #[derive(serde::Deserialize)]
        struct IdOnly {
            id: String,
        }
        #[derive(serde::Deserialize)]
        struct IdListResponse {
            #[serde(default)]
            files: Vec<IdOnly>,
        }

        let parent_id = dir.to_string_lossy();
        let token = self.get_token()?;
        let q = format!(
            "'{}' in parents and name = '{}' and trashed = false",
            parent_id.replace('\'', "\\'"),
            name.replace('\'', "\\'"),
        );
        let fields = "files(id)";
        let url = format!(
            "{}/files?q={}&fields={}&pageSize=1",
            self.base_url,
            urlencoding::encode(&q),
            urlencoding::encode(fields),
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "resolve_existing").await?;
        let page: IdListResponse = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(page.files.into_iter().next().map(|f| PathBuf::from(f.id)))
    }

    pub(super) async fn create_file_async(
        &self,
        parent_path: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        let parent_id = parent_path.to_string_lossy();
        let token = self.get_token()?;
        let body = serde_json::json!({
            "name": base_name,
            "parents": [parent_id.as_ref()],
        });
        let resp = self
            .client
            .post(format!("{}/files", self.base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        let resp = check_drive_response(resp, "create_file").await?;
        let file: DriveFile = resp.json().await.map_err(|e: reqwest::Error| {
            AppError::GoogleDriveError(format!("JSON parse error: {}", e))
        })?;
        Ok(PathBuf::from(file.id))
    }

    pub(super) async fn rename_async(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        let file_id = extract_file_id(target);
        let token = self.get_token()?;
        let body = serde_json::json!({ "name": new_name });
        let resp = self
            .client
            .patch(format!("{}/files/{}", self.base_url, file_id))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "rename").await?;
        Ok(())
    }

    pub(super) async fn delete_items_async(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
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
            let file_id = extract_file_id(path);
            let resp = self
                .client
                .delete(format!("{}/files/{}", self.base_url, file_id))
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
            check_drive_response(resp, "delete").await?;
            if let Some(cb) = progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: display_name_at(names, i, &file_id),
                });
            }
        }
        Ok(())
    }

    pub(super) async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(src);
        let parent_id = dest_parent.to_string_lossy();
        let token = self.get_token()?;
        let mut body = serde_json::json!({ "parents": [parent_id.as_ref()] });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        let resp = self
            .client
            .post(format!("{}/files/{}/copy", self.base_url, file_id))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "copy_item").await?;
        Ok(())
    }

    pub(super) async fn copy_items_async(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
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
            self.copy_item_async(src, dest, None).await?;
            if let Some(cb) = progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: display_name_at(names, i, &extract_file_id(src)),
                });
            }
        }
        Ok(())
    }

    pub(super) async fn move_items_async(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let dest_id = dest.to_string_lossy();
        let token = self.get_token()?;
        let total = srcs.len();

        for (i, src) in srcs.iter().enumerate() {
            if cancellation_token
                .map(|t| t.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                return Err(AppError::OperationCancelled);
            }
            let file_id = extract_file_id(src);

            // 現在の親を取得
            let url = format!("{}/files/{}?fields=parents", self.base_url, file_id);
            let meta_resp = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
            let meta_resp = check_drive_response(meta_resp, "move: get parents").await?;
            let meta: serde_json::Value = meta_resp.json().await.map_err(|e: reqwest::Error| {
                AppError::GoogleDriveError(format!("JSON parse error: {}", e))
            })?;
            let current_parents = meta["parents"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();

            let move_url = format!(
                "{}/files/{}?addParents={}&removeParents={}&fields=id",
                self.base_url,
                file_id,
                urlencoding::encode(dest_id.as_ref()),
                urlencoding::encode(&current_parents),
            );
            let resp = self
                .client
                .patch(&move_url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
            check_drive_response(resp, "move").await?;

            if let Some(cb) = progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: display_name_at(names, i, &file_id),
                });
            }
        }
        Ok(())
    }

    pub(super) async fn update_modified_time_async(
        &self,
        path: &Path,
        mtime: SystemTime,
    ) -> Result<(), AppError> {
        let file_id = extract_file_id(path);
        let token = self.get_token()?;
        let secs = mtime
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let dt = chrono::DateTime::from_timestamp(secs as i64, 0)
            .ok_or_else(|| AppError::InvalidPath("Invalid timestamp".to_string()))?;
        let rfc3339 = dt.to_rfc3339();
        let body = serde_json::json!({ "modifiedTime": rfc3339 });
        let resp = self
            .client
            .patch(format!("{}/files/{}", self.base_url, file_id))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::GoogleDriveError(e.to_string()))?;
        check_drive_response(resp, "update_modified_time").await?;
        Ok(())
    }
}
