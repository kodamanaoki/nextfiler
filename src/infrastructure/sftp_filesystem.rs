//! SFTP file system (#539).
//!
//! Implements the [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider)
//! of the connection file system base (#890, [`crate::infrastructure::connection_filesystem`])
//! with russh + russh-sftp. Combining `SftpProvider` with [`ConnectionPool`] +
//! [`ConnectionFileSystem`] yields an `Arc<dyn FileSystem>`.
//!
//! - [`provider`] — the SFTP implementation of `ConnectionProvider` (connect, list, read).
//! - [`session`] — SSH connection setup, authentication, host key verification and error mapping.
//! - [`agent`] — connection to the SSH agent (OpenSSH agent / Pageant) (#949).
//! - [`host_key`] — known_hosts persistence and the TOFU decision (russh-independent,
//!   unit-testable).
//! - [`transfer`] — the download stream that bridges an async file to a synchronous `Read`.
//! - [`blocking`] — `block_on` onto the owned runtime (works whatever the calling thread's
//!   context is, #1324).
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

// Live verification that depends on an external real SFTP server (`#[ignore]`, not part of CI).
#[cfg(test)]
mod live_server_test;

pub use connections::{SftpConnections, endpoint_profile};
pub use host_key::{CapturedHostKey, HostKeyStatus, KnownHostsStore};
pub use provider::{SFTP_DEFAULT_PORT, SftpProvider};
pub use repository::SftpConnectionRepository;
