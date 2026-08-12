use crate::application::auth_service::AuthService;
use crate::infrastructure::chunk_uploader::{ChunkUploader, GraphApiChunkStrategy, UploadChunk};
use crate::infrastructure::upload_config::MAX_CHUNK_ATTEMPTS;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[cfg(test)]
#[path = "upload/tests.rs"]
mod tests;

/// 4 MB 以下のファイルを一括 PUT でアップロードする。
pub(crate) async fn do_simple_put(
    client: &reqwest::Client,
    token: &str,
    url: &str,
    bytes: Vec<u8>,
) -> std::io::Result<()> {
    // `Content-Length` は明示する（#1077）。reqwest 0.13 / hyper 1.9 は**長さ 0 の**ボディに
    // `Content-Length` も `Transfer-Encoding: chunked` も付けないため、0 バイトのファイルを
    // アップロードすると Graph の前段（IIS）が 411 Length Required で拒否する。
    let len = bytes.len();
    let response = client
        .put(url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_LENGTH, len)
        .body(bytes)
        .send()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    if !response.status().is_success() {
        let err = response
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
        return Err(std::io::Error::other(format!(
            "Failed to upload to Graph drive: {}",
            err
        )));
    }
    Ok(())
}

/// Graph API のレジュームアップロードセッションを作成して uploadUrl を返す。
pub(crate) async fn create_upload_session(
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
        let err = resp
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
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

/// バックグラウンドで 4 MB 以下のファイルを一括 PUT するタスク。
/// `rx` から受信したバイト列を `do_simple_put` で送信し、結果を `result_tx` で返す。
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

/// バックグラウンドで Graph API のアップロードセッションへチャンクを送信するタスク。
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
