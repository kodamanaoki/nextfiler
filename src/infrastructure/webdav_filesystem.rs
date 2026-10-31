//! WebDAV file system (#870). `webdav://` (plain HTTP) and `davs://` (HTTPS).
//!
//! One implementation covers the many servers that speak WebDAV (RFC 4918), such as Nextcloud /
//! ownCloud / NAS devices like Synology and QNAP / IIS.
//!
//! # Why it is implemented independently instead of on a foundation
//!
//! This follows the decision in `docs/dev/development/filesystem_requirements.md` §4.
//!
//! - **Connection file system foundation ③** ([`ConnectionFileSystem`]) assumes "talking to a
//!   non-HTTP stateful connection from a synchronous crate" (staying independent of tokio is a
//!   design principle), so HTTP WebDAV does not fit on it.
//! - **Cloud foundation ①** ([`RestCloudFileSystem`]) assumes "OAuth + REST-JSON + cursor
//!   paging", whose structure differs from WebDAV's PROPFIND / XML multistatus / path-based
//!   operations.
//!
//! So `FileSystem` / [`WritableFileSystem`] are implemented directly, and the asynchronous reqwest
//! is bridged to the synchronous contract with
//! [`block_on_async`](crate::infrastructure::async_utils::block_on_async) (the same async→sync
//! approach as the cloud foundation). Reuse of HTTP connections is handled by reqwest's internal
//! pool, so there is no connection-pool layer.
//!
//! # Module layout
//!
//! - [`client`] — a thin WebDAV client on top of reqwest (PROPFIND / GET / PUT / MKCOL /
//!   DELETE / COPY / MOVE, Basic / Digest authentication, certificate TOFU for `davs://`).
//! - [`digest`] — challenge parsing and response computation for Digest authentication
//!   (RFC 7616), independent of HTTP.
//! - [`propfind`] — parsing of the multistatus XML (independent of HTTP, unit-testable).
//! - [`transfer`] — transfer streams that bridge synchronous `Read`/`Write` and asynchronous HTTP.
//! - [`error`] — the mapping of HTTP statuses / reqwest errors to
//!   [`AppError`](crate::domain::error::AppError).
//! - [`filesystem`] — the main implementation of `FileSystem` / [`WritableFileSystem`].
//! - [`repository`] — persistence of connection profiles (JSON) and credentials (DPAPI).
//! - [`connections`] — the connection holder shared by the whole application (the entry point of
//!   scheme resolution).
//!
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem
//! [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem

pub mod client;
pub mod digest;
pub mod error;
pub mod filesystem;
pub mod propfind;

mod connections;
mod repository;
mod transfer;

// Live verification that depends on a real WebDAV server (`#[ignore]`, not run in CI).
#[cfg(test)]
mod live_server_test;
// Helpers for the mock server, shared by the tests of `client` / `transfer`.
#[cfg(test)]
mod test_support;

pub use client::{WEBDAV_DEFAULT_PORT_HTTP, WEBDAV_DEFAULT_PORT_HTTPS, WebDavClient};
pub use connections::{WebDavConnections, endpoint_profile};
pub use filesystem::WebDavFileSystem;
pub use repository::WebDavConnectionRepository;
