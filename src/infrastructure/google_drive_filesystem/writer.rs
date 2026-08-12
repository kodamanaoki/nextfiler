use super::provider::extract_file_id;
use crate::domain::error::AppError;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::chunk_uploader::{ChunkUploader, GoogleDriveChunkStrategy, UploadChunk};
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use crate::infrastructure::upload_config::{
    MAX_CHUNK_ATTEMPTS, SESSION_CHUNK_SIZE, SIMPLE_UPLOAD_LIMIT,
};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `open_write` で返す Writer。
///
/// サイズに応じて 2 つの方式を使い分ける（OneDrive / SharePoint と同構造）:
/// - `≤ SIMPLE_UPLOAD_LIMIT`: バッファして `flush` 時に `uploadType=media` で一括 PATCH。
/// - それ以外（サイズ不明含む）: resumable セッションを開始し、チャンク単位でストリーミング送信。
pub fn open_write(
    http: &CloudHttp<'_>,
    path: &Path,
    size_hint: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let file_id = extract_file_id(path);
    let token = http.token.to_string();
    let client = http.client.clone();
    // base_url=".../drive/v3"。アップロードは "/upload/drive/v3" 配下に出すため接尾辞を除く。
    // テストではモック URL に "/drive/v3" を含まないため、そのまま使われる。
    let upload_base = http.base_url.replace("/drive/v3", "");

    let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);

    if !use_session {
        let url = format!(
            "{}/upload/drive/v3/files/{}?uploadType=media",
            upload_base, file_id
        );
        return Ok(Box::new(GoogleDriveWriter {
            mode: GoogleDriveUploadMode::SimplePut {
                buffer: Vec::new(),
                url,
                token,
                client,
            },
        }));
    }

    // resumable: セッションを開始し、チャンク送信先となる uploadUrl(=Location) を得る。
    let session_url = block_on_async(async {
        create_resumable_session(&client, &token, &upload_base, &file_id, size_hint)
            .await
            .map_err(AppError::Io)
    })
    .and_then(|r| r)?;

    let (tx, rx) = tokio::sync::mpsc::channel::<UploadChunk>(2);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<io::Result<()>>();
    let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

    let task_future = background_upload_task(
        rx,
        result_tx,
        ack_tx,
        client,
        session_url,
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
                .map_err(|e| AppError::Io(io::Error::other(e.to_string())))?;
            rt.spawn(task_future);
            Some(rt)
        }
    };

    Ok(Box::new(GoogleDriveWriter {
        mode: GoogleDriveUploadMode::UploadSession {
            chunk_buf: Vec::new(),
            tx: Some(tx),
            ack_rx,
            result_rx,
            _runtime: owned_runtime,
        },
    }))
}

/// 小ファイルを `uploadType=media`（simple upload）で一括 PATCH する。
async fn do_simple_put(
    client: &reqwest::Client,
    token: &str,
    url: &str,
    bytes: Vec<u8>,
) -> io::Result<()> {
    let resp = client
        .patch(url)
        .bearer_auth(token)
        .body(bytes)
        .send()
        .await
        .map_err(io::Error::other)?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(io::Error::other(format!(
            "Google Drive upload failed: HTTP {} - {}",
            status, body
        )));
    }
    Ok(())
}

/// resumable アップロードセッションを開始し、`Location`（セッション URI）を返す。
///
/// 既にファイルは `create_file` で作成済みのため、内容更新の `PATCH` を使う。
async fn create_resumable_session(
    client: &reqwest::Client,
    token: &str,
    upload_base: &str,
    file_id: &str,
    total_size: Option<u64>,
) -> io::Result<String> {
    let url = format!(
        "{}/upload/drive/v3/files/{}?uploadType=resumable",
        upload_base, file_id
    );
    let mut req = client.patch(&url).bearer_auth(token);
    if let Some(t) = total_size {
        req = req.header("X-Upload-Content-Length", t.to_string());
    }
    let resp = req.send().await.map_err(io::Error::other)?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(io::Error::other(format!(
            "Failed to create resumable session: HTTP {} - {}",
            status, body
        )));
    }
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| io::Error::other("resumable session response missing Location header"))?
        .to_string();
    Ok(location)
}

/// バックグラウンドで resumable セッションへチャンクを送信するタスク。
/// 既存の Tokio ランタイム上で動作し、`block_on_async` は使わない。
#[allow(clippy::too_many_arguments)]
async fn background_upload_task(
    rx: tokio::sync::mpsc::Receiver<UploadChunk>,
    result_tx: std::sync::mpsc::Sender<io::Result<()>>,
    ack_tx: std::sync::mpsc::Sender<()>,
    client: reqwest::Client,
    session_url: String,
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) {
    let strategy = GoogleDriveChunkStrategy::new(client, session_url, MAX_CHUNK_ATTEMPTS);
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

enum GoogleDriveUploadMode {
    /// `≤ SIMPLE_UPLOAD_LIMIT`: バッファして flush 時に一度だけ PATCH 送信する。
    SimplePut {
        buffer: Vec<u8>,
        url: String,
        token: String,
        client: reqwest::Client,
    },
    /// `> SIMPLE_UPLOAD_LIMIT`: バックグラウンドタスクへチャンク送信し、チャンクごとの
    /// ACK で `write()` をブロックすることで実アップロード速度のバックプレッシャーをかける。
    /// これにより呼び出し元（`copy_one_item`）の進捗コールバックが実アップロード進行に追従する。
    UploadSession {
        /// `SESSION_CHUNK_SIZE` を **超える** までバイトを溜める。最終チャンクは常にここに
        /// 残り、`flush()` が `is_last = true` で送る（#1553）。
        chunk_buf: Vec<u8>,
        /// 送信側。`flush()` で最終チャンクを送ってから `None` にする。
        tx: Option<tokio::sync::mpsc::Sender<UploadChunk>>,
        /// チャンク 1 件アップロード完了ごとに `()` を受信する。`write()` はこれでブロックする。
        ack_rx: std::sync::mpsc::Receiver<()>,
        /// バックグラウンドタスクの最終結果を受け取る。
        result_rx: std::sync::mpsc::Receiver<io::Result<()>>,
        /// Tokio コンテキストが無かった場合に生成したランタイム（タスク完了まで保持）。
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

struct GoogleDriveWriter {
    mode: GoogleDriveUploadMode,
}

impl Write for GoogleDriveWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.mode {
            GoogleDriveUploadMode::SimplePut { buffer, .. } => {
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            GoogleDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                ack_rx,
                result_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                // SESSION_CHUNK_SIZE 単位でバックグラウンドへ送り、各チャンクの ACK を待つ。
                // ACK 待ちで write() が実アップロード完了までブロックする。
                // 厳密大なりで切り出すため、ここから送るチャンクは末尾ではあり得ない（#1553）。
                while chunk_buf.len() > SESSION_CHUNK_SIZE {
                    let data: Vec<u8> = chunk_buf.drain(..SESSION_CHUNK_SIZE).collect();
                    if let Some(sender) = tx.as_ref() {
                        sender
                            .blocking_send(UploadChunk {
                                data,
                                is_last: false,
                            })
                            .map_err(|e| {
                                io::Error::other(format!(
                                    "Upload task terminated unexpectedly: {}",
                                    e
                                ))
                            })?;
                        // ACK が切れた＝バックグラウンドが先に終了した。切断そのものは症状
                        // なので、残された本当の失敗理由（HTTP ステータス等）を返す。
                        if ack_rx.recv().is_err() {
                            return Err(crate::infrastructure::chunk_uploader::upload_failure(
                                result_rx,
                            ));
                        }
                    }
                }
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.mode {
            GoogleDriveUploadMode::SimplePut {
                buffer,
                url,
                token,
                client,
            } => {
                if buffer.is_empty() {
                    return Ok(());
                }
                let bytes = std::mem::take(buffer);
                let client = client.clone();
                let token = token.clone();
                let url = url.clone();
                // 小ファイルの 1 回 PUT なら block_on_async で十分。
                block_on_async(async move { do_simple_put(&client, &token, &url, bytes).await })
                    .map_err(io::Error::other)
                    .and_then(|r| r)
            }
            GoogleDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                // 取り置いた残りを最終チャンク（`is_last = true`）として送信する。
                let remaining = std::mem::take(chunk_buf);
                if !remaining.is_empty()
                    && let Some(sender) = tx.as_ref()
                {
                    sender
                        .blocking_send(UploadChunk {
                            data: remaining,
                            is_last: true,
                        })
                        .map_err(|e| {
                            io::Error::other(format!("Upload task terminated unexpectedly: {}", e))
                        })?;
                }
                // sender をドロップしてバックグラウンドタスクを解放する。
                *tx = None;
                result_rx.recv().map_err(|e| {
                    io::Error::other(format!("Upload task did not return a result: {}", e))
                })?
            }
        }
    }
}
