//! FTP / FTPS file system (#871).
//!
//! Implements the [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider)
//! of the connection file system base (#890, [`crate::infrastructure::connection_filesystem`])
//! with suppaftp (synchronous, rustls with aws-lc-rs). Combining `FtpProvider` with [`ConnectionPool`] +
//! [`ConnectionFileSystem`] yields an `Arc<dyn FileSystem>`. A single provider handles `ftp://`
//! (plain text) and `ftps://` (Explicit TLS), and the FTPS certificate is verified by fingerprint
//! TOFU.
//!
//! - [`provider`] — the FTP/FTPS implementation of `ConnectionProvider` (connect, list, read,
//!   write).
//! - [`session`] — connection setup, TLS upgrade, certificate TOFU verification and error mapping.
//! - [`transfer`] — the transfer stream that bridges a data connection to a synchronous
//!   `Read`/`Write`.
//!
//! The certificate TOFU (trust store and rustls verifier) is shared with WebDAV over HTTPS (#870),
//! so it lives in [`crate::infrastructure::cert_tofu`].
//!
//! [`ConnectionPool`]: crate::infrastructure::connection_filesystem::ConnectionPool
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem

mod connections;
mod provider;
mod repository;
mod session;
mod transfer;

// Live verification that depends on an external real FTP/FTPS server (`#[ignore]`, not part of CI).
#[cfg(test)]
mod live_server_test;

pub use connections::{FtpConnections, endpoint_profile};
pub use provider::{FTP_DEFAULT_PORT, FtpProvider};
pub use repository::FtpConnectionRepository;
