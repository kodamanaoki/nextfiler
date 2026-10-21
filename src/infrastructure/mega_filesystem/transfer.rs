//! MEGA の転送ストリーム（#2536）。同期の [`Read`] / [`Write`] と、暗号化した内容の HTTP 転送を
//! 橋渡しする。
//!
//! # ダウンロード
//!
//! `g` で得た一時 URL の範囲（`<url>/<start>-<end>`）を、クラウド FS と共通の
//! [`spawn_streaming_download`] で GET し、受け取った暗号文を AES-128-CTR で順に復号する。
//! **全体を読み切ったときだけ**チャンク MAC を畳んだメタ MAC をノード鍵の値と照合し、
//! 食い違えば読み出しをエラーで終える（SDK も不一致を `EKEY` で失敗させる）。先頭だけを読む
//! 範囲読み（プレビュー等）は照合できないので照合しない。本文が名乗った長さに届かずに
//! 終わったら `UnexpectedEof`（途中で切れた内容を完結した内容として渡さない）。
//!
//! # アップロード
//!
//! `u` は**総サイズを先に要求する**ので、サイズが分かっていればそのまま流し、分からなければ
//! 一時ファイルへ溜めてから `flush` で流す。内容はチャンク境界（[`chunk_boundaries`]）ごとに
//! MAC を取って CTR で暗号化し、`POST <url>/<offset>` で送る。最後のチャンクの応答が完了
//! トークンで、`flush` がそれを `p` でノード化する（鍵 = 乱数の AES 鍵・ノンス・メタ MAC を
//! 詰めてマスター鍵で包んだもの、属性 = 名前）。
//!
//! # `Drop` では確定しない（中断する）
//!
//! 共通層（`cross_fs_copy_items`）はキャンセルや読み取り失敗で **`flush()` を呼ばずに writer を
//! drop する**。MEGA では完了トークンを `p` でノード化しない限り何も現れないので、`flush` だけが
//! `p` を送り、drop は送信スレッドを止めるだけにする。途中まで送った内容は宛先に何も残さない
//! （既存ファイルの上書きも `p` の `ov` で起きるので、drop では既存は変わらない）。

use crate::domain::error::AppError;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::mega_filesystem::client::{MegaClient, RawNode, UploadChunkResponse};
use crate::infrastructure::mega_filesystem::crypto::{
    FileKey, aes_ctr_apply, aes_ecb_encrypt, b64_encode, chunk_boundaries, chunk_mac,
    condense_macs, encrypt_attributes, pack_file_key,
};
use crate::infrastructure::mega_filesystem::error::map_http_status;
use serde_json::{Value, json};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

/// アップロードで in-flight に留めるチャンク数（チャンクは最大 1 MiB なので数 MiB に収まる）。
const UPLOAD_CHANNEL_CAPACITY: usize = 4;
/// 1 チャンクの送信を再試行する回数（同じオフセットへの再送は MEGA が受け付ける）。
const CHUNK_ATTEMPTS: u32 = 3;
/// ダウンロードが 429（ストレージサーバーの絞り込み）だったときの待ち（SDK と同じ 0.5 秒）。
const THROTTLE_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
/// 429 で取り直す回数の上限（最初の 1 回を含む）。
const THROTTLE_ATTEMPTS: u32 = 4;

// ─── ダウンロード ────────────────────────────────────────────────────

/// ファイルの内容を同期 [`Read`] として返す。
///
/// - `size`: ノードのサイズ。0 なら通信せず空を返す。
/// - `limit`: 先頭から読むバイト数の上限。`Some` なら範囲だけを取り、MAC は照合しない。
pub fn open_reader(
    client: &MegaClient,
    handle: &str,
    key: FileKey,
    size: u64,
    limit: Option<u64>,
) -> Result<Box<dyn Read + Send>, AppError> {
    let end = limit.map_or(size, |l| l.min(size));
    if end == 0 {
        return Ok(Box::new(io::empty()));
    }
    let ticket = block_on_async(client.download_url(handle, None))??;
    let mut attempt = 0;
    let inner = loop {
        attempt += 1;
        let request = client.download_request(&ticket.url, 0, end - 1);
        // 429 だったかを検査の外へ運ぶ印（エラーの文言で判別しない）。
        let throttled = Arc::new(AtomicBool::new(false));
        let mark = throttled.clone();
        let opened = spawn_streaming_download(request, move |response| async move {
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            if status.as_u16() == 429 {
                mark.store(true, Ordering::Relaxed);
            }
            let time_left = response
                .headers()
                .get("x-mega-time-left")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            Err(map_http_status(status, time_left, "MEGA download"))
        });
        match opened {
            Ok(reader) => break reader,
            // ストレージサーバーの一時的な絞り込み。SDK と同じく 0.5 秒待って同じ範囲を取り直す。
            Err(_) if throttled.load(Ordering::Relaxed) && attempt < THROTTLE_ATTEMPTS => {
                std::thread::sleep(THROTTLE_WAIT);
            }
            Err(e) => return Err(e),
        }
    };
    Ok(Box::new(DecryptingReader::new(
        inner,
        key,
        end,
        limit.is_none() || end == size,
    )))
}

/// 暗号文を CTR で復号しながら渡し、全体を読み切ったらメタ MAC を照合するリーダー。
pub struct DecryptingReader<R> {
    inner: R,
    key: FileKey,
    /// 読み出すべき総バイト数。
    total: u64,
    /// ここまでに渡したバイト数（＝次に復号する位置）。
    pos: u64,
    /// 全体を読む読み出しか（偽なら MAC を照合しない）。
    verify: bool,
    /// まだ閉じていないチャンクの `(開始, 長さ)` の列（照合するときだけ使う）。
    chunks: std::vec::IntoIter<(u64, u64)>,
    current: Option<(u64, u64)>,
    /// 現在のチャンクの平文。
    chunk_plain: Vec<u8>,
    macs: Vec<[u8; 16]>,
    finished: bool,
}

impl<R: Read> DecryptingReader<R> {
    pub fn new(inner: R, key: FileKey, total: u64, verify: bool) -> Self {
        let mut chunks = if verify {
            chunk_boundaries(total).into_iter()
        } else {
            Vec::new().into_iter()
        };
        let current = chunks.next();
        Self {
            inner,
            key,
            total,
            pos: 0,
            verify,
            chunks,
            current,
            chunk_plain: Vec::new(),
            macs: Vec::new(),
            finished: false,
        }
    }

    /// 平文をチャンクへ振り分け、閉じたチャンクの MAC を取る。
    fn feed_mac(&mut self, mut plain: &[u8]) {
        while !plain.is_empty() {
            let Some((start, len)) = self.current else {
                return;
            };
            let room = (start + len - self.pos_of_chunk_fill()) as usize;
            let take = room.min(plain.len());
            self.chunk_plain.extend_from_slice(&plain[..take]);
            plain = &plain[take..];
            if self.chunk_plain.len() as u64 == len {
                self.macs.push(chunk_mac(
                    &self.key.aes_key,
                    &self.key.nonce,
                    &self.chunk_plain,
                ));
                self.chunk_plain.clear();
                self.current = self.chunks.next();
            }
        }
    }

    /// 現在のチャンクのどこまで埋まったか（絶対位置）。
    fn pos_of_chunk_fill(&self) -> u64 {
        self.current.map_or(0, |(start, _)| start) + self.chunk_plain.len() as u64
    }

    fn finish(&mut self) -> io::Result<()> {
        self.finished = true;
        if self.pos < self.total {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "MEGA download ended after {} of {} bytes",
                    self.pos, self.total
                ),
            ));
        }
        if self.verify && condense_macs(&self.macs, &self.key.aes_key) != self.key.meta_mac {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MEGA download failed the integrity check (MAC mismatch)",
            ));
        }
        Ok(())
    }
}

impl<R: Read> Read for DecryptingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        // 名乗った長さを越えては渡さない（サーバーが余分に返しても切る）。
        let want = buf.len().min((self.total - self.pos) as usize);
        if want == 0 {
            self.finish()?;
            return Ok(0);
        }
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            self.finish()?;
            return Ok(0);
        }
        aes_ctr_apply(&self.key.aes_key, &self.key.nonce, self.pos, &mut buf[..n]);
        if self.verify {
            self.feed_mac(&buf[..n]);
        }
        self.pos += n as u64;
        Ok(n)
    }
}

// ─── アップロード ────────────────────────────────────────────────────

/// アップロードの宛先と、ノード化に要るもの。
pub struct UploadTarget {
    /// 親フォルダーのハンドル。
    pub parent: String,
    /// 作るファイルの名前。
    pub name: String,
    /// 上書きする既存ノード（`p` の `ov`）。新規なら `None`。
    pub overwrite: Option<String>,
    /// マスター鍵（ノード鍵を包む）。
    pub master_key: [u8; 16],
}

/// ノード化が成功したときに呼ばれる（FS がツリーへ反映する）。
pub type OnCreated = Box<dyn FnOnce(&[RawNode]) + Send>;

/// 送信スレッドへ渡すもの。
struct Chunk {
    offset: u64,
    body: Vec<u8>,
}

/// 内容をチャンクに切って MAC を取り、暗号化して送信スレッドへ渡す部分。
struct ChunkPipeline {
    key: [u8; 16],
    nonce: [u8; 8],
    size: u64,
    boundaries: std::vec::IntoIter<(u64, u64)>,
    current: Option<(u64, u64)>,
    buf: Vec<u8>,
    sent: u64,
    macs: Vec<[u8; 16]>,
    tx: Option<tokio::sync::mpsc::Sender<Chunk>>,
    done: mpsc::Receiver<io::Result<String>>,
}

impl ChunkPipeline {
    /// `u` で URL を取り、送信スレッドを起こす。
    fn start(
        client: Arc<MegaClient>,
        size: u64,
        key: [u8; 16],
        nonce: [u8; 8],
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, AppError> {
        let url = block_on_async(client.upload_url(size, None))??;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Chunk>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<String>>();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(io::Error::other(format!(
                        "failed to build the Tokio runtime for the MEGA upload: {e}"
                    ))));
                    return;
                }
            };
            let outcome = rt.block_on(async move {
                let mut token = None;
                while let Some(chunk) = rx.recv().await {
                    if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(io::Error::other("upload cancelled"));
                    }
                    let mut attempt = 0;
                    let response = loop {
                        attempt += 1;
                        match client
                            .upload_chunk(&url, chunk.offset, chunk.body.clone())
                            .await
                        {
                            Ok(r) => break r,
                            // 通信の失敗だけ同じオフセットへ再送する。応答が負数のエラーや、解釈
                            // できない応答（`InvalidData`）は再送しても変わらないので送り直さない。
                            Err(AppError::Io(e))
                                if attempt < CHUNK_ATTEMPTS
                                    && e.kind() != io::ErrorKind::InvalidData =>
                            {
                                log::debug!("MEGA upload chunk retry after: {e}");
                                continue;
                            }
                            Err(e) => return Err(io::Error::other(e.to_string())),
                        }
                    };
                    if let UploadChunkResponse::Completed(t) = response {
                        token = Some(t);
                    }
                }
                // 送信端が落ちた。確定の印（全チャンクを送り終えた）は呼び出し側が持つので、
                // ここではトークンの有無だけを返す。
                token
                    .ok_or_else(|| io::Error::other("MEGA upload ended without a completion token"))
            });
            let _ = done_tx.send(outcome);
        });
        let mut boundaries = chunk_boundaries(size).into_iter();
        let current = boundaries.next();
        Ok(Self {
            key,
            nonce,
            size,
            boundaries,
            current,
            buf: Vec::new(),
            sent: 0,
            macs: Vec::new(),
            tx: Some(tx),
            done: done_rx,
        })
    }

    /// 送信スレッドが先に終わっていたら、その理由を取り出す。
    fn sender_failure(&mut self) -> io::Error {
        self.tx.take();
        match self.done.recv() {
            Ok(Err(e)) => e,
            _ => io::Error::other("MEGA upload aborted"),
        }
    }

    fn send(&mut self, offset: u64, body: Vec<u8>) -> io::Result<()> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::other("MEGA upload already finished"));
        };
        // 満杯ならブロックして背圧をかける（呼び出し元はジョブのワーカースレッド）。
        if tx.blocking_send(Chunk { offset, body }).is_err() {
            return Err(self.sender_failure());
        }
        Ok(())
    }

    fn push(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let Some((start, len)) = self.current else {
                return Err(io::Error::other(format!(
                    "MEGA upload received more than the declared {} bytes",
                    self.size
                )));
            };
            let room = (len as usize) - self.buf.len();
            let take = room.min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() as u64 == len {
                let mut body = std::mem::take(&mut self.buf);
                self.macs.push(chunk_mac(&self.key, &self.nonce, &body));
                aes_ctr_apply(&self.key, &self.nonce, start, &mut body);
                self.send(start, body)?;
                self.sent = start + len;
                self.current = self.boundaries.next();
            }
        }
        Ok(())
    }

    /// 全チャンクを送り終えたことを確かめ、完了トークンとメタ MAC を返す。
    fn finish(mut self) -> io::Result<(String, [u8; 8])> {
        if self.sent != self.size || self.current.is_some() {
            return Err(io::Error::other(format!(
                "MEGA upload got {} of the declared {} bytes",
                self.sent + self.buf.len() as u64,
                self.size
            )));
        }
        if self.size == 0 {
            // 0 バイトでも空の POST を 1 回送ると完了トークンが返る（実測）。
            self.send(0, Vec::new())?;
        }
        self.tx.take();
        let token = match self.done.recv() {
            Ok(result) => result?,
            Err(_) => {
                return Err(io::Error::other(
                    "the MEGA upload thread ended without reporting a result",
                ));
            }
        };
        Ok((token, condense_macs(&self.macs, &self.key)))
    }
}

/// 書き込みの段階。
enum Mode {
    /// サイズが分かっている: そのまま流す。
    Streaming(ChunkPipeline),
    /// サイズが分からない: 一時ファイルへ溜め、`flush` で流す。名前を持たない一時ファイル
    /// （閉じると OS が消す）なので、異常終了しても `%TEMP%` に残骸を残さない。
    Spooling(std::fs::File),
    /// 確定または中断済み。
    Done,
}

/// MEGA へのアップロード用ライター。**サーバー側のエラーは `flush` で確定する。**
pub struct MegaWriter {
    client: Arc<MegaClient>,
    target: UploadTarget,
    key: [u8; 16],
    nonce: [u8; 8],
    mode: Mode,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    on_created: Option<OnCreated>,
}

impl MegaWriter {
    /// ライターを作る。`size_hint` があれば `u` を今送って流し始める。
    pub fn start(
        client: Arc<MegaClient>,
        target: UploadTarget,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
        on_created: OnCreated,
    ) -> Result<Self, AppError> {
        Self::start_with_key(
            client,
            target,
            size_hint,
            progress,
            cancel,
            on_created,
            rand::random(),
            rand::random(),
        )
    }

    /// 鍵とノンスを指定して作る（テストで暗号文を決めるため）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_with_key(
        client: Arc<MegaClient>,
        target: UploadTarget,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
        on_created: OnCreated,
        key: [u8; 16],
        nonce: [u8; 8],
    ) -> Result<Self, AppError> {
        let mode = match size_hint {
            Some(size) => Mode::Streaming(ChunkPipeline::start(
                client.clone(),
                size,
                key,
                nonce,
                cancel.clone(),
            )?),
            None => Mode::Spooling(tempfile::tempfile()?),
        };
        Ok(Self {
            client,
            target,
            key,
            nonce,
            mode,
            written: 0,
            progress,
            cancel,
            on_created: Some(on_created),
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// 中断する。送信スレッドは送信端が落ちて終わり、`p` は送らない。
    fn abort(&mut self) {
        self.mode = Mode::Done;
    }

    /// 全内容を送り、完了トークンを `p` でノード化する。
    fn finalize(&mut self) -> io::Result<()> {
        let mode = std::mem::replace(&mut self.mode, Mode::Done);
        let pipeline = match mode {
            Mode::Done => return Ok(()),
            Mode::Streaming(pipeline) => pipeline,
            Mode::Spooling(mut file) => {
                let size = file.metadata()?.len();
                let mut pipeline = ChunkPipeline::start(
                    self.client.clone(),
                    size,
                    self.key,
                    self.nonce,
                    self.cancel.clone(),
                )
                .map_err(|e| io::Error::other(e.to_string()))?;
                let reader = &mut file;
                reader.seek(SeekFrom::Start(0))?;
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    if self.is_cancelled() {
                        return Err(io::Error::other("upload cancelled"));
                    }
                    let n = reader.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    pipeline.push(&buf[..n])?;
                }
                pipeline
            }
        };
        if self.is_cancelled() {
            return Err(io::Error::other("upload cancelled"));
        }
        let (token, meta_mac) = pipeline.finish()?;

        let packed = pack_file_key(&self.key, &self.nonce, &meta_mac);
        let mut wrapped = packed;
        aes_ecb_encrypt(&self.target.master_key, &mut wrapped)
            .map_err(|e| io::Error::other(e.to_string()))?;
        let attributes = encrypt_attributes(&self.key, &json!({ "n": self.target.name }));
        let mut node = json!({
            "h": token,
            "t": 0,
            "a": b64_encode(&attributes),
            "k": b64_encode(&wrapped),
        });
        if let Some(old) = &self.target.overwrite {
            node["ov"] = Value::String(old.clone());
        }
        let created = block_on_async(self.client.put_nodes(&self.target.parent, vec![node], None))
            .and_then(|r| r)
            .map_err(|e| io::Error::other(e.to_string()))?;
        if created.is_empty() {
            return Err(io::Error::other("MEGA did not return the uploaded node"));
        }
        if let Some(on_created) = self.on_created.take() {
            on_created(&created);
        }
        Ok(())
    }
}

impl Write for MegaWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` は `write_all` が再試行の合図として扱い無限ループに
            // なるため使わない（Seafile / S3 のライターと同じ判断）。
            return Err(io::Error::other("upload cancelled"));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let result = match &mut self.mode {
            Mode::Streaming(pipeline) => pipeline.push(buf),
            Mode::Spooling(file) => file.write_all(buf),
            Mode::Done => Err(io::Error::other("MEGA upload stream already finalized")),
        };
        if let Err(e) = result {
            self.abort();
            return Err(e);
        }
        self.written += buf.len() as u64;
        if let Some(cb) = &self.progress {
            cb(self.written);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // 共通層は転送後にここを呼ぶ。確定してサーバー側エラーを伝播する。
        let result = self.finalize();
        if result.is_err() {
            self.abort();
        }
        result
    }
}

impl Drop for MegaWriter {
    /// **Drop では確定しない。中断する**（モジュール doc 参照）。
    fn drop(&mut self) {
        if !matches!(self.mode, Mode::Done) {
            log::debug!("MEGA upload dropped without flush: aborting instead of finalizing");
            self.abort();
        }
    }
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
