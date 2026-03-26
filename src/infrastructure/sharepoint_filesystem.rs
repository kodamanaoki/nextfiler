use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, WritableFileSystem};
use crate::domain::virtual_path::VirtualPath;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

fn block_on_async<F, R>(future: F) -> R
where
    F: std::future::Future<Output = R> + Send,
    R: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => std::thread::scope(|s| s.spawn(move || rt.block_on(future)).join().unwrap()),
        Err(_) => {
            // tokioコンテキストが存在しない場合（ワーカースレッド等）、新しくランタイムを作成して実行する
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(future)
        }
    }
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
    #[serde(rename = "webUrl")]
    web_url: Option<String>,
}

#[derive(Deserialize, Debug)]
#[allow(dead_code)]
struct GraphMonitorResponse {
    #[serde(rename = "percentageComplete")]
    percentage_complete: Option<f64>,
    status: Option<String>,
    error: Option<serde_json::Value>,
}

use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Files up to this size use the simple PUT endpoint (Graph API limit: 4 MB).
const SIMPLE_UPLOAD_LIMIT: usize = 4 * 1024 * 1024;
/// Each upload-session chunk must be a multiple of 320 KiB; 4 × 320 KiB ≈ 1.25 MiB gives
/// fine-grained progress updates without excessive HTTP round-trips.
const SESSION_CHUNK_SIZE: usize = 4 * 327_680; // 1.25 MiB = 4 × 320 KiB
/// Maximum number of retry attempts for a failed chunk upload.
const MAX_CHUNK_RETRIES: u32 = 3;

/// Internal upload strategy for [`SharePointWriter`].
enum SharePointUploadMode {
    /// Files ≤ SIMPLE_UPLOAD_LIMIT: buffer everything then use a single PUT on flush.
    SimplePut {
        buffer: Vec<u8>,
        url: String,
        auth_service: Arc<AuthService>,
        client: reqwest::Client,
    },
    /// Files > SIMPLE_UPLOAD_LIMIT: stream chunks to a background Tokio task that
    /// owns the upload session.  After each chunk upload the background task sends an
    /// ACK through `ack_rx`, causing `write()` to block at actual upload speed.  This
    /// makes progress callbacks in `cross_fs_copy_items` reflect real upload throughput
    /// rather than instant local-read speed.
    UploadSession {
        /// Accumulates bytes until SESSION_CHUNK_SIZE is reached.
        chunk_buf: Vec<u8>,
        /// Sending side; set to `None` in `flush()` to signal EOF to the background task.
        tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
        /// Receives one `()` per successfully uploaded chunk; `write()` blocks on this
        /// after each `blocking_send` so the caller experiences real upload latency.
        ack_rx: std::sync::mpsc::Receiver<()>,
        /// Receives the final upload result from the background task.
        result_rx: std::sync::mpsc::Receiver<std::io::Result<()>>,
        /// Owned runtime created when no Tokio context was available at construction time.
        /// Kept alive here so the background task continues running until `flush()` completes.
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

pub struct SharePointWriter {
    mode: SharePointUploadMode,
}

/// A synchronous `Read` implementation that streams a SharePoint file download
/// from a background thread.  The background thread owns a single-threaded
/// Tokio runtime and feeds byte chunks through a bounded channel; `read()`
/// blocks on the receiving end, so callers (e.g. `cross_fs_copy_items`) see
/// real network latency between each chunk and can report accurate progress.
struct SharePointStreamingReader {
    rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
    /// Bytes that arrived in the last chunk but haven't been consumed yet.
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl SharePointStreamingReader {
    fn new(rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl std::io::Read for SharePointStreamingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            // Drain the current pending chunk first.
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

            // Need the next chunk from the download thread.
            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    self.pending = Some(bytes);
                    self.pending_offset = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0), // Channel closed — background thread finished (EOF).
            }
        }
    }
}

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
            "Failed to upload to SharePoint: {}",
            err
        )));
    }
    Ok(())
}

/// Creates a Graph API resumable upload session and returns the `uploadUrl`.
async fn create_upload_session(
    client: &reqwest::Client,
    auth_service: &AuthService,
    content_url: &str,
) -> std::io::Result<String> {
    // ".../root:/{path}:/content"  →  ".../root:/{path}:/createUploadSession"
    let session_url = content_url.replace(":/content", ":/createUploadSession");

    let token = auth_service
        .get_access_token()
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    #[derive(serde::Deserialize)]
    struct UploadSession {
        #[serde(rename = "uploadUrl")]
        upload_url: String,
    }

    let session_body = serde_json::json!({
        "item": { "@microsoft.graph.conflictBehavior": "replace" }
    });

    let session_resp = client
        .post(&session_url)
        .bearer_auth(&token)
        .json(&session_body)
        .send()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    if !session_resp.status().is_success() {
        let err = session_resp.text().await.unwrap_or_default();
        return Err(std::io::Error::other(format!(
            "Failed to create upload session: {}",
            err
        )));
    }

    let session: UploadSession = session_resp
        .json()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    Ok(session.upload_url)
}

/// Background Tokio task that receives file chunks and uploads them to an
/// already-created Graph API upload session.  Runs entirely on the existing
/// Tokio runtime — no `block_on_async` is used here.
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

    // Peek-ahead: hold the current chunk until we know whether the next chunk
    // exists, so we can set a concrete total in the final Content-Range.
    let mut pending: Option<Vec<u8>> = rx.recv().await;

    loop {
        let chunk = match pending.take() {
            None => break, // channel drained → all chunks uploaded
            Some(c) => c,
        };

        // Check cancellation before uploading this chunk.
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

        // Non-blocking peek: check whether the next chunk is already queued.
        // Using try_recv() instead of a blocking recv() avoids the deadlock that
        // would occur with the ACK mechanism: if the writer is blocked in
        // ack_rx.recv() waiting for the ACK of the current chunk, a blocking
        // rx.recv().await here would wait forever for a chunk that the writer
        // won't send until it gets the ACK — a classic circular wait.
        //
        // Disconnected = channel closed (flush() dropped the sender) → last chunk.
        // Empty        = no next chunk buffered yet; is_last remains false until we
        //                check again after the upload (channel may close by then).
        let (peek, peek_is_last) = match rx.try_recv() {
            Ok(next_chunk) => (Some(next_chunk), false),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => (None, true),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => (None, false),
        };

        // Build the Content-Range header value.
        let chunk_len = chunk.len() as u64;
        let range_end = offset + chunk_len - 1;
        let total_str = if let Some(t) = total_size {
            t.to_string()
        } else if peek_is_last {
            // Compute the concrete total from what we have uploaded so far.
            (offset + chunk_len).to_string()
        } else {
            "*".to_string()
        };
        let range = format!("bytes {}-{}/{}", offset, range_end, total_str);

        // Upload this chunk with up to MAX_CHUNK_RETRIES retry attempts.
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
                    // 200 OK / 201 Created = done; 202 Accepted = more chunks expected.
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
                // Notify write() that this chunk has been uploaded.  The writer is
                // now unblocked and may enqueue the next chunk, making
                // `rx.recv().await` below safe (no circular wait).
                let _ = ack_tx.send(());
                // Use the already-peeked chunk if available; otherwise wait for the
                // next one (safe now that the ACK has been sent).
                pending = if peek.is_some() {
                    peek
                } else {
                    rx.recv().await
                };
            }
            Err(e) => {
                upload_result = Err(e);
                // Drain the receiver so any blocking_send in the caller can unblock.
                drop(peek);
                while rx.recv().await.is_some() {}
                break;
            }
        }
    }

    // Send the result back to flush() which is blocking on result_rx.recv().
    let _ = result_tx.send(upload_result);
}

impl std::io::Write for SharePointWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &mut self.mode {
            SharePointUploadMode::SimplePut { buffer, .. } => {
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            SharePointUploadMode::UploadSession {
                chunk_buf,
                tx,
                ack_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                // Send full SESSION_CHUNK_SIZE chunks to the background task and then
                // wait for the per-chunk ACK.  Blocking on the ACK makes write() return
                // only after the chunk has actually been uploaded, so the caller's
                // progress callbacks (in cross_fs_copy_items) fire at real upload speed
                // rather than at instant local-read speed.
                while chunk_buf.len() >= SESSION_CHUNK_SIZE {
                    let chunk: Vec<u8> = chunk_buf.drain(..SESSION_CHUNK_SIZE).collect();
                    if let Some(sender) = tx.as_ref() {
                        sender.blocking_send(chunk).map_err(|_| {
                            std::io::Error::other("Upload task terminated unexpectedly")
                        })?;
                        // Block until the background task confirms the chunk was uploaded.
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
            SharePointUploadMode::SimplePut {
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
                // Small file: a single block_on_async for one PUT is acceptable.
                block_on_async(async move {
                    let token = auth_service
                        .get_access_token()
                        .map_err(|e| std::io::Error::other(e.to_string()))?;
                    do_simple_put(&client, &token, &url, bytes).await
                })
            }
            SharePointUploadMode::UploadSession {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                // Send any remaining bytes as the final chunk.
                let remaining = std::mem::take(chunk_buf);
                if !remaining.is_empty()
                    && let Some(sender) = tx.as_ref()
                {
                    sender.blocking_send(remaining).map_err(|_| {
                        std::io::Error::other("Upload task terminated unexpectedly")
                    })?;
                }
                // Close the channel: dropping the sender signals EOF to the background task.
                *tx = None;
                // Block until the background task sends its result.
                result_rx
                    .recv()
                    .map_err(|_| std::io::Error::other("Upload task did not return a result"))?
            }
        }
    }
}

pub struct SharePointFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    drive_id_cache: RwLock<HashMap<(String, String), String>>,
    /// 共有リンク URL → 解決済み folder_web_url のキャッシュ
    sharing_url_cache: RwLock<HashMap<String, String>>,
    base_url: String,
}

impl SharePointFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            drive_id_cache: RwLock::new(HashMap::new()),
            sharing_url_cache: RwLock::new(HashMap::new()),
            base_url: "https://graph.microsoft.com/v1.0".to_string(),
        }
    }

    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// SharePoint 共有リンク（/:f:/s/ 等）かどうかを判定する。
    fn is_sharing_url(url_str: &str) -> bool {
        // 共有リンクはパスに /:X:/s/ または /:X:/g/ のセグメントを含む
        url_str.contains("/:") && (url_str.contains(":/s/") || url_str.contains(":/g/"))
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
        log::debug!(
            "[SharePoint::list_sharing_url_async] sharing_url: {:?}",
            sharing_url
        );
        let share_id = Self::encode_sharing_url(sharing_url);
        let token = self.get_token()?;

        // 共有アイテムのメタデータ（webUrl）を取得する
        #[derive(serde::Deserialize)]
        struct SharedItem {
            #[serde(rename = "webUrl")]
            web_url: Option<String>,
        }

        let item_url = format!("{}/shares/{}/driveItem", self.base_url, share_id);
        let response = self
            .client
            .get(&item_url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Graph API error (driveItem): {}",
                err_body
            )));
        }

        let shared_item: SharedItem = response
            .json()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        let folder_web_url = shared_item
            .web_url
            .ok_or_else(|| AppError::SharePointError("Shared item has no webUrl".to_string()))?;
        log::debug!(
            "[SharePoint::list_sharing_url_async] folder_web_url: {:?}",
            folder_web_url
        );

        // 共有リンク → 解決済み URL をキャッシュに保存する（BackSpace による go_up 時に使用）
        if let Ok(mut cache) = self.sharing_url_cache.write() {
            cache.insert(sharing_url.to_string(), folder_web_url.clone());
        }

        // 親ディレクトリ URL: SharePoint URL のパスの末尾セグメントを除去する
        let parent_url = {
            let vp = VirtualPath::from_string(&folder_web_url);
            vp.parent()
                .map(|p| p.display_path())
                .unwrap_or_else(|| folder_web_url.clone())
        };

        let mut items = Vec::new();
        items.push(FileItem::new(
            "..".to_string(),
            PathBuf::from(parent_url),
            FileType::ParentDir,
            0,
            None,
            0,
        ));

        // 子アイテムを取得する
        let children_url = format!("{}/shares/{}/driveItem/children", self.base_url, share_id);
        let response = self
            .client
            .get(&children_url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::SharePointError(format!(
                "Graph API error (children): {}",
                err_body
            )));
        }

        let json: GraphResponse<GraphItem> = response
            .json()
            .await
            .map_err(|e| AppError::SharePointError(e.to_string()))?;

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
                PathBuf::from(format!("{}/{}", folder_web_url, gi.name))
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

        Ok(items)
    }

    /// パス文字列を (site_url, library_name_or_drive_id, item_path) に分割
    ///
    /// 新形式: https:// URL → VirtualPath::parse_sharepoint_url_parts() で分割
    /// 旧形式 (後方互換): site_url|drive_id|item_path のパイプ区切り
    fn parse_drive_path(path: &Path) -> (String, String, String) {
        let path_str = path.to_string_lossy();
        log::debug!("[SharePoint::parse_drive_path] input path: {:?}", path_str);

        // https:// 形式の SharePoint URL
        if path_str.starts_with("https://")
            && let Some((site_url, library, item_path)) =
                crate::domain::virtual_path::VirtualPath::parse_sharepoint_url_parts(&path_str)
        {
            log::debug!(
                "[SharePoint::parse_drive_path] parsed → site_url={:?}, library={:?}, item_path={:?}",
                site_url,
                library,
                item_path
            );
            return (site_url, library, item_path);
        }

        // 後方互換: パイプ区切り形式 (site_url|drive_id|item_path)
        let mut parts = path_str.splitn(3, '|');
        let site_url = parts.next().unwrap_or("").to_string();

        if let Some(drive_id) = parts.next() {
            let item_path = parts.next().unwrap_or("").to_string();
            (site_url, drive_id.to_string(), item_path.replace('\\', "/"))
        } else {
            let mut parts = path_str.splitn(2, '/');
            let drive_id = parts.next().unwrap_or("").to_string();
            let item_path = parts.next().unwrap_or("").to_string();
            (String::new(), drive_id, item_path.replace('\\', "/"))
        }
    }

    /// Graph API URL の `/drives/{id}/root:/{path}` 形式で使う `item_path` を
    /// パーセントエンコードする。`parse_drive_path` がデコードした item_path を
    /// API URL に埋め込む前に使用する。
    fn encode_item_path_for_api(item_path: &str) -> String {
        item_path
            .split('/')
            .map(|s| urlencoding::encode(s).into_owned())
            .collect::<Vec<_>>()
            .join("/")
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
            format!("{}/drives/{}/root", self.base_url, drive_id)
        } else {
            format!(
                "{}/drives/{}/root:/{}",
                self.base_url,
                drive_id,
                Self::encode_item_path_for_api(&item_path)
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
            format!("{}/drives/{}/root", self.base_url, drive_id)
        } else {
            format!(
                "{}/drives/{}/root:/{}",
                self.base_url,
                drive_id,
                Self::encode_item_path_for_api(&item_path)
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

        let full_item_path = if item_path.is_empty() {
            gi.name.clone()
        } else {
            format!("{}/{}", item_path, gi.name)
        };
        Ok(FileItem::new(
            gi.name,
            PathBuf::from(VirtualPath::build_sharepoint_url(
                &site_url,
                &drive_id_or_name,
                &full_item_path,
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
            format!("{}/drives/{}/root/children", self.base_url, drive_id)
        } else {
            format!(
                "{}/drives/{}/root:/{}:/children",
                self.base_url,
                drive_id,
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

        let encoded_name = urlencoding::encode(name).into_owned();
        let url = if item_path.is_empty() {
            format!(
                "{}/drives/{}/root:/{}:/content",
                self.base_url, drive_id, encoded_name
            )
        } else {
            format!(
                "{}/drives/{}/root:/{}/{}:/content",
                self.base_url,
                drive_id,
                Self::encode_item_path_for_api(&item_path),
                encoded_name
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

        let full_item_path = if item_path.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", item_path, name)
        };
        Ok(PathBuf::from(VirtualPath::build_sharepoint_url(
            &site_url,
            &drive_id_or_name,
            &full_item_path,
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        total_items: usize,
        item_index: usize,
    ) -> Result<(), AppError> {
        let item_name = src
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        // Fix B: 操作開始前に 0% を通知してダイアログを早期生成させる
        if let Some(callback) = progress_callback {
            callback(crate::domain::file_system::ProgressInfo {
                total_items,
                processed_items: item_index,
                total_bytes: 100,
                processed_bytes: 0,
                current_item_name: item_name.clone(),
            });
        }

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
        // conflictBehavior はリクエストボディではなく URL クエリパラメータとして渡す必要がある。
        // ボディに含めると SharePoint が無視してデフォルト (fail) が適用され nameAlreadyExists になる。
        // 参考: https://github.com/OneDrive/onedrive-api-docs/issues/981
        let url = format!(
            "{}/drives/{}/root:/{}:/copy?@microsoft.graph.conflictBehavior=replace",
            self.base_url,
            src_drive_id,
            Self::encode_item_path_for_api(&src_item_path)
        );

        let dest_item_id = self
            .resolve_item_id(&dest_drive_id, &dest_item_path)
            .await?;

        let mut body = serde_json::json!({
            "parentReference": { "driveId": dest_drive_id, "id": dest_item_id }
        });
        if let Some(name) = new_name {
            body["name"] = serde_json::json!(name);
        }

        let response = self
            .client
            .post(&url)
            .bearer_auth(token.clone())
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

        // Monitor progress if 202 Accepted and Location header is present
        #[allow(clippy::collapsible_if)]
        if response.status() == reqwest::StatusCode::ACCEPTED {
            if let Some(location_url) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
            {
                let mut first_poll = true;
                loop {
                    // Check for cancellation
                    if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }

                    // 初回はすぐポーリング、2回目以降は待機（速く完了するコピーの進捗を捕捉するため）
                    if first_poll {
                        first_poll = false;
                    } else {
                        tokio::time::sleep(Duration::from_millis(1500)).await;

                        // Check for cancellation again after sleep
                        if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                            return Err(AppError::OperationCancelled);
                        }
                    }

                    let monitor_response = self
                        .client
                        .get(location_url)
                        .send()
                        .await
                        .map_err(|e| AppError::SharePointError(e.to_string()))?;

                    if !monitor_response.status().is_success() {
                        let err_body = monitor_response.text().await.unwrap_or_default();
                        return Err(AppError::SharePointError(format!(
                            "Monitor polling failed: {}",
                            err_body
                        )));
                    }

                    let monitor_data: GraphMonitorResponse = monitor_response
                        .json()
                        .await
                        .map_err(|e| AppError::SharePointError(e.to_string()))?;

                    let is_completed = if let Some(status) = monitor_data.status.as_deref() {
                        if status == "failed" {
                            return Err(AppError::SharePointError(format!(
                                "Copy job failed: {:?}",
                                monitor_data.error
                            )));
                        }
                        status == "completed"
                    } else {
                        false
                    };

                    if let Some(callback) = progress_callback {
                        // Graph API の監視レスポンスには実バイト数が含まれないため、
                        // total_bytes=100 を固定スケールとして使い、processed_bytes に
                        // percentage_complete (0〜100) の値をマップする百分率代用方式。
                        let mut progress = crate::domain::file_system::ProgressInfo {
                            total_items,
                            processed_items: if is_completed {
                                item_index + 1
                            } else {
                                item_index
                            },
                            total_bytes: 100, // 固定スケール（実バイト数ではなく百分率の分母）
                            processed_bytes: 0,
                            current_item_name: item_name.clone(),
                        };
                        if let Some(percent) = monitor_data.percentage_complete {
                            progress.processed_bytes = percent.round() as u64; // 0〜100 の百分率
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
        } else {
            // 即時完了 (200/201) の場合も百分率代用で total_bytes=100, processed_bytes=100 を返す。
            // Graph API がバイト転送情報を提供しないため、ポーリングブランチと同じスケールを維持する。
            if let Some(callback) = progress_callback {
                let progress = crate::domain::file_system::ProgressInfo {
                    total_items,
                    processed_items: item_index + 1,
                    total_bytes: 100, // 固定スケール（実バイト数ではなく百分率の分母）
                    processed_bytes: 100, // 完了 = 100%
                    current_item_name: item_name.clone(),
                };
                callback(progress);
            }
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
            "{}/drives/{}/root:/{}",
            self.base_url,
            src_drive_id,
            Self::encode_item_path_for_api(&src_item_path)
        );

        let dest_item_id = self
            .resolve_item_id(&dest_drive_id, &dest_item_path)
            .await?;

        let body = serde_json::json!({
            "parentReference": { "driveId": dest_drive_id, "id": dest_item_id }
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
            "{}/sites/{}",
            self.base_url,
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
        let url = format!("{}/sites/{}/drives", self.base_url, site_id);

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

    /// graph item id を解決
    async fn resolve_item_id(&self, drive_id: &str, item_path: &str) -> Result<String, AppError> {
        let token = self.get_token()?;
        let url = if item_path.is_empty() {
            format!("{}/drives/{}/root", self.base_url, drive_id)
        } else {
            format!(
                "{}/drives/{}/root:/{}",
                self.base_url,
                drive_id,
                Self::encode_item_path_for_api(item_path)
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
                "Failed to resolve item ID: {}",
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
            .ok_or_else(|| AppError::SharePointError("Item ID not found in response".to_string()))
    }

    async fn list_directory_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        log::debug!("[SharePoint::list_directory_async] path: {:?}", path);
        let url_str = path.to_string_lossy();
        if Self::is_sharing_url(url_str.as_ref()) {
            return self.list_sharing_url_async(url_str.as_ref()).await;
        }
        let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(path);
        log::debug!(
            "[SharePoint::list_directory_async] site_url={:?}, drive_id_or_name={:?}, item_path={:?}",
            site_url,
            drive_id_or_name,
            item_path
        );
        let drive_id = self
            .resolve_drive_id_cached(&site_url, &drive_id_or_name)
            .await?;
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/drives/{}/root/children", self.base_url, drive_id)
        } else {
            format!(
                "{}/drives/{}/root:/{}:/children",
                self.base_url,
                drive_id,
                Self::encode_item_path_for_api(&item_path)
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

        // ライブラリルート以外の場合、".." 親フォルダーアイテムを先頭に追加
        if !item_path.is_empty() {
            let parent_item_path = match item_path.rfind('/') {
                Some(pos) => item_path[..pos].to_string(),
                None => String::new(),
            };
            let parent_virtual_path =
                VirtualPath::build_sharepoint_url(&site_url, &drive_id_or_name, &parent_item_path);
            items.push(FileItem::new(
                "..".to_string(),
                PathBuf::from(parent_virtual_path),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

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
                PathBuf::from(VirtualPath::build_sharepoint_url(
                    &site_url,
                    &drive_id_or_name,
                    &new_item_path,
                )),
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

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        // Resolve metadata (drive ID, token) synchronously — these are cheap
        // cached lookups — then hand off the actual HTTP streaming to a
        // background thread so that `cross_fs_copy_items` sees real per-chunk
        // latency and can report meaningful progress.
        let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(path);
        let drive_id = block_on_async(async {
            self.resolve_drive_id_cached(&site_url, &drive_id_or_name)
                .await
        })?;
        let token = self.get_token()?;

        let url = format!(
            "{}/drives/{}/root:/{}:/content",
            self.base_url,
            drive_id,
            Self::encode_item_path_for_api(&item_path)
        );

        // Bounded channel: at most 4 in-flight chunks to cap memory usage while
        // keeping the downloader one step ahead of the writer.
        // Bounded channel: at most 4 in-flight chunks to cap memory usage while
        // keeping the downloader one step ahead of the writer.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, std::io::Error>>(4);
        let client = self.client.clone();

        std::thread::spawn(move || {
            // Each spawned thread gets its own single-threaded Tokio runtime so
            // we never need to worry about whether a runtime is already active.
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build Tokio runtime for SharePoint download");

            rt.block_on(async move {
                let mut response = match client.get(&url).bearer_auth(&token).send().await {
                    Ok(r) if r.status().is_success() => r,
                    Ok(r) => {
                        let err = r.text().await.unwrap_or_default();
                        let _ = tx.send(Err(std::io::Error::other(format!(
                            "Failed to download from SharePoint: {}",
                            err
                        ))));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(std::io::Error::other(e)));
                        return;
                    }
                };

                // Stream response body in network-sized chunks.  `chunk()` does
                // not require the `stream` reqwest feature.
                loop {
                    match response.chunk().await {
                        Ok(Some(bytes)) => {
                            if tx.send(Ok(bytes.to_vec())).is_err() {
                                // Reader was dropped; abort early.
                                break;
                            }
                        }
                        Ok(None) => break, // EOF
                        Err(e) => {
                            let _ = tx.send(Err(std::io::Error::other(e)));
                            break;
                        }
                    }
                }
                // `tx` is dropped here, which closes the channel and signals EOF
                // to the `SharePointStreamingReader`.
            });
        });

        Ok(Box::new(SharePointStreamingReader::new(rx)) as Box<dyn std::io::Read + Send>)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url_str = path.to_string_lossy();
        if Self::is_sharing_url(url_str.as_ref()) {
            let cache = self.sharing_url_cache.read().ok()?;
            cache.get(url_str.as_ref()).map(PathBuf::from)
        } else {
            None
        }
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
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

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        // Resolve drive ID: block_on_async is acceptable here because we are only
        // making a metadata API call, not streaming any file data.
        let (url, use_session) = block_on_async(async {
            let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(path);
            let drive_id = self
                .resolve_drive_id_cached(&site_url, &drive_id_or_name)
                .await?;

            if item_path.is_empty() {
                return Err(AppError::SharePointError(
                    "Cannot write file content to root".to_string(),
                ));
            }

            let url = format!(
                "{}/drives/{}/root:/{}:/content",
                self.base_url,
                drive_id,
                Self::encode_item_path_for_api(&item_path)
            );

            // Use the resumable session path when the file is known to be large or
            // when size is unknown (safe default to avoid OOM on very large files).
            let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);
            Ok((url, use_session))
        })?;

        if !use_session {
            return Ok(Box::new(SharePointWriter {
                mode: SharePointUploadMode::SimplePut {
                    buffer: Vec::new(),
                    url,
                    auth_service: self.auth_service.clone(),
                    client: self.client.clone(),
                },
            }));
        }

        // Create the upload session upfront: another single metadata call.
        let upload_url = block_on_async(async {
            create_upload_session(&self.client, &self.auth_service, &url)
                .await
                .map_err(AppError::Io)
        })?;

        // Channel for sending file chunks to the background upload task.
        // Capacity 2: provides backpressure so at most 2 chunks are buffered in flight.
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
        // Channel for the background task to return its final result to flush().
        let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        // Per-chunk ACK channel: background task sends () after each successful chunk
        // upload so write() can block at actual upload speed for accurate progress.
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

        // Spawn the background upload task on the existing Tokio runtime.
        // If no runtime is available (e.g., in synchronous unit tests), create a
        // temporary multi-threaded runtime owned by the writer.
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

        Ok(Box::new(SharePointWriter {
            mode: SharePointUploadMode::UploadSession {
                chunk_buf: Vec::new(),
                tx: Some(tx),
                ack_rx,
                result_rx,
                _runtime: owned_runtime,
            },
        }))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;

            let (site_url, drive_id_or_name, item_path) = Self::parse_drive_path(target);
            let drive_id = self
                .resolve_drive_id_cached(&site_url, &drive_id_or_name)
                .await?;

            let url = format!(
                "{}/drives/{}/root:/{}",
                self.base_url,
                drive_id,
                Self::encode_item_path_for_api(&item_path)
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
                    "{}/drives/{}/root:/{}",
                    self.base_url,
                    drive_id,
                    Self::encode_item_path_for_api(&item_path)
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
        owner: Option<isize>,
        progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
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
                if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                // 競合チェック: コピー先に同名ファイルが存在する場合はユーザーに確認する
                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let target_path = {
                    let s = dest.to_string_lossy();
                    if s.starts_with("https://") {
                        std::path::PathBuf::from(format!(
                            "{}/{}",
                            s.trim_end_matches('/'),
                            item_name
                        ))
                    } else {
                        dest.join(&item_name)
                    }
                };
                // block_on_async のネストを避けるため exists_async を直接 await する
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

    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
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
                if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                // 競合チェック: 移動先に同名ファイルが存在する場合はユーザーに確認する
                let target_path = {
                    let s = dest.to_string_lossy();
                    if s.starts_with("https://") {
                        std::path::PathBuf::from(format!(
                            "{}/{}",
                            s.trim_end_matches('/'),
                            item_name
                        ))
                    } else {
                        dest.join(&item_name)
                    }
                };
                // block_on_async のネストを避けるため exists_async を直接 await する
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

                // Fix B: 各ファイル移動前に 0% を通知してダイアログを早期生成させる
                if let Some(callback) = progress_callback {
                    callback(crate::domain::file_system::ProgressInfo {
                        total_items: total,
                        processed_items: i,
                        total_bytes: 1,
                        processed_bytes: 0,
                        current_item_name: item_name.clone(),
                    });
                }

                self.move_item_async(src, dest).await?;

                if let Some(callback) = progress_callback {
                    callback(crate::domain::file_system::ProgressInfo {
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
    use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, TokenStorage};
    use mockito::Server;
    use std::sync::Arc;

    struct DummyProvider;
    impl AuthTokenProvider for DummyProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(AuthToken {
                access_token: "dummy_token".to_string(),
                refresh_token: None,
                expires_at: Some(
                    std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
                ),
                user_email: None,
                user_display_name: None,
            })
        }
        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, AppError> {
            Err(AppError::AuthenticationError("Not supported".to_string()))
        }
    }

    struct DummyStorage;
    impl TokenStorage for DummyStorage {
        fn save(&self, _token: &AuthToken) -> Result<(), AppError> {
            Ok(())
        }
        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(None)
        }
        fn clear(&self) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn create_test_fs(url: &str) -> SharePointFileSystem {
        let auth_service = Arc::new(AuthService::new(
            Arc::new(DummyProvider),
            Arc::new(DummyStorage),
            AuthConfig {
                client_id: "dummy".to_string(),
                tenant_id: "dummy".to_string(),
                scopes: vec![],
                service_type: crate::domain::auth::ServiceType::SharePoint,
            },
        ));
        auth_service.start_login(None).unwrap();
        SharePointFileSystem::new(auth_service).with_base_url(url)
    }

    #[tokio::test]
    async fn test_exists_async_found() {
        let mut server = Server::new_async().await;
        let path = Path::new("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create_async()
            .await;

        let _mock_item = server.mock("GET", "/drives/drive1/root:/folder/file.txt")
            .with_status(200)
            .with_body(r#"{"id": "item1", "name": "file.txt", "size": 1024, "lastModifiedDateTime": "2026-03-08T12:00:00Z"}"#)
            .create_async().await;

        let fs = create_test_fs(&server.url());
        let exists = fs.exists_async(path).await.unwrap();

        assert!(exists);
        _mock_site.assert_async().await;
        _mock_drives.assert_async().await;
        _mock_item.assert_async().await;
    }

    #[tokio::test]
    async fn test_exists_async_not_found() {
        let mut server = Server::new_async().await;
        let path = Path::new("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create_async()
            .await;

        let _mock_item = server
            .mock("GET", "/drives/drive1/root:/folder/file.txt")
            .with_status(404)
            .create_async()
            .await;

        let fs = create_test_fs(&server.url());
        let exists = fs.exists_async(path).await.unwrap();

        assert!(!exists);
        _mock_site.assert_async().await;
        _mock_drives.assert_async().await;
        _mock_item.assert_async().await;
    }

    #[tokio::test]
    async fn test_get_item_async() {
        let mut server = Server::new_async().await;
        let path = Path::new("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create_async()
            .await;

        let _mock_item = server.mock("GET", "/drives/drive1/root:/folder/file.txt")
            .with_status(200)
            .with_body(r#"{"id": "item1", "name": "file.txt", "size": 1024, "lastModifiedDateTime": "2026-03-08T12:00:00Z"}"#)
            .create_async().await;

        let fs = create_test_fs(&server.url());
        let item = fs.get_item_async(path).await.unwrap();

        assert_eq!(item.name, "file.txt");
        assert_eq!(item.size, 1024);
        assert!(!item.is_dir());
    }

    #[tokio::test]
    async fn test_create_dir_async() {
        let mut server = Server::new_async().await;
        let path = Path::new("testsite|testdrive|folder");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create_async()
            .await;

        let _mock_create = server
            .mock("POST", "/drives/drive1/root:/folder:/children")
            .match_body(mockito::Matcher::Json(serde_json::json!({
                "name": "newdir",
                "folder": {},
                "@microsoft.graph.conflictBehavior": "fail"
            })))
            .with_status(201)
            .create_async()
            .await;

        let fs = create_test_fs(&server.url());
        fs.create_dir_async(path, "newdir").await.unwrap();

        _mock_create.assert_async().await;
    }

    #[tokio::test]
    async fn test_create_file_async() {
        let mut server = Server::new_async().await;
        let path = Path::new("testsite|testdrive|folder");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create_async()
            .await;

        let _mock_create = server
            .mock("PUT", "/drives/drive1/root:/folder/newfile.txt:/content")
            .with_status(201)
            .create_async()
            .await;

        let fs = create_test_fs(&server.url());
        let created_path = fs.create_file_async(path, "newfile.txt").await.unwrap();

        assert_eq!(
            created_path.to_string_lossy(),
            "https://testsite/testdrive/folder/newfile.txt"
        );
        _mock_create.assert_async().await;
    }

    #[tokio::test]
    async fn test_copy_item_async() {
        let mut server = Server::new_async().await;
        let src = Path::new("testsite|testdrive|folder/file.txt");
        let dest = Path::new("testsite|testdrive|folder2");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .expect_at_least(1)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .expect_at_least(1)
            .create_async()
            .await;

        let _mock_dest_id = server
            .mock("GET", "/drives/drive1/root:/folder2")
            .with_status(200)
            .with_body(r#"{"id": "folder2_id"}"#)
            .create_async()
            .await;

        let _mock_copy = server
            .mock(
                "POST",
                mockito::Matcher::Regex(
                    r"^/drives/drive1/root:/folder/file\.txt:/copy".to_string(),
                ),
            )
            .match_body(mockito::Matcher::Json(serde_json::json!({
                "parentReference": {
                    "driveId": "drive1",
                    "id": "folder2_id"
                },
                "name": "copied.txt"
            })))
            .with_status(202)
            .create_async()
            .await;

        let fs = create_test_fs(&server.url());
        fs.copy_item_async(src, dest, Some("copied.txt"), None, None, 1, 0)
            .await
            .unwrap();

        _mock_copy.assert_async().await;
        _mock_dest_id.assert_async().await;
    }

    #[tokio::test]
    async fn test_copy_item_async_polling() {
        let mut server = Server::new_async().await;
        let src = Path::new("testsite|testdrive|folder/file.txt");
        let dest = Path::new("testsite|testdrive|folder2");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .expect_at_least(1)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .expect_at_least(1)
            .create_async()
            .await;

        let monitor_url = format!("{}/monitor", server.url());

        let _mock_dest_id = server
            .mock("GET", "/drives/drive1/root:/folder2")
            .with_status(200)
            .with_body(r#"{"id": "folder2_id"}"#)
            .create_async()
            .await;

        let _mock_copy = server
            .mock(
                "POST",
                mockito::Matcher::Regex(
                    r"^/drives/drive1/root:/folder/file\.txt:/copy".to_string(),
                ),
            )
            .with_status(202)
            .with_header("Location", &monitor_url)
            .create_async()
            .await;

        let _mock_monitor = server
            .mock("GET", "/monitor")
            .with_status(200)
            .with_body(r#"{"status": "completed", "percentageComplete": 100.0}"#)
            .expect(1)
            .create_async()
            .await;

        let fs = create_test_fs(&server.url());

        let progress_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let progress_called_clone = progress_called.clone();

        let cb = move |info: crate::domain::file_system::ProgressInfo| {
            if info.processed_bytes == 100 {
                progress_called_clone.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };

        fs.copy_item_async(src, dest, Some("copied.txt"), Some(&cb), None, 1, 0)
            .await
            .unwrap();

        _mock_copy.assert_async().await;
        _mock_dest_id.assert_async().await;
        _mock_monitor.assert_async().await;
        assert!(progress_called.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn test_move_item_async() {
        let mut server = Server::new_async().await;
        let src = Path::new("testsite|testdrive|folder/file.txt");
        let dest = Path::new("testsite|testdrive|folder2");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .expect_at_least(1)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .expect_at_least(1)
            .create_async()
            .await;

        let _mock_dest_id = server
            .mock("GET", "/drives/drive1/root:/folder2")
            .with_status(200)
            .with_body(r#"{"id": "folder2_id"}"#)
            .create_async()
            .await;

        let _mock_move = server
            .mock("PATCH", "/drives/drive1/root:/folder/file.txt")
            .match_body(mockito::Matcher::Json(serde_json::json!({
                "parentReference": {
                    "driveId": "drive1",
                    "id": "folder2_id"
                }
            })))
            .with_status(200)
            .create_async()
            .await;

        let fs = create_test_fs(&server.url());
        fs.move_item_async(src, dest).await.unwrap();

        _mock_move.assert_async().await;
        _mock_dest_id.assert_async().await;
    }

    #[test]
    fn test_move_items_progress_callback() {
        let mut server = Server::new();
        let src1 = PathBuf::from("testsite|testdrive|folder/file1.txt");
        let src2 = PathBuf::from("testsite|testdrive|folder/file2.txt");
        let dest = Path::new("testsite|testdrive|folder2");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .expect_at_least(1)
            .create();

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .expect_at_least(1)
            .create();

        let _mock_dest_id = server
            .mock("GET", "/drives/drive1/root:/folder2")
            .with_status(200)
            .with_body(r#"{"id": "folder2_id"}"#)
            .expect_at_least(1)
            .create();

        let _mock_move1 = server
            .mock("PATCH", "/drives/drive1/root:/folder/file1.txt")
            .with_status(200)
            .expect(1)
            .create();

        let _mock_move2 = server
            .mock("PATCH", "/drives/drive1/root:/folder/file2.txt")
            .with_status(200)
            .expect(1)
            .create();

        let fs = create_test_fs(&server.url());

        let call_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let call_count_clone = call_count.clone();

        let cb = move |_info: crate::domain::file_system::ProgressInfo| {
            call_count_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        };

        fs.move_items(&[src1, src2], dest, None, Some(&cb), None)
            .unwrap();

        // Fix B により各ファイルの開始時(0%)と完了時の2回ずつ、合計4回呼ばれる
        assert_eq!(call_count.load(std::sync::atomic::Ordering::Relaxed), 4);
        _mock_move1.assert();
        _mock_move2.assert();
    }

    #[test]
    fn test_move_items_cancellation() {
        let server = Server::new();
        let src1 = PathBuf::from("testsite|testdrive|folder/file1.txt");
        let src2 = PathBuf::from("testsite|testdrive|folder/file2.txt");
        let dest = Path::new("testsite|testdrive|folder2");

        // No mocks needed — cancellation fires before any HTTP call

        let fs = create_test_fs(&server.url());

        let cancel = std::sync::atomic::AtomicBool::new(true);
        let result = fs.move_items(&[src1, src2], dest, None, None, Some(&cancel));

        assert!(
            matches!(
                result,
                Err(crate::domain::error::AppError::OperationCancelled)
            ),
            "Expected OperationCancelled, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn test_error_handling_500() {
        let mut server = Server::new_async().await;
        let path = Path::new("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create_async()
            .await;

        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create_async()
            .await;

        let _mock_item = server
            .mock("GET", "/drives/drive1/root:/folder/file.txt")
            .with_status(500)
            .with_body("Internal Server Error")
            .create_async()
            .await;

        let fs = create_test_fs(&server.url());
        let res = fs.get_item_async(path).await;

        assert!(res.is_err());
        match res {
            Err(AppError::SharePointError(msg)) => assert!(msg.contains("Internal Server Error")),
            _ => panic!("Expected SharePointError"),
        }
    }

    // -----------------------------------------------------------------------
    // 未認証状態で list_directory を呼ぶと AuthenticationError が返る
    // -----------------------------------------------------------------------
    #[test]
    fn test_list_directory_unauthenticated() {
        // start_login を呼ばずに作成した FS はトークンを持たない
        let auth_service = Arc::new(AuthService::new(
            Arc::new(DummyProvider),
            Arc::new(DummyStorage),
            crate::domain::auth::AuthConfig {
                client_id: "dummy".to_string(),
                tenant_id: "dummy".to_string(),
                scopes: vec![],
                service_type: crate::domain::auth::ServiceType::SharePoint,
            },
        ));
        // start_login を意図的に呼ばない
        let fs = SharePointFileSystem::new(auth_service).with_base_url("http://localhost:1");

        let res = fs.list_directory(Path::new("testsite|testdrive|folder"));
        assert!(res.is_err());
        assert!(
            matches!(res.unwrap_err(), AppError::AuthenticationError(_)),
            "unauthenticated list_directory should return AuthenticationError"
        );
    }

    // -----------------------------------------------------------------------
    // list_directory: Graph API が 500 を返すとき SharePointError が返る
    // -----------------------------------------------------------------------
    #[test]
    fn test_list_directory_500() {
        let mut server = Server::new();
        let path = Path::new("testsite|testdrive|folder");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        let _mock_list = server
            .mock("GET", "/drives/drive1/root:/folder:/children")
            .with_status(500)
            .with_body("Internal Server Error")
            .create();

        let fs = create_test_fs(&server.url());
        let res = fs.list_directory(path);

        assert!(res.is_err());
        match res {
            Err(AppError::SharePointError(msg)) => {
                assert!(msg.contains("Graph API error"), "got: {}", msg)
            }
            _ => panic!("Expected SharePointError"),
        }
    }

    // -----------------------------------------------------------------------
    // list_directory: Graph API が 401 を返すとき SharePointError が返る
    // -----------------------------------------------------------------------
    #[test]
    fn test_list_directory_401() {
        let mut server = Server::new();
        let path = Path::new("testsite|testdrive|folder");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        let _mock_list = server
            .mock("GET", "/drives/drive1/root:/folder:/children")
            .with_status(401)
            .with_body("Unauthorized")
            .create();

        let fs = create_test_fs(&server.url());
        let res = fs.list_directory(path);

        assert!(res.is_err());
        assert!(matches!(res.unwrap_err(), AppError::SharePointError(_)));
    }

    // -----------------------------------------------------------------------
    // rename: 正常系 (PATCH 200)
    // -----------------------------------------------------------------------
    #[test]
    fn test_rename_async_success() {
        let mut server = Server::new();
        let path = Path::new("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        let _mock_patch = server
            .mock("PATCH", "/drives/drive1/root:/folder/file.txt")
            .with_status(200)
            .with_body(r#"{"id": "item1", "name": "renamed.txt"}"#)
            .create();

        let fs = create_test_fs(&server.url());
        let res = fs.as_writable().unwrap().rename(path, "renamed.txt", None);

        assert!(res.is_ok());
        _mock_patch.assert();
    }

    // -----------------------------------------------------------------------
    // rename: エラー系 (PATCH 500)
    // -----------------------------------------------------------------------
    #[test]
    fn test_rename_async_error() {
        let mut server = Server::new();
        let path = Path::new("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        let _mock_patch = server
            .mock("PATCH", "/drives/drive1/root:/folder/file.txt")
            .with_status(500)
            .with_body("Server Error")
            .create();

        let fs = create_test_fs(&server.url());
        let res = fs.as_writable().unwrap().rename(path, "renamed.txt", None);

        assert!(res.is_err());
        match res {
            Err(AppError::SharePointError(msg)) => {
                assert!(msg.contains("Failed to rename"), "got: {}", msg)
            }
            _ => panic!("Expected SharePointError"),
        }
    }

    // -----------------------------------------------------------------------
    // delete_items: 正常系 (DELETE 204)
    // -----------------------------------------------------------------------
    #[test]
    fn test_delete_items_async_success() {
        let mut server = Server::new();
        let path = PathBuf::from("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        let _mock_delete = server
            .mock("DELETE", "/drives/drive1/root:/folder/file.txt")
            .with_status(204)
            .create();

        let fs = create_test_fs(&server.url());
        let res = fs
            .as_writable()
            .unwrap()
            .delete_items(&[path], None, None, None);

        assert!(res.is_ok());
        _mock_delete.assert();
    }

    // -----------------------------------------------------------------------
    // delete_items: 非成功レスポンス (403) はサイレントに無視され Ok が返る
    // -----------------------------------------------------------------------
    #[test]
    fn test_delete_items_async_non_success_is_silent() {
        let mut server = Server::new();
        let path = PathBuf::from("testsite|testdrive|folder/file.txt");

        let _mock_site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let _mock_drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        let _mock_delete = server
            .mock("DELETE", "/drives/drive1/root:/folder/file.txt")
            .with_status(403)
            .with_body("Forbidden")
            .create();

        let fs = create_test_fs(&server.url());
        // delete_items は HTTP 非成功をログに記録するだけで Ok を返す（現在の仕様）
        let res = fs
            .as_writable()
            .unwrap()
            .delete_items(&[path], None, None, None);

        assert!(
            res.is_ok(),
            "delete_items should silently swallow HTTP errors and return Ok"
        );
    }
}
