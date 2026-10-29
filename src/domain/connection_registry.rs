//! An abstraction that manages the saved connections of connection file systems (#1329).
//!
//! The connection holders (infrastructure layer) of SFTP / FTP / WebDAV / S3 implement it, and the
//! connection management UI touches them only through this trait. What differs per protocol — "the
//! identifier of the endpoint", "whether a TOFU record exists", "whether it holds a real session" —
//! is confined to the implementation side, so that from the UI it looks like three operations:
//! list, disconnect and delete.
//!
//! # The difference between "disconnect" and "delete"
//!
//! - [`disconnect`](ConnectionRegistry::disconnect): closes the currently established session and
//!   removes the created [`FileSystem`](crate::domain::file_system::FileSystem) from the cache.
//!   **The saved profile, credentials and TOFU record are kept**, so navigating to that path next
//!   reconnects automatically.
//! - [`forget`](ConnectionRegistry::forget): after disconnecting, also erases the saved profile,
//!   credentials and TOFU record (host key / server certificate). Later navigation is guided to the
//!   connection dialog.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::error::AppError;

/// A registry that bundles the saved connections of one protocol.
///
/// The implementation is a connection holder of the infrastructure layer (such as
/// `SftpConnections`). One holder may handle multiple schemes (FTP has `ftp` / `ftps`, WebDAV has
/// `webdav` / `davs`, S3 has `s3` / `s3http`).
pub trait ConnectionRegistry: Send + Sync {
    /// Returns the list of saved connection profiles. Empty if nothing is saved.
    fn list(&self) -> Vec<ConnectionProfile>;

    /// Whether the app currently holds the [`FileSystem`](crate::domain::file_system::FileSystem) of
    /// this endpoint (= whether it is a target of [`disconnect`](Self::disconnect)).
    ///
    /// **This is not whether a socket is open at this very moment.** Every connection file system
    /// connects lazily, creating one alone does not connect, and a pooled session is kept idle. The
    /// status column of the UI is displayed with this definition as is.
    fn is_mounted(&self, profile: &ConnectionProfile) -> bool;

    /// Closes the session and removes the created FS from the cache. Saved settings are not erased.
    ///
    /// It may be called even when not connected (`is_mounted` is false) (it does nothing). Even if a
    /// pane keeps holding the `Arc`, the idle session is closed and connected again by the next
    /// operation.
    fn disconnect(&self, profile: &ConnectionProfile);

    /// After disconnecting, deletes the saved profile, credentials and TOFU record.
    ///
    /// It succeeds even when called on an entry that does not exist (idempotent).
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError>;
}
