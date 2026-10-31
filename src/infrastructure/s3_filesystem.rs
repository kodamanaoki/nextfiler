//! File system for Amazon S3 / S3-compatible storage (#407). `s3://` (HTTPS) / `s3http://` (plain
//! HTTP).
//!
//! One implementation covers AWS S3, Wasabi, Cloudflare R2, MinIO and the many other services that
//! speak the S3 API.
//!
//! # Why it is implemented independently without a foundation
//!
//! It follows the decision flow in §1 of `docs/dev/development/filesystem_requirements.md`.
//!
//! - **Cloud foundation (1)** ([`RestCloudFileSystem`]) presupposes "OAuth + REST-JSON + cursor
//!   paging" and is designed so that `CloudHttp` carries a bearer token for one operation. S3
//!   **signs every request with AWS Signature Version 4**, so it does not fit this shape.
//! - **The Graph twin (2)** is dedicated to Microsoft Graph.
//! - **Connection foundation (3)** ([`ConnectionFileSystem`]) presupposes "talking a non-HTTP
//!   stateful connection through a synchronous crate" (staying free of tokio is a design
//!   principle), so HTTP-based S3 does not fit it.
//!
//! So, as with WebDAV (#870), it implements `FileSystem` / [`WritableFileSystem`] directly and
//! bridges async reqwest to the synchronous contract with
//! [`block_on_async`](crate::infrastructure::async_utils::block_on_async). Reuse of HTTP
//! connections is handled by reqwest's internal pool, so it has no connection-pool layer.
//!
//! # The credentials model
//!
//! Unlike the five OAuth clouds, which keep "one service, one account permanently in the tree", it
//! is treated as **the same connection family as SMB / SFTP / FTP / WebDAV**. Each endpoint has a
//! [`ConnectionProfile`] and a [`Credential::AccessKey`], and the credentials are stored with DPAPI
//! encryption (added from `Network > Connect to S3 Storage`). This shape is needed because AWS, Wasabi, R2
//! and MinIO must be registrable **at the same time**.
//!
//! # Mapping between keys and folders
//!
//! The S3 key space is flat and has no concept of a directory. When `delimiter=/` is passed to
//! `ListObjectsV2`, the `CommonPrefixes` are shown as folders and the `Contents` as files. Creating
//! a folder is expressed as "a `PUT` of a 0-byte object named `key/`" (the same convention as the
//! AWS console).
//!
//! # Module layout
//!
//! - [`sigv4`] — Signature computation of AWS Signature Version 4 (HTTP-independent, unit-testable).
//! - [`xml`] — Parsing of S3 response XML (HTTP-independent, unit-testable).
//! - [`client`] — A thin S3 client on top of reqwest (holds the endpoint / region / addressing
//!   style and sends each API).
//! - [`error`] — The mapping of the HTTP status / the S3 error XML to
//!   [`AppError`](crate::domain::error::AppError).
//! - [`transfer`] — The transfer streams that bridge synchronous `Read`/`Write` and async HTTP.
//! - [`filesystem`] — The main implementation of `FileSystem` / [`WritableFileSystem`].
//! - [`repository`] — Persistence of the connection profiles (JSON) and the credentials (DPAPI).
//! - [`connections`] — The connection holder shared by the whole app (the entry point for scheme
//!   resolution).
//!
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem
//! [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem
//! [`ConnectionProfile`]: crate::domain::connection_profile::ConnectionProfile
//! [`Credential::AccessKey`]: crate::domain::credential::Credential::AccessKey

pub mod client;
pub mod error;
pub mod filesystem;
pub mod path;
pub mod sigv4;
pub mod xml;

mod connections;
mod repository;
mod transfer;

// Live verification that depends on a real S3 / S3-compatible server (`#[ignore]`, not run in CI).
#[cfg(test)]
mod live_server_test;

pub use client::{S3_DEFAULT_PORT_HTTP, S3_DEFAULT_PORT_HTTPS, S3Client, S3Endpoint};
pub(crate) use connections::scheme_str;
pub use connections::{S3Connections, default_port, endpoint_profile};
pub use filesystem::S3FileSystem;
pub use repository::S3ConnectionRepository;
