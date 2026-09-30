//! SFTP 転送ストリーム（#539）。
//!
//! 非同期の [`russh_sftp::client::fs::File`] を、同期の [`std::io::Read`] /
//! [`std::io::Write`] へ橋渡しする。プロバイダーが所有する tokio ランタイム上で各チャンクを
//! [`blocking::block_on`](super::blocking::block_on) する。転送の間は [`SessionLease`] で 1 本の
//! 接続を占有し、ストリームが drop されると健全ならセッションはプールへ返る（I/O 失敗時は
//! [`SessionLease::poison`] で返却を抑止する）。
//!
//! チャンクごとに呼び出しスレッドの文脈を判定するのは、ここが **UI スレッドへ露出しうる**
//! ため（#1324）。確認できた読み手——ジョブスレッドと、遅延レンダリング（#597/#874）の
//! `IStream::Read` を運ぶ OS の RPC ワーカースレッド——はどちらもランタイムの外にあるが、
//! `open_read` の呼び出し元は層をまたいで散っており「UI スレッドから来ることは無い」を
//! 恒久的に保証する手立ては無い。同じ橋渡しが [`provider`](super::provider) 側では実際に
//! UI スレッドから呼ばれていた以上、ここだけ素の `Runtime::block_on` を残せば同じ abort が
//! 別の入口で再発する。判定コストは `Handle::try_current()` 1 回で、ジョブスレッドの
//! ストリーミングには影響しない。

use crate::domain::connection_provider::SessionLease;
use crate::infrastructure::sftp_filesystem::blocking;
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::session::SftpSession;
use russh_sftp::client::fs::File;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// SFTP ファイルのダウンロード用リーダー。
///
/// フィールド順に注意: `file` を `lease` より先に宣言し、drop 時に**ファイルを先に閉じてから**
/// セッションをプールへ返す（[`File`] の `Drop` は `close_nowait` でサーバー側ハンドルを解放する）。
pub(crate) struct SftpReader {
    runtime: Arc<SftpRuntime>,
    file: File,
    lease: SessionLease<SftpSession>,
}

impl SftpReader {
    pub(crate) fn new(
        runtime: Arc<SftpRuntime>,
        file: File,
        lease: SessionLease<SftpSession>,
    ) -> Self {
        Self {
            runtime,
            file,
            lease,
        }
    }
}

impl Read for SftpReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match blocking::block_on(&self.runtime, self.file.read(buf)) {
            Ok(n) => Ok(n),
            Err(e) => {
                // I/O 失敗はセッションを壊す。プールへ返さない（次の転送で再接続させる）。
                self.lease.poison();
                Err(e)
            }
        }
    }
}

/// SFTP ファイルのアップロード用ライター。
///
/// `open_write` で開いた [`File`]（`CREATE | TRUNCATE | WRITE`）へ、同期の [`Write`] 経由で
/// 各チャンクを `block_on` して書き込む。[`SftpReader`] と同じくフィールド順に注意し、`file` を
/// `lease` より先に宣言して drop 時に**ファイルを先に閉じてから**セッションをプールへ返す。
///
/// `write` は毎回 [`cancellation_token`](Self::cancel) を確認し、要求されていれば I/O 失敗として
/// リースを [`poison`](SessionLease::poison) してから中断エラーを返す（中途セッションをプールへ
/// 返さない）。
///
/// # `flush` の役割はエラー検出（データ耐久性ではない）
///
/// russh-sftp の書き込みは `write` を呼んだ時点で WRITE パケットが送信キューへ投入され、`Drop`
/// 時の `close_nowait` が送る CLOSE より前に順序付けられる（同一チャネルを背景タスクが順に
/// フラッシュする）。転送後に `flush` されずに **健全なまま** drop されても、セッションはプールに
/// 残って生き続けるため送信は完了し、データは失われない。したがって `flush` の目的は**書き込み
/// 応答（ack）を待ってサーバー側エラーを検出する**ことにある。共通層のクロス FS ループは転送後に
/// 必ず `flush` を呼んでエラーを伝播する。
pub(crate) struct SftpWriter {
    runtime: Arc<SftpRuntime>,
    file: File,
    lease: SessionLease<SftpSession>,
    /// これまでに書き込んだ累積バイト数（進捗コールバック用）。
    written: u64,
    /// 確定バイト数を通知する進捗コールバック（`None` なら通知しない）。
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    /// チャンク間での中断に使うキャンセルトークン（`None` なら中断しない）。
    cancel: Option<Arc<AtomicBool>>,
}

impl SftpWriter {
    pub(crate) fn new(
        runtime: Arc<SftpRuntime>,
        file: File,
        lease: SessionLease<SftpSession>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            runtime,
            file,
            lease,
            written: 0,
            progress,
            cancel,
        }
    }

    /// キャンセル要求済みなら `true`。
    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }
}

impl Write for SftpWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            // I/O 失敗扱い: 中途の（壊れた）セッションをプールへ返さない。
            self.lease.poison();
            // `ErrorKind::Interrupted` は使わない: `Write::write_all` はそれを「再試行せよ」の
            // 合図として扱い、キャンセルが立ったままだと無限ループする。中断は再試行されない
            // 種別（`Other`）で返す。切断系（ConnectionReset 等）も避け、プールの自動再接続を
            // 誤って誘発しない。
            return Err(io::Error::other("upload cancelled"));
        }
        match blocking::block_on(&self.runtime, self.file.write(buf)) {
            Ok(n) => {
                self.written += n as u64;
                if let Some(cb) = &self.progress {
                    cb(self.written);
                }
                Ok(n)
            }
            Err(e) => {
                self.lease.poison();
                Err(e)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match blocking::block_on(&self.runtime, self.file.flush()) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.lease.poison();
                Err(e)
            }
        }
    }
}
