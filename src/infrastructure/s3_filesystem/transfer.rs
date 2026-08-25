//! S3 の転送ストリーム（#407）。同期の [`Read`] / [`Write`] と非同期 HTTP を橋渡しする。
//!
//! - **ダウンロード（`GetObject`）**: クラウド FS と共通の
//!   [`spawn_streaming_download`] を再利用する（WebDAV と同じ）。
//! - **アップロード**: 小さいものは `PutObject` 1 本、大きいもの（またはサイズ不明）は
//!   マルチパートアップロード。
//!
//! # なぜ「まず貯めてから決める」のか
//!
//! WebDAV のライターは本文をストリームのまま `PUT` へ流せるが、S3 は
//! `x-amz-content-sha256` に**本文のハッシュ**を要求する。流しながらでは計算できないので
//! 選択肢は 2 つある:
//!
//! 1. `UNSIGNED-PAYLOAD` を使う（本文を署名対象から外す）
//! 2. 送る単位ぶんだけバッファしてからハッシュを取る
//!
//! 本実装は **2 を採る**。`UNSIGNED-PAYLOAD` は HTTPS 前提の緩和で、平文 HTTP の
//! S3 互換サーバー（MinIO の開発構成など）で拒否されうるうえ、本文の完全性が署名で
//! 守られなくなる。マルチパートはどのみちパート単位でバッファするので、実質的な
//! 追加コストは「1 パートぶんのメモリ」だけで済む。
//!
//! # パートサイズ
//!
//! S3 のマルチパートは **最終パート以外 5 MiB 以上**・**最大 10,000 パート**という制約が
//! ある。サイズが分かっているときは `ceil(size / 10000)` を下限に取り直すことで、
//! 大きなファイルでもパート数の上限に当たらないようにする（8 MiB 固定だと 80 GiB で
//! 頭打ちになる）。

use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::s3_filesystem::client::S3Client;
use crate::infrastructure::s3_filesystem::error::to_io_error;
use reqwest::RequestBuilder;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// S3 のマルチパート最小パートサイズ（最終パートを除く）。
const MIN_PART_SIZE: usize = 5 * 1024 * 1024;
/// 既定のパートサイズ。最小の 5 MiB より少し大きく取り、往復回数を抑える。
const DEFAULT_PART_SIZE: usize = 8 * 1024 * 1024;
/// S3 のマルチパート最大パート数。
const MAX_PARTS: u64 = 10_000;

/// サイズヒントからパートサイズを決める。
///
/// サイズ不明なら既定値。既知なら「10,000 パートに収まる」ことを満たす最小の
/// 8 MiB の倍数へ切り上げる。
pub(crate) fn part_size_for(size_hint: Option<u64>) -> usize {
    let Some(size) = size_hint else {
        return DEFAULT_PART_SIZE;
    };
    let required = size.div_ceil(MAX_PARTS).max(MIN_PART_SIZE as u64);
    let blocks = required.div_ceil(DEFAULT_PART_SIZE as u64).max(1);
    (blocks * DEFAULT_PART_SIZE as u64) as usize
}

/// `GetObject` のレスポンスボディを同期 [`Read`] として返す。
///
/// 非 2xx はボディを読む前にエラーへ写像する（S3 のエラー XML を中身として掴まされない）。
/// 検査は [`spawn_streaming_download`] が返る前に済むので、失敗はここで表面化する（#1864）。
pub(crate) fn open_read(
    request: RequestBuilder,
    context: String,
) -> Result<Box<dyn Read + Send>, AppError> {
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

/// アップロードスレッドへ送る指示。
enum UploadCommand {
    /// パート 1 件（またはシンプル PUT の本文全体）。
    Chunk(Vec<u8>),
    /// 送信完了。確定してよい。
    Finish,
}

/// S3 へのアップロード用ライター。
///
/// `write` は [`part_size_for`] で決めたサイズまでバッファし、埋まるたびにアップロード
/// スレッドへ渡して ACK を待つ（背圧）。`flush` で残りを送って確定し、サーバー側の
/// エラーをここで伝播する（WebDAV / FTP のライターと同じ契約）。
pub(crate) struct S3Writer {
    /// 未送信のバイト列（パートサイズまで貯める）。
    buffer: Vec<u8>,
    part_size: usize,
    /// アップロードスレッドへの指示。`None` は確定済み。
    tx: Option<std::sync::mpsc::SyncSender<UploadCommand>>,
    /// パート 1 件の完了 ACK（背圧）。
    ack: std::sync::mpsc::Receiver<io::Result<()>>,
    /// 確定結果。
    done: std::sync::mpsc::Receiver<io::Result<()>>,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    finalized: bool,
}

impl S3Writer {
    /// アップロードスレッドを起こし、そこへ書き込むライターを返す。
    ///
    /// スレッドは「最初のチャンクが来て、かつそれが最後」なら `PutObject` 1 本、
    /// そうでなければマルチパートへ切り替える。**サイズ不明でも中身が小さければ
    /// シンプル PUT になる**（マルチパートを起こしてから 1 パートで終わる無駄を避ける）。
    ///
    /// `part_size` は [`part_size_for`] で決める（テストが小さい値を注入できるよう、
    /// サイズヒントではなく確定した値を受け取る）。
    pub(crate) fn start(
        client: Arc<S3Client>,
        bucket: String,
        key: String,
        part_size: usize,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        // 1 つ先まで受け取れるようにして、書き手を送信の一歩先に保つ。
        let (tx, rx) = std::sync::mpsc::sync_channel::<UploadCommand>(1);
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<io::Result<()>>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<io::Result<()>>();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(io::Error::other(format!(
                        "failed to build the Tokio runtime for the S3 upload: {e}"
                    ))));
                    return;
                }
            };
            let outcome = rt.block_on(upload_loop(&client, &bucket, &key, rx, &ack_tx));
            let _ = done_tx.send(outcome);
        });

        Self {
            buffer: Vec::with_capacity(part_size.min(DEFAULT_PART_SIZE)),
            part_size,
            tx: Some(tx),
            ack: ack_rx,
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

    /// 貯めたパートを 1 件送り、完了を待つ（背圧）。
    fn send_chunk(&mut self, chunk: Vec<u8>) -> io::Result<()> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::other("S3 upload stream already finalized"));
        };
        if tx.send(UploadCommand::Chunk(chunk)).is_err() {
            // 受信側が消えた＝アップロードが失敗して終了している。真因を確定処理で取り出す。
            return Err(self.take_failure());
        }
        match self.ack.recv() {
            Ok(result) => result,
            Err(_) => Err(self.take_failure()),
        }
    }

    /// アップロードスレッドの失敗理由を取り出す。
    fn take_failure(&mut self) -> io::Error {
        self.finalized = true;
        self.tx.take();
        match self.done.recv() {
            Ok(Err(e)) => e,
            _ => io::Error::other("the S3 upload ended without reporting a result"),
        }
    }

    /// 残りを送って確定し、サーバー側のエラーを伝播する。
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        let remaining = std::mem::take(&mut self.buffer);
        // **空でも送る。** 0 バイトのファイルはここを通さないと実体が作られない
        // （Dropbox で同型の無音失敗を踏んだ #1080 と同じ轍）。
        self.send_chunk(remaining)?;

        self.finalized = true;
        if let Some(tx) = self.tx.as_ref()
            && tx.send(UploadCommand::Finish).is_err()
        {
            return Err(self.take_failure());
        }
        self.tx.take();
        match self.done.recv() {
            Ok(result) => result,
            Err(_) => Err(io::Error::other(
                "the S3 upload thread ended without reporting a result",
            )),
        }
    }

    /// 中途アップロードを破棄する（キャンセル・`flush` されずに drop されたとき）。
    ///
    /// 送信端を落とすだけ。アップロードスレッドは `rx.recv()` が `Err` になったのを見て
    /// **開始済みのマルチパートを abort し、何も確定しない**。単発 `PutObject` の経路では
    /// まだ 1 バイトも送っていないので、宛先には何も生まれない。
    fn abort(&mut self) {
        self.finalized = true;
        self.tx.take();
    }
}

impl Write for S3Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` は `write_all` が再試行の合図として扱い無限ループに
            // なるため使わない（WebDAV / FTP のライターと同じ判断）。
            return Err(io::Error::other("upload cancelled"));
        }
        if self.finalized {
            return Err(io::Error::other("S3 upload stream already finalized"));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        self.buffer.extend_from_slice(buf);
        while self.buffer.len() >= self.part_size {
            let chunk: Vec<u8> = self.buffer.drain(..self.part_size).collect();
            self.send_chunk(chunk)?;
        }
        self.written += buf.len() as u64;
        if let Some(cb) = &self.progress {
            cb(self.written);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.finalize()
    }
}

impl Drop for S3Writer {
    /// **Drop では確定しない。中断する。**
    ///
    /// 共通層（`job_manager::cross_fs_copy_items`）は writer を作った後、キャンセルや
    /// `reader.read()` の失敗で **`flush()` を呼ばずに return する**（`job_manager.rs` の
    /// 転送ループ。`?` と `return Err(OperationCancelled)` がいずれも `flush()` より前にある）。
    /// ここで `finalize()` を呼ぶと:
    ///
    /// - 一度も書かれなかった writer → **空の `PutObject`**
    /// - 途中まで書かれた writer → **部分データの `PutObject` / マルチパート完了**
    ///
    /// になる。S3 の `PutObject` は無条件に上書きするので、**キャンセルや読み込み失敗が
    /// 既存の宛先を 0 バイトや途中までの内容へ壊す**。Dropbox で同型の経路を潰した
    /// #1080 と同じ判断で、実体の確定は明示的な `flush()` だけに限る。
    fn drop(&mut self) {
        if !self.finalized {
            log::debug!("S3 upload dropped without flush: aborting instead of finalizing");
            self.abort();
        }
    }
}

/// アップロードスレッドの本体。
///
/// 「1 チャンク受け取って、それが最後なら `PutObject`。2 つ目が来たらマルチパートへ
/// 切り替える」という形にすることで、**サイズ不明でも小さいファイルは 1 往復**で済む。
async fn upload_loop(
    client: &S3Client,
    bucket: &str,
    key: &str,
    rx: std::sync::mpsc::Receiver<UploadCommand>,
    ack: &std::sync::mpsc::Sender<io::Result<()>>,
) -> io::Result<()> {
    let mut pending: Option<Vec<u8>> = None;
    let mut upload_id: Option<String> = None;
    let mut parts: Vec<(u32, String)> = Vec::new();

    let to_io = |e: AppError| io::Error::other(e.to_string());

    loop {
        let command = match rx.recv() {
            Ok(command) => command,
            // 送信端が確定処理を経ずに落ちた＝ライターが drop された。
            // 開始済みのマルチパートは中断して破片を残さない。
            Err(_) => {
                if let Some(id) = &upload_id {
                    let _ = client.abort_multipart_upload(bucket, key, id).await;
                }
                return Err(io::Error::other("the S3 upload was abandoned"));
            }
        };

        match command {
            UploadCommand::Chunk(chunk) => {
                // 直前のチャンクがある＝これ以上は 1 本の PUT で送れない。
                if let Some(previous) = pending.take() {
                    if upload_id.is_none() {
                        match client.create_multipart_upload(bucket, key).await {
                            Ok(id) => upload_id = Some(id),
                            Err(e) => {
                                let _ = ack.send(Err(to_io(e)));
                                return Err(io::Error::other(
                                    "failed to start the S3 multipart upload",
                                ));
                            }
                        }
                    }
                    let id = upload_id.as_deref().unwrap_or_default();
                    let number = parts.len() as u32 + 1;
                    match client.upload_part(bucket, key, id, number, previous).await {
                        Ok(etag) => parts.push((number, etag)),
                        Err(e) => {
                            let _ = client.abort_multipart_upload(bucket, key, id).await;
                            let error = to_io(e);
                            let _ = ack.send(Err(io::Error::new(error.kind(), error.to_string())));
                            return Err(error);
                        }
                    }
                }
                pending = Some(chunk);
                let _ = ack.send(Ok(()));
            }
            UploadCommand::Finish => {
                let last = pending.take().unwrap_or_default();
                return match upload_id {
                    // 一度もパートを送っていない＝ファイル全体が 1 チャンクに収まった。
                    None => client.put_object(bucket, key, last).await.map_err(to_io),
                    Some(id) => {
                        // 最終パートは 5 MiB 未満でよい。空なら送らない
                        // （S3 は 0 バイトのパートを受け付けない）。
                        if !last.is_empty() {
                            let number = parts.len() as u32 + 1;
                            match client.upload_part(bucket, key, &id, number, last).await {
                                Ok(etag) => parts.push((number, etag)),
                                Err(e) => {
                                    let _ = client.abort_multipart_upload(bucket, key, &id).await;
                                    return Err(to_io(e));
                                }
                            }
                        }
                        match client
                            .complete_multipart_upload(bucket, key, &id, &parts)
                            .await
                        {
                            Ok(()) => Ok(()),
                            Err(e) => {
                                // 完了に失敗したら破片（未完了のパート）を残さない。
                                let _ = client.abort_multipart_upload(bucket, key, &id).await;
                                Err(to_io(e))
                            }
                        }
                    }
                };
            }
        }
    }
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
