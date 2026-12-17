//! A trait that factors out the protocol-specific points of connection-type (non-HTTP) protocol
//! FSes (#890).
//!
//! The [`CloudProvider`] / `GraphProvider` obtained from the unification of cloud FSes (parent
//! #689) presuppose "stateless HTTP through OAuth + reqwest", and **stateful connection-type
//! protocols** such as FTP (#871) and SFTP (#539) do not fit on them. FTP has two channels
//! (command / data) and SFTP uses channels on an SSH session, and both require lifecycle
//! management that HTTP does not have: **establishing, maintaining, reconnecting and pooling
//! connections**.
//!
//! So the common layer
//! ([`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool) /
//! [`ConnectionFileSystem`](crate::infrastructure::connection_filesystem::ConnectionFileSystem))
//! takes on establishing a connection (using the [`Credential`] of #885), connection pooling /
//! reuse, disconnect detection and reconnection, and timeouts, and only the protocol-specific
//! points are factored out into this trait. A new connection-type protocol obtains `FileSystem` /
//! [`WritableFileSystem`](crate::domain::file_system::WritableFileSystem) just by implementing this
//! trait and registering its scheme.
//!
//! # Difference from the cloud foundation
//!
//! Whereas the cloud foundation bridges async (reqwest) synchronously with `block_on_async`, the
//! typical Rust crates for SFTP/FTP (the sync APIs of `ssh2` / `suppaftp`) are **synchronous**, and
//! the `FileSystem` trait itself is also synchronous, so this foundation completes **synchronously**
//! without involving tokio (the shared session is protected by a `Mutex`).
//!
//! [`CloudProvider`]: crate::infrastructure::rest_cloud_filesystem::CloudProvider

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{EmptyDirRemoval, FileItem, NameEquivalence};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The default judgment of whether an error indicates "a session break (recoverable by
/// reconnecting)".
///
/// Disconnections that originate from the socket (`ConnectionReset` / `ConnectionAborted` /
/// `BrokenPipe` / `UnexpectedEof` / `TimedOut` / `NotConnected`) are regarded as targets for
/// reconnection. The SFTP/FTP crates map the errors of the underlying socket onto these
/// [`ErrorKind`]s, so many providers can use this function as is as the implementation of
/// [`ConnectionProvider::is_fatal_disconnect`].
pub fn is_disconnect_io_error(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Io(e) if matches!(
            e.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::TimedOut
                | ErrorKind::NotConnected
        )
    )
}

/// Whether an error returned by the base FS of a connection type is **a loss of the connection
/// itself** rather than something specific to that folder (#1388).
///
/// In all four protocols, disconnections and timeouts are mapped to an `AppError::Io` that keeps a
/// disconnect-type [`ErrorKind`](std::io::ErrorKind) (the same criterion as the automatic
/// reconnection of the pool, [`is_disconnect_io_error`]). A failure of reconnecting itself
/// (connection refused, unreachable), an authentication failure, and invalidation of the pool
/// (#1593) likewise mean that no later folder can be read. Insufficient permission and absence are
/// specific to a folder, so they are not included.
pub fn is_connection_lost(error: &AppError) -> bool {
    is_disconnect_io_error(error)
        || matches!(
            error,
            AppError::FileSystemRetired(_)
                | AppError::AuthenticationError(_)
                | AppError::CredentialsNotConfigured(_)
                | AppError::ConnectionNotRegistered(_)
                | AppError::ConnectionAmbiguous { .. }
                | AppError::DeviceNotConnected(_)
                | AppError::DeviceUnresponsive(_)
        )
        || matches!(
            error,
            AppError::Io(e) if matches!(
                e.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::NetworkDown
            )
        )
}

/// An RAII lease that occupies one session only for the duration of a transfer (read/write) and
/// **returns it to the pool after the transfer completes**.
///
/// The reader / writer returned by `open_read` / `open_write` holds this, and the session is
/// accessed through [`get`](Self::get) / [`get_mut`](Self::get_mut). When the reader / writer is
/// dropped, the lease is dropped too, and **if healthy** the held session is returned to the pool
/// through the return callback (it is reused by the next transfer, avoiding SSH/FTP reconnection
/// and re-authentication).
///
/// If I/O fails and the session is broken, call [`poison`](Self::poison) before returning. The
/// return callback is discarded, which prevents the broken session from going back to the pool and
/// being reused.
///
/// So as not to depend on the destination of the return (the pool), the means of returning is
/// injected as an `FnOnce` (domain does not depend on the pool type of infra).
pub struct SessionLease<S: Send> {
    session: Option<S>,
    on_release: Option<Box<dyn FnOnce(S) + Send>>,
}

impl<S: Send> SessionLease<S> {
    /// Creates a lease from a session and a callback that "returns it to the pool on healthy
    /// completion".
    pub fn new(session: S, on_release: Box<dyn FnOnce(S) + Send>) -> Self {
        Self {
            session: Some(session),
            on_release: Some(on_release),
        }
    }

    /// Creates a session managed by the lease (with no means of returning). A convenience
    /// constructor for tests and for one-off transfers that have no destination for the return.
    /// On drop it just closes the session.
    pub fn detached(session: S) -> Self {
        Self {
            session: Some(session),
            on_release: None,
        }
    }

    /// Borrows the held session.
    pub fn get(&self) -> &S {
        self.session
            .as_ref()
            .expect("session is present until drop")
    }

    /// Mutably borrows the held session (used for reading and writing the data channel).
    pub fn get_mut(&mut self) -> &mut S {
        self.session
            .as_mut()
            .expect("session is present until drop")
    }

    /// Marks the session as broken so that it is not returned to the pool on drop (it is
    /// discarded). Call this before propagating an I/O error.
    pub fn poison(&mut self) {
        self.on_release = None;
    }
}

impl<S: Send> Drop for SessionLease<S> {
    fn drop(&mut self) {
        if let (Some(session), Some(on_release)) = (self.session.take(), self.on_release.take()) {
            on_release(session);
        }
        // If poisoned (on_release=None), the session is dropped and the connection is closed.
    }
}

/// A trait that factors out the specific points of connection-type protocol FSes (corresponds to
/// [`CloudProvider`]).
///
/// Connection pooling, reconnection, count-based progress and the `FileSystem` /
/// [`WritableFileSystem`] bridge are implemented by the common layer, so a provider only has to
/// implement "establishing one session", "unit operations that borrow a session", and a few
/// policies.
///
/// It is used with static dispatch (generic `P: ConnectionProvider`) and is finally type-erased
/// into `Arc<dyn FileSystem>`. So there is no need to make the trait an object, and it can have the
/// associated type [`Session`](Self::Session).
///
/// [`CloudProvider`]: crate::infrastructure::rest_cloud_filesystem::CloudProvider
/// [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem
pub trait ConnectionProvider: Send + Sync + 'static {
    /// An established live connection session.
    /// Held by the [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool)
    /// and lent to unit operations as `&Session`. For a transfer (read/write), one is lent with its
    /// ownership.
    ///
    /// `Send` is required because it may be passed across the pool (`Mutex<Vec<Session>>`) to a
    /// background job on another thread.
    type Session: Send;

    /// The URL scheme name (`"sftp"` / `"ftp"`, etc.).
    fn scheme(&self) -> &str;

    /// The default port number (used when [`ConnectionProfile::port`] is `None`).
    fn default_port(&self) -> u16;

    /// Establishes one session from `profile` + `credential` (using the Credential of #885).
    ///
    /// `timeout` is the upper limit applied to establishing the connection and to each later
    /// operation. The implementation sets it to the read/write timeouts of the underlying socket to
    /// prevent hangs on an unresponsive server.
    ///
    /// When `credential` is `None`, an anonymous connection is attempted (a provider that does not
    /// support it returns `Err`). FTP logs in with the password `anonymous@nextfiler` (the user name
    /// is the value of the profile, `anonymous` if empty), and SFTP requires a credential, so it
    /// returns [`AppError::AuthenticationError`] (it does not fall back to the agent either). This
    /// convention belongs to this trait only: SMB does not ride on this trait, and an SMB connection
    /// that passes no credential connects with the default credentials of the logon session rather
    /// than anonymously (`docs/dev/specs/filesystem/smb.md` §3.1).
    fn connect(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        timeout: Duration,
    ) -> Result<Self::Session, AppError>;

    /// Whether this error indicates a session break (recoverable by reconnecting).
    ///
    /// When `true`, the [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool)
    /// discards that session together with every idle one (they share the endpoint, #3335),
    /// reconnects once, and retries the operation (reads only). Many providers can use
    /// [`is_disconnect_io_error`] as is.
    fn is_fatal_disconnect(&self, error: &AppError) -> bool {
        is_disconnect_io_error(error)
    }

    /// Whether this session may be returned to the pool after an operation or a transfer.
    ///
    /// Called before the pool takes a session back. When `false`, the pool closes the session
    /// instead of returning it. Providers use this when the session itself is no longer usable
    /// even though the error is not a disconnect (for example an FTP session that stopped reading
    /// a reply halfway, leaving the control connection out of sync). This is the `&Session`
    /// counterpart of [`SessionLease::poison`]. The default is `true`.
    fn is_reusable(&self, _session: &Self::Session) -> bool {
        true
    }

    /// Whether paths on the server side are case-sensitive (#970).
    /// [`ConnectionFileSystem`](crate::infrastructure::connection_filesystem::ConnectionFileSystem)
    /// exposes it as is as
    /// [`FileSystem::name_equivalence`](crate::domain::file_system::FileSystem::name_equivalence).
    ///
    /// The default is [`NameEquivalence::Exact`]. The peers of connection-type protocols are mostly
    /// POSIX-family servers, where `readme.txt` and `README.TXT` can coexist.
    ///
    /// Even if the declaration is off against a case-insensitive server (such as an FTP server on
    /// Windows), as long as the collision check is matched against the actual spelling of the
    /// directory listing (the normal route of batch rename), a rename that changes only the case
    /// goes through as before. The mismatch shows up as a false detection (rejecting as a collision
    /// a rename that should be executable) only in the fallback route that checks existence on the
    /// server one item at a time. This is safer than the side that misses it and loses an existing
    /// file, so the default is case-sensitive.
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
    }

    // ─── Data plane (unit operations that borrow `&Session`) ──────────────────────────

    /// Enumerates the items directly under a directory.
    ///
    /// Connection-type protocols (SFTP `readdir` / FTP `LIST`) have no cursor paging like the cloud
    /// and return everything at once, so it is returned as a `Vec`. Shaping the display order is
    /// the job of [`finalize_listing`](Self::finalize_listing).
    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError>;

    /// Gets the metadata of a single item.
    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError>;

    /// Returns the real path on the server, with the symbolic links and `.` / `..` of `path`
    /// resolved (#2805).
    ///
    /// `Ok(None)` means there is no means of resolving (FTP). `Err` is a communication failure (the
    /// pool classifies a disconnect and reconnects). If the caller cannot resolve, it compares the
    /// input as is. It costs one round trip, so use it only for the items that need it (the items
    /// that collided).
    fn canonicalize(
        &self,
        _session: &Self::Session,
        _path: &Path,
    ) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// Creates a directory at `path` and returns the real path.
    fn create_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<std::path::PathBuf, AppError>;

    /// Creates an empty file named `base_name` under `parent` and returns the real path.
    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<std::path::PathBuf, AppError>;

    /// Renames `target` to `new_name` within the same directory.
    fn rename(
        &self,
        session: &Self::Session,
        target: &Path,
        new_name: &str,
    ) -> Result<(), AppError>;

    /// Deletes a single item (the provider decides whether it is a directory or a file).
    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError>;

    /// Removes one empty directory (#2029). The contract is the same as
    /// [`WritableFileSystem::remove_empty_dir`](crate::domain::file_system::WritableFileSystem::remove_empty_dir)
    /// — **it is always `Err` if the directory is not empty**. The default is "not supported" (does
    /// nothing).
    fn remove_empty_dir(
        &self,
        _session: &Self::Session,
        _path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        Ok(EmptyDirRemoval::Unsupported)
    }

    /// Whether `remove_empty_dir` has a real primitive (#3404); see
    /// `WritableFileSystem::removes_empty_dirs`.
    fn removes_empty_dirs(&self) -> bool {
        false
    }

    /// Copies a single item under `dest_parent` (renaming it if `new_name` is given).
    ///
    /// Plain SFTP/FTP have no server-side copy, and many providers set
    /// [`supports_native_transfer`](Self::supports_native_transfer) to `false` and leave it to
    /// cross-FS streaming (download+upload). The default is [`AppError::Unsupported`].
    fn copy_one(
        &self,
        _session: &Self::Session,
        _src: &Path,
        _dest_parent: &Path,
        _new_name: Option<&str>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// Moves a single item under `dest_parent` (renaming it if `new_name` is given).
    ///
    /// SFTP, which has POSIX `rename`, can do a move to another directory on the server side. The
    /// default is [`AppError::Unsupported`] (setting
    /// [`supports_native_transfer`](Self::supports_native_transfer) to `false` falls back to the
    /// cross-FS copy+delete).
    ///
    /// `new_name` has the same meaning as in [`copy_one`](Self::copy_one) (#1479). **Do not give it
    /// to only one of them** — it would split so that the name is folded only in a flatten
    /// copy and not in a flatten move.
    fn move_one(
        &self,
        _session: &Self::Session,
        _src: &Path,
        _dest_parent: &Path,
        _new_name: Option<&str>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// Rewrites the modified time. The default is [`AppError::Unsupported`] (#1828).
    ///
    /// Whether to implement it must be **paired** with the declaration of
    /// [`timestamp_change_support`](Self::timestamp_change_support). The default is `Err` rather
    /// than `Ok(())` so that a provider that only made the declaration and forgot to implement does
    /// not return "changed, but the value has not changed" — the common layer looks at the
    /// declaration to decide whether to call, so when the declaration and the implementation split,
    /// a silent success is the hardest to understand.
    fn update_modified_time(
        &self,
        _session: &Self::Session,
        _path: &Path,
        _mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// The range of support for changing timestamps (#1828). The default is
    /// [`TimestampSupport::None`] (not supported).
    ///
    /// Connection types have **a different mechanism per protocol** (SFTP uses `SSH_FXP_SETSTAT`,
    /// FTP the optional extension `MFMT`), so it cannot be declared uniformly in the common layer
    /// ([`ConnectionFileSystem`](crate::infrastructure::connection_filesystem::ConnectionFileSystem)).
    /// The declaration is placed here = on the provider side, and the common layer passes it
    /// through (the same shape as [`CloudProvider`]).
    ///
    /// A provider that returns anything other than `None` must implement
    /// [`update_modified_time`](Self::update_modified_time).
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        crate::domain::file_system::TimestampSupport::None
    }

    // ─── I/O (transfers that occupy one session with a lease) ────────────────────────

    /// Returns a streaming reader for download.
    ///
    /// One connection is occupied with a [`SessionLease`], and the returned reader holds it. Even a
    /// protocol such as FTP, which cannot send other commands to the control channel during a data
    /// transfer, can stream safely. When the reader is dropped the lease is dropped too, and **if
    /// healthy** the session is returned to the pool and reused by the next transfer. If I/O fails
    /// and the session is broken, call [`SessionLease::poison`] inside the reader to suppress the
    /// return.
    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError>;

    /// Returns a writer for upload. The handling of `lease` is the same as
    /// [`open_read`](Self::open_read) (it occupies one and returns it to the pool on healthy
    /// completion).
    ///
    /// `size_hint` is the total number of bytes planned to be uploaded. `progress_callback` is
    /// called with the cumulative number of bytes confirmed to the server, and `cancellation_token`
    /// is used for interruption between chunks.
    fn open_write(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError>;

    // ─── Policy hooks (with default values) ──────────────────────────────────────────

    /// Shaping of the listing after everything is fetched (the default is no shaping). Folders
    /// first + name order and the like are applied here.
    fn finalize_listing(&self, _items: &mut Vec<FileItem>) {}

    /// The display name for the progress dialog (the default is the last element of the path).
    fn progress_name(&self, path: &Path) -> String {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    }

    /// Whether the entity (the real file) must be created before writing (default `false`).
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// Whether it can be guaranteed that `create_file` does not change an existing entity (default
    /// `false`). The meaning is the same as `WritableFileSystem::supports_exclusive_create`, and
    /// `ConnectionFileSystem` delegates it as is.
    fn supports_exclusive_create(&self) -> bool {
        false
    }

    /// Whether server-side copy/move ([`copy_one`](Self::copy_one) /
    /// [`move_one`](Self::move_one)) can be done within the same instance.
    ///
    /// **Default `false`.** Because the default implementations of [`copy_one`](Self::copy_one) /
    /// [`move_one`](Self::move_one) are [`AppError::Unsupported`], left at the default, a copy/move
    /// within the same FS falls back to the cross-FS streaming route (copy=download+upload,
    /// move=copy+delete). A provider that has server-side operations opts in by returning `true`
    /// **after implementing both `copy_one` and `move_one`** (implementing only one and returning
    /// `true` is not allowed, because the unimplemented side always fails on the native route).
    fn supports_native_transfer(&self) -> bool {
        false
    }

    /// Whether, when carrying within the same instance, writing cannot start until the read of the
    /// source is closed (#2796).
    ///
    /// **Default `false`.** When it returns true, the streaming transfer of the common layer reads
    /// the source to the end into a temporary file and opens the destination after closing the
    /// read. This is because a device that accepts requests to one unit only one at a time (WPD)
    /// rejects with `ERROR_BUSY` the start of a write and a rename (setting aside an overwrite)
    /// while a download is left open.
    fn needs_source_closed_before_write(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state in which the connection itself does not exist or has been lost falls under the
    /// judgment "abort the rest" of searches and jobs. This pins it so that, when the variant
    /// representing unregistered was split from `CredentialsNotConfigured` (#2720), the new side
    /// does not slip out of the judgment and revert to the behavior of piling up failures one by one
    /// at an unconnected place.
    #[test]
    fn unconnected_and_lost_connections_stop_the_rest() {
        for err in [
            AppError::ConnectionNotRegistered("sftp://nas.local:22".into()),
            AppError::ConnectionAmbiguous {
                endpoint: "s3://s3.example.com:443".into(),
                count: 2,
            },
            AppError::CredentialsNotConfigured("Google Drive".into()),
            AppError::FileSystemRetired("sftp://nas.local:22".into()),
            AppError::DeviceNotConnected("Pixel 8".into()),
            AppError::DeviceUnresponsive("Pixel 8".into()),
            AppError::AuthenticationError("a".into()),
            AppError::Io(std::io::Error::from(ErrorKind::ConnectionReset)),
            AppError::Io(std::io::Error::from(ErrorKind::ConnectionRefused)),
        ] {
            assert!(is_connection_lost(&err), "{err:?}");
        }
    }

    /// Insufficient permission and absence are specific to that folder, so they do not abort. A
    /// device that cannot be read during a transfer (#2759) also does not abort, because the
    /// connection is alive and it goes through once the transfer ends.
    #[test]
    fn folder_specific_errors_do_not_stop_the_rest() {
        for err in [
            AppError::PermissionDenied("/home/a".into()),
            AppError::PathNotFound("/home/a".into()),
            AppError::Io(std::io::Error::from(ErrorKind::NotFound)),
            AppError::DeviceBusy("Pixel 8".into()),
        ] {
            assert!(!is_connection_lost(&err), "{err:?}");
        }
    }
}
