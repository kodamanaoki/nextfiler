//! SFTP ファイルシステム（#539）。
//!
//! 接続型 FS 基盤（#890、[`crate::infrastructure::connection_filesystem`]）の
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) を
//! russh + russh-sftp で実装する。`SftpProvider` を [`ConnectionPool`] +
//! [`ConnectionFileSystem`] と組み合わせて `Arc<dyn FileSystem>` を得る。
//!
//! - [`provider`] — `ConnectionProvider` の SFTP 実装（接続・列挙・読み取り）。
//! - [`session`] — SSH 接続確立・認証・ホスト鍵検証・エラー写像。
//! - [`agent`] — SSH エージェント（OpenSSH agent / Pageant）への接続（#949）。
//! - [`host_key`] — known_hosts 永続化と TOFU 判定（russh 非依存・単体テスト可）。
//! - [`transfer`] — 非同期ファイルを同期 `Read` へ橋渡しするダウンロードストリーム。
//! - [`blocking`] — 所有ランタイムへの `block_on`（呼び出しスレッドの文脈を問わない, #1324）。
//!
//! [`ConnectionPool`]: crate::infrastructure::connection_filesystem::ConnectionPool
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem

mod agent;
mod blocking;
mod connections;
pub mod host_key;
mod provider;
mod repository;
mod session;
mod transfer;

#[cfg(test)]
mod server_test;

// 外部の実 SFTP サーバーに依存するライブ検証（`#[ignore]`、CI 非対象）。
#[cfg(test)]
mod live_server_test;

pub use connections::{SftpConnections, endpoint_profile};
pub use host_key::{CapturedHostKey, HostKeyStatus, KnownHostsStore};
pub use provider::{SFTP_DEFAULT_PORT, SftpProvider};
pub use repository::SftpConnectionRepository;
