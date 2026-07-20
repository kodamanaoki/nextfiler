//! FTP / FTPS ファイルシステム（#871）。
//!
//! 接続型 FS 基盤（#890、[`crate::infrastructure::connection_filesystem`]）の
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) を suppaftp
//! （同期・rustls-ring）で実装する。`FtpProvider` を [`ConnectionPool`] +
//! [`ConnectionFileSystem`] と組み合わせて `Arc<dyn FileSystem>` を得る。`ftp://`（平文）と
//! `ftps://`（Explicit TLS）を単一プロバイダーで扱い、FTPS の証明書は指紋 TOFU で検証する。
//!
//! - [`provider`] — `ConnectionProvider` の FTP/FTPS 実装（接続・列挙・読み書き）。
//! - [`session`] — 接続確立・TLS 昇格・証明書 TOFU 検証・エラー写像。
//! - [`cert_trust`] — 信頼済み証明書の永続化と TOFU 判定（rustls 非依存・単体テスト可）。
//! - [`transfer`] — データ接続を同期 `Read`/`Write` へ橋渡しする転送ストリーム。
//!
//! [`ConnectionPool`]: crate::infrastructure::connection_filesystem::ConnectionPool
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem

pub mod cert_trust;
mod connections;
mod provider;
mod repository;
mod session;
mod transfer;

// 外部の実 FTP/FTPS サーバーに依存するライブ検証（`#[ignore]`、CI 非対象）。
#[cfg(test)]
mod live_server_test;

pub use cert_trust::{CapturedCert, CertStatus, TrustedCertsStore};
pub use connections::FtpConnections;
pub use provider::{FTP_DEFAULT_PORT, FtpProvider};
pub use repository::FtpConnectionRepository;
