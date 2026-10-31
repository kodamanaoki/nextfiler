//! Connection file system for MEGA (mega.nz) (#2536).
//!
//! # Why it is implemented directly without a foundation
//!
//! MEGA is end-to-end encrypted, and the server holds none of the file names, attributes or contents
//! in plain text. On every listing and transfer the client has to unlock the keys and decrypt the
//! attributes and contents, so it does not fit the shape of #689's `CloudProvider` (OAuth +
//! REST-JSON + cursor paging). Like Seafile (#2537) and S3 (#407), it implements `FileSystem` /
//! `WritableFileSystem` directly (added in a follow-up).
//!
//! # Module layout
//!
//! - [`crypto`] — Pure cryptographic parts that involve no HTTP (the AES modes, key derivation, raw
//!   RSA decryption, the file key, attributes, the MAC, chunk boundaries, base64url). **The primary
//!   source of the specification is the C++ source of the MEGA SDK**, and the expected values are
//!   taken from the SDK's official unit tests.
//! - [`hashcash`] — Solving the PoW (`X-Hashcash`) at sign-in.
//! - [`client`] — The API client on top of reqwest (sending and receiving `cs` and its retries, sign-in,
//!   saving and resuming the session, node operations, raw HTTP for transfers).
//! - [`error`] — The mapping of the API's negative codes, HTTP statuses and reqwest errors to
//!   `AppError`.
//! - [`tree`] — The node tree decrypted from the response of `f` (a pure data structure with no
//!   HTTP).
//! - [`path`] — The correspondence between the boundary path (`/` and `/<handle>/<handle>/…`) and
//!   the node tree.
//! - [`transfer`] — The bridge between synchronous `Read` / `Write` and the HTTP transfer of the
//!   encrypted contents (decryption and MAC verification, chunk sending, and turning the upload into
//!   a node at `flush`).
//! - [`filesystem`] — The implementation of `FileSystem` / `WritableFileSystem` (fetching the tree
//!   and its TTL, reflecting one's own operations into the tree, checking for conflicts beforehand).
//! - `repository` — Persistence of the connection profiles (JSON) and the sessions (DPAPI).
//! - `connections` — The shared holder of connections (sign-in, registration, session resume,
//!   `ConnectionRegistry`).
//!
//! # The credentials are the session only
//!
//! Only [`Credential::MegaSession`](crate::domain::credential::Credential::MegaSession) is stored,
//! and **the password is not stored**. An account with 2FA enabled cannot reuse the password, while
//! a session can be resumed without signing in again. A session is separate for every sign-in (unlike
//! Seafile's token, it is not shared with other clients), so deleting a connection also closes the
//! session on the server side with `sml`.

pub mod client;
pub mod crypto;
pub mod error;
pub mod filesystem;
pub mod hashcash;
pub mod path;
pub mod transfer;
pub mod tree;

mod connections;
mod repository;

pub(crate) use connections::MEGA_SCHEME;
pub use connections::{LoginOutcome, MegaConnections, endpoint_profile};
pub use filesystem::MegaFileSystem;
pub use repository::MegaConnectionRepository;

#[cfg(test)]
mod live_server_test;
#[cfg(test)]
mod test_support;
