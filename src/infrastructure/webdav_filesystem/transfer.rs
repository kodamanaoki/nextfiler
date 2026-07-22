//! WebDAV の転送ストリーム（#870）。同期の [`Read`] / [`Write`] と非同期 HTTP を橋渡しする。
//!
//! `FileSystem` の契約は同期だが reqwest は非同期のため、転送は**専用スレッド＋単一スレッド
//! ランタイム**で走らせ、有界チャンネルでバイト列をやり取りする（メモリ使用量を抑えつつ
//! 背圧をかける）。
//!
//! - **ダウンロード（GET）**: クラウド FS と共通の
//!   [`spawn_streaming_download`] を再利用する。
//! - **アップロード（PUT）**: 素の WebDAV にはチャンクアップロードセッションが無く（Nextcloud
//!   固有拡張はスコープ外）、1 回の `PUT` でボディ全体を送る。全体をメモリに載せないよう、
//!   同期 `write` が有界チャンネルへ送り、アップロードスレッドがそれを
//!   [`reqwest::Body::wrap_stream`] のストリームとして消費する。

use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::webdav_filesystem::error::{location_header, status_to_io_error};
use reqwest::RequestBuilder;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::task::{Context, Poll};

/// アップロード 1 回で in-flight に留めるチャンク数。書き手を読み手の少し先に保ちつつ、
/// メモリ使用量を「チャンクサイズ × 4」程度に抑える。
const UPLOAD_CHANNEL_CAPACITY: usize = 4;

/// `GET` のレスポンスボディを同期 [`Read`] として返す。
///
/// 非 2xx はボディを読む前にエラーへ写像する（HTML のエラーページを中身として
/// 掴まされるのを防ぐ）。3xx も同様に失敗扱い（リダイレクトは自動追従しない。
/// 対象はファイルのため末尾 `/` の補完も効かないので、`Location` を添えて表面化させる）。
pub(crate) fn open_read(request: RequestBuilder, context: String) -> Box<dyn Read + Send> {
    spawn_streaming_download(request, move |response| async move {
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            Err(status_to_io_error(
                status,
                location_header(&response),
                &context,
            ))
        }
    })
}

/// 有界チャンネルのバイト列を [`reqwest::Body::wrap_stream`] へ渡すためのストリーム。
///
/// `tokio` の `Receiver::poll_recv` をそのまま [`futures_core::Stream`] へ写す薄い順応子。
struct ChunkStream {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
}

impl futures_core::Stream for ChunkStream {
    type Item = Result<Vec<u8>, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx).map(|chunk| chunk.map(Ok))
    }
}

/// `PUT` アップロード用のライター。
///
/// `write` は有界チャンネルへチャンクを送り（満杯ならブロックして背圧をかける）、
/// `flush`（共通層が転送後に必ず呼ぶ）でチャンネルを閉じてサーバーの応答を待ち、
/// ステータスを検査する。**サーバー側のエラーはここで初めて分かる**ため、`flush` で
/// 必ず伝播する（FTP の `FtpWriter` と同じ設計）。
pub(crate) struct WebDavWriter {
    /// アップロードスレッドへチャンクを送る。`None` は確定済み（EOF 送信済み）。
    tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    /// アップロード完了（ステータス検査済み）の結果を受け取る。
    done: mpsc::Receiver<io::Result<()>>,
    /// これまでに送った累積バイト数（進捗コールバック用）。
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    finalized: bool,
}

impl WebDavWriter {
    /// `PUT` リクエストをアップロードスレッドで開始し、そこへ書き込むライターを返す。
    ///
    /// `size_hint` が既知なら `Content-Length` を明示する。ストリーミングボディの既定は
    /// chunked transfer-encoding だが、これを受け付けない WebDAV サーバー（一部の NAS・
    /// 旧 IIS）があるため、サイズが分かるときは content-length 付きで送って互換性を優先する。
    pub(crate) fn start(
        request: RequestBuilder,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
        context: String,
    ) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<()>>();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(io::Error::other(format!(
                        "Failed to build Tokio runtime for WebDAV upload: {e}"
                    ))));
                    return;
                }
            };
            rt.block_on(async move {
                let body = reqwest::Body::wrap_stream(ChunkStream { rx });
                let request = match size_hint {
                    Some(len) => request.header(reqwest::header::CONTENT_LENGTH, len),
                    None => request,
                };
                let outcome = match request.body(body).send().await {
                    Ok(response) => {
                        let status = response.status();
                        if status.is_success() {
                            Ok(())
                        } else {
                            Err(status_to_io_error(
                                status,
                                location_header(&response),
                                &context,
                            ))
                        }
                    }
                    Err(e) => Err(io::Error::other(format!("{context}: {e}"))),
                };
                let _ = done_tx.send(outcome);
            });
        });

        Self {
            tx: Some(tx),
            done: done_rx,
            written: 0,
            progress,
            cancel,
            finalized: false,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// チャンネルを閉じてアップロードを確定し、サーバーの応答を検査する。
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        // 送信端を落とすとストリームが EOF になり、リクエストのボディが完結する。
        self.tx.take();
        match self.done.recv() {
            Ok(result) => result,
            // アップロードスレッドが結果を返さず終了した（パニック等）。
            Err(_) => Err(io::Error::other(
                "WebDAV upload thread ended without reporting a result",
            )),
        }
    }

    /// 中途アップロードを破棄する（キャンセル時）。送信端を落とせばリクエストは中断される。
    fn abort(&mut self) {
        self.finalized = true;
        self.tx.take();
    }
}

impl Write for WebDavWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` は `write_all` が再試行の合図として扱い無限ループに
            // なるため使わない（FTP のライターと同じ判断）。
            return Err(io::Error::other("upload cancelled"));
        }
        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::other("WebDAV upload stream already finalized"));
        };
        if buf.is_empty() {
            return Ok(0);
        }
        // 有界チャンネルが満杯ならここでブロックし、アップロード速度に合わせて背圧をかける。
        // 呼び出し元はランタイム上ではなくジョブのワーカースレッドのため blocking_send でよい。
        if tx.blocking_send(buf.to_vec()).is_err() {
            // 受信側が消えた＝アップロードが失敗して終了している。確定処理で真因を取り出す。
            self.finalized = true;
            self.tx.take();
            return Err(match self.done.recv() {
                Ok(Err(e)) => e,
                _ => io::Error::other("WebDAV upload aborted"),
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

impl Drop for WebDavWriter {
    fn drop(&mut self) {
        if !self.finalized {
            // flush されずに drop された（保険）。Drop からはエラーを伝播できないため、
            // 少なくともログに残して観測性を確保する（通常は共通層が flush 済みで no-op）。
            if let Err(e) = self.finalize() {
                log::warn!("WebDAV upload finalize on drop failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// アップロードスレッドを起こさずにライターの状態遷移だけを検証するための構築子。
    /// （`start` は実リクエストを要するため、ここではチャンネルを直接組み立てる。）
    fn writer_with_channels() -> (
        WebDavWriter,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
        mpsc::Sender<io::Result<()>>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<()>>();
        let writer = WebDavWriter {
            tx: Some(tx),
            done: done_rx,
            written: 0,
            progress: None,
            cancel: None,
            finalized: false,
        };
        (writer, rx, done_tx)
    }

    #[test]
    fn test_write_sends_chunks_and_reports_progress() {
        let (mut writer, mut rx, done_tx) = writer_with_channels();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        writer.progress = Some(Arc::new(move |n| sink.lock().unwrap().push(n)));

        assert_eq!(writer.write(b"hello").unwrap(), 5);
        assert_eq!(writer.write(b" world").unwrap(), 6);
        assert_eq!(rx.blocking_recv().as_deref(), Some(&b"hello"[..]));
        assert_eq!(rx.blocking_recv().as_deref(), Some(&b" world"[..]));
        // 進捗は累積バイト数で通知される。
        assert_eq!(*seen.lock().unwrap(), vec![5, 11]);

        // flush でチャンネルが閉じ、アップロード結果が伝播する。
        done_tx.send(Ok(())).unwrap();
        writer.flush().unwrap();
        assert!(rx.blocking_recv().is_none(), "送信端が落ちて EOF になる");
    }

    #[test]
    fn test_flush_propagates_server_error() {
        let (mut writer, _rx, done_tx) = writer_with_channels();
        done_tx
            .send(Err(io::Error::other("PUT /a: HTTP 507")))
            .unwrap();
        let err = writer
            .flush()
            .expect_err("サーバーエラーは flush で表面化する");
        assert!(err.to_string().contains("507"), "got {err}");
    }

    #[test]
    fn test_flush_is_idempotent() {
        let (mut writer, _rx, done_tx) = writer_with_channels();
        done_tx.send(Ok(())).unwrap();
        writer.flush().unwrap();
        // 2 回目は確定済みなので何もせず成功する（drop からの再確定も同様）。
        writer.flush().unwrap();
    }

    #[test]
    fn test_write_after_finalize_errors() {
        let (mut writer, _rx, done_tx) = writer_with_channels();
        done_tx.send(Ok(())).unwrap();
        writer.flush().unwrap();
        let err = writer.write(b"x").expect_err("確定後の書き込みは失敗する");
        assert!(err.to_string().contains("already finalized"), "got {err}");
    }

    #[test]
    fn test_cancel_aborts_without_interrupted_kind() {
        let (mut writer, _rx, _done_tx) = writer_with_channels();
        let cancel = Arc::new(AtomicBool::new(true));
        writer.cancel = Some(cancel);
        let err = writer.write(b"x").expect_err("キャンセル時は中断エラー");
        // `write_all` が再試行してしまう Interrupted は使わない。
        assert_ne!(err.kind(), io::ErrorKind::Interrupted);
        assert!(err.to_string().contains("cancelled"), "got {err}");
    }

    #[test]
    fn test_empty_write_is_noop() {
        let (mut writer, _rx, _done_tx) = writer_with_channels();
        assert_eq!(writer.write(b"").unwrap(), 0);
        assert_eq!(writer.written, 0);
    }

    // ─── リダイレクトの表面化（#962） ────────────────────────────────────
    //
    // GET / PUT は対象がファイルのため末尾 `/` 再試行が効かない。3xx をそのまま失敗にし、
    // `Location` を添えて表面化させる配線をモックサーバーで固定する。
    // 転送は自前スレッド＋ランタイムで走るので、テストは同期（非 `#[tokio::test]`）で書く。

    /// モックサーバーへ向いた平文クライアントを作る。
    fn mock_client(
        server: &mockito::Server,
    ) -> crate::infrastructure::webdav_filesystem::WebDavClient {
        use crate::infrastructure::cert_tofu::{CertMode, TrustedCertsStore};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let host_with_port = server.host_with_port();
        let (host, port) = host_with_port
            .rsplit_once(':')
            .expect("mockito returns host:port");
        crate::infrastructure::webdav_filesystem::WebDavClient::new(
            host,
            port.parse().expect("port is numeric"),
            false,
            "alice",
            Some("secret"),
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(5),
            Duration::from_secs(5),
            CertMode::Strict,
        )
        .expect("client builds")
    }

    #[test]
    fn test_download_surfaces_redirect_with_location() {
        let mut server = mockito::Server::new();
        let _redirected = server
            .mock("GET", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .create();

        let client = mock_client(&server);
        let url = client.url_for("/dav/a.txt", false);
        let mut reader = open_read(
            client.authorized_request(reqwest::Method::GET, &url),
            "GET /dav/a.txt".to_string(),
        );

        let mut buf = Vec::new();
        let err = reader
            .read_to_end(&mut buf)
            .expect_err("3xx はボディを読ませず失敗させる");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    #[test]
    fn test_upload_surfaces_redirect_with_location() {
        let mut server = mockito::Server::new();
        let _redirected = server
            .mock("PUT", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .create();

        let client = mock_client(&server);
        let url = client.url_for("/dav/a.txt", false);
        let mut writer = WebDavWriter::start(
            client.authorized_request(reqwest::Method::PUT, &url),
            Some(5),
            None,
            None,
            "PUT /dav/a.txt".to_string(),
        );

        // サーバー側のエラーは flush（確定）で初めて分かる。
        let _ = writer.write(b"hello");
        let err = writer.flush().expect_err("3xx は確定時に伝播する");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }
}
