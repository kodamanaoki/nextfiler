use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, FileType, ProgressInfo, WritableFileSystem,
};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

fn block_on_async<F, R>(future: F) -> R
where
    F: std::future::Future<Output = R> + Send,
    R: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => std::thread::scope(|s| s.spawn(move || rt.block_on(future)).join().unwrap()),
        Err(_) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(future)
        }
    }
}

/// OneDrive の種別（個人用 / Business 用）
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OneDriveType {
    /// 個人用 OneDrive (onedrive.live.com)
    Personal,
    /// OneDrive for Business (-my.sharepoint.com/personal/...)
    Business,
}

#[derive(Deserialize, Debug)]
struct GraphResponse<T> {
    value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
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
    #[serde(rename = "webUrl")]
    web_url: Option<String>,
}

#[derive(Deserialize, Debug)]
struct GraphDriveItem {
    #[allow(dead_code)]
    id: String,
    #[allow(dead_code)]
    name: String,
    #[serde(rename = "webUrl")]
    web_url: Option<String>,
    #[serde(rename = "parentReference")]
    #[allow(dead_code)]
    parent_reference: Option<GraphParentReference>,
}

#[derive(Deserialize, Debug)]
struct GraphParentReference {
    #[serde(rename = "driveId")]
    #[allow(dead_code)]
    drive_id: Option<String>,
    #[allow(dead_code)]
    path: Option<String>,
}

#[derive(Deserialize, Debug)]
struct GraphMonitorResponse {
    #[serde(rename = "percentageComplete")]
    percentage_complete: Option<f64>,
    status: Option<String>,
    error: Option<serde_json::Value>,
}

// ─── アップロード定数 ───────────────────────────────────────────────────────

/// 4 MB 以下はシンプル PUT を使用（Graph API 制限）
const SIMPLE_UPLOAD_LIMIT: usize = 4 * 1024 * 1024;
/// チャンクサイズ: 320 KiB の倍数（4 × 320 KiB = 1.25 MiB）
const SESSION_CHUNK_SIZE: usize = 4 * 327_680;
/// チャンクアップロードの最大リトライ回数
const MAX_CHUNK_RETRIES: u32 = 3;

// ─── アップロード内部実装 ──────────────────────────────────────────────────

enum OneDriveUploadMode {
    /// 4 MB 以下: バッファリングして flush 時に一括 PUT
    SimplePut {
        buffer: Vec<u8>,
        url: String,
        auth_service: Arc<AuthService>,
        client: reqwest::Client,
    },
    /// 4 MB 超: バックグラウンドタスクへチャンク送信し ACK でバックプレッシャーをかける
    UploadSession {
        chunk_buf: Vec<u8>,
        tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
        ack_rx: std::sync::mpsc::Receiver<()>,
        result_rx: std::sync::mpsc::Receiver<std::io::Result<()>>,
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

pub struct OneDriveWriter {
    mode: OneDriveUploadMode,
}

impl std::io::Write for OneDriveWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &mut self.mode {
            OneDriveUploadMode::SimplePut { buffer, .. } => {
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            OneDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                ack_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                while chunk_buf.len() >= SESSION_CHUNK_SIZE {
                    let chunk: Vec<u8> = chunk_buf.drain(..SESSION_CHUNK_SIZE).collect();
                    if let Some(sender) = tx.as_ref() {
                        sender.blocking_send(chunk).map_err(|_| {
                            std::io::Error::other("Upload task terminated unexpectedly")
                        })?;
                        ack_rx.recv().map_err(|_| {
                            std::io::Error::other("Upload chunk failed or was cancelled")
                        })?;
                    }
                }
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.mode {
            OneDriveUploadMode::SimplePut {
                buffer,
                url,
                auth_service,
                client,
            } => {
                if buffer.is_empty() {
                    return Ok(());
                }
                let bytes = std::mem::take(buffer);
                let auth_service = auth_service.clone();
                let client = client.clone();
                let url = url.clone();
                block_on_async(async move {
                    let token = auth_service
                        .get_access_token()
                        .map_err(|e| std::io::Error::other(e.to_string()))?;
                    do_simple_put(&client, &token, &url, bytes).await
                })
            }
            OneDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                let remaining = std::mem::take(chunk_buf);
                if !remaining.is_empty()
                    && let Some(sender) = tx.as_ref()
                {
                    sender.blocking_send(remaining).map_err(|_| {
                        std::io::Error::other("Upload task terminated unexpectedly")
                    })?;
                }
                *tx = None;
                result_rx
                    .recv()
                    .map_err(|_| std::io::Error::other("Upload task did not return a result"))?
            }
        }
    }
}

// ─── モジュールレベルのアップロードヘルパー ───────────────────────────────

async fn do_simple_put(
    client: &reqwest::Client,
    token: &str,
    url: &str,
    bytes: Vec<u8>,
) -> std::io::Result<()> {
    let response = client
        .put(url)
        .bearer_auth(token)
        .body(bytes)
        .send()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    if !response.status().is_success() {
        let err = response.text().await.unwrap_or_default();
        return Err(std::io::Error::other(format!(
            "Failed to upload to OneDrive: {}",
            err
        )));
    }
    Ok(())
}

/// Graph API のレジュームアップロードセッションを作成して uploadUrl を返す。
async fn create_upload_session(
    client: &reqwest::Client,
    auth_service: &AuthService,
    content_url: &str,
) -> std::io::Result<String> {
    // "…/content" → "…/createUploadSession"
    let session_url = content_url.replace(":/content", ":/createUploadSession");

    let token = auth_service
        .get_access_token()
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    #[derive(serde::Deserialize)]
    struct UploadSession {
        #[serde(rename = "uploadUrl")]
        upload_url: String,
    }

    let body = serde_json::json!({
        "item": { "@microsoft.graph.conflictBehavior": "replace" }
    });

    let resp = client
        .post(&session_url)
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    if !resp.status().is_success() {
        let err = resp.text().await.unwrap_or_default();
        return Err(std::io::Error::other(format!(
            "Failed to create upload session: {}",
            err
        )));
    }

    let session: UploadSession = resp
        .json()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    Ok(session.upload_url)
}

/// バックグラウンドで Graph API のアップロードセッションへチャンクを送信するタスク。
#[allow(clippy::too_many_arguments)]
async fn background_upload_task(
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    result_tx: std::sync::mpsc::Sender<std::io::Result<()>>,
    ack_tx: std::sync::mpsc::Sender<()>,
    client: reqwest::Client,
    upload_url: String,
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
) {
    let mut offset: u64 = 0;
    let mut upload_result: std::io::Result<()> = Ok(());

    let mut pending: Option<Vec<u8>> = rx.recv().await;

    loop {
        let chunk = match pending.take() {
            None => break,
            Some(c) => c,
        };

        if cancellation_token
            .as_ref()
            .is_some_and(|t| t.load(Ordering::Relaxed))
        {
            upload_result = Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "Upload cancelled",
            ));
            break;
        }

        let (peek, peek_is_last) = match rx.try_recv() {
            Ok(next_chunk) => (Some(next_chunk), false),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => (None, true),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => (None, false),
        };

        let chunk_len = chunk.len() as u64;
        let range_end = offset + chunk_len - 1;
        let total_str = if let Some(t) = total_size {
            t.to_string()
        } else if peek_is_last {
            (offset + chunk_len).to_string()
        } else {
            "*".to_string()
        };
        let range = format!("bytes {}-{}/{}", offset, range_end, total_str);

        let mut attempt = 0u32;
        let chunk_result: std::io::Result<()> = loop {
            attempt += 1;
            let resp = client
                .put(&upload_url)
                .header("Content-Range", &range)
                .header("Content-Length", chunk_len.to_string())
                .body(chunk.clone())
                .send()
                .await;

            match resp {
                Err(_e) if attempt < MAX_CHUNK_RETRIES => {
                    tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                }
                Err(e) => break Err(std::io::Error::other(e.to_string())),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        break Ok(());
                    } else if status.is_server_error() && attempt < MAX_CHUNK_RETRIES {
                        tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                    } else {
                        let body = r.text().await.unwrap_or_default();
                        break Err(std::io::Error::other(format!(
                            "Upload chunk failed ({}): {}",
                            range, body
                        )));
                    }
                }
            }
        };

        match chunk_result {
            Ok(()) => {
                offset += chunk_len;
                if let Some(cb) = &progress_callback {
                    cb(chunk_len);
                }
                let _ = ack_tx.send(());
                pending = if peek.is_some() {
                    peek
                } else {
                    rx.recv().await
                };
            }
            Err(e) => {
                upload_result = Err(e);
                drop(peek);
                while rx.recv().await.is_some() {}
                break;
            }
        }
    }

    let _ = result_tx.send(upload_result);
}

// ─── OneDriveStreamingReader ──────────────────────────────────────────────

/// 同期的な Read を提供する OneDrive ストリーミングリーダー。
struct OneDriveStreamingReader {
    rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl OneDriveStreamingReader {
    fn new(rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl std::io::Read for OneDriveStreamingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(chunk) = &self.pending {
                let remaining = chunk.len() - self.pending_offset;
                if remaining > 0 {
                    let to_copy = remaining.min(buf.len());
                    buf[..to_copy].copy_from_slice(
                        &chunk[self.pending_offset..self.pending_offset + to_copy],
                    );
                    self.pending_offset += to_copy;
                    if self.pending_offset >= chunk.len() {
                        self.pending = None;
                        self.pending_offset = 0;
                    }
                    return Ok(to_copy);
                }
            }

            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    self.pending = Some(bytes);
                    self.pending_offset = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0),
            }
        }
    }
}

// ─── OneDriveFileSystem 本体 ───────────────────────────────────────────────

pub struct OneDriveFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    pub drive_type: OneDriveType,
    base_url: String,
    /// 共有リンク URL → 正規 webUrl のキャッシュ（BackSpace ナビゲーション用）
    sharing_url_cache: std::sync::RwLock<std::collections::HashMap<String, String>>,
}

impl OneDriveFileSystem {
    pub fn new(auth_service: Arc<AuthService>, drive_type: OneDriveType) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            drive_type,
            base_url: "https://graph.microsoft.com/v1.0".to_string(),
            sharing_url_cache: std::sync::RwLock::new(std::collections::HashMap::new()),
        }
    }

    /// テスト用にベース URL を差し替える
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// OneDrive URL を `(url_prefix, item_path)` に分解する。
    fn parse_onedrive_path(path: &Path) -> (String, String) {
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

    /// `url_prefix` と `item_path`（デコード済み）から OneDrive VirtualPath URL を組み立てる。
    /// パスセグメントをパーセントエンコードして RFC 3986 準拠の URL を返す。
    fn build_onedrive_url(url_prefix: &str, item_path: &str) -> String {
        if item_path.is_empty() {
            url_prefix.to_string()
        } else {
            let encoded = item_path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| urlencoding::encode(s).into_owned())
                .collect::<Vec<_>>()
                .join("/");
            format!("{}/{}", url_prefix.trim_end_matches('/'), encoded)
        }
    }

    /// Graph API URL の `/me/drive/root:/{path}` 形式で使う item_path をパーセントエンコードする。
    /// `parse_onedrive_path` がデコードした item_path を API URL に埋め込む前に使用する。
    fn encode_item_path_for_api(item_path: &str) -> String {
        item_path
            .split('/')
            .map(|s| urlencoding::encode(s).into_owned())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// 共有リンクかどうかを判定する。
    fn is_sharing_url(url_str: &str) -> bool {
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

    /// SharePoint 共有リンクを解決してフォルダ内容を一覧する。
    async fn list_sharing_url_async(&self, sharing_url: &str) -> Result<Vec<FileItem>, AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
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
        let folder_web_url = shared_item.web_url.ok_or_else(|| {
            AppError::OneDriveError("Shared item has no webUrl".to_string())
        })?;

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
            let children =
                format!("{}/me/drive/items/{}/children", self.base_url, item_id);
            (canonical, children)
        } else {
            let children = format!(
                "{}/shares/{}/driveItem/children",
                self.base_url, share_id
            );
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
                let err_body = response.text().await.unwrap_or_default();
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
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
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

    async fn list_directory_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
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
                let err_body = response.text().await.unwrap_or_default();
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

    async fn get_item_async(&self, path: &Path) -> Result<FileItem, AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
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

    async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::OneDriveError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        Ok(true)
    }

    // ─── 書き込み系ヘルパー ───────────────────────────────────────────────

    /// パスからアイテムの Graph item id を解決する。
    async fn resolve_item_id_async(&self, item_path: &str) -> Result<String, AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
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

    async fn create_dir_async(&self, parent_path: &Path, name: &str) -> Result<(), AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::OneDriveError(format!(
                "Failed to create directory: {}",
                err_body
            )));
        }

        Ok(())
    }

    // ─── #60: create_file ────────────────────────────────────────────────

    async fn create_file_async(&self, parent_path: &Path, name: &str) -> Result<PathBuf, AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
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

    async fn rename_async(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::OneDriveError(format!(
                "Failed to rename: {}",
                err_body
            )));
        }

        Ok(())
    }

    // ─── #63: copy_item ──────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    async fn copy_item_async(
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
            let err_body = response.text().await.unwrap_or_default();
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
                        let err_body = monitor_resp.text().await.unwrap_or_default();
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

    async fn move_item_async(&self, src: &Path, dest_parent: &Path) -> Result<(), AppError> {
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
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::OneDriveError(format!(
                "Failed to move item: {}",
                err_body
            )));
        }

        Ok(())
    }
}

// ─── #53: FileSystem トレイト骨格 / #54-57: 各メソッド実装 ────────────────

impl FileSystem for OneDriveFileSystem {
    /// #54: ディレクトリ一覧取得（ページネーション対応）
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        block_on_async(self.list_directory_async(path))
    }

    /// #56: アイテム存在確認（404 = 存在しない）
    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.exists_async(path)).unwrap_or(false)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// 共有リンクを正規 URL に解決する。
    /// `list_sharing_url_async` で取得した webUrl をキャッシュから返す。
    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url_str = path.to_string_lossy();
        if !Self::is_sharing_url(url_str.as_ref()) {
            return None;
        }
        self.sharing_url_cache
            .read()
            .ok()
            .and_then(|cache| cache.get(url_str.as_ref()).map(PathBuf::from))
    }

    /// #55: アイテムメタデータ取得
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_item_async(path))
    }

    /// #57: ストリーミングダウンロード（バックグラウンドスレッド方式）
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (_, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/me/drive/root/content", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}:/content",
                self.base_url,
                Self::encode_item_path_for_api(&item_path)
            )
        };

        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, std::io::Error>>(4);
        let client = self.client.clone();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build Tokio runtime for OneDrive download");

            rt.block_on(async move {
                let mut response = match client.get(&url).bearer_auth(&token).send().await {
                    Ok(r) if r.status().is_success() => r,
                    Ok(r) => {
                        let err = r.text().await.unwrap_or_default();
                        let _ = tx.send(Err(std::io::Error::other(format!(
                            "Failed to download from OneDrive: {}",
                            err
                        ))));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(std::io::Error::other(e)));
                        return;
                    }
                };

                loop {
                    match response.chunk().await {
                        Ok(Some(bytes)) => {
                            if tx.send(Ok(bytes.to_vec())).is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx.send(Err(std::io::Error::other(e)));
                            break;
                        }
                    }
                }
            });
        });

        Ok(Box::new(OneDriveStreamingReader::new(rx)) as Box<dyn std::io::Read + Send>)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

// ─── #58-64: WritableFileSystem 実装 ─────────────────────────────────────

impl WritableFileSystem for OneDriveFileSystem {
    // ─── #59 ──────────────────────────────────────────────────────────────
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        let name = parent_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let parent_dir = parent_path.parent().unwrap_or_else(|| Path::new(""));
        block_on_async(self.create_dir_async(parent_dir, &name))
    }

    // ─── #60 ──────────────────────────────────────────────────────────────
    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))
    }

    // ─── #58 ──────────────────────────────────────────────────────────────
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        let (_, item_path) = Self::parse_onedrive_path(path);

        if item_path.is_empty() {
            return Err(AppError::OneDriveError(
                "Cannot write file content to drive root".to_string(),
            ));
        }

        let content_url = format!(
            "{}/me/drive/root:/{}:/content",
            self.base_url,
            Self::encode_item_path_for_api(&item_path)
        );

        // 4 MB 以下はシンプル PUT、それ以外（またはサイズ不明）はアップロードセッション
        let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);

        if !use_session {
            return Ok(Box::new(OneDriveWriter {
                mode: OneDriveUploadMode::SimplePut {
                    buffer: Vec::new(),
                    url: content_url,
                    auth_service: self.auth_service.clone(),
                    client: self.client.clone(),
                },
            }));
        }

        let upload_url = block_on_async(async {
            create_upload_session(&self.client, &self.auth_service, &content_url)
                .await
                .map_err(AppError::Io)
        })?;

        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
        let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

        let client = self.client.clone();
        let task_future = background_upload_task(
            rx,
            result_tx,
            ack_tx,
            client,
            upload_url,
            size_hint,
            progress_callback,
            cancellation_token,
        );

        let owned_runtime = match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(task_future);
                None
            }
            Err(_) => {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
                rt.spawn(task_future);
                Some(rt)
            }
        };

        Ok(Box::new(OneDriveWriter {
            mode: OneDriveUploadMode::UploadSession {
                chunk_buf: Vec::new(),
                tx: Some(tx),
                ack_rx,
                result_rx,
                _runtime: owned_runtime,
            },
        }))
    }

    // ─── #61 ──────────────────────────────────────────────────────────────
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(self.rename_async(target, new_name))
    }

    // ─── #62 ──────────────────────────────────────────────────────────────
    fn delete_items(
        &self,
        paths: &[PathBuf],
        _owner: Option<isize>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;

            for path in paths {
                let (_, item_path) = Self::parse_onedrive_path(path);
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
                    .delete(&url)
                    .bearer_auth(token.clone())
                    .send()
                    .await
                    .map_err(|e| AppError::OneDriveError(e.to_string()))?;

                if !response.status().is_success() {
                    let err_body = response.text().await.unwrap_or_default();
                    log::error!("Failed to delete {}: {}", path.display(), err_body);
                }
            }
            Ok(())
        })
    }

    // ─── #63 ──────────────────────────────────────────────────────────────
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        use crate::application::file_service::make_conflict_callback;
        use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;

        let total = srcs.len();
        let show_all_buttons = total > 1;
        let conflict_cb = make_conflict_callback(owner);
        let mut overwrite_all = false;
        let mut skip_all = false;

        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                let target_path = {
                    let s = dest.to_string_lossy();
                    PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), item_name))
                };

                if self.exists_async(&target_path).await.unwrap_or(false) {
                    if skip_all {
                        continue;
                    }
                    if !overwrite_all {
                        match conflict_cb(&item_name, show_all_buttons) {
                            OverwriteChoice::Overwrite => {}
                            OverwriteChoice::OverwriteAll => overwrite_all = true,
                            OverwriteChoice::Skip => continue,
                            OverwriteChoice::SkipAll => {
                                skip_all = true;
                                continue;
                            }
                            OverwriteChoice::Cancel => return Err(AppError::OperationCancelled),
                        }
                    }
                }

                self.copy_item_async(
                    src,
                    dest,
                    None,
                    progress_callback,
                    cancellation_token,
                    total,
                    i,
                )
                .await?;
            }
            Ok(())
        })
    }

    // ─── #64 ──────────────────────────────────────────────────────────────
    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        use crate::application::file_service::make_conflict_callback;
        use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;

        let total = srcs.len();
        let show_all_buttons = total > 1;
        let conflict_cb = make_conflict_callback(owner);
        let mut overwrite_all = false;
        let mut skip_all = false;

        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                let target_path = {
                    let s = dest.to_string_lossy();
                    PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), item_name))
                };

                if self.exists_async(&target_path).await.unwrap_or(false) {
                    if skip_all {
                        continue;
                    }
                    if !overwrite_all {
                        match conflict_cb(&item_name, show_all_buttons) {
                            OverwriteChoice::Overwrite => {}
                            OverwriteChoice::OverwriteAll => overwrite_all = true,
                            OverwriteChoice::Skip => continue,
                            OverwriteChoice::SkipAll => {
                                skip_all = true;
                                continue;
                            }
                            OverwriteChoice::Cancel => return Err(AppError::OperationCancelled),
                        }
                    }
                }

                if let Some(callback) = progress_callback {
                    callback(ProgressInfo {
                        total_items: total,
                        processed_items: i,
                        total_bytes: 1,
                        processed_bytes: 0,
                        current_item_name: item_name.clone(),
                    });
                }

                self.move_item_async(src, dest).await?;

                if let Some(callback) = progress_callback {
                    callback(ProgressInfo {
                        total_items: total,
                        processed_items: i + 1,
                        total_bytes: 1,
                        processed_bytes: 1,
                        current_item_name: item_name,
                    });
                }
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
        block_on_async(self.copy_item_async(src, dest_parent, Some(new_name), None, None, 1, 0))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_consumer_onedrive_root() {
        let path = PathBuf::from("https://onedrive.live.com");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(prefix, "https://onedrive.live.com");
        assert_eq!(item_path, "");
    }

    #[test]
    fn test_parse_consumer_onedrive_subfolder() {
        let path = PathBuf::from("https://onedrive.live.com/Documents/folder");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(prefix, "https://onedrive.live.com");
        assert_eq!(item_path, "Documents/folder");
    }

    #[test]
    fn test_parse_consumer_onedrive_with_personal_user_id() {
        // ブラウザの ?id= から展開された personal/{user_id}/{path} 形式
        let path = PathBuf::from(
            "https://onedrive.live.com/personal/351b05e83ae50a44/Documents/Temp",
        );
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(prefix, "https://onedrive.live.com");
        // personal/{user_id} はドライブコンテナのため除外し、Documents/Temp のみが item_path になる
        assert_eq!(item_path, "Documents/Temp");
    }

    #[test]
    fn test_parse_consumer_onedrive_personal_root() {
        // personal/{user_id} のみ（アイテムなし）→ ドライブルート
        let path =
            PathBuf::from("https://onedrive.live.com/personal/351b05e83ae50a44");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(prefix, "https://onedrive.live.com");
        assert_eq!(item_path, "");
    }

    #[test]
    fn test_parse_business_onedrive_root() {
        let path = PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(
            prefix,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com"
        );
        assert_eq!(item_path, "");
    }

    #[test]
    fn test_parse_business_onedrive_library_root() {
        // ライブラリルート（Documents フォルダ）のみの場合
        let path =
            PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        // "Documents" はドライブルートに相当するため url_prefix に含まれ、item_path は空
        assert_eq!(
            prefix,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
        );
        assert_eq!(item_path, "");
    }

    #[test]
    fn test_parse_business_onedrive_subfolder() {
        let path = PathBuf::from(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder",
        );
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        // "Documents" はドライブルートに相当するため url_prefix に含め、item_path から除外する
        assert_eq!(
            prefix,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
        );
        assert_eq!(item_path, "folder");
    }

    #[test]
    fn test_parse_business_onedrive_nested_subfolder() {
        // ネストしたサブフォルダの場合
        let path = PathBuf::from(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder/sub",
        );
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(
            prefix,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
        );
        assert_eq!(item_path, "folder/sub");
    }

    #[test]
    fn test_build_onedrive_url_empty_path() {
        let url = OneDriveFileSystem::build_onedrive_url("https://onedrive.live.com", "");
        assert_eq!(url, "https://onedrive.live.com");
    }

    #[test]
    fn test_build_onedrive_url_with_path() {
        let url =
            OneDriveFileSystem::build_onedrive_url("https://onedrive.live.com", "Documents/folder");
        assert_eq!(url, "https://onedrive.live.com/Documents/folder");
    }

    #[test]
    fn test_build_onedrive_url_business() {
        let url = OneDriveFileSystem::build_onedrive_url(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com",
            "Documents/report.xlsx",
        );
        assert_eq!(
            url,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx"
        );
    }

    #[test]
    fn test_parse_business_portal_url_my() {
        // ブラウザのポータル URL (https://tenant-my.sharepoint.com/my) はルートとして扱う
        let path = PathBuf::from("https://nkodamatest-my.sharepoint.com/my");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(prefix, "https://nkodamatest-my.sharepoint.com");
        assert_eq!(item_path, "");
    }
}
