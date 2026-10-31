//! Connection file system for the Seafile Web API (#2537). `seafile://` (HTTPS) / `seafilehttp://`
//! (plain HTTP).
//!
//! # Why it is implemented directly without a foundation
//!
//! Following the decision flow in §1 of `docs/dev/development/filesystem_requirements.md`, like S3
//! (#407) and WebDAV (#870), it implements `FileSystem` / `WritableFileSystem` directly and bridges
//! async reqwest to the synchronous contract with
//! [`block_on_async`](crate::infrastructure::async_utils::block_on_async).
//!
//! - The cloud foundation (1) (`RestCloudFileSystem`) presupposes OAuth and does not fit Seafile's
//!   authentication, which obtains an API token with a user name + password (+ 2FA).
//! - The connection foundation (3) (`ConnectionFileSystem`) is for non-HTTP stateful connections.
//!
//! # The credentials are the token only
//!
//! Only `Credential::ApiToken { username, token }` is stored, and **the password is not stored**.
//! A user with 2FA enabled cannot reuse the password, and the token is one per user and has the same
//! value no matter how many times one signs in (measurement). For that reason, deleting a connection
//! does not revoke the token on the server (revoking it would also log the same user out of their
//! other clients).
//!
//! # A library is identified by repo_id
//!
//! The boundary path is `/<repo_id>/<path inside the library>` (`/` = the library list).
//! **Libraries with the same name can be listed side by side** (one can create the same name
//! oneself, and a shared library can have the same name as one's own; measurement), so a library
//! cannot be identified by its name. The name is used only for display.
//!
//! # On a conflict the server silently renames (measurement)
//!
//! Creating, renaming, copying and moving **do not fail but succeed by renaming, as in `x (1)`**,
//! even when the same name exists (the `obj_name` of the response is the actual name). An upload
//! also lands under another name with `replace=0`. A conflict cannot be detected from the success
//! of the API, so the policy is for the FS side to **check beforehand that the destination exists**.
//! The client of this module is responsible only for returning the name that actually landed, as
//! is; not silently turning a mismatch with the requested name (renamed by a race) into a success
//! is the job of the caller (the FS implementation).
//!
//! # Module layout
//!
//! - [`path`] — Mutual conversion between the boundary path `/<repo_id>/<path>` and (repo_id, path
//!   inside the library).
//! - [`error`] — The mapping of the HTTP status and body (`error_msg` / `detail` /
//!   `non_field_errors`) to [`AppError`](crate::domain::error::AppError).
//! - [`filesystem`] — The implementation of `FileSystem` / `WritableFileSystem`.
//! - [`client`] — A thin Seafile client on top of reqwest (token authentication, each API).
//! - [`transfer`] — The transfer streams that bridge synchronous `Read`/`Write` and async HTTP.
//! - `repository` — Persistence of connection profiles (JSON) and API tokens (DPAPI).
//! - `connections` — The shared holder of connections (sign-in, registration, scheme resolution,
//!   `ConnectionRegistry`).

pub mod client;
pub mod error;
pub mod filesystem;
pub mod path;

pub mod transfer;

mod connections;
mod repository;

pub use client::{
    AuthTokenOutcome, SEAFILE_DEFAULT_PORT_HTTP, SEAFILE_DEFAULT_PORT_HTTPS, SeafileClient,
    SeafileDirent, SeafileEndpoint, SeafileItemKind, SeafileRepo,
};
pub(crate) use connections::scheme_str;
pub use connections::{LoginOutcome, SeafileConnections, default_port, endpoint_profile};
pub use filesystem::SeafileFileSystem;
pub use path::SeafileLocation;
pub use repository::SeafileConnectionRepository;

#[cfg(test)]
mod live_server_test;
