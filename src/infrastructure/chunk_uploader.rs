//! 汎用チャンクアップロード基盤。
//!
//! [`ChunkUploadStrategy`] トレイトを実装することで、Microsoft Graph API・
//! Google Drive・S3 など仕様の異なるクラウドストレージに対応できる。
//! オーケストレーション（ピークアヘッド・キャンセル・プログレス・ACK）は
//! [`ChunkUploader`] が担い、プロバイダー固有の HTTP 送信ロジックは
//! [`ChunkUploadStrategy`] の実装に隠蔽される。

use std::sync::Arc;
use std::sync::atomic::Ordering;

// ─── プロバイダー固有トレイト ─────────────────────────────────────────────────

/// チャンク 1 件のアップロードを担うプロバイダー固有のストラテジー。
///
/// # 実装ガイド
/// - リトライは実装側で行う（[`crate::infrastructure::async_utils::with_retry`] を利用推奨）。
/// - `offset` はファイル先頭からのバイト位置。
/// - `is_last` が `true` のとき、このチャンクがファイルの末尾であることを示す
///   （Content-Range の total フィールドを確定させるために利用する）。
/// - `total_size` はファイルサイズが事前に判明している場合にのみ `Some`。
pub(crate) trait ChunkUploadStrategy: Send + Sync {
    fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> impl std::future::Future<Output = std::io::Result<()>> + Send;
}

// ─── 汎用オーケストレーター ───────────────────────────────────────────────────

/// プロバイダー非依存のチャンクアップロードオーケストレーター。
///
/// チャネル管理・ピークアヘッド・キャンセルチェック・プログレスコールバック・
/// ACK 送信を担い、HTTP 送信は `S` に委譲する。
pub(crate) struct ChunkUploader<S: ChunkUploadStrategy> {
    strategy: S,
}

impl<S: ChunkUploadStrategy> ChunkUploader<S> {
    pub(crate) fn new(strategy: S) -> Self {
        Self { strategy }
    }

    /// バックグラウンドタスクのメインループ。
    ///
    /// - `rx`: 呼び出し元（`write()`）から届くチャンクデータ。
    /// - `result_tx`: 最終結果を `flush()` へ送り返す。
    /// - `ack_tx`: チャンク 1 件アップロード完了ごとに ACK を送り `write()` をアンブロック。
    pub(crate) async fn run(
        &self,
        mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
        result_tx: std::sync::mpsc::Sender<std::io::Result<()>>,
        ack_tx: std::sync::mpsc::Sender<()>,
        total_size: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) {
        let mut offset: u64 = 0;
        let mut upload_result: std::io::Result<()> = Ok(());

        // ピークアヘッド: 現在チャンクを保持しつつ次チャンクの有無を確認することで、
        // Content-Range の total フィールドを正確に設定できる。
        let mut pending: Option<Vec<u8>> = rx.recv().await;

        loop {
            let chunk = match pending.take() {
                None => break, // チャネル枯渇 → 全チャンク送信済み
                Some(c) => c,
            };

            // キャンセルチェック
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

            // ノンブロッキングなピーク。
            // try_recv() を使う理由: write() が ack_rx.recv() でブロック中のとき、
            // ここで rx.recv().await すると ACK を待つ write() と循環デッドロックになる。
            let (peek, peek_is_last) = match rx.try_recv() {
                Ok(next_chunk) => (Some(next_chunk), false),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => (None, true),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => (None, false),
            };

            let chunk_len = chunk.len() as u64;
            let is_last = peek_is_last && peek.is_none();

            match self
                .strategy
                .upload_chunk(&chunk, offset, is_last, total_size)
                .await
            {
                Ok(()) => {
                    offset += chunk_len;
                    if let Some(cb) = &progress_callback {
                        cb(chunk_len);
                    }
                    // ACK を送り write() をアンブロック（このあと rx.recv().await が安全になる）
                    let _ = ack_tx.send(());
                    pending = if peek.is_some() {
                        peek
                    } else {
                        rx.recv().await
                    };
                }
                Err(e) => {
                    upload_result = Err(e);
                    // 呼び出し元の blocking_send をアンブロックするためチャネルを枯渇させる
                    drop(peek);
                    while rx.recv().await.is_some() {}
                    break;
                }
            }
        }

        let _ = result_tx.send(upload_result);
    }
}

// ─── Microsoft Graph API 実装 ─────────────────────────────────────────────────

/// Microsoft Graph API のチャンクアップロード仕様に準拠したストラテジー。
///
/// SharePoint・OneDrive の両方で使用できる。
/// リトライ条件: ネットワークエラーまたは 5xx サーバーエラー。
pub(crate) struct GraphApiChunkStrategy {
    client: reqwest::Client,
    upload_url: String,
    max_retries: u32,
}

impl GraphApiChunkStrategy {
    pub(crate) fn new(client: reqwest::Client, upload_url: String, max_retries: u32) -> Self {
        Self {
            client,
            upload_url,
            max_retries,
        }
    }

    fn build_content_range(
        offset: u64,
        chunk_len: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> String {
        let range_end = offset + chunk_len - 1;
        let total_str = if let Some(t) = total_size {
            t.to_string()
        } else if is_last {
            (offset + chunk_len).to_string()
        } else {
            "*".to_string()
        };
        format!("bytes {}-{}/{}", offset, range_end, total_str)
    }
}

impl ChunkUploadStrategy for GraphApiChunkStrategy {
    async fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> std::io::Result<()> {
        let chunk_len = chunk.len() as u64;
        let range = Self::build_content_range(offset, chunk_len, is_last, total_size);
        let chunk = chunk.to_vec();

        crate::infrastructure::async_utils::with_retry(self.max_retries, |attempt| {
            let client = self.client.clone();
            let upload_url = self.upload_url.clone();
            let range = range.clone();
            let chunk = chunk.clone();
            async move {
                let resp = client
                    .put(&upload_url)
                    .header("Content-Range", &range)
                    .header("Content-Length", chunk_len.to_string())
                    .body(chunk)
                    .send()
                    .await
                    .map_err(|e| std::io::Error::other(e.to_string()))?;

                let status = resp.status();
                if status.is_success() {
                    Ok(())
                } else if status.is_server_error() && attempt < self.max_retries {
                    // with_retry がリトライするよう Err を返す
                    Err(std::io::Error::other(format!(
                        "Server error ({}), will retry",
                        status
                    )))
                } else {
                    let body = resp.text().await.unwrap_or_default();
                    Err(std::io::Error::other(format!(
                        "Upload chunk failed ({}): {}",
                        range, body
                    )))
                }
            }
        })
        .await
    }
}
