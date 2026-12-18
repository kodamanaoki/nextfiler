//! The SFTP provider (#539). Implements the [`ConnectionProvider`] of the connection file system
//! base (#890) with russh + russh-sftp.
//!
//! russh is async, so each operation is run with `block_on` on the tokio runtime that the
//! provider owns, bridging to the synchronous [`ConnectionProvider`] contract (the context of the
//! calling thread is absorbed by [`blocking`](super::blocking)). The runtime is **multi-thread**
//! so that the session run loop of russh (driven by `tokio::spawn`) stays alive between
//! operations (so that the `close_nowait` of `File::Drop` and the like are handled reliably).
//!
//! In addition to reading (`connect` / `list_dir` / `stat` / `open_read`), Phase 3 implements
//! **writing** (`create_dir` / `create_file` / `rename` / `delete_one` / `open_write`).
//!
//! # Why native transfer is not opted into
//!
//! The plain SFTP protocol has no server-side copy (though it has `rename`), and opting into
//! [`supports_native_transfer`](ConnectionProvider::supports_native_transfer) requires
//! implementing **both** `copy_one` and `move_one`. So the default (`false`) is kept, and a
//! copy/move within the same server falls back to the common layer's cross-FS streaming
//! (copy = download + upload, move = copy + delete). Renaming a single item (F2) can be done
//! quickly with the server-side [`rename`](ConnectionProvider::rename). A native optimization of
//! a same-server move using POSIX `rename` will be considered in a follow-up Issue (separate from
//! #949).

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{EmptyDirRemoval, FileItem, FileType, TimestampSupport};
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use crate::infrastructure::sftp_filesystem::blocking;
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::host_key::{CapturedHostKey, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::session::{
    SftpSession, establish, map_sftp_error, probe_host_key,
};
use crate::infrastructure::sftp_filesystem::transfer::{SftpReader, SftpWriter};
use russh::client;
use russh_sftp::client::SftpSession as RusshSftpSession;
use russh_sftp::protocol::FileAttributes;
use russh_sftp::protocol::FileType as SftpFileType;
use russh_sftp::protocol::OpenFlags;
use russh_sftp::protocol::StatusCode;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The default port of SFTP.
pub const SFTP_DEFAULT_PORT: u16 = 22;

/// The SFTP implementation of [`ConnectionProvider`].
pub struct SftpProvider {
    /// The shared tokio runtime (the async of russh is run with `block_on` on it).
    runtime: Arc<SftpRuntime>,
    /// The known_hosts store used for TOFU verification of host keys.
    known_hosts: Arc<KnownHostsStore>,
    /// The russh client configuration (algorithms and so on).
    config: Arc<client::Config>,
}

impl SftpProvider {
    /// Builds the provider from the shared runtime and the known_hosts store.
    pub(crate) fn new(runtime: Arc<SftpRuntime>, known_hosts: Arc<KnownHostsStore>) -> Self {
        // Detect an unresponsive server with keepalive. Connection establishment (TCP + handshake)
        // is bounded by the `tokio::time::timeout` of `establish`, and SFTP requests (listing,
        // stat, read, and so on) by the default 10-second request timeout of russh-sftp. The
        // **SSH transport layer** in between (authentication, channel establishment, the subsystem
        // request), however, has no limit by default, so it pings every `keepalive_interval` and
        // turns the connection into an error after `keepalive_max` consecutive non-responses,
        // preventing an endless hang on an unresponsive server. `inactivity_timeout` is not used
        // (so as not to cut idle pooled connections; a healthy peer answers the keepalive and
        // survives).
        let config = client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            ..Default::default()
        };
        Self {
            runtime,
            known_hosts,
            config: Arc::new(config),
        }
    }

    /// Runs a future synchronously on the owned runtime.
    ///
    /// The context of the calling thread does not matter (it is absorbed by
    /// [`blocking::block_on`]). Operations of the connection file system (list_dir/stat/open_read
    /// and the connect that goes through them) mostly run on a **plain OS thread** of the
    /// JobManager, but `clipboardcopy` (#874) and the drag & drop to the outside (#597) call the
    /// same operations synchronously from the **UI thread**. The UI thread is driving the runtime
    /// because of `#[tokio::main]`, so a plain `Runtime::block_on` would be a runtime-in-runtime
    /// panic = a process abort (#1324).
    fn block_on<F>(&self, fut: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        blocking::block_on(&self.runtime, fut)
    }

    /// Pre-validates the credentials: opens one connection with `profile` + `credential`, and once
    /// authentication goes through, discards the session and returns `Ok(())`. If connecting,
    /// authenticating or establishing the SFTP subsystem fails, it returns that [`AppError`] (for
    /// an authentication failure, [`AuthenticationError`](AppError::AuthenticationError)).
    ///
    /// It is called in the connect dialog flow = from the **UI thread** (driving the runtime
    /// because of `#[tokio::main]`), but [`block_on`](Self::block_on) sets the work aside onto a
    /// scratch thread, so it does not become a runtime-in-runtime panic.
    pub fn validate_connection(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
        timeout: Duration,
    ) -> Result<(), AppError> {
        let host = profile.host.clone();
        let port = profile.port.unwrap_or(SFTP_DEFAULT_PORT);
        let user = profile.username.clone().unwrap_or_default();
        // The session is established on a scratch thread (outside the runtime context) and is
        // dropped inside the closure when that returns (close is non-blocking on the russh side =
        // close_nowait). If authentication goes through, `Ok(())`.
        self.block_on(async move {
            establish(
                self.config.clone(),
                &host,
                port,
                &user,
                Some(credential),
                self.known_hosts.clone(),
                timeout,
            )
            .await
            .map(|_session| ())
        })
    }

    /// Fetches only the host key (for TOFU). Captures the server-presented key in the handshake
    /// before authentication and returns it with the [`HostKeyStatus`](super::HostKeyStatus)
    /// obtained by checking it against known_hosts. The UI's TOFU dialog uses it for the
    /// acceptance decision. It is called from the UI thread (which is driving the runtime), but
    /// [`block_on`](Self::block_on) takes care of setting the work aside.
    pub fn probe_host_key(
        &self,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<CapturedHostKey, AppError> {
        self.block_on(probe_host_key(
            self.config.clone(),
            host,
            port,
            self.known_hosts.clone(),
            timeout,
        ))
    }
}

impl ConnectionProvider for SftpProvider {
    type Session = SftpSession;

    fn scheme(&self) -> &str {
        "sftp"
    }

    fn default_port(&self) -> u16 {
        SFTP_DEFAULT_PORT
    }

    fn connect(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        let host = profile.host.clone();
        let port = profile.port.unwrap_or(SFTP_DEFAULT_PORT);
        let user = profile.username.clone().unwrap_or_default();
        self.block_on(establish(
            self.config.clone(),
            &host,
            port,
            &user,
            credential,
            self.known_hosts.clone(),
            timeout,
        ))
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let dir = to_remote_path(path);
        let read_dir = self
            .block_on(session.sftp.read_dir(dir.clone()))
            .map_err(map_sftp_error)?;
        let mut items = Vec::new();
        for entry in read_dir {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let metadata = entry.metadata();
            let child = join_remote(&dir, &name);
            items.push(FileItem::new(
                name,
                PathBuf::from(child),
                map_file_type(entry.file_type()),
                metadata.len(),
                metadata.modified().ok(),
                0,
            ));
        }
        Ok(items)
    }

    /// Resolves up to the link of the last component with the server's `realpath` (#2805; a real
    /// OpenSSH resolves and returns a nonexistent tail too). A failure is returned as `Err`, and
    /// the caller (`canonicalize_path`) falls back to the input. A disconnect is retried by the
    /// pool after it reconnects.
    fn canonicalize(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<Option<PathBuf>, AppError> {
        let resolved = self
            .block_on(session.sftp.canonicalize(to_remote_path(path)))
            .map_err(map_sftp_error)?;
        Ok(Some(PathBuf::from(resolved)))
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        let remote = to_remote_path(path);
        let metadata = self
            .block_on(session.sftp.metadata(remote.clone()))
            .map_err(map_sftp_error)?;
        Ok(FileItem::new(
            base_name(&remote),
            PathBuf::from(&remote),
            map_file_type(metadata.file_type()),
            metadata.len(),
            metadata.modified().ok(),
            0,
        ))
    }

    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let remote = to_remote_path(path);
        let file = self
            .block_on(lease.get().sftp.open(remote))
            .map_err(map_sftp_error)?;
        Ok(Box::new(SftpReader::new(self.runtime.clone(), file, lease)))
    }

    // ─── Writing (Phase 3) ──────────────────────────────────────────────────

    /// `create_file` opens with O_EXCL (CREATE | EXCLUDE), so it does not change an existing one
    /// (#2627). It is confirmed on a real server by `live_exclusive_create_keeps_existing_content`
    /// (a live test).
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_dir(&self, session: &Self::Session, path: &Path) -> Result<PathBuf, AppError> {
        let remote = to_remote_path(path);
        self.block_on(session.sftp.create_dir(remote))
            .map_err(map_sftp_error)?;
        Ok(path.to_path_buf())
    }

    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        let full = join_remote(&to_remote_path(parent), base_name);
        // Open with CREATE | EXCLUDE | WRITE (O_EXCL) (#2627). If it exists, fail without
        // truncating — `create` (CREATE | TRUNCATE) would empty the existing contents. The opened
        // handle is simply dropped, leaving an empty file and closing it.
        let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
        match self.block_on(session.sftp.open_with_flags(full.clone(), flags)) {
            Ok(_file) => {}
            Err(error) => {
                // OpenSSH with SFTPv3 returns an O_EXCL collision with an existing file as the
                // generic `SSH_FX_FAILURE` (from v5 on it is `FILE_ALREADY_EXISTS`). If it is
                // anything other than NoSuchFile / PermissionDenied, look up whether the file
                // really exists on the same session, and if it does, reinterpret it as
                // `AlreadyExists`.
                let ambiguous = matches!(
                    &error,
                    russh_sftp::client::error::Error::Status(status)
                        if !matches!(
                            status.status_code,
                            StatusCode::NoSuchFile | StatusCode::PermissionDenied
                        )
                );
                if ambiguous
                    && self
                        .block_on(session.sftp.symlink_metadata(full.clone()))
                        .is_ok()
                {
                    return Err(AppError::AlreadyExists(full));
                }
                return Err(map_sftp_error(error));
            }
        }
        Ok(PathBuf::from(full))
    }

    fn rename(
        &self,
        session: &Self::Session,
        target: &Path,
        new_name: &str,
    ) -> Result<(), AppError> {
        let old = to_remote_path(target);
        let new = join_remote(&parent_remote(&old), new_name);
        self.block_on(session.sftp.rename(old, new))
            .map_err(map_sftp_error)
    }

    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError> {
        // The SFTP `remove_dir` fails on a non-empty directory, so the contents are deleted
        // recursively before the parent is removed. A symbolic link is not followed
        // (`symlink_metadata`); the link itself is removed with `remove_file`.
        let remote = to_remote_path(path);
        self.block_on(delete_recursive(&session.sftp, remote))
    }

    /// `SSH_FXP_RMDIR` returns `SSH_FX_FAILURE` (OpenSSH) on a non-empty directory, so it rides on
    /// the primitive as is (#2029).
    fn remove_empty_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let remote = to_remote_path(path);
        self.block_on(session.sftp.remove_dir(remote))
            .map_err(map_sftp_error)
            .map(|()| EmptyDirRemoval::Removed)
    }

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
    }

    /// **Does not send when something other than the modified time cannot be left alone.**
    /// `SSH_FXP_SETSTAT` applies all the items whose flags are set together, so in a situation
    /// where "only the modified time" cannot be protected, the only option is to stop. There are
    /// two conditions for refusing:
    ///
    /// - **A symbolic link, and a response that cannot be confirmed not to be a link.** v3 has no
    ///   `lsetstat` and `SETSTAT` follows links, so executing it would change the time not of the
    ///   selected link but of the **entity the link points to** (which may be in another
    ///   directory). The contract of
    ///   [`update_timestamps`](crate::domain::file_system::WritableFileSystem::update_timestamps)
    ///   is to target the link itself, so it refuses rather than follow. **It also refuses when
    ///   the kind is unknown** — `FileAttributes::is_symlink()` reads the kind bits from
    ///   `permissions`, so if the server omits `permissions` it **returns `false` even for a
    ///   link** (the attributes are optional fields). Sending without confirming "it is not a
    ///   link" would turn that hole directly into rewriting the link target.
    /// - **An item for which the server does not return the access time.** `ACMODTIME` is a flag
    ///   that **sends the access time and the modified time as a pair**, and russh-sftp raises the
    ///   flag even when `atime` is `None` and writes 0 (1970-01-01). Since the current value
    ///   cannot be filled back in, sending would certainly corrupt the access time. SFTP
    ///   attributes are optional fields, so servers / items that do not return it can really
    ///   exist.
    ///
    /// One `symlink_metadata` (= `SSH_FXP_LSTAT`) is enough for both the check and obtaining the
    /// current value — because for a non-link it returns the same values as `stat`.
    fn update_modified_time(
        &self,
        session: &Self::Session,
        path: &Path,
        mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        let remote = to_remote_path(path);
        let secs = to_sftp_seconds(mtime)?;
        let current = self
            .block_on(session.sftp.symlink_metadata(remote.clone()))
            .map_err(map_sftp_error)?;
        // Without `permissions` the kind cannot be determined (`is_symlink()` returns `false`
        // then). Since "it is not a link" cannot be asserted, do not send.
        if current.permissions.is_none() {
            log::info!(
                "SFTP: the server reports no permissions for {remote}; cannot rule out a symlink"
            );
            return Err(AppError::Unsupported);
        }
        if current.is_symlink() {
            log::info!("SFTP: refusing to set the modified time through a symlink: {remote}");
            return Err(AppError::Unsupported);
        }
        let Some(atime) = current.atime else {
            log::info!("SFTP: the server reports no access time for {remote}; not sending SETSTAT");
            return Err(AppError::Unsupported);
        };
        // Build from `FileAttributes::empty()` (`Default` is a "dummy attribute set" holding size=0
        // / permissions=0o777, and sending it as is would truncate the file and rewrite the mode).
        let mut attrs = FileAttributes::empty();
        attrs.atime = Some(atime);
        attrs.mtime = Some(secs);
        self.block_on(session.sftp.set_metadata(remote, attrs))
            .map_err(map_sftp_error)
    }

    fn timestamp_change_support(&self) -> TimestampSupport {
        // `SSH_FXP_SETSTAT` is an operation the protocol requires, and it works on both files and
        // directories. On the other hand the attributes of SFTP v3 hold only the modified time and
        // the access time (there is no creation time), so `ModifiedOnly` (#1828).
        TimestampSupport::ModifiedOnly
    }

    fn open_write(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
        _size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let remote = to_remote_path(path);
        // Open with `create` (CREATE | TRUNCATE | WRITE). `requires_create_before_write` is false,
        // so the common layer does not call `create_file` beforehand and comes directly here (an
        // existing file is truncated).
        let file = self
            .block_on(lease.get().sftp.create(remote))
            .map_err(map_sftp_error)?;
        Ok(Box::new(SftpWriter::new(
            self.runtime.clone(),
            file,
            lease,
            progress_callback,
            cancellation_token,
        )))
    }

    // ─── Policy hooks ───────────────────────────────────────────────────────

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // Sort folders first, then by name ascending (case-insensitive).
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

/// Converts the `&Path` passed to [`ConnectionProvider`] (an absolute path on the server) to the
/// `/`-separated string that SFTP uses. So that separators do not get mixed even when going
/// through a `PathBuf` on Windows, `\` is normalized to `/`, and an empty path becomes the root
/// `/`.
///
/// # Calling convention
///
/// What is passed is **an absolute server path derived from `VirtualPath::fs_boundary_path()`**
/// (`/upload/sub`), not a canonical URL (`sftp://user@host:22/upload/sub`). This function only
/// unifies the separators, so even if a URL is passed it **turns into a plausible-looking server
/// path**. A violation of the convention is therefore detected and raised with
/// [`debug_assert_server_path`] (see the module doc of that function for the background).
fn to_remote_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("SFTP", &s);
    if s.is_empty() { "/".to_string() } else { s }
}

/// Converts a [`SystemTime`](std::time::SystemTime) to the seconds of SFTP v3 (Unix time, `u32`)
/// (#1828).
///
/// The `atime` / `mtime` of v3 are **32-bit unsigned**, so times before 1970-01-01 and from
/// 2106-02-07 on cannot be represented. The dialog's date-time picker can be moved that far, so
/// it is made an error instead of being silently rounded — rounding would show "set successfully"
/// and then store a different date and time.
fn to_sftp_seconds(time: std::time::SystemTime) -> Result<u32, AppError> {
    let secs = time
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| out_of_range_error())?
        .as_secs();
    u32::try_from(secs).map_err(|_| out_of_range_error())
}

/// The out-of-range error of [`to_sftp_seconds`].
fn out_of_range_error() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-timestamp-out-of-range")
            .into_io(std::io::ErrorKind::InvalidInput),
    )
}

/// Joins a directory path and a child name with `/` (without creating a duplicate slash).
fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Returns the last element (the display name) of a server path. The root `/` returns `/`.
fn base_name(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
    }
}

/// Returns the parent directory of a server path (for assembling the destination of `rename`).
/// It strips the trailing slash and returns everything before the last `/`; if the parent is the
/// root it returns `/`, and if there is no separator it returns `/`.
fn parent_remote(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
    }
}

/// Deletes `path` recursively (for a directory, the contents are deleted first and then
/// `remove_dir` is called).
///
/// Because of the async recursion, the return value is [`Box::pin`]ned. The kind is determined
/// with `symlink_metadata`, and a symbolic link is not followed; the link itself is removed with
/// [`remove_file`](RusshSftpSession::remove_file) (the entity the link points to is not deleted).
/// For the contents of a directory, this function is called recursively for each child.
fn delete_recursive<'a>(
    sftp: &'a RusshSftpSession,
    path: String,
) -> Pin<Box<dyn Future<Output = Result<(), AppError>> + Send + 'a>> {
    Box::pin(async move {
        let metadata = sftp
            .symlink_metadata(path.clone())
            .await
            .map_err(map_sftp_error)?;
        if metadata.file_type() == SftpFileType::Dir {
            let entries = sftp.read_dir(path.clone()).await.map_err(map_sftp_error)?;
            for entry in entries {
                let name = entry.file_name();
                if name == "." || name == ".." {
                    continue;
                }
                delete_recursive(sftp, join_remote(&path, &name)).await?;
            }
            sftp.remove_dir(path).await.map_err(map_sftp_error)?;
        } else {
            sftp.remove_file(path).await.map_err(map_sftp_error)?;
        }
        Ok(())
    })
}

/// Maps the [`FileType`](SftpFileType) of russh-sftp to the domain's [`FileType`].
fn map_file_type(ft: SftpFileType) -> FileType {
    match ft {
        SftpFileType::Dir => FileType::Directory,
        SftpFileType::File => FileType::File,
        SftpFileType::Symlink => FileType::Symlink,
        SftpFileType::Other => FileType::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_remote_path_normalizes_separators() {
        assert_eq!(to_remote_path(Path::new("/home/user")), "/home/user");
        // Even if `\` gets mixed in via a PathBuf on Windows, it is corrected to `/`.
        assert_eq!(to_remote_path(Path::new(r"\home\user")), "/home/user");
        assert_eq!(to_remote_path(Path::new("")), "/");
    }

    /// The calling convention (#963): passing a canonical URL fails in a debug build. This is to
    /// detect here, rather than as a server error, the mix-up where a controller passed
    /// `to_path_buf()` instead of `fs_boundary_path()`. In release it only emits `log::warn!` and
    /// continues.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a canonical URL was passed")]
    fn test_to_remote_path_rejects_canonical_url() {
        let _ = to_remote_path(Path::new("sftp://tester@127.0.0.1:2222/upload"));
    }

    /// #2627: `create_file` opens with O_EXCL (CREATE | EXCLUDE), so it declares exclusive
    /// creation. The declaration and the implementation (the flags of `open_with_flags`) are a
    /// pair. The backing on a real server is the live test.
    #[test]
    fn sftp_declares_exclusive_create() {
        let runtime = Arc::new(SftpRuntime::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap(),
        ));
        let known_hosts = Arc::new(KnownHostsStore::with_path(std::path::PathBuf::from(
            "unused.json",
        )));
        let provider = SftpProvider::new(runtime, known_hosts);
        assert!(provider.supports_exclusive_create());
    }

    #[test]
    fn test_join_remote_no_double_slash() {
        assert_eq!(join_remote("/", "a.txt"), "/a.txt");
        assert_eq!(join_remote("/home", "a.txt"), "/home/a.txt");
        assert_eq!(join_remote("/home/", "a.txt"), "/home/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/home/user/file.txt"), "file.txt");
        assert_eq!(base_name("/home"), "home");
        assert_eq!(base_name("/"), "/");
        assert_eq!(base_name("/dir/"), "dir");
    }

    #[test]
    fn test_parent_remote() {
        assert_eq!(parent_remote("/home/user/file.txt"), "/home/user");
        // The parent is the root.
        assert_eq!(parent_remote("/home"), "/");
        // A trailing slash is ignored.
        assert_eq!(parent_remote("/home/user/"), "/home");
        // A relative name with no separator, and the root, are treated as the root.
        assert_eq!(parent_remote("/"), "/");
        assert_eq!(parent_remote("name"), "/");
    }

    #[test]
    fn test_map_file_type() {
        assert_eq!(map_file_type(SftpFileType::Dir), FileType::Directory);
        assert_eq!(map_file_type(SftpFileType::File), FileType::File);
        assert_eq!(map_file_type(SftpFileType::Symlink), FileType::Symlink);
        assert_eq!(map_file_type(SftpFileType::Other), FileType::Unknown);
    }
}
