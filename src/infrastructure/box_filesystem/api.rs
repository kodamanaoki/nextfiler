use super::BoxFileSystem;
use super::models::{BoxEntry, BoxFolderItems, BoxUploadResult, BoxUploadSession, ROOT_ID};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, ProgressInfo};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// 一覧・メタデータ取得で要求するフィールド。
const ITEM_FIELDS: &str = "id,name,type,size,modified_at";
/// resolve_virtual_path 用に親フォルダー情報を含めたフィールド。
const FIELDS_WITH_PARENT: &str = "id,name,type,size,modified_at,parent";
/// 1 ページあたりの取得件数（Box の上限）。
const PAGE_LIMIT: u64 = 1000;

// ─── HTTP ユーティリティ ──────────────────────────────────────────────────────

/// Box API レスポンスのステータスを確認し、エラーの場合はエラーを返す。
pub(super) async fn check_box_response(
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
        return Err(AppError::BoxError(format!(
            "{}: HTTP {} - {}",
            context, status, body
        )));
    }
    Ok(response)
}

/// 受け取ったパスから Box の item_id を取り出す。
///
/// 一覧アイテムの `FileItem.path` は `box://{id}` 形式で生成されるため、コピー元・削除・
/// リネーム等でこの形式のまま渡ってくることがある。スキームを剥がして裸の id を返す。
/// ナビゲーション経由（`VirtualPath::to_fs_path()`）の裸 id はそのまま返す（no-op）。
pub(super) fn extract_file_id(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix("box://").unwrap_or(&s).to_string()
}

/// 進捗ダイアログ用の表示名を返す。`names[i]` があればそれを、無ければ `fallback`
/// （通常は item_id）を使う。Box は `box://{id}` パスから実名を復元できないため、
/// 呼び出し元が引き回した実名を優先する（GD #467 と同方針）。
fn display_name_at(names: Option<&[String]>, i: usize, fallback: &str) -> String {
    names
        .and_then(|n| n.get(i))
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

// ─── 読み取り操作 ─────────────────────────────────────────────────────────────

impl BoxFileSystem {
    /// `path` が示す folder_id の子アイテム一覧を取得する（全ページ収集）。
    pub(super) async fn list_children_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let folder_id = extract_file_id(path);
        let token = self.get_token()?;
        let mut items: Vec<FileItem> = Vec::new();
        let mut offset: u64 = 0;

        loop {
            let url = format!(
                "{}/folders/{}/items?fields={}&limit={}&offset={}",
                self.base_url,
                folder_id,
                urlencoding::encode(ITEM_FIELDS),
                PAGE_LIMIT,
                offset,
            );
            let resp = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
            let resp = check_box_response(resp, "list_children").await?;
            let page: BoxFolderItems = resp.json().await.map_err(|e: reqwest::Error| {
                AppError::BoxError(format!("JSON parse error: {}", e))
            })?;

            items.extend(page.entries.iter().map(|e| e.to_file_item()));

            let fetched = page.offset + page.entries.len() as u64;
            if page.entries.is_empty() || fetched >= page.total_count {
                break;
            }
            offset = fetched;
        }

        Ok(items)
    }

    /// `path` が示す item のメタデータを取得する。
    ///
    /// Box は id だけでは file/folder を判別できず取得エンドポイントが分かれるため、
    /// まず `/folders/{id}` を試し、404 の場合は `/files/{id}` を試す。
    pub(super) async fn get_entry_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let id = extract_file_id(path);
        let entry = self.fetch_entry(&id, ITEM_FIELDS).await?;
        Ok(entry.to_file_item())
    }

    /// `id` のフォルダーメタデータを親フォルダー情報込みで取得する。
    /// resolve_virtual_path での親チェーン補完に使用する。
    pub(super) async fn get_box_folder_async(&self, id: &str) -> Result<BoxEntry, AppError> {
        let token = self.get_token()?;
        let url = format!(
            "{}/folders/{}?fields={}",
            self.base_url,
            id,
            urlencoding::encode(FIELDS_WITH_PARENT),
        );
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let resp = check_box_response(resp, "get_box_folder").await?;
        resp.json()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))
    }

    /// `/folders/{id}` を試し、404 なら `/files/{id}` を試して `BoxEntry` を返す。
    async fn fetch_entry(&self, id: &str, fields: &str) -> Result<BoxEntry, AppError> {
        let token = self.get_token()?;
        for kind in ["folders", "files"] {
            let url = format!(
                "{}/{}/{}?fields={}",
                self.base_url,
                kind,
                id,
                urlencoding::encode(fields),
            );
            let resp = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND && kind == "folders" {
                // フォルダーとして存在しない → ファイルとして再試行する
                continue;
            }
            let resp = check_box_response(resp, "get_entry").await?;
            return resp.json().await.map_err(|e: reqwest::Error| {
                AppError::BoxError(format!("JSON parse error: {}", e))
            });
        }
        Err(AppError::PathNotFound(id.to_string()))
    }

    // ─── 書き込み操作 ──────────────────────────────────────────────────────

    /// `upload.box.com` のアップロード用ベース URL を導出する。
    ///
    /// 本番では `https://api.box.com/2.0` → `https://upload.box.com/api/2.0` に置換する。
    /// テストでは `base_url` がモックサーバー URL のため置換は no-op となり、同一サーバーへ
    /// アップロードが向かう（Google Drive writer と同方針）。
    pub(super) fn upload_base(&self) -> String {
        self.base_url
            .replace("https://api.box.com/2.0", "https://upload.box.com/api/2.0")
    }

    /// マルチパート simple upload を実行し、作成・更新されたファイルのレスポンスを返す。
    /// `attributes` を渡すと multipart の `attributes` パートとして先に送る（新規作成用）。
    async fn multipart_upload_async(
        &self,
        url: &str,
        attributes: Option<serde_json::Value>,
        bytes: Vec<u8>,
    ) -> Result<BoxUploadResult, AppError> {
        let token = self.get_token()?;
        let mut form = reqwest::multipart::Form::new();
        if let Some(attrs) = attributes {
            form = form.text("attributes", attrs.to_string());
        }
        form = form.part(
            "file",
            reqwest::multipart::Part::bytes(bytes).file_name("file"),
        );
        let resp = self
            .client
            .post(url)
            .bearer_auth(&token)
            .multipart(form)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let resp = check_box_response(resp, "upload").await?;
        resp.json()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))
    }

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
            .map(extract_file_id)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ROOT_ID.to_string());

        let token = self.get_token()?;
        let body = serde_json::json!({
            "name": dir_name,
            "parent": { "id": parent_id },
        });
        let resp = self
            .client
            .post(format!("{}/folders", self.base_url))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let resp = check_box_response(resp, "create_dir").await?;
        let entry: BoxEntry = resp
            .json()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))?;
        Ok(PathBuf::from(entry.id))
    }

    /// 親フォルダー直下に空ファイルを作成し、新しく割り当てられた **実 id** を返す。
    /// Box はメタデータのみのファイル作成エンドポイントを持たないため、空の本体を
    /// simple upload して実 id を得る（その後 `open_write` が新バージョンを送る）。
    pub(super) async fn create_file_async(
        &self,
        parent_path: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        let parent_id = extract_file_id(parent_path);
        let url = format!("{}/files/content", self.upload_base());
        let attributes = serde_json::json!({
            "name": base_name,
            "parent": { "id": parent_id },
        });
        let result = self
            .multipart_upload_async(&url, Some(attributes), Vec::new())
            .await?;
        let entry = result
            .entries
            .into_iter()
            .next()
            .ok_or_else(|| AppError::BoxError("create_file: empty upload response".to_string()))?;
        Ok(PathBuf::from(entry.id))
    }

    /// `dir`（親フォルダー id）の直下に `name` と同名のアイテムがあれば、その **実 id** を返す。
    /// 合成パスは有効な id にならず `exists` が常に false になるため、子を列挙して名前一致を引く。
    pub(super) async fn resolve_existing_async(
        &self,
        dir: &Path,
        name: &str,
    ) -> Result<Option<PathBuf>, AppError> {
        let items = self.list_children_async(dir).await?;
        Ok(items
            .into_iter()
            .find(|i| i.name == name)
            .map(|i| PathBuf::from(extract_file_id(&i.path))))
    }

    /// chunked upload セッションを開始し、セッション情報（id・part_size）を返す。
    pub(super) async fn create_upload_session_async(
        &self,
        file_id: &str,
        file_size: u64,
    ) -> Result<BoxUploadSession, AppError> {
        let token = self.get_token()?;
        let url = format!("{}/files/{}/upload_sessions", self.upload_base(), file_id);
        let body = serde_json::json!({ "file_size": file_size });
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        let resp = check_box_response(resp, "create_upload_session").await?;
        resp.json()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(format!("JSON parse error: {}", e)))
    }

    /// file → folder の順に `PUT /{kind}/{id}` を試し、JSON ボディで属性を更新する。
    /// rename（`name`）・move（`parent.id`）・timestamp 更新で共用する。
    async fn update_item_async(
        &self,
        id: &str,
        body: &serde_json::Value,
        context: &str,
    ) -> Result<(), AppError> {
        let token = self.get_token()?;
        for kind in ["files", "folders"] {
            let resp = self
                .client
                .put(format!("{}/{}/{}", self.base_url, kind, id))
                .bearer_auth(&token)
                .json(body)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND && kind == "files" {
                continue; // ファイルとして存在しない → フォルダーとして再試行する
            }
            check_box_response(resp, context).await?;
            return Ok(());
        }
        Err(AppError::PathNotFound(id.to_string()))
    }

    pub(super) async fn rename_async(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        let id = extract_file_id(target);
        let body = serde_json::json!({ "name": new_name });
        self.update_item_async(&id, &body, "rename").await
    }

    pub(super) async fn update_modified_time_async(
        &self,
        path: &Path,
        mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        let id = extract_file_id(path);
        let secs = mtime
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let dt = chrono::DateTime::from_timestamp(secs as i64, 0)
            .ok_or_else(|| AppError::InvalidPath("Invalid timestamp".to_string()))?;
        let body = serde_json::json!({ "content_modified_at": dt.to_rfc3339() });
        // タイムスタンプはファイル本体の属性。フォルダーには適用しない（files のみ）。
        let token = self.get_token()?;
        let resp = self
            .client
            .put(format!("{}/files/{}", self.base_url, id))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
        check_box_response(resp, "update_modified_time").await?;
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
            let id = extract_file_id(path);
            // file → folder(?recursive=true) の順に試す。
            let mut deleted = false;
            for (kind, suffix) in [("files", ""), ("folders", "?recursive=true")] {
                let resp = self
                    .client
                    .delete(format!("{}/{}/{}{}", self.base_url, kind, id, suffix))
                    .bearer_auth(&token)
                    .send()
                    .await
                    .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
                if resp.status() == reqwest::StatusCode::NOT_FOUND && kind == "files" {
                    continue; // ファイルとして存在しない → フォルダーとして再試行する
                }
                check_box_response(resp, "delete").await?;
                deleted = true;
                break;
            }
            if !deleted {
                return Err(AppError::PathNotFound(id.clone()));
            }
            if let Some(cb) = progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: display_name_at(names, i, &id),
                });
            }
        }
        Ok(())
    }

    /// 単一アイテムを `dest_parent`（フォルダー id）配下へコピーする。
    /// file → folder の順に `POST /{kind}/{id}/copy` を試す。
    pub(super) async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
    ) -> Result<(), AppError> {
        let id = extract_file_id(src);
        let parent_id = extract_file_id(dest_parent);
        let token = self.get_token()?;
        let mut body = serde_json::json!({ "parent": { "id": parent_id } });
        if let Some(name) = new_name {
            body["name"] = serde_json::Value::String(name.to_string());
        }
        for kind in ["files", "folders"] {
            let resp = self
                .client
                .post(format!("{}/{}/{}/copy", self.base_url, kind, id))
                .bearer_auth(&token)
                .json(&body)
                .send()
                .await
                .map_err(|e: reqwest::Error| AppError::BoxError(e.to_string()))?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND && kind == "files" {
                continue; // ファイルとして存在しない → フォルダーとして再試行する
            }
            check_box_response(resp, "copy_item").await?;
            return Ok(());
        }
        Err(AppError::PathNotFound(id))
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
        let dest_id = extract_file_id(dest);
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if cancellation_token
                .map(|t| t.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                return Err(AppError::OperationCancelled);
            }
            let id = extract_file_id(src);
            // 移動は親 id の付け替え。Box は単一親のため `parent.id` を更新するだけ。
            let body = serde_json::json!({ "parent": { "id": dest_id } });
            self.update_item_async(&id, &body, "move").await?;
            if let Some(cb) = progress_callback {
                cb(ProgressInfo {
                    total_items: total,
                    processed_items: i + 1,
                    total_bytes: 0,
                    processed_bytes: 0,
                    current_item_name: display_name_at(names, i, &id),
                });
            }
        }
        Ok(())
    }
}
