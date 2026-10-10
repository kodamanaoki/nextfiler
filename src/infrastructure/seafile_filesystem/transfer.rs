//! Seafile の転送ストリーム（#2537）。同期の [`Read`] / [`Write`] と非同期 HTTP を橋渡しする。
//!
//! - **ダウンロード**: `download_link` で得たリンクを、クラウド FS と共通の
//!   [`spawn_streaming_download`] で GET する（WebDAV / S3 と同じ）。リンクは **1 回使うと失効**
//!   する（実測）ので再試行しない。リンクには **Authorization を付けない**。
//! - **アップロード**: `upload-link`（親ディレクトリ）で得たリンクへ
//!   `multipart/form-data` を POST する（`?ret-json=1`、フォーム `parent_dir`・`replace=1`・
//!   `file`）。本文は有界チャンネル→ストリームとして流し、全体をメモリに載せない。
//!   サイズが分かるときは長さ付き、不明なら長さ不明（chunked。実測で 200）で送る。
//!
//! # `Drop` では確定しない（中断する）
//!
//! ストリームの本文を**正常に閉じる**と、サーバーはそれまでに届いた分で完結した
//! アップロードとして扱い既存ファイルを置き換える（`replace=1`）。ところが共通層
//! （`cross_fs_copy_items`）はキャンセルや読み取り失敗で **`flush()` を呼ばずに writer を
//! drop する**。そこで確定すると、**途中までの内容や空ファイルで宛先を壊す**（S3 #1080 と
//! 同じ轍）。そこで本文ストリームは「確定済みの印（`finished`）が立った状態で閉じたときだけ」
//! 正常終了とし、印が無いまま閉じたら**エラーで終わらせる**。すると HTTP 側は本文を
//! 完結させず接続を切り、サーバーは何も確定しない（実測: **途中で接続を切った POST は既存
//! ファイルの中身を壊さない**）。実体の確定は明示的な `flush()` だけに限る。

use crate::domain::error::AppError;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::seafile_filesystem::client::SeafileClient;
use crate::infrastructure::seafile_filesystem::error::to_io_error;
use reqwest::Method;
use reqwest::RequestBuilder;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::task::{Context, Poll};

/// アップロード 1 回で in-flight に留めるチャンク数（メモリ使用量はチャンクサイズ × 4 程度）。
const UPLOAD_CHANNEL_CAPACITY: usize = 4;

/// ダウンロードのリンクを取り、本文を同期 [`Read`] として返す。
///
/// 非 2xx はボディを読む前にエラーへ写像する（エラー JSON を中身として掴まされない）。
/// 検査は [`spawn_streaming_download`] が返る前に済むので、失敗はここで表面化する（#1864）。
pub fn open_reader(
    client: &SeafileClient,
    repo_id: &str,
    inner: &str,
) -> Result<Box<dyn Read + Send>, AppError> {
    let link = block_on_async(client.download_link(repo_id, inner))??;
    let request = client.link_request(Method::GET, &link)?;
    let context = format!("GET download link of {inner}");
    spawn_streaming_download(request, move |response| async move {
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            let body = response.text().await.unwrap_or_default();
            Err(to_io_error(status, &body, &context))
        }
    })
}

/// 有界チャンネルのバイト列を本文ストリームへ写す順応子。
///
/// チャンネルが閉じたとき、`finished` が立っていれば正常終了、立っていなければ**エラー**
/// （モジュール doc の「`Drop` では確定しない」）。
struct ChunkStream {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    finished: Arc<AtomicBool>,
}

impl futures_core::Stream for ChunkStream {
    type Item = Result<Vec<u8>, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(None) => {
                if self.finished.load(Ordering::Acquire) {
                    Poll::Ready(None)
                } else {
                    Poll::Ready(Some(Err(io::Error::other(
                        "Seafile upload aborted before completion",
                    ))))
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Seafile へのアップロード用ライター。
///
/// `write` は有界チャンネルへチャンクを送り（満杯ならブロックして背圧をかける）、`flush` で
/// 本文を完結させてサーバーの応答を検査する。**サーバー側のエラーは `flush` で初めて分かる**。
pub struct SeafileWriter {
    /// アップロードスレッドへチャンクを送る。`None` は確定または中断済み。
    tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    /// 本文を正常に閉じてよいことを示す印（`flush` だけが立てる）。
    finished: Arc<AtomicBool>,
    /// アップロード完了（応答検査済み）の結果。
    done: mpsc::Receiver<io::Result<()>>,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    finalized: bool,
}

impl SeafileWriter {
    /// 親ディレクトリの upload-link を取り、アップロードスレッドを起こしてライターを返す。
    ///
    /// - `dir_inner`: 書き込み先の親（ライブラリ内の絶対パス）。リンク取得時と `parent_dir` で
    ///   同じ値を使う（違うと 403。実測）。
    /// - `name`: 書き込み先のファイル名（`replace=1` で同名を上書きする）。
    /// - `size_hint`: 既知なら長さ付きで送る。
    pub fn start(
        client: &SeafileClient,
        repo_id: &str,
        dir_inner: &str,
        name: &str,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, AppError> {
        let link = block_on_async(client.upload_link(repo_id, dir_inner))??;
        let url = if link.contains('?') {
            format!("{link}&ret-json=1")
        } else {
            format!("{link}?ret-json=1")
        };
        let request = client.link_request(Method::POST, &url)?;
        let context = format!("POST upload of {name}");

        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<()>>();
        let finished = Arc::new(AtomicBool::new(false));
        let stream_finished = finished.clone();
        let parent_dir = dir_inner.to_string();
        let file_name = name.to_string();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(io::Error::other(format!(
                        "failed to build the Tokio runtime for the Seafile upload: {e}"
                    ))));
                    return;
                }
            };
            let outcome = rt.block_on(upload(
                request,
                ChunkStream {
                    rx,
                    finished: stream_finished,
                },
                size_hint,
                parent_dir,
                file_name,
                context,
            ));
            let _ = done_tx.send(outcome);
        });

        Ok(Self {
            tx: Some(tx),
            finished,
            done: done_rx,
            written: 0,
            progress,
            cancel,
            finalized: false,
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// 本文を完結させ、サーバーの応答を検査する。
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        // 印を立ててから送信端を落とす（順序が逆だとストリームが「中断」と読む）。
        self.finished.store(true, Ordering::Release);
        self.tx.take();
        match self.done.recv() {
            Ok(result) => result,
            Err(_) => Err(io::Error::other(
                "the Seafile upload thread ended without reporting a result",
            )),
        }
    }

    /// 中途アップロードを破棄する（キャンセル・`flush` されずに drop されたとき）。
    /// **印を立てずに**送信端を落とすので、本文は完結せず接続が切られる。
    fn abort(&mut self) {
        self.finalized = true;
        self.tx.take();
    }
}

/// アップロード本体。応答（200 の JSON 配列）まで検査する。
async fn upload(
    request: RequestBuilder,
    stream: ChunkStream,
    size_hint: Option<u64>,
    parent_dir: String,
    file_name: String,
    context: String,
) -> io::Result<()> {
    let body = reqwest::Body::wrap_stream(stream);
    let part = match size_hint {
        Some(len) => reqwest::multipart::Part::stream_with_length(body, len),
        None => reqwest::multipart::Part::stream(body),
    }
    .file_name(file_name)
    .mime_str("application/octet-stream")
    .map_err(io::Error::other)?;
    // ファイル名を `%XX` に変換させない（既定の変換だと日本語名が文字化けして保存される）。
    let form = reqwest::multipart::Form::new()
        .percent_encode_noop()
        .text("parent_dir", parent_dir)
        .text("replace", "1")
        .part("file", part);

    let response = request
        .multipart(form)
        .send()
        .await
        .map_err(|e| io::Error::other(format!("{context}: {e}")))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(to_io_error(status, &text, &context));
    }
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(serde_json::Value::Array(_)) => Ok(()),
        _ => Err(io::Error::other(format!(
            "{context}: unexpected response from the Seafile server (expected a JSON array)"
        ))),
    }
}

impl Write for SeafileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` は `write_all` が再試行の合図として扱い無限ループに
            // なるため使わない（WebDAV / S3 のライターと同じ判断）。
            return Err(io::Error::other("upload cancelled"));
        }
        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::other("Seafile upload stream already finalized"));
        };
        if buf.is_empty() {
            return Ok(0);
        }
        // 有界チャンネルが満杯ならここでブロックし、アップロード速度に合わせて背圧をかける。
        // 呼び出し元はジョブのワーカースレッドのため blocking_send でよい。
        if tx.blocking_send(buf.to_vec()).is_err() {
            // 受信側が消えた＝アップロードが失敗して終了している。真因を取り出す。
            self.finalized = true;
            self.tx.take();
            return Err(match self.done.recv() {
                Ok(Err(e)) => e,
                _ => io::Error::other("Seafile upload aborted"),
            });
        }
        self.written += buf.len() as u64;
        if let Some(cb) = &self.progress {
            cb(self.written);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // 共通層は転送後にここを呼ぶ。確定してサーバー側エラーを伝播する。
        self.finalize()
    }
}

impl Drop for SeafileWriter {
    /// **Drop では確定しない。中断する**（モジュール doc 参照）。
    fn drop(&mut self) {
        if !self.finalized {
            log::debug!("Seafile upload dropped without flush: aborting instead of finalizing");
            self.abort();
        }
    }
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
