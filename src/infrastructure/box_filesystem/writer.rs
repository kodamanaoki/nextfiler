use super::provider::{create_upload_session, extract_file_id, upload_base};
use crate::domain::error::AppError;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::chunk_uploader::{BoxChunkStrategy, ChunkUploader, UploadChunk};
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use crate::infrastructure::upload_config::MAX_CHUNK_ATTEMPTS;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// このサイズ以上のファイルは chunked upload セッションを使う。
/// 未満（およびサイズ不明）は simple upload（マルチパート 1 回）で送る。
/// Box の chunked upload はセッション作成時に総サイズが必須のため、サイズ不明時は使えない。
const CHUNK_THRESHOLD: u64 = 20 * 1024 * 1024;

/// `open_write` で返す Writer。
///
/// サイズに応じて 2 つの方式を使い分ける（Google Drive writer と同構造）:
/// - `≤ CHUNK_THRESHOLD`（サイズ不明含む）: バッファして `flush` 時に新バージョンを
///   マルチパートで一括アップロードする。
/// - `> CHUNK_THRESHOLD`: chunked upload セッションを開始し、サーバー指定の `part_size`
///   単位でストリーミング送信する（パートごと SHA-1 ＋ 全体 SHA-1 commit は
///   `BoxChunkStrategy` が担う）。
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
    let upload_base = upload_base(http.base_url);

    let use_session = size_hint.is_some_and(|s| s > CHUNK_THRESHOLD);

    if !use_session {
        let url = format!("{}/files/{}/content", upload_base, file_id);
        return Ok(Box::new(BoxWriter {
            mode: BoxUploadMode::Simple {
                buffer: Vec::new(),
                url,
                token,
                client,
            },
        }));
    }

    // chunked: セッションを開始して part_size と Box 割り当ての実エンドポイントを得る。
    // パート PUT / commit の URL はリージョン等で upload ホストが変わり得るため、
    // 自前で組み立てず必ずレスポンスの session_endpoints を使う。
    let total_size = size_hint;
    let session = block_on_async(create_upload_session(
        http,
        &file_id,
        size_hint.unwrap_or(0),
    ))
    .and_then(|r| r)?;
    let part_size = session.part_size.max(1) as usize;
    let part_url = session.session_endpoints.upload_part;
    let commit_url = session.session_endpoints.commit;

    let (tx, rx) = tokio::sync::mpsc::channel::<UploadChunk>(2);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<io::Result<()>>();
    let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

    let task_future = background_upload_task(
        rx,
        result_tx,
        ack_tx,
        client,
        token,
        part_url,
        commit_url,
        total_size,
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

    Ok(Box::new(BoxWriter {
        mode: BoxUploadMode::Session {
            chunk_buf: Vec::new(),
            part_size,
            tx: Some(tx),
            ack_rx,
            result_rx,
            _runtime: owned_runtime,
        },
    }))
}

/// 小ファイルを新バージョンとしてマルチパートで一括アップロードする。
///
/// Box の upload／upload version は `attributes`（JSON）パートを `file` より先に必須とする。
/// 新バージョンでは名前・親を変更しないため空オブジェクトを送る。
async fn do_simple_upload(
    client: &reqwest::Client,
    token: &str,
    url: &str,
    bytes: Vec<u8>,
) -> io::Result<()> {
    let form = reqwest::multipart::Form::new()
        .text("attributes", "{}")
        .part(
            "file",
            reqwest::multipart::Part::bytes(bytes).file_name("file"),
        );
    let resp = client
        .post(url)
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
        .map_err(io::Error::other)?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(io::Error::other(format!(
            "Box upload failed: HTTP {} - {}",
            status, body
        )));
    }
    Ok(())
}

/// バックグラウンドで chunked upload セッションへパートを送信し、最後に commit するタスク。
/// 既存の Tokio ランタイム上で動作し、`block_on_async` は使わない。
#[allow(clippy::too_many_arguments)]
async fn background_upload_task(
    rx: tokio::sync::mpsc::Receiver<UploadChunk>,
    result_tx: std::sync::mpsc::Sender<io::Result<()>>,
    ack_tx: std::sync::mpsc::Sender<()>,
    client: reqwest::Client,
    token: String,
    part_url: String,
    commit_url: String,
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) {
    let strategy = BoxChunkStrategy::new(client, token, part_url, commit_url, MAX_CHUNK_ATTEMPTS);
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

enum BoxUploadMode {
    /// `≤ CHUNK_THRESHOLD`: バッファして flush 時に一度だけマルチパート POST する。
    Simple {
        buffer: Vec<u8>,
        url: String,
        token: String,
        client: reqwest::Client,
    },
    /// `> CHUNK_THRESHOLD`: バックグラウンドタスクへ `part_size` 単位でパートを送り、
    /// パートごとの ACK で `write()` をブロックしてバックプレッシャーをかける。
    Session {
        /// `part_size` を **超える** までバイトを溜める。最終パートは常にここに残り、
        /// `flush()` が `is_last = true` で送る（#1553）。
        chunk_buf: Vec<u8>,
        /// サーバー指定の 1 パートのバイト数（最終パートを除き厳守する）。
        part_size: usize,
        /// 送信側。`flush()` で最終パートを送ってから `None` にする。
        tx: Option<tokio::sync::mpsc::Sender<UploadChunk>>,
        /// パート 1 件アップロード完了ごとに `()` を受信する。`write()` はこれでブロックする。
        ack_rx: std::sync::mpsc::Receiver<()>,
        /// バックグラウンドタスクの最終結果（commit 含む）を受け取る。
        result_rx: std::sync::mpsc::Receiver<io::Result<()>>,
        /// Tokio コンテキストが無かった場合に生成したランタイム（タスク完了まで保持）。
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

struct BoxWriter {
    mode: BoxUploadMode,
}

impl Write for BoxWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.mode {
            BoxUploadMode::Simple { buffer, .. } => {
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            BoxUploadMode::Session {
                chunk_buf,
                part_size,
                tx,
                ack_rx,
                result_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                // part_size 単位でバックグラウンドへ送り、各パートの ACK を待つ。
                // ACK 待ちで write() が実アップロード完了までブロックする。
                // 厳密大なりで切り出すため、ここから送るパートは末尾ではあり得ない（#1553）。
                // Box が要求する「最終以外は part_size ちょうど」も保たれる。
                while chunk_buf.len() > *part_size {
                    let data: Vec<u8> = chunk_buf.drain(..*part_size).collect();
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
            BoxUploadMode::Simple {
                buffer,
                url,
                token,
                client,
            } => {
                // 空ファイル（0 バイトの新バージョン）でもアップロードして内容を確定する。
                let bytes = std::mem::take(buffer);
                let client = client.clone();
                let token = token.clone();
                let url = url.clone();
                block_on_async(async move { do_simple_upload(&client, &token, &url, bytes).await })
                    .map_err(io::Error::other)
                    .and_then(|r| r)
            }
            BoxUploadMode::Session {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                // 取り置いた残りを最終パート（`is_last = true`）として送信する。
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
                // sender をドロップしてバックグラウンドタスクを解放する（commit が走る）。
                *tx = None;
                result_rx.recv().map_err(|e| {
                    io::Error::other(format!("Upload task did not return a result: {}", e))
                })?
            }
        }
    }
}
