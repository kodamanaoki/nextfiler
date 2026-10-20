use super::models::UploadResponse;
use super::provider::{build_url, check_result, empty_upload_form, read_json};
use crate::domain::error::AppError;
use crate::infrastructure::async_utils::block_on_async;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

/// 1 回の送信で読み出す塊の大きさ。
const SEND_CHUNK: usize = 64 * 1024;

/// 上書き先: 既存ファイルの親フォルダーと名前。同名は**同じ fileid のまま**上書きされる。
pub(crate) struct UploadTarget {
    pub client: reqwest::Client,
    pub token: String,
    /// `stat` で解決済みのリージョンのベース URL（`PCloudProvider::api_call` が決めたもの）。
    pub base: String,
    pub parent_folder_id: u64,
    pub name: String,
    /// 不在エラーに載せる `pcloud://f…`。
    pub subject: String,
}

/// 書き込み側（`open_write`）。受け取ったバイトは**一時ファイルへ溜め**、明示的な `flush` で
/// 長さ付き（`Content-Length`）の 1 回の `PUT uploadfile` として送る。pCloud は長さが必須
/// （チャンク転送は使えない）で、`size_hint` は当てにならないため、溜めてから長さを確定する。
///
/// **`Drop` では送らない**（捨てるだけ）。生成直後・最初の `write` の前に中断された経路で空の
/// 本文を送ると、上書き対象の既存ファイルが 0 バイトになる（`project_cloud_create_and_naming`
/// の Dropbox の教訓）。
pub(crate) fn open_write(
    target: UploadTarget,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let spool = tempfile::tempfile().map_err(AppError::Io)?;
    Ok(Box::new(PCloudWriter {
        spool: Some(spool),
        written: 0,
        target: Some(target),
        progress: progress_callback,
        cancel: cancellation_token,
    }))
}

struct PCloudWriter {
    spool: Option<File>,
    written: u64,
    /// 送信したら `None`（二重送信の抑止）。
    target: Option<UploadTarget>,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

fn is_cancelled(cancel: &Option<Arc<AtomicBool>>) -> bool {
    cancel
        .as_ref()
        .map(|c| c.load(Ordering::Relaxed))
        .unwrap_or(false)
}

impl Write for PCloudWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // `ErrorKind::Interrupted` は `write_all` が再試行の合図として扱い無限ループになる。
        if is_cancelled(&self.cancel) {
            self.target = None;
            return Err(io::Error::other("upload cancelled"));
        }
        let Some(spool) = self.spool.as_mut() else {
            return Err(io::Error::other("pCloud upload already finalized"));
        };
        spool.write_all(buf)?;
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let Some(target) = self.target.take() else {
            return Ok(()); // 送信済み（または中断済み）
        };
        let Some(mut spool) = self.spool.take() else {
            return Ok(());
        };
        if is_cancelled(&self.cancel) {
            return Err(io::Error::other("upload cancelled"));
        }
        spool.flush()?;
        spool.seek(SeekFrom::Start(0))?;
        let len = self.written;
        let progress = self.progress.clone();
        let cancel = self.cancel.clone();
        block_on_async(upload(target, spool, len, progress, cancel))
            .map_err(io::Error::other)?
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

/// 一時ファイルを塊ごとに読んで本文として流すストリーム。送った累計を進捗へ通知し、塊の境界で
/// キャンセルを確認する。
struct SpoolStream {
    file: File,
    remaining: u64,
    sent: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl futures_core::Stream for SpoolStream {
    type Item = io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        if is_cancelled(&self.cancel) {
            return Poll::Ready(Some(Err(io::Error::other("upload cancelled"))));
        }
        let want = (self.remaining as usize).min(SEND_CHUNK);
        let mut buf = vec![0u8; want];
        match self.file.read(&mut buf) {
            Ok(0) => Poll::Ready(Some(Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "spool file ended before the announced length",
            )))),
            Ok(n) => {
                buf.truncate(n);
                self.remaining -= n as u64;
                self.sent += n as u64;
                if let Some(cb) = &self.progress {
                    cb(self.sent);
                }
                Poll::Ready(Some(Ok(buf)))
            }
            Err(e) => Poll::Ready(Some(Err(e))),
        }
    }
}

/// `PUT uploadfile` を 1 回送り、応答（`result` と `metadata` 配列）まで検査する。
async fn upload(
    target: UploadTarget,
    file: File,
    len: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<(), AppError> {
    let folder = target.parent_folder_id.to_string();
    let url = build_url(
        &target.base,
        "uploadfile",
        &[
            ("folderid", &folder),
            ("filename", &target.name),
            ("nopartial", "1"),
        ],
    );
    let request = if len == 0 {
        // 0 バイトは PUT で送らない（長さ 0 の PUT はサーバーが約 2 分応答しない。
        // `empty_upload_form` 参照）。空のファイル部を持つ multipart の POST で同じ fileid へ上書きする。
        let (content_type, form) = empty_upload_form(&target.name);
        target
            .client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .header(reqwest::header::CONTENT_LENGTH, form.len())
            .body(form)
    } else {
        let stream = SpoolStream {
            file,
            remaining: len,
            sent: 0,
            progress,
            cancel,
        };
        target
            .client
            .put(url)
            // 長さは必須。ストリームには長さが無いので明示する。
            .header(reqwest::header::CONTENT_LENGTH, len)
            .body(reqwest::Body::wrap_stream(stream))
    };
    let resp = request
        .bearer_auth(&target.token)
        .send()
        .await
        .map_err(|e| AppError::PCloudError(format!("uploadfile: {e}")))?;
    let value = read_json(resp, "uploadfile").await?;
    let value = check_result("uploadfile", value, &target.subject)?;
    let parsed: UploadResponse = serde_json::from_value(value)
        .map_err(|e| AppError::PCloudError(format!("uploadfile: JSON parse error: {e}")))?;
    if parsed.metadata.is_empty() {
        return Err(AppError::PCloudError(
            "uploadfile: empty metadata in response".to_string(),
        ));
    }
    Ok(())
}
