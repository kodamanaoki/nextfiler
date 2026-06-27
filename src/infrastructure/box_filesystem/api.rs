use super::BoxFileSystem;
use super::models::{BoxEntry, BoxFolderItems};
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use std::path::Path;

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
}
