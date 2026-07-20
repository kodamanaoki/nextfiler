//! SFTP 転送ストリーム（#539）。
//!
//! 非同期の [`russh_sftp::client::fs::File`] を、同期の [`std::io::Read`] へ橋渡しする。
//! プロバイダーが所有する tokio ランタイム上で各チャンクを `block_on` する。転送の間は
//! [`SessionLease`] で 1 本の接続を占有し、リーダーが drop されると健全ならセッションは
//! プールへ返る（I/O 失敗時は [`SessionLease::poison`] で返却を抑止する）。

use crate::domain::connection_provider::SessionLease;
use crate::infrastructure::sftp_filesystem::session::SftpSession;
use russh_sftp::client::fs::File;
use std::io::{self, Read};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::runtime::Runtime;

/// SFTP ファイルのダウンロード用リーダー。
///
/// フィールド順に注意: `file` を `lease` より先に宣言し、drop 時に**ファイルを先に閉じてから**
/// セッションをプールへ返す（[`File`] の `Drop` は `close_nowait` でサーバー側ハンドルを解放する）。
pub(crate) struct SftpReader {
    runtime: Arc<Runtime>,
    file: File,
    lease: SessionLease<SftpSession>,
}

impl SftpReader {
    pub(crate) fn new(runtime: Arc<Runtime>, file: File, lease: SessionLease<SftpSession>) -> Self {
        Self {
            runtime,
            file,
            lease,
        }
    }
}

impl Read for SftpReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.runtime.block_on(self.file.read(buf)) {
            Ok(n) => Ok(n),
            Err(e) => {
                // I/O 失敗はセッションを壊す。プールへ返さない（次の転送で再接続させる）。
                self.lease.poison();
                Err(e)
            }
        }
    }
}
