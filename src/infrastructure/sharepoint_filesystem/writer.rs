use crate::application::auth_service::AuthService;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::chunk_uploader::{ChunkUploader, GraphApiChunkStrategy};
use crate::infrastructure::upload_config::{MAX_CHUNK_RETRIES, SESSION_CHUNK_SIZE};
use std::sync::Arc;

/// Internal upload strategy for [`SharePointWriter`].
pub(super) enum SharePointUploadMode {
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
    pub(super) mode: SharePointUploadMode,
}

pub(super) async fn do_simple_put(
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
pub(super) async fn create_upload_session(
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
pub(super) async fn background_upload_task(
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    result_tx: std::sync::mpsc::Sender<std::io::Result<()>>,
    ack_tx: std::sync::mpsc::Sender<()>,
    client: reqwest::Client,
    upload_url: String,
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
) {
    let strategy = GraphApiChunkStrategy::new(client, upload_url, MAX_CHUNK_RETRIES);
    let uploader = ChunkUploader::new(strategy);
    uploader
        .run(
            rx,
            result_tx,
            ack_tx,
            total_size,
            progress_callback,
            cancellation_token,
        )
        .await;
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
                .map_err(|e| std::io::Error::other(e.to_string()))
                .and_then(|r| r)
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
