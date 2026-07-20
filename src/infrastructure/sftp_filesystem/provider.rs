//! SFTP プロバイダー（#539）。接続型 FS 基盤（#890）の
//! [`ConnectionProvider`] を russh + russh-sftp で実装する。
//!
//! russh は async のため、プロバイダーが所有する tokio ランタイム上で各操作を
//! `block_on` して同期の [`ConnectionProvider`] 契約へ橋渡しする。ランタイムは
//! **multi-thread** で、russh のセッション実行ループ（`tokio::spawn` で駆動）が
//! 操作の合間も生き続けるようにする（`File::Drop` の `close_nowait` 等を確実に処理）。
//!
//! 本 Phase（#539 Phase 2）は**読み取り**（`connect` / `list_dir` / `stat` /
//! `open_read`）を実装する。書き込み（`create_dir` / `create_file` / `rename` /
//! `delete_one` / `open_write`）は Phase 3 で実装する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::infrastructure::sftp_filesystem::host_key::{CapturedHostKey, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::session::{
    SftpSession, establish, map_sftp_error, probe_host_key,
};
use crate::infrastructure::sftp_filesystem::transfer::SftpReader;
use russh::client;
use russh_sftp::protocol::FileType as SftpFileType;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::runtime::Runtime;

/// SFTP の既定ポート。
pub const SFTP_DEFAULT_PORT: u16 = 22;

/// [`ConnectionProvider`] の SFTP 実装。
pub struct SftpProvider {
    /// 共有 tokio ランタイム（russh の async をこの上で `block_on` する）。
    runtime: Arc<Runtime>,
    /// ホスト鍵の TOFU 検証に使う known_hosts ストア。
    known_hosts: Arc<KnownHostsStore>,
    /// russh クライアント設定（アルゴリズム等）。
    config: Arc<client::Config>,
}

impl SftpProvider {
    /// 共有ランタイムと known_hosts ストアからプロバイダーを構築する。
    pub fn new(runtime: Arc<Runtime>, known_hosts: Arc<KnownHostsStore>) -> Self {
        // キープアライブで無応答サーバーを検知する。接続確立（TCP＋ハンドシェイク）は
        // `establish` の `tokio::time::timeout` で、SFTP リクエスト（列挙・stat・read 等）は
        // russh-sftp 既定の 10 秒リクエストタイムアウトで、それぞれ上限化される。一方、
        // その間の **SSH トランス層**（認証・チャネル確立・サブシステム要求）には既定で上限が
        // 無いため、`keepalive_interval` ごとに ping し `keepalive_max` 回連続無応答で接続を
        // エラーにして、無応答サーバーでの無限ハングを防ぐ。`inactivity_timeout` は使わない
        // （アイドルのプール接続を切らないため。健全な相手はキープアライブに応答して生存する）。
        let config = client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            ..Default::default()
        };
        Self {
            runtime,
            known_hosts,
            config: Arc::new(config),
        }
    }

    /// 所有ランタイム上で future を同期実行する。
    ///
    /// 接続型 FS の操作（list_dir/stat/open_read やそれ経由の connect）は JobManager の
    /// **プレーンな OS スレッド**（tokio ワーカーではない）で実行されるため、ここで直接
    /// `block_on` してよい（runtime-in-runtime パニックは起きない）。
    fn block_on<F: std::future::Future>(&self, fut: F) -> F::Output {
        self.runtime.block_on(fut)
    }

    /// tokio ランタイムコンテキスト内から呼ばれても安全に `block_on` する。
    ///
    /// `probe_host_key` は**接続ダイアログのフロー＝UI スレッド**から呼ばれるが、アプリは
    /// `#[tokio::main]` のため UI スレッドはランタイムコンテキスト内にある。そこで
    /// `Runtime::block_on` を直接呼ぶと「runtime 内で runtime を開始できない」でパニックする。
    /// ランタイム内なら別のスクラッチスレッド（コンテキスト外）で `block_on` する。
    fn block_on_maybe_in_runtime<F>(&self, fut: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| self.runtime.block_on(fut))
                    .join()
                    .expect("SFTP probe thread panicked")
            })
        } else {
            self.runtime.block_on(fut)
        }
    }

    /// ホスト鍵だけを取得する（TOFU 用）。認証前のハンドシェイクでサーバー提示鍵を捕捉し、
    /// known_hosts と照合した [`HostKeyStatus`](super::HostKeyStatus) 付きで返す。UI の TOFU
    /// ダイアログが受理判断に使う。UI スレッド（ランタイム内）から呼ばれるため
    /// [`block_on_maybe_in_runtime`](Self::block_on_maybe_in_runtime) を使う。
    pub fn probe_host_key(
        &self,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<CapturedHostKey, AppError> {
        self.block_on_maybe_in_runtime(probe_host_key(
            self.config.clone(),
            host,
            port,
            self.known_hosts.clone(),
            timeout,
        ))
    }
}

impl ConnectionProvider for SftpProvider {
    type Session = SftpSession;

    fn scheme(&self) -> &str {
        "sftp"
    }

    fn default_port(&self) -> u16 {
        SFTP_DEFAULT_PORT
    }

    fn connect(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        let host = profile.host.clone();
        let port = profile.port.unwrap_or(SFTP_DEFAULT_PORT);
        let user = profile.username.clone().unwrap_or_default();
        self.block_on(establish(
            self.config.clone(),
            &host,
            port,
            &user,
            credential,
            self.known_hosts.clone(),
            timeout,
        ))
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let dir = to_remote_path(path);
        let read_dir = self
            .block_on(session.sftp.read_dir(dir.clone()))
            .map_err(map_sftp_error)?;
        let mut items = Vec::new();
        for entry in read_dir {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let metadata = entry.metadata();
            let child = join_remote(&dir, &name);
            items.push(FileItem::new(
                name,
                PathBuf::from(child),
                map_file_type(entry.file_type()),
                metadata.len(),
                metadata.modified().ok(),
                0,
            ));
        }
        Ok(items)
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        let remote = to_remote_path(path);
        let metadata = self
            .block_on(session.sftp.metadata(remote.clone()))
            .map_err(map_sftp_error)?;
        Ok(FileItem::new(
            base_name(&remote),
            PathBuf::from(&remote),
            map_file_type(metadata.file_type()),
            metadata.len(),
            metadata.modified().ok(),
            0,
        ))
    }

    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let remote = to_remote_path(path);
        let file = self
            .block_on(lease.get().sftp.open(remote))
            .map_err(map_sftp_error)?;
        Ok(Box::new(SftpReader::new(self.runtime.clone(), file, lease)))
    }

    // ─── 書き込み（Phase 3 で実装）──────────────────────────────────────────

    fn create_dir(&self, _session: &Self::Session, _path: &Path) -> Result<PathBuf, AppError> {
        Err(AppError::Unsupported)
    }

    fn create_file(
        &self,
        _session: &Self::Session,
        _parent: &Path,
        _base_name: &str,
    ) -> Result<PathBuf, AppError> {
        Err(AppError::Unsupported)
    }

    fn rename(
        &self,
        _session: &Self::Session,
        _target: &Path,
        _new_name: &str,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn delete_one(&self, _session: &Self::Session, _path: &Path) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn open_write(
        &self,
        _lease: SessionLease<Self::Session>,
        _path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        Err(AppError::Unsupported)
    }

    // ─── ポリシー hook ─────────────────────────────────────────────────────

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // フォルダー優先＋名前昇順（大文字小文字無視）で並べる。
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

/// [`ConnectionProvider`] へ渡される `&Path`（サーバー上の絶対パス）を、SFTP が使う
/// `/` 区切りの文字列へ変換する。Windows で `PathBuf` を経由してもセパレーターが
/// 混ざらないよう `\` を `/` へ正規化し、空なら root `/` にする。
fn to_remote_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.is_empty() { "/".to_string() } else { s }
}

/// ディレクトリパスと子名を `/` で連結する（重複スラッシュを作らない）。
fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// サーバーパスの末尾要素（表示名）を返す。root `/` は `/` を返す。
fn base_name(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
    }
}

/// russh-sftp の [`FileType`](SftpFileType) をドメインの [`FileType`] へ写像する。
fn map_file_type(ft: SftpFileType) -> FileType {
    match ft {
        SftpFileType::Dir => FileType::Directory,
        SftpFileType::File => FileType::File,
        SftpFileType::Symlink => FileType::Symlink,
        SftpFileType::Other => FileType::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_remote_path_normalizes_separators() {
        assert_eq!(to_remote_path(Path::new("/home/user")), "/home/user");
        // Windows で PathBuf 経由に `\` が混ざっても `/` へ直す。
        assert_eq!(to_remote_path(Path::new(r"\home\user")), "/home/user");
        assert_eq!(to_remote_path(Path::new("")), "/");
    }

    #[test]
    fn test_join_remote_no_double_slash() {
        assert_eq!(join_remote("/", "a.txt"), "/a.txt");
        assert_eq!(join_remote("/home", "a.txt"), "/home/a.txt");
        assert_eq!(join_remote("/home/", "a.txt"), "/home/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/home/user/file.txt"), "file.txt");
        assert_eq!(base_name("/home"), "home");
        assert_eq!(base_name("/"), "/");
        assert_eq!(base_name("/dir/"), "dir");
    }

    #[test]
    fn test_map_file_type() {
        assert_eq!(map_file_type(SftpFileType::Dir), FileType::Directory);
        assert_eq!(map_file_type(SftpFileType::File), FileType::File);
        assert_eq!(map_file_type(SftpFileType::Symlink), FileType::Symlink);
        assert_eq!(map_file_type(SftpFileType::Other), FileType::Unknown);
    }
}
