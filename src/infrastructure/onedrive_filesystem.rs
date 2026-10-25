//! OneDrive（個人用 / Business）の [`GraphProvider`] 実装。
//!
//! Graph 双子の汎用 body は [`crate::infrastructure::graph_filesystem`] に集約され、
//! ここは OneDrive 固有の差分（`/me/drive` ルート・3系統のパス分解・1drv.ms 共有
//! リンク・`items/{id}` 正規化）だけを担う。`OneDriveFileSystem` は
//! `GraphFileSystem<OneDriveProvider>` の型エイリアスで、既存の呼び出し元は不変。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::graph_api_utils;
use crate::infrastructure::graph_api_utils::{GraphItem, GraphResponse};
use crate::infrastructure::graph_filesystem::{
    GraphFileSystem, GraphProvider, item_path_as_url, item_url,
};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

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
    /// 個人用 OneDrive の CID（`d.docs.live.net` の直リンクに要る、#858）。
    /// ログイン中は不変なので初回解決時にキャッシュする。Business では使わない。
    cid: RwLock<Option<String>>,
}

impl OneDriveProvider {
    pub fn new(drive_type: OneDriveType) -> Self {
        Self {
            drive_type,
            cid: RwLock::new(None),
        }
    }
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
            // /my はブラウザーのポータルパスであり実際のフォルダーではないためルートとして扱う。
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
            // ブラウザーの ?id= から展開されたパスは /personal/{user_id}/{items...} の形式になる。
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
///
/// この判定は `list_directory` の振り分け（`/shares/{id}` 経路）・`resolve_canonical_path`・
/// `supports_search` を決めるので、**ドメインの [`VirtualPath::is_sharepoint_sharing_url`] と
/// 同じ綴りを共有リンクと呼ばなければならない**。短縮リンクの判定を分けて持つと、ドメインが
/// 「通常の項目」と読む URL を FS が `/shares/` へ投げる食い違いになる（PR #1814 レビュー P2）。
fn is_sharing_url_impl(url_str: &str) -> bool {
    // 個人用 OneDrive 短縮共有リンク（例: https://1drv.ms/f/c/...）。**ホストで判定する**
    // ——`1drv.ms` は項目名として実在しうる綴りなので部分文字列では割れない。
    if VirtualPath::is_onedrive_short_link(url_str) {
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
        GraphFileSystem::with_provider(auth_service, OneDriveProvider::new(drive_type))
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

    /// 共有リンクを解決してフォルダー内容を一覧する。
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

                let last_modified = gi.last_modified_time();
                let created = gi.created_time();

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

                items.push(
                    FileItem::new(gi.name, child_path, file_type, gi.size, last_modified, 0)
                        .with_created(created),
                );
            }

            next_url = json.next_link;
        }

        Ok(items)
    }
}

// ─── 個人用 OneDrive の外部オープン URL（#858）───────────────────────────

/// 個人用 OneDrive の Office 直リンクのホスト。ここに `/{CID}/{item_path}` を続けたものが
/// Excel の「ファイル > 情報 > パスのコピー」が返す URL と**バイト単位で一致**する
/// （項目パスのパーセントエンコードが `build_graph_url` と同じ規則のため）。
const PERSONAL_DOCS_HOST: &str = "https://d.docs.live.net";

/// CID として解釈できる文字列なら小文字化して返す。
///
/// Graph の `/me/drive` が返す個人用ドライブ ID は CID そのもの。アイテム ID 由来だと
/// `155619F8C0A76AC3!123` のように大文字＋サフィックス付きになりうるため、`!` 以降を
/// 落として実機で確定した小文字形へ揃える。
///
/// CID は 64bit 値の 16 進表記なので長さで Business のドライブ ID（`b!Ci8…`）と切り分ける。
/// `!` で切るだけだと Business の `b!…` が「1 桁の 16 進」として通ってしまう。
fn normalize_cid(raw: &str) -> Option<String> {
    const CID_HEX_LEN: std::ops::RangeInclusive<usize> = 8..=16;

    let candidate = raw.split('!').next().unwrap_or(raw);
    if CID_HEX_LEN.contains(&candidate.len()) && candidate.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(candidate.to_ascii_lowercase())
    } else {
        None
    }
}

/// `https://onedrive.live.com/?cid=155619f8c0a76ac3` 形式の URL から CID を取り出す。
fn cid_from_web_url(web_url: &str) -> Option<String> {
    let parsed = url::Url::parse(web_url).ok()?;
    let raw = parsed
        .query_pairs()
        .find(|(key, _)| key == "cid")
        .map(|(_, value)| value.into_owned())?;
    normalize_cid(&raw)
}

impl OneDriveProvider {
    /// 個人用ドライブの CID を解決する（初回のみ API、以降はキャッシュ）。
    ///
    /// `GET /me/drive` の `id` を第一候補とし、CID として解釈できなければ同じ応答の
    /// `webUrl` の `cid=` クエリへフォールバックする。1 回の往復で両方を試せる。
    fn resolve_cid(&self, fs: &GraphFileSystem<Self>) -> Result<String, AppError> {
        if let Ok(cached) = self.cid.read()
            && let Some(cid) = cached.as_ref()
        {
            return Ok(cid.clone());
        }

        let cid = block_on_async(fetch_personal_cid(fs))??;
        if let Ok(mut slot) = self.cid.write() {
            *slot = Some(cid.clone());
        }
        Ok(cid)
    }
}

/// `GET /me/drive` から個人用ドライブの CID を取得する。
async fn fetch_personal_cid(fs: &GraphFileSystem<OneDriveProvider>) -> Result<String, AppError> {
    let token = fs.get_token()?;
    let url = format!("{}/me/drive", fs.base_url);
    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::OneDriveError(e.to_string()))?;
    let response =
        graph_api_utils::check_graph_response(response, "Graph API error", AppError::OneDriveError)
            .await?;
    let drive: GraphDriveItem = response
        .json()
        .await
        .map_err(|e| AppError::OneDriveError(e.to_string()))?;

    normalize_cid(&drive.id)
        .or_else(|| drive.web_url.as_deref().and_then(cid_from_web_url))
        .ok_or_else(|| {
            AppError::OneDriveError(format!(
                "Could not determine the personal OneDrive CID (drive id: {})",
                drive.id
            ))
        })
}

/// 項目の Graph `webUrl`（ブラウザー表示用の実 URL）を取得する。
async fn fetch_item_web_url(
    fs: &GraphFileSystem<OneDriveProvider>,
    item_path: &str,
) -> Result<String, AppError> {
    let token = fs.get_token()?;
    let content_root = format!("{}/me/drive", fs.base_url);
    let url = format!("{}?select=id,webUrl", item_url(&content_root, item_path));
    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::OneDriveError(e.to_string()))?;
    let response =
        graph_api_utils::check_graph_response(response, "Graph API error", AppError::OneDriveError)
            .await?;
    let item: GraphDriveItem = response
        .json()
        .await
        .map_err(|e| AppError::OneDriveError(e.to_string()))?;

    item.web_url
        .ok_or_else(|| AppError::OneDriveError(format!("No webUrl for item: {item_path}")))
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

    /// 個人用 OneDrive（Consumer）は `@microsoft.graph.conflictBehavior` 非対応（#1102）。
    /// Business は SharePoint と同じ Graph の挙動なので受け付ける。
    ///
    /// これは copy / move の `conflictBehavior`（`replace`）の話。content PUT（`create_file`）の
    /// `conflictBehavior=fail` は個人用でも 409 `nameAlreadyExists` になる（#2627 で実測
    /// 2026-10-13）ので、`create_file` はこの宣言を見ずに常に付ける。
    fn supports_conflict_behavior(&self) -> bool {
        self.drive_type == OneDriveType::Business
    }

    fn is_sharing_url(url: &str) -> bool {
        is_sharing_url_impl(url)
    }

    /// Business は `https://{tenant}-my.sharepoint.com/personal/{user}/Documents/{path}` という
    /// 実在の URL になるため項目パスをそのまま直リンクとして使える（既定のまま）。
    ///
    /// 個人用は `https://onedrive.live.com/{path}` が内部 locator でしかない（実 URL は
    /// `?cid=…&id=…`）ため、CID を解決して `https://d.docs.live.net/{CID}/{item_path}` を
    /// 組み立てる。パス部の組み立ては項目パスと同じ `build_graph_url` を使う（#858）。
    fn document_url(&self, fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        if self.drive_type == OneDriveType::Business {
            return item_path_as_url::<Self>(path);
        }

        let ctx = block_on_async(self.resolve_context(fs, path))??;
        if ctx.item_path.is_empty() {
            return Err(AppError::OneDriveError(
                "The drive root has no document URL".to_string(),
            ));
        }
        let cid = self.resolve_cid(fs)?;
        Ok(graph_api_utils::build_graph_url(
            &format!("{PERSONAL_DOCS_HOST}/{cid}"),
            &ctx.item_path,
        ))
    }

    /// Business / SharePoint は項目パスがそのままブラウザーで開ける（既定のまま）。
    ///
    /// 個人用の項目パスは内部 locator なので、Graph の `webUrl` を取りに行く（#858）。
    /// `d.docs.live.net` の直リンクはブラウザーで開くと認証を求められるため流用できない。
    fn browser_url(&self, fs: &GraphFileSystem<Self>, path: &Path) -> Result<String, AppError> {
        if self.drive_type == OneDriveType::Business {
            return item_path_as_url::<Self>(path);
        }

        let ctx = block_on_async(self.resolve_context(fs, path))??;
        block_on_async(fetch_item_web_url(fs, &ctx.item_path))?
    }

    // trait は `block_on_async` の Send 制約のため `-> impl Future + Send` で宣言する。
    // impl 側は `async fn` で書けば Send は自動検証され、記述も簡潔になる。
    async fn resolve_context_impl(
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

    /// 個人用も業務用も戻せる。個人用は `POST items/{id}/restore`（id 不変・削除時のパスへ。元の親が
    /// 移動された後は 404。実測 2026-10-21 / 2026-10-24、#2775）。
    fn trashes_restorably(&self) -> bool {
        true
    }

    /// 業務用は `items/{id}/restore` が 400 `notSupported`（#2713）なので、自分の OneDrive サイトの
    /// recycleBin（beta）で戻す（#2750）。
    fn restores_via_site_recycle_bin(&self) -> bool {
        self.drive_type == OneDriveType::Business
    }

    /// OneDrive の `content_root` は ctx を使わない。
    fn key_content_root(fs: &GraphFileSystem<Self>) -> Option<String> {
        Some(format!("{}/me/drive", fs.base_url))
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
