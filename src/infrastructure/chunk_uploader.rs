//! 汎用チャンクアップロード基盤。
//!
//! [`ChunkUploadStrategy`] トレイトを実装することで、Microsoft Graph API・
//! Google Drive・S3 など仕様の異なるクラウドストレージに対応できる。
//! オーケストレーション（チャンク送信・キャンセル・プログレス・ACK）は
//! [`ChunkUploader`] が担い、プロバイダー固有の HTTP 送信ロジックは
//! [`ChunkUploadStrategy`] の実装に隠蔽される。
//!
//! 終端（最終チャンク）は [`UploadChunk::is_last`] としてデータと同じメッセージに載る。
//! チャネルの切断は終端の合図ではない（#1553）。

use base64::Engine as _;
use sha1::{Digest as _, Sha1};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(test)]
mod tests;

// ─── チャネルの要素型 ─────────────────────────────────────────────────────────

/// writer からバックグラウンドタスクへ渡すチャンク 1 件。
///
/// 終端をデータと同じメッセージに載せるための型（#1553）。writer は最終チャンクを
/// 取り置いて `flush()` で `is_last = true` として送るため、受信側はチャネルの状態
/// （`try_recv` の `Disconnected` / `Empty`）から終端を推測しない。
pub(crate) struct UploadChunk {
    pub(crate) data: Vec<u8>,
    /// このチャンクがファイル末尾であること（Content-Range の total 確定に使う）。
    pub(crate) is_last: bool,
}

/// ACK チャネルが切れたときに、バックグラウンドタスクが残した**本当の**失敗理由を取り出す。
///
/// `write()` の `ack_rx.recv()` が返すのは「送信側が drop された」という症状でしかなく、
/// HTTP のステータスも Content-Range も含まない。[`ChunkUploader::run`] は抜ける前に必ず
/// `result_tx` へ結果を送ってから `ack_tx` を drop するため、ACK が切れた時点で結果は
/// 到着済み（または直後に到着する）。それをそのまま呼び出し元へ返す。
pub(crate) fn upload_failure(
    result_rx: &std::sync::mpsc::Receiver<std::io::Result<()>>,
) -> std::io::Error {
    match result_rx.recv() {
        Ok(Err(e)) => e,
        Ok(Ok(())) => {
            std::io::Error::other("Upload task finished before all chunks were sent".to_string())
        }
        Err(e) => std::io::Error::other(format!("Upload task ended without a result: {}", e)),
    }
}

// ─── プロバイダー固有トレイト ─────────────────────────────────────────────────

/// チャンク 1 件のアップロードを担うプロバイダー固有のストラテジー。
///
/// # 実装ガイド
/// - リトライは実装側で行う（[`crate::infrastructure::async_utils::with_retry`] を利用推奨）。
/// - `offset` はファイル先頭からのバイト位置。
/// - `is_last` が `true` のとき、このチャンクがファイルの末尾であることを示す
///   （Content-Range の total フィールドを確定させるために利用する）。値は
///   [`UploadChunk::is_last`] がそのまま渡る＝writer が明示した終端であり、
///   `total_size` が `None` でも信頼してよい。
/// - `total_size` はファイルサイズが事前に判明している場合にのみ `Some`。
pub(crate) trait ChunkUploadStrategy: Send + Sync {
    fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> impl std::future::Future<Output = std::io::Result<()>> + Send;

    /// 全チャンク送信が成功した後に 1 回だけ呼ばれる確定処理。
    ///
    /// Box のようにアップロードセッションへ全パートを送った後に `commit` が必要な
    /// プロバイダーで実装する。Microsoft Graph / Google Drive は最終チャンクの
    /// レスポンスで確定するため確定処理は不要で、既定実装（no-op）をそのまま使う。
    fn finalize(&self) -> impl std::future::Future<Output = std::io::Result<()>> + Send {
        async { Ok(()) }
    }
}

// ─── 汎用オーケストレーター ───────────────────────────────────────────────────

/// プロバイダー非依存のチャンクアップロードオーケストレーター。
///
/// チャネル管理・キャンセルチェック・プログレスコールバック・ACK 送信を担い、
/// HTTP 送信は `S` に委譲する。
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
        mut rx: tokio::sync::mpsc::Receiver<UploadChunk>,
        result_tx: std::sync::mpsc::Sender<std::io::Result<()>>,
        ack_tx: std::sync::mpsc::Sender<()>,
        total_size: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) {
        let mut offset: u64 = 0;
        let mut upload_result: std::io::Result<()> = Ok(());
        // 明示的な `is_last` を観測したか。チャネル切断はその代わりにならない。
        let mut saw_last = false;

        // 終端は `is_last` として届く。チャネルが閉じても（＝writer が最終チャンクを
        // 送らないまま drop されても）勝手に終端とはみなさない。
        while let Some(chunk) = rx.recv().await {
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

            let chunk_len = chunk.data.len() as u64;

            match self
                .strategy
                .upload_chunk(&chunk.data, offset, chunk.is_last, total_size)
                .await
            {
                Ok(()) => {
                    offset += chunk_len;
                    if let Some(cb) = &progress_callback {
                        cb(chunk_len);
                    }
                    // ACK を先に送って write() をアンブロックする。この順序が肝で、
                    // 逆にすると ACK 待ちの write() と次チャンク待ちの rx.recv().await が
                    // 循環デッドロックになる。
                    let _ = ack_tx.send(());
                    if chunk.is_last {
                        // 最終チャンク送信済み。Sender の drop を待たずに確定処理へ進む。
                        saw_last = true;
                        break;
                    }
                }
                Err(e) => {
                    // break して run() を抜ければ ack_tx と rx(Receiver) が drop され、
                    // writer 側の ack_rx.recv()／blocking_send が確実にエラーで戻り、
                    // 失敗が呼び出し元へ伝播する（キャンセル分岐と同じ扱い）。
                    upload_result = Err(e);
                    break;
                }
            }
        }

        // 最終チャンクを観測しないまま抜けた＝writer が `flush()` に到達せずに drop された
        // （呼び出し元のキャンセル・読み取り失敗など）。送信済みのぶんはファイル全体ではない
        // ので、確定処理も成功報告もしない。Box でここを通すと、ACK 済みのパートだけを
        // commit して**部分ファイルを完成品として確定**してしまう。
        if upload_result.is_ok() && !saw_last {
            upload_result = Err(std::io::Error::other(
                "Upload ended before the final chunk was sent",
            ));
        }

        // 全パート送信が成功した場合のみ確定処理を実行する（Box の commit 等）。
        // 既定実装は no-op のため Graph / Google Drive は影響を受けない。
        if upload_result.is_ok() {
            upload_result = self.strategy.finalize().await;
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
    max_attempts: u32,
}

impl GraphApiChunkStrategy {
    pub(crate) fn new(client: reqwest::Client, upload_url: String, max_attempts: u32) -> Self {
        Self {
            client,
            upload_url,
            max_attempts,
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
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .put(&self.upload_url)
                .header("Content-Range", &range)
                .header("Content-Length", chunk_len.to_string())
                .body(chunk.to_vec())
                .send()
                .await;

            match resp {
                // ネットワークエラー: リトライ可能
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(e.to_string())),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        return Ok(());
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        // 5xx: リトライ可能
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        // 4xx やその他: 即座に失敗（リトライしない）
                        let body = r.text().await.unwrap_or_default();
                        return Err(std::io::Error::other(format!(
                            "Upload chunk failed ({}): {}",
                            range, body
                        )));
                    }
                }
            }
        }
    }
}

// ─── Google Drive API 実装 ─────────────────────────────────────────────────────

/// Google Drive の resumable upload 仕様に準拠したストラテジー。
///
/// Graph API との差分:
/// - 中間チャンクのレスポンスは `308 Resume Incomplete`、最終チャンクは `200`/`201`。
///   reqwest では 308 は `is_success()` に含まれないため、`308` を明示的に
///   「チャンク受理・継続」として成功扱いする（`GraphApiChunkStrategy` をそのまま
///   使うと中間チャンクで失敗する）。
/// - チャンク PUT はセッション URI 自体が認証済みのため Authorization ヘッダを付けない。
///
/// Content-Range の組み立ては Graph 実装と共通のため `GraphApiChunkStrategy` のものを流用する。
/// リトライ条件: ネットワークエラーまたは 5xx サーバーエラー。
pub(crate) struct GoogleDriveChunkStrategy {
    client: reqwest::Client,
    session_url: String,
    max_attempts: u32,
}

impl GoogleDriveChunkStrategy {
    pub(crate) fn new(client: reqwest::Client, session_url: String, max_attempts: u32) -> Self {
        Self {
            client,
            session_url,
            max_attempts,
        }
    }
}

impl ChunkUploadStrategy for GoogleDriveChunkStrategy {
    async fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> std::io::Result<()> {
        let chunk_len = chunk.len() as u64;
        let range =
            GraphApiChunkStrategy::build_content_range(offset, chunk_len, is_last, total_size);
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .put(&self.session_url)
                .header("Content-Range", &range)
                .header("Content-Length", chunk_len.to_string())
                .body(chunk.to_vec())
                .send()
                .await;

            match resp {
                // ネットワークエラー: リトライ可能
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(e.to_string())),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        // 200/201: アップロード完了。
                        return Ok(());
                    } else if status == reqwest::StatusCode::PERMANENT_REDIRECT && !is_last {
                        // 308 Resume Incomplete: 中間チャンク受理 → 継続。
                        // 最終チャンクの 308 は未完了を意味するため成功扱いせず、下の失敗分岐へ。
                        // 末尾かどうかは writer が明示した `is_last` だけで決める（#1553）。
                        // total_size はサイズ不明のアップロードでは判定材料にならない。
                        return Ok(());
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        // 5xx: リトライ可能
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        // 4xx・最終チャンクの 308・その他: 即座に失敗（リトライしない）
                        let body = r.text().await.unwrap_or_default();
                        return Err(std::io::Error::other(format!(
                            "Upload chunk failed ({}): {}",
                            range, body
                        )));
                    }
                }
            }
        }
    }
}

// ─── Box API 実装 ──────────────────────────────────────────────────────────────

/// Box のチャンクアップロード仕様に準拠したストラテジー。
///
/// Graph / Google Drive との差分:
/// - 各パートを `PUT {upload}/files/upload_sessions/{id}` へ送り、パートごとに
///   `Digest: sha=<base64(SHA-1(part))>` を付与する。レスポンスの `part` オブジェクトを
///   収集し、`finalize`（commit）でまとめて送る必要がある。
/// - 全パート送信後に `POST .../commit` を呼び、全体の `Digest: sha=<base64(SHA-1(file))>`
///   と収集したパート配列を送って初めてファイルが確定する。
/// - 各パートの `Content-Range` total は常に既知（chunked は総サイズが判明している場合のみ）。
///
/// パート PUT のレスポンス `part` 収集と全体 SHA-1 は内部可変状態として保持する。
/// リトライ条件: ネットワークエラーまたは 5xx サーバーエラー。
pub(crate) struct BoxChunkStrategy {
    client: reqwest::Client,
    token: String,
    /// パート PUT 先（`{upload}/files/upload_sessions/{session_id}`）。
    part_url: String,
    /// commit 先（`{upload}/files/upload_sessions/{session_id}/commit`）。
    commit_url: String,
    max_attempts: u32,
    /// パート PUT で返る `part` オブジェクトを送信順に収集する（commit 用）。
    parts: std::sync::Mutex<Vec<serde_json::Value>>,
    /// ファイル全体の SHA-1（commit の `Digest` ヘッダー用）。パートを送るたびに更新する。
    whole_sha1: std::sync::Mutex<Sha1>,
}

impl BoxChunkStrategy {
    pub(crate) fn new(
        client: reqwest::Client,
        token: String,
        part_url: String,
        commit_url: String,
        max_attempts: u32,
    ) -> Self {
        Self {
            client,
            token,
            part_url,
            commit_url,
            max_attempts,
            parts: std::sync::Mutex::new(Vec::new()),
            whole_sha1: std::sync::Mutex::new(Sha1::new()),
        }
    }

    /// バイト列の SHA-1 を base64（標準）にした Box の `Digest` ヘッダー値（`sha=...`）。
    fn digest_header(bytes: &[u8]) -> String {
        let mut hasher = Sha1::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        format!(
            "sha={}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        )
    }
}

impl ChunkUploadStrategy for BoxChunkStrategy {
    async fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> std::io::Result<()> {
        let chunk_len = chunk.len() as u64;
        let range =
            GraphApiChunkStrategy::build_content_range(offset, chunk_len, is_last, total_size);
        let part_digest = Self::digest_header(chunk);
        // 全体 SHA-1 をパート順に更新する（commit 用）。
        if let Ok(mut h) = self.whole_sha1.lock() {
            h.update(chunk);
        }
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .put(&self.part_url)
                .bearer_auth(&self.token)
                .header("Digest", &part_digest)
                .header("Content-Range", &range)
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(chunk.to_vec())
                .send()
                .await;

            match resp {
                // ネットワークエラー: リトライ可能
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(e.to_string())),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        // レスポンスの `part` オブジェクトを収集する（commit で必須）。
                        let body: serde_json::Value = r
                            .json()
                            .await
                            .map_err(|e| std::io::Error::other(e.to_string()))?;
                        let part = body.get("part").cloned().ok_or_else(|| {
                            std::io::Error::other("Box upload part response missing 'part'")
                        })?;
                        if let Ok(mut parts) = self.parts.lock() {
                            parts.push(part);
                        }
                        return Ok(());
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        // 5xx: リトライ可能
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        // 4xx やその他: 即座に失敗（リトライしない）
                        let body = r.text().await.unwrap_or_default();
                        return Err(std::io::Error::other(format!(
                            "Box upload part failed ({}): {}",
                            range, body
                        )));
                    }
                }
            }
        }
    }

    /// 収集した全パートと全体 SHA-1 を `commit` エンドポイントへ送り、ファイルを確定する。
    async fn finalize(&self) -> std::io::Result<()> {
        let parts = self.parts.lock().map(|p| p.clone()).unwrap_or_default();
        let whole_digest = {
            let hasher = self
                .whole_sha1
                .lock()
                .map_err(|_| std::io::Error::other("whole-file SHA-1 mutex poisoned"))?
                .clone();
            let digest = hasher.finalize();
            format!(
                "sha={}",
                base64::engine::general_purpose::STANDARD.encode(digest)
            )
        };
        let body = serde_json::json!({ "parts": parts });
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .post(&self.commit_url)
                .bearer_auth(&self.token)
                .header("Digest", &whole_digest)
                .json(&body)
                .send()
                .await;

            match resp {
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(e.to_string())),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        // 201 Created: 確定完了。
                        return Ok(());
                    } else if status == reqwest::StatusCode::ACCEPTED && attempt < self.max_attempts
                    {
                        // 202 Accepted: 非同期処理中。Retry-After 後に commit を再試行する。
                        let retry_after = r
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(1);
                        tokio::time::sleep(std::time::Duration::from_secs(retry_after)).await;
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        let body = r.text().await.unwrap_or_default();
                        return Err(std::io::Error::other(format!(
                            "Box upload commit failed: HTTP {} - {}",
                            status, body
                        )));
                    }
                }
            }
        }
    }
}
