use crate::application::auth_service::AuthService;
use crate::domain::error::ErrorDetail;
use crate::infrastructure::chunk_uploader::{ChunkUploader, GraphApiChunkStrategy, UploadChunk};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::upload_config::MAX_CHUNK_ATTEMPTS;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[cfg(test)]
#[path = "upload/tests.rs"]
mod tests;

/// Uploads a file of 4 MB or less with a single PUT.
pub(crate) async fn do_simple_put(
    client: &reqwest::Client,
    token: &str,
    url: &str,
    bytes: Vec<u8>,
) -> std::io::Result<()> {
    // `Content-Length` is set explicitly (#1077). reqwest 0.13 / hyper 1.9 attach neither
    // `Content-Length` nor `Transfer-Encoding: chunked` to a body of **length 0**, so uploading a
    // 0-byte file gets rejected with 411 Length Required by the front end of Graph (IIS).
    let len = bytes.len();
    let response = client
        .put(url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_LENGTH, len)
        .timeout(crate::infrastructure::http_client::upload_timeout(
            len as u64,
        ))
        .body(bytes)
        .send()
        .await
        .map_err(|e| std::io::Error::other(error_text(&e)))?;

    if !response.status().is_success() {
        let err = response
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read response body: {})", error_text(&e)));
        return Err(ErrorDetail::with_diagnostic(
            "error-detail-upload-failed",
            format!("graph drive: {err}"),
        )
        .into_io(std::io::ErrorKind::Other));
    }
    Ok(())
}

/// Creates a resumable upload session of the Graph API and returns the uploadUrl.
pub(crate) async fn create_upload_session(
    client: &reqwest::Client,
    auth_service: &AuthService,
    content_url: &str,
) -> std::io::Result<String> {
    // "…/content" → "…/createUploadSession"
    let session_url = content_url.replace(":/content", ":/createUploadSession");

    let token = auth_service
        .get_access_token()
        .map_err(|e| e.to_io_error(std::io::ErrorKind::Other))?;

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
        .map_err(|e| std::io::Error::other(error_text(&e)))?;

    if !resp.status().is_success() {
        let err = resp
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read response body: {})", error_text(&e)));
        return Err(ErrorDetail::with_diagnostic(
            "error-detail-upload-failed",
            format!("create upload session: {err}"),
        )
        .into_io(std::io::ErrorKind::Other));
    }

    let session: UploadSession = resp
        .json()
        .await
        .map_err(|e| std::io::Error::other(error_text(&e)))?;

    Ok(session.upload_url)
}

/// A task that PUTs a file of 4 MB or less in one go in the background.
/// It sends the bytes received from `rx` with `do_simple_put` and returns the result through
/// `result_tx`.
pub(crate) async fn background_simple_put_task(
    rx: tokio::sync::oneshot::Receiver<Vec<u8>>,
    result_tx: std::sync::mpsc::Sender<std::io::Result<()>>,
    client: reqwest::Client,
    access_token: String,
    url: String,
) {
    let result = match rx.await {
        Ok(bytes) => do_simple_put(&client, &access_token, &url, bytes).await,
        Err(_) => Ok(()), // sender dropped without sending (empty flush)
    };
    let _ = result_tx.send(result);
}

/// A task that sends chunks to an upload session of the Graph API in the background.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn background_upload_task(
    rx: tokio::sync::mpsc::Receiver<UploadChunk>,
    result_tx: std::sync::mpsc::Sender<std::io::Result<()>>,
    ack_tx: std::sync::mpsc::Sender<()>,
    client: reqwest::Client,
    upload_url: String,
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) {
    let strategy = GraphApiChunkStrategy::new(client, upload_url, MAX_CHUNK_ATTEMPTS);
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
