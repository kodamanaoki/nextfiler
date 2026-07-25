//! OneDrive（個人用 / Business）の [`GraphProvider`] 実装。
//!
//! Graph 双子の汎用 body は [`crate::infrastructure::graph_filesystem`] に集約され、
//! ここは OneDrive 固有の差分（`/me/drive` ルート・3系統のパス分解・1drv.ms 共有
//! リンク・`items/{id}` 正規化）だけを担う。`OneDriveFileSystem` は
//! `GraphFileSystem<OneDriveProvider>` の型エイリアスで、既存の呼び出し元は不変。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::infrastructure::graph_api_utils;
use crate::infrastructure::graph_api_utils::{GraphItem, GraphResponse};
use crate::infrastructure::graph_filesystem::{GraphFileSystem, GraphProvider};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[cfg(test)]
#[path = "onedrive_filesystem/tests.rs"]
mod tests;

/// OneDrive の種別（個人用 / Business 用）
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OneDriveType {
    /// 個人用 OneDrive (onedrive.live.com)
    Personal,
    /// OneDrive for Business (-my.sharepoint.com/personal/...)
    Business,
}

/// OneDrive の [`GraphProvider`]。種別を保持する。
pub struct OneDriveProvider {
    pub drive_type: OneDriveType,
}

/// OneDrive のパス解決コンテキスト。`parse_onedrive_path` の結果に相当し、
/// `items/{id}` 形式は canonical パスへ正規化済み。
pub struct OneDriveCtx {
    url_prefix: String,
    item_path: String,
}

/// `OneDriveFileSystem` は Graph 双子汎用 body を OneDrive で単特殊化したもの。
pub type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>;

#[derive(Deserialize, Debug)]
struct GraphDriveItem {
    id: String,
    #[serde(rename = "webUrl")]
    web_url: Option<String>,
}

/// OneDrive URL を `(url_prefix, item_path)` に分解する。
fn parse_onedrive_path_impl(path: &Path) -> (String, String) {
    let url_str = path.to_string_lossy();
    if let Ok(parsed) = url::Url::parse(url_str.as_ref()) {
        let host = parsed.host_str().unwrap_or("").to_string();
        let segments: Vec<String> = parsed
            .path_segments()
            .map(|segs| {
                segs.map(|s| {
                    urlencoding::decode(s)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| s.to_string())
                })
                .filter(|s| !s.is_empty())
                .collect()
            })
            .unwrap_or_default();

        if host.contains("-my.sharepoint.com")
            && segments.first().map(|s| s.as_str()) == Some("personal")
        {
            // Business OneDrive: /personal/{username}/{library}/{item...}
            // segments[2] はドキュメントライブラリ名（"Documents"）でドライブルートに相当する。
            // Graph API では /me/drive/root がこのライブラリルートに対応するため、
            // url_prefix にライブラリ名まで含め、item_path はライブラリ以降のパスのみとする。
            let url_prefix = if segments.len() >= 3 {
                format!("https://{}/personal/{}/{}", host, segments[1], segments[2])
            } else if segments.len() >= 2 {
                format!("https://{}/personal/{}", host, segments[1])
            } else {
                format!("https://{}", host)
            };
            let item_path = if segments.len() > 3 {
                segments[3..].join("/")
            } else {
                String::new()
            };
            (url_prefix, item_path)
        } else if host.contains("-my.sharepoint.com") {
            // ポータル URL (例: https://tenant-my.sharepoint.com/my) の場合、
            // /my はブラウザのポータルパスであり実際のフォルダではないためルートとして扱う。
            let portal_segments = ["my", "_layouts", "_api"];
            let item_path = if segments
                .first()
                .map(|s| portal_segments.contains(&s.as_str()))
                .unwrap_or(false)
            {
                segments[1..].join("/")
            } else {
                segments.join("/")
            };
            (format!("https://{}", host), item_path)
        } else {
            // Consumer OneDrive (onedrive.live.com)
            // ブラウザの ?id= から展開されたパスは /personal/{user_id}/{items...} の形式になる。
            // personal/{user_id} はドライブコンテナを表すため item_path から除外する。
            let item_path = if segments.first().map(|s| s.as_str()) == Some("personal")
                && segments.len() >= 2
            {
                segments[2..].join("/")
            } else {
                segments.join("/")
            };
            (format!("https://{}", host), item_path)
        }
    } else {
        (String::new(), String::new())
    }
}

/// 共有リンクかどうかを判定する。
fn is_sharing_url_impl(url_str: &str) -> bool {
    // 個人用 OneDrive 短縮共有リンク（例: https://1drv.ms/f/c/...）
    if url_str.contains("1drv.ms") {
        return true;
    }
    // OneDrive for Business 共有リンク: /:X:/g/ のセグメントを含む (例: /:f:/g/, /:fl:/g/)
    url_str.contains("/:") && url_str.contains(":/g/")
}

/// 共有リンクを Graph API の shares エンドポイント用に base64url エンコードする。
fn encode_sharing_url(url: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(url.as_bytes());
    let encoded = encoded
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string();
    format!("u!{}", encoded)
}

// ─── OneDrive 固有の具象メソッド ─────────────────────────────────────────

impl GraphFileSystem<OneDriveProvider> {
    /// 認証サービスと種別から OneDrive FS を構築する。
    pub fn new(
        auth_service: Arc<crate::application::auth_service::AuthService>,
        drive_type: OneDriveType,
    ) -> Self {
        GraphFileSystem::with_provider(auth_service, OneDriveProvider { drive_type })
    }

    /// OneDrive URL を `(url_prefix, item_path)` に分解する。
    pub fn parse_onedrive_path(path: &Path) -> (String, String) {
        parse_onedrive_path_impl(path)
    }

    /// ドライブルートの webUrl を取得する（Business OneDrive のツリーノード URL 解決用）。
    /// `GET /me/drive/root` → `webUrl` フィールドを返す。
    pub async fn get_drive_root_url(&self) -> Result<String, AppError> {
        #[derive(Deserialize)]
        struct DriveRoot {
            #[serde(rename = "webUrl")]
            web_url: String,
        }

        let token = self.get_token()?;
        let url = format!("{}/me/drive/root", self.base_url);
        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;
        let response = graph_api_utils::check_graph_response(
            response,
            "Graph API error",
            AppError::OneDriveError,
        )
        .await?;
        let root: DriveRoot = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;
        Ok(root.web_url)
    }

    /// Graph API アイテム ID から OneDrive の正規 item_path (デコード済み) を解決する。
    ///
    /// `parentReference.path` の形式: "/drive/root:/Documents/Temp" または "/drive/root:" (ルート直下)
    /// → "Documents/Temp" または "FolderName" を返す。
    async fn resolve_item_id_to_canonical_path(&self, item_id: &str) -> Result<String, AppError> {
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
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;
        let response = graph_api_utils::check_graph_response(
            response,
            "Graph API error",
            AppError::OneDriveError,
        )
        .await?;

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

    /// 共有リンクを解決してフォルダ内容を一覧する。
    async fn list_sharing_url_async(&self, sharing_url: &str) -> Result<Vec<FileItem>, AppError> {
        let share_id = encode_sharing_url(sharing_url);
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
        let response = graph_api_utils::check_graph_response(
            response,
            "Graph API error",
            AppError::OneDriveError,
        )
        .await?;

        let shared_item: GraphDriveItem = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        let item_id = shared_item.id;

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
                    graph_api_utils::build_graph_url("https://onedrive.live.com", &path)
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
            (folder_web_url, children)
        };

        // 共有リンク → 正規 URL のマッピングをキャッシュする（BackSpace ナビゲーション用）
        if let Ok(mut cache) = self.sharing_url_cache.write() {
            cache.insert(sharing_url.to_string(), canonical_url.clone());
        }

        let (url_prefix, item_path) = {
            let p = PathBuf::from(&canonical_url);
            parse_onedrive_path_impl(&p)
        };

        let mut items = Vec::new();

        // 親ディレクトリ (..) エントリを追加する
        let parent_item_path = match item_path.rfind('/') {
            Some(pos) => item_path[..pos].to_string(),
            None => String::new(),
        };
        let parent_url = graph_api_utils::build_graph_url(&url_prefix, &parent_item_path);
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
            let response = graph_api_utils::check_graph_response(
                response,
                "Graph API error",
                AppError::OneDriveError,
            )
            .await?;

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
                    PathBuf::from(graph_api_utils::build_graph_url(
                        &url_prefix,
                        &new_item_path,
                    ))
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
}

// ─── GraphProvider 実装 ──────────────────────────────────────────────────

impl GraphProvider for OneDriveProvider {
    type Ctx = OneDriveCtx;

    const SERVICE_NAME: &'static str = "OneDrive";

    fn make_error(msg: String) -> AppError {
        AppError::OneDriveError(msg)
    }

    fn should_refresh_on_unauthorized() -> bool {
        false
    }

    fn is_sharing_url(url: &str) -> bool {
        is_sharing_url_impl(url)
    }

    /// Business は `https://{tenant}-my.sharepoint.com/personal/{user}/Documents/{path}` という
    /// 実在の URL になるため直リンクとして使える。個人用は `https://onedrive.live.com/{path}` が
    /// 内部 locator でしかない（実 URL は `?cid=…&id=…`）ため `false`（#857）。
    fn provides_direct_document_url(&self) -> bool {
        self.drive_type == OneDriveType::Business
    }

    // trait は `block_on_async` の Send 制約のため `-> impl Future + Send` で宣言する。
    // impl 側は `async fn` で書けば Send は自動検証され、記述も簡潔になる。
    async fn resolve_context(
        &self,
        fs: &GraphFileSystem<Self>,
        path: &Path,
    ) -> Result<Self::Ctx, AppError> {
        let (url_prefix, item_path) = parse_onedrive_path_impl(path);

        // items/{id} 形式: viewid ベースのアクセス。
        // アイテム ID から正規パスを解決し、通常のパスベース処理へ移行する。
        if let Some(item_id) = item_path.strip_prefix("items/") {
            let canonical = fs.resolve_item_id_to_canonical_path(item_id).await?;
            return Ok(OneDriveCtx {
                url_prefix: "https://onedrive.live.com".to_string(),
                item_path: canonical,
            });
        }

        Ok(OneDriveCtx {
            url_prefix,
            item_path,
        })
    }

    fn item_path(ctx: &Self::Ctx) -> &str {
        &ctx.item_path
    }

    fn content_root(fs: &GraphFileSystem<Self>, _ctx: &Self::Ctx) -> String {
        format!("{}/me/drive", fs.base_url)
    }

    fn build_result_path(ctx: &Self::Ctx, item_path: &str) -> PathBuf {
        PathBuf::from(graph_api_utils::build_graph_url(&ctx.url_prefix, item_path))
    }

    async fn dest_parent_reference(
        fs: &GraphFileSystem<Self>,
        _src_ctx: &Self::Ctx,
        dest_ctx: &Self::Ctx,
    ) -> Result<serde_json::Value, AppError> {
        let content_root = Self::content_root(fs, dest_ctx);
        let dest_id = fs
            .resolve_item_id(&content_root, &dest_ctx.item_path)
            .await?;
        Ok(serde_json::json!({ "parentReference": { "id": dest_id } }))
    }

    async fn list_sharing_url(
        fs: &GraphFileSystem<Self>,
        url: &str,
    ) -> Result<Vec<FileItem>, AppError> {
        fs.list_sharing_url_async(url).await
    }
}
