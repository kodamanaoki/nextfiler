//! FTP / FTPS provider (#871). Implements the [`ConnectionProvider`] of the connection file system
//! base (#890) with suppaftp (synchronous, rustls with aws-lc-rs).
//!
//! A single provider handles `ftp://` (plain text) and `ftps://` (Explicit TLS), and whether a TLS
//! upgrade is needed is decided by the `scheme` of the connection profile (`"ftp"` / `"ftps"`).
//! The FTPS certificate is verified by fingerprint TOFU ([`crate::infrastructure::cert_tofu`]).
//! suppaftp is synchronous, so no tokio runtime is interposed.
//!
//! # Why native transfer is not opted into
//!
//! The bare FTP protocol has no server-side copy, and opting into
//! [`supports_native_transfer`](ConnectionProvider::supports_native_transfer) requires
//! implementing **both** `copy_one` and `move_one`. So it stays at the default (`false`), and
//! copy/move within the same server falls back to the cross-FS streaming of the common layer
//! (copy = download + upload, move = copy + delete). Renaming a single item (F2) can be done fast
//! with the server-side [`rename`](ConnectionProvider::rename) (RNFR/RNTO). A native RNFR/RNTO
//! optimization of same-server move will be considered in a follow-up Issue.

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{EmptyDirRemoval, FileItem, FileType, TimestampSupport};
use crate::infrastructure::cert_tofu::{CapturedCert, CertMode, TrustedCertsStore};
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use crate::infrastructure::ftp_filesystem::session::{
    FtpSession, establish, map_ftp_error, probe_cert,
};
use crate::infrastructure::ftp_filesystem::transfer::{FtpReader, FtpWriter, finish_upload};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use suppaftp::list::{File as FtpFile, ListParser};
use suppaftp::{FtpError, Status};

/// The default FTP port (control connection; Explicit FTPS uses the same 21).
pub const FTP_DEFAULT_PORT: u16 = 21;

/// The FTP / FTPS implementation of [`ConnectionProvider`].
pub struct FtpProvider {
    /// The trust store used for the TOFU of the FTPS server certificate.
    trusted_certs: Arc<TrustedCertsStore>,
    /// Timeout for connection establishment.
    connect_timeout: Duration,
    /// Timeout of each operation (read/write).
    op_timeout: Duration,
}

impl FtpProvider {
    /// Builds a provider from a trust store and timeouts.
    pub fn new(
        trusted_certs: Arc<TrustedCertsStore>,
        connect_timeout: Duration,
        op_timeout: Duration,
    ) -> Self {
        Self {
            trusted_certs,
            connect_timeout,
            op_timeout,
        }
    }

    /// Returns whether the profile is FTPS (`scheme == "ftps"`).
    fn is_secure(profile: &ConnectionProfile) -> bool {
        profile.scheme.eq_ignore_ascii_case("ftps")
    }

    /// Pre-verifies the credential: connects once, goes through authentication, and disconnects
    /// immediately on success.
    ///
    /// A lazily connected [`FileSystem`](crate::domain::file_system::FileSystem) does not fail at
    /// this point even if the credential is wrong, and only becomes an authentication error in the
    /// background first listing. In the connection dialog flow this function checks **before**
    /// register, and on failure presents it to the user immediately, avoiding saving and caching.
    /// For FTPS, [`trust_cert`](TrustedCertsStore::insert) must already be done (call after the
    /// TOFU acceptance).
    pub fn validate_connection(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        let host = &profile.host;
        let port = profile.port.unwrap_or(FTP_DEFAULT_PORT);
        let user = profile.username.as_deref().unwrap_or("");
        let (session, _cert) = establish(
            host,
            port,
            user,
            Some(credential),
            Self::is_secure(profile),
            self.trusted_certs.clone(),
            self.connect_timeout,
            self.op_timeout,
            CertMode::Strict,
            true,
        )?;
        // Authentication went through, so disconnect immediately (best-effort).
        session.quit();
        Ok(())
    }

    /// FTPS TOFU probe: captures and returns the fingerprint of the server certificate (for the
    /// UI's acceptance decision).
    pub fn probe_cert(&self, host: &str, port: u16) -> Result<CapturedCert, AppError> {
        probe_cert(
            host,
            port,
            self.trusted_certs.clone(),
            self.connect_timeout,
            self.op_timeout,
        )
    }

    /// Looks up the metadata of one item at `path` from the listing of its parent directory.
    ///
    /// FTP has no single-item stat command (`SIZE` is files only, and so is `MDTM`). It LISTs the
    /// parent and returns the item whose name matches. The root `/` returns a synthesized
    /// directory item. The matching against the listing and the sorting into "does not exist" /
    /// "unknown" is done by [`stat_from_listing`].
    fn stat_via_parent(&self, session: &FtpSession, path: &Path) -> Result<FileItem, AppError> {
        let remote = to_remote_path(path);
        if remote == "/" {
            return Ok(FileItem::new(
                "/".to_string(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
        let parent = parent_remote(&remote);
        let entries = list_dir_raw(session, &parent)?;
        stat_from_listing(entries, &parent, &remote)
    }
}

/// Looks up the item `remote` from the LIST reply `lines` of the parent `parent` (the matching
/// part of [`FtpProvider::stat_via_parent`]; it is a pure function so that the sorting can be
/// pinned down without a mock FTP server).
///
/// If a line matches the name, `Ok`. If none does, **if even one line could not be parsed it is
/// [`AppError::Io`] (unknown)**, and only when every line could be parsed is it
/// [`AppError::PathNotFound`] (definitely does not exist) (#2162). `PathNotFound` is the only kind
/// that `try_exists` maps to `Ok(false)`, and it is the basis for the permanent deletion of the
/// tag cleanup (`is_confirmed_missing`) and for the vanishing decision of the displayed folder
/// (`presence_from_app_error`). On a server that returns a non-standard LIST format, or one where
/// only some lines are not accepted by `parse_list_line`, silently skipping such a line and
/// asserting "does not exist" would clean up the key of an `ftp://` item that really exists.
///
/// The summary line `total N` that a server passing `ls -l` through (busybox ftpd, etc.) emits at
/// the top is excluded as a non-entry line **only when the same listing has at least one
/// POSIX-format line** ([`is_ls_total_header`]). If it were excluded unconditionally, then on a
/// server that returns only bare names, when an item that really exists named `total 12` is the
/// only line, it would be thrown away as a summary line and `PathNotFound` returned (the cleanup
/// that this is meant to prevent would recur). Conversely, counting the summary line as
/// unparsable would make the stat of an absent item **always** `Io` on busybox-like servers, and
/// neither the cleanup nor the vanishing decision would ever take effect. A listing of only a
/// `total N` without POSIX lines (an empty directory of `ls -l`, or a bare-name `total 12`)
/// cannot be told apart, so it is counted on the "unknown" side. Whitespace-only lines are always
/// ignored.
fn stat_from_listing(lines: Vec<String>, parent: &str, remote: &str) -> Result<FileItem, AppError> {
    let target_name = base_name(remote);
    let mut unparsable = 0usize;
    let mut posix_entries = 0usize;
    let mut ls_total_header = false;
    for (index, line) in lines.iter().enumerate() {
        match parse_list_line(line) {
            Some(file) if file.name() == target_name => {
                let child = join_remote(parent, file.name());
                return Ok(to_file_item(&file, &child));
            }
            Some(_) => {
                if ListParser::parse_posix(line).is_ok() {
                    posix_entries += 1;
                }
            }
            None if line.trim().is_empty() => {}
            None if index == 0 && is_ls_total_header(line) => ls_total_header = true,
            None => {
                // Leave the raw line. `list_dir` also silently discards the same line, so without
                // recording it here we could not tell afterwards which line format of which server
                // does not pass `parse_list_line`.
                log::warn!("FTP LIST of {parent}: unparsable line {line:?}");
                unparsable += 1;
            }
        }
    }
    if ls_total_header && posix_entries == 0 {
        log::warn!(
            "FTP LIST of {parent}: leading `total N` line without any POSIX entry; \
             cannot tell an ls summary from a bare file name"
        );
        unparsable += 1;
    }
    if unparsable > 0 {
        log::info!("FTP LIST of {parent} has {unparsable} unparsable line(s)");
        return Err(AppError::Io(
            ErrorDetail::key_with(
                "error-detail-existence-unconfirmed",
                vec![("path", remote.to_string()), ("parent", parent.to_string())],
            )
            .into_io(std::io::ErrorKind::InvalidData),
        ));
    }
    Err(AppError::PathNotFound(remote.to_string()))
}

/// Whether it has the shape of the leading summary `total N` of `ls -l`. This judges only the
/// shape; whether it may be treated as a summary line is decided by [`stat_from_listing`] from the
/// whole listing (the presence of POSIX lines).
fn is_ls_total_header(line: &str) -> bool {
    line.trim()
        .strip_prefix("total ")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

impl ConnectionProvider for FtpProvider {
    type Session = FtpSession;

    fn scheme(&self) -> &str {
        // A single provider handles ftp/ftps. Return the base scheme name (for information).
        "ftp"
    }

    fn default_port(&self) -> u16 {
        FTP_DEFAULT_PORT
    }

    fn connect(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        let host = &profile.host;
        let port = profile.port.unwrap_or(FTP_DEFAULT_PORT);
        let user = profile.username.as_deref().unwrap_or("");
        // Use the caller-specified timeout for connection establishment, and the provider's
        // op_timeout for each operation.
        let (session, _cert) = establish(
            host,
            port,
            user,
            credential,
            Self::is_secure(profile),
            self.trusted_certs.clone(),
            timeout,
            self.op_timeout,
            CertMode::Strict,
            true,
        )?;
        Ok(session)
    }

    /// A session after a failure that stopped partway through reading a reply
    /// ([`FtpSession::run`]) has the reply synchronization of its control connection out of step,
    /// so it is closed instead of being returned to the pool (#2908).
    fn is_reusable(&self, session: &Self::Session) -> bool {
        !session.is_broken()
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let dir = to_remote_path(path);
        let lines = list_dir_raw(session, &dir)?;
        let mut items = Vec::new();
        for line in lines {
            let Some(file) = parse_list_line(&line) else {
                continue;
            };
            let name = file.name();
            if name == "." || name == ".." || name.is_empty() {
                continue;
            }
            let child = join_remote(&dir, name);
            items.push(to_file_item(&file, &child));
        }
        Ok(items)
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        self.stat_via_parent(session, path)
    }

    fn create_dir(&self, session: &Self::Session, path: &Path) -> Result<PathBuf, AppError> {
        let remote = to_remote_path(path);
        session
            .run(|ftp| ftp.mkdir(&remote))
            .map_err(map_ftp_error)?;
        Ok(path.to_path_buf())
    }

    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        let full = join_remote(&to_remote_path(parent), base_name);
        // FTP has no touch, so STOR an empty byte sequence to create an empty file (truncating if
        // it exists). With an empty reader `put_file` never writes even once, and on FTPS waits 30
        // seconds for the completion reply (#2901).
        session
            .run(|ftp| ftp.put_with_stream(&full).and_then(finish_upload))
            .map_err(map_ftp_error)?;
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
        session
            .run(|ftp| ftp.rename(&old, &new))
            .map_err(map_ftp_error)
    }

    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError> {
        let remote = to_remote_path(path);
        delete_recursive(session, &remote)
    }

    /// `RMD` on the major servers (vsftpd / ProFTPD / pyftpdlib / IIS) is equivalent to `rmdir(2)`,
    /// and returns 550 if the directory is not empty (#2029).
    fn remove_empty_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let remote = to_remote_path(path);
        session
            .run(|ftp| ftp.rmdir(&remote))
            .map_err(map_ftp_error)
            .map(|_| EmptyDirRemoval::Removed)
    }

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
    }

    fn update_modified_time(
        &self,
        session: &Self::Session,
        path: &Path,
        mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        let remote = to_remote_path(path);
        let stamp = to_mfmt_timestamp(mtime)?;
        // `MFMT` (derived from a draft of RFC 3659; an optional extension). suppaftp has no such
        // command, so send it directly with `custom_command`. The success reply is 213
        // (`213 Modify=<stamp>; <path>`).
        session
            .run(|ftp| ftp.custom_command(format!("MFMT {stamp} {remote}"), &[Status::File]))
            .map(|_| ())
            .map_err(|e| map_mfmt_error(&remote, e))
    }

    fn timestamp_change_support(&self) -> TimestampSupport {
        // FTP can hold only the modified time (`MFMT`; there is no command for creation / access
        // times), so `ModifiedOnly` (#1828).
        //
        // **`MFMT` is an optional extension**, and whether it is accepted depends on the server.
        // Measured (#1828):
        //
        // - vsftpd (alpine, `delfer/alpine-ftp-server`) … `FEAT` has no `MFMT`, and it replies
        //   `500 Unknown command.`. It has no effect on files or directories.
        // - pyftpdlib … files go through, and the value can be read back. **Directories are
        //   rejected with `550 ... is not retrievable`**.
        //
        // The reason for still not declaring `None` is that `None` would close the entry point
        // altogether even for servers that support it — whether a server accepts it is not known
        // until it is actually sent. The failure is returned by [`map_mfmt_error`] (the dialog of
        // #939 reports it as a failure, and the folder time preservation of #1486 is best-effort,
        // so it falls to a warn log).
        TimestampSupport::ModifiedOnly
    }

    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let remote = to_remote_path(path);
        let data = lease
            .get()
            .run(|ftp| ftp.retr_as_stream(&remote))
            .map_err(map_ftp_error)?;
        Ok(Box::new(FtpReader::new(data, lease)))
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
        let data = lease
            .get()
            .run(|ftp| ftp.put_with_stream(&remote))
            .map_err(map_ftp_error)?;
        Ok(Box::new(FtpWriter::new(
            data,
            lease,
            progress_callback,
            cancellation_token,
        )))
    }

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // Folders first, then name ascending (case-insensitive).
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

/// Gets the vector of raw LIST lines (also used by `stat` and `delete_recursive`).
fn list_dir_raw(session: &FtpSession, dir: &str) -> Result<Vec<String>, AppError> {
    session
        .run(|ftp| ftp.list(Some(dir)))
        .map_err(map_ftp_error)
}

/// Parses one LIST line into an [`FtpFile`]. POSIX (`ls -l`) is preferred, and if it fails the DOS
/// format is tried. `None` if neither can parse it. Listing (`list_dir`) and recursive deletion
/// skip `None` lines, but `stat` needs grounds to assert "does not exist", so it counts them
/// ([`stat_from_listing`], #2162).
fn parse_list_line(line: &str) -> Option<FtpFile> {
    ListParser::parse_posix(line)
        .or_else(|_| ListParser::parse_dos(line))
        .ok()
}

/// Builds a [`FileItem`] from an [`FtpFile`] and the absolute path on the server.
fn to_file_item(file: &FtpFile, remote_path: &str) -> FileItem {
    let file_type = if file.is_directory() {
        FileType::Directory
    } else if file.is_symlink() {
        FileType::Symlink
    } else {
        FileType::File
    };
    FileItem::new(
        file.name().to_string(),
        PathBuf::from(remote_path),
        file_type,
        file.size() as u64,
        Some(file.modified()),
        0,
    )
}

/// Recursively deletes `path` (`DELE` for a file; for a directory, delete the contents first and
/// then `RMD`).
///
/// The kind is decided by **trying `DELE` first**. `DELE` succeeds for a file and returns 550 on
/// effectively every server for a directory, so on failure it falls back to recursive deletion as
/// a directory. The decision "it is a directory if `LIST <path>` succeeds" cannot be used: vsftpd /
/// proftpd and others return the file's own line for `LIST <regular_file>`, so a file would be
/// mistaken for a directory and the deletion would fail.
fn delete_recursive(session: &FtpSession, remote: &str) -> Result<(), AppError> {
    // Try DELE (file deletion) first. If it succeeds it was a file.
    match session.run(|ftp| ftp.rm(remote)) {
        Ok(()) => return Ok(()),
        // A failure that broke the session (stopped partway through reading a reply, a connection
        // abnormality) is not a sign of a directory. Going on to LIST would return `run`'s
        // `NotConnected` and lose the original cause, so return the original error here (#2908).
        Err(e) if session.is_broken() => return Err(map_ftp_error(e)),
        Err(_) => {}
    }
    // DELE failed = a directory (or inaccessible). List the contents, delete them recursively, and
    // finally RMD. If LIST fails here it is a true error (nonexistent, insufficient permission),
    // so propagate it.
    let lines = session
        .run(|ftp| ftp.list(Some(remote)))
        .map_err(map_ftp_error)?;
    for line in lines {
        let Some(file) = parse_list_line(&line) else {
            continue;
        };
        let name = file.name();
        if name == "." || name == ".." || name.is_empty() {
            continue;
        }
        delete_recursive(session, &join_remote(remote, name))?;
    }
    session.run(|ftp| ftp.rmdir(remote)).map_err(map_ftp_error)
}

/// Converts a `&Path` (an absolute path on the server) into the `/`-separated string that FTP
/// uses. Even if `\` gets mixed in via `PathBuf` on Windows, it is normalized to `/`, and an empty
/// path becomes root `/`.
///
/// # Calling convention
///
/// What is passed is **a server absolute path derived from `VirtualPath::fs_boundary_path()`**
/// (`/pub/example`), not a canonical URL (`ftp://user@host:21/pub/example`). This function only
/// aligns the separators, so even if a URL is passed it **turns into a plausible-looking server
/// path**. So a violation of the convention is detected and sounded by
/// [`debug_assert_server_path`] (see the module doc of that function for the background).
fn to_remote_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("FTP", &s);
    if s.is_empty() { "/".to_string() } else { s }
}

/// Builds the date-time argument of `MFMT` (`YYYYMMDDHHMMSS`, **UTC**) (#1828).
///
/// The time representation of RFC 3659 is fixed to GMT, and sending local time makes the server
/// write a shifted value. Sub-second parts cannot be represented, so they are truncated toward the
/// earlier second (the granularity of `MFMT` is seconds), before 1970 too: flipping the sign of
/// a truncated distance to the epoch sent 1969-12-31 23:59:59.5 as the next second (#3460, where
/// a copy started to carry such a time here).
fn to_mfmt_timestamp(mtime: std::time::SystemTime) -> Result<String, AppError> {
    let stamp =
        crate::infrastructure::filetime_utils::system_time_to_utc(mtime).ok_or_else(|| {
            AppError::Io(
                ErrorDetail::key("error-detail-timestamp-out-of-range")
                    .into_io(std::io::ErrorKind::InvalidInput),
            )
        })?;
    Ok(stamp.format("%Y%m%d%H%M%S").to_string())
}

/// Maps a failure of `MFMT` (#1828).
///
/// **Unsupported (500 / 502 / 504) becomes [`AppError::Unsupported`]**. `MFMT` is an optional
/// extension, and "this server cannot change the time" is not a failure of the route but an
/// absence of capability. The reply body does not ride on `Unsupported`, so it is left in the log
/// here for diagnosis. Anything else (550 insufficient permission, directory rejection, etc.) is
/// left to the ordinary mapping.
fn map_mfmt_error(remote: &str, error: FtpError) -> AppError {
    if let FtpError::UnexpectedResponse(resp) = &error
        && matches!(
            resp.status,
            Status::BadCommand | Status::NotImplemented | Status::NotImplementedParameter
        )
    {
        log::info!(
            "FTP MFMT is not supported by this server (path={remote}, status={:?}): {}",
            resp.status,
            String::from_utf8_lossy(&resp.body).trim()
        );
        return AppError::Unsupported;
    }
    map_ftp_error(error)
}

/// Joins a directory path and a child name with `/` (does not create duplicate slashes).
fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Returns the last element (display name) of a server path. The root `/` returns `/`.
fn base_name(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
    }
}

/// Returns the parent directory of a server path (for assembling the destination of `rename`, and
/// for `stat`).
fn parent_remote(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::exists_from_lookup;

    #[test]
    fn test_to_remote_path_normalizes_separators() {
        assert_eq!(to_remote_path(Path::new("/pub/files")), "/pub/files");
        assert_eq!(to_remote_path(Path::new(r"\pub\files")), "/pub/files");
        assert_eq!(to_remote_path(Path::new("")), "/");
    }

    /// Calling convention (#963): passing a canonical URL panics in debug builds. This is to detect
    /// here, rather than through a server error, the mix-up where a controller passed
    /// `to_path_buf()` instead of `fs_boundary_path()`. In release it only does `log::warn!` and
    /// continues.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a canonical URL was passed")]
    fn test_to_remote_path_rejects_canonical_url() {
        let _ = to_remote_path(Path::new("ftp://demo@test.rebex.net:21/pub"));
    }

    /// Declares that FTP can change only the modified time (`MFMT`) (#1828).
    ///
    /// Going back to `None` would close the whole date-time field of the dialog of #939, and the
    /// folder time preservation of #1486 would silently do nothing when the destination is FTP.
    /// Pinned together with the implementation (`update_modified_time`).
    #[test]
    fn test_timestamp_change_support_is_modified_only_for_ftp() {
        let provider = FtpProvider::new(
            Arc::new(TrustedCertsStore::with_path(std::path::PathBuf::from(
                "unused.json",
            ))),
            Duration::from_secs(1),
            Duration::from_secs(1),
        );
        assert_eq!(
            provider.timestamp_change_support(),
            TimestampSupport::ModifiedOnly
        );
    }

    /// An empty STOR on FTP truncates an existing file, so it must not declare exclusive creation
    /// (#2627). Making it `true` would enable checksum creation on FTP too, which could empty an
    /// existing file of the same name.
    #[test]
    fn ftp_does_not_declare_exclusive_create() {
        let provider = FtpProvider::new(
            Arc::new(TrustedCertsStore::with_path(std::path::PathBuf::from(
                "unused.json",
            ))),
            Duration::from_secs(1),
            Duration::from_secs(1),
        );
        assert!(!provider.supports_exclusive_create());
    }

    /// The `MFMT` date-time is **UTC** (the time representation of RFC 3659 is fixed to GMT).
    /// Sending local time makes the server write the shifted value as is — the server's reply is a
    /// successful 213, so **the shift is invisible at runtime**. Pinned here (#1828).
    #[test]
    fn test_to_mfmt_timestamp_is_utc() {
        // 2021-01-01T00:00:00Z.
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_609_459_200);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "20210101000000");
        // The epoch itself.
        assert_eq!(
            to_mfmt_timestamp(std::time::UNIX_EPOCH).unwrap(),
            "19700101000000"
        );
    }

    /// Sub-seconds are truncated (the granularity of `MFMT` is seconds). Rounding up would put in a
    /// time one second ahead.
    #[test]
    fn test_to_mfmt_timestamp_truncates_subseconds() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_609_459_200_999);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "20210101000000");
    }

    /// Times before the epoch can also be represented (`MFMT` has no lower bound; whether the
    /// server accepts it depends on the server).
    #[test]
    fn test_to_mfmt_timestamp_handles_pre_epoch() {
        let t = std::time::UNIX_EPOCH - std::time::Duration::from_secs(1);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "19691231235959");
        // A fraction before the epoch stays in its own second, not the next one (#3460).
        let t = std::time::UNIX_EPOCH - std::time::Duration::from_millis(500);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "19691231235959");
        let t = std::time::UNIX_EPOCH - std::time::Duration::from_millis(1_500);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "19691231235958");
    }

    /// A 500 / 502 / 504 from a server that does not support it is [`AppError::Unsupported`]
    /// (#1828).
    ///
    /// `MFMT` is an optional extension, so this is not a failure of the route but an absence of
    /// capability. Mixing it into [`AppError::Io`] like other 5xx would leave the caller unable to
    /// tell "the server does not support it".
    #[test]
    fn test_map_mfmt_error_reports_unsupported_for_unimplemented_command() {
        for status in [
            Status::BadCommand,
            Status::NotImplemented,
            Status::NotImplementedParameter,
        ] {
            let err = map_mfmt_error("/pub/a.txt", unexpected(status, "Command not understood"));
            assert!(
                matches!(err, AppError::Unsupported),
                "{status:?} should map to Unsupported, got {err:?}"
            );
        }
    }

    /// 550 gets the mapping as before (insufficient permission / does not exist). Servers that
    /// reject directories also come here.
    #[test]
    fn test_map_mfmt_error_keeps_ordinary_mapping_for_other_failures() {
        let err = map_mfmt_error(
            "/pub/a.txt",
            unexpected(Status::FileUnavailable, "Permission denied"),
        );
        assert!(matches!(err, AppError::PermissionDenied(_)), "{err:?}");
    }

    fn unexpected(status: Status, body: &str) -> FtpError {
        FtpError::UnexpectedResponse(suppaftp::types::Response::new(
            status,
            body.as_bytes().to_vec(),
        ))
    }

    #[test]
    fn test_join_remote_no_double_slash() {
        assert_eq!(join_remote("/", "a.txt"), "/a.txt");
        assert_eq!(join_remote("/pub", "a.txt"), "/pub/a.txt");
        assert_eq!(join_remote("/pub/", "a.txt"), "/pub/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/pub/files/a.txt"), "a.txt");
        assert_eq!(base_name("/pub"), "pub");
        assert_eq!(base_name("/"), "/");
        assert_eq!(base_name("/dir/"), "dir");
    }

    #[test]
    fn test_parent_remote() {
        assert_eq!(parent_remote("/pub/files/a.txt"), "/pub/files");
        assert_eq!(parent_remote("/pub"), "/");
        assert_eq!(parent_remote("/pub/files/"), "/pub");
        assert_eq!(parent_remote("/"), "/");
        assert_eq!(parent_remote("name"), "/");
    }

    #[test]
    fn test_parse_list_line_posix() {
        // The typical unix ls -l format can be parsed.
        let line = "-rw-r--r--   1 owner group        1024 Jan 01 12:00 hello.txt";
        let file = parse_list_line(line).expect("posix line should parse");
        assert_eq!(file.name(), "hello.txt");
        assert!(file.is_file());
        assert_eq!(file.size(), 1024);

        let dir_line = "drwxr-xr-x   2 owner group        4096 Jan 01 12:00 subdir";
        let dir = parse_list_line(dir_line).expect("posix dir line should parse");
        assert_eq!(dir.name(), "subdir");
        assert!(dir.is_directory());
    }

    #[test]
    fn test_parse_list_line_rejects_garbage() {
        assert!(parse_list_line("not a valid listing line !!!").is_none());
    }

    const POSIX_FILE: &str = "-rw-r--r--   1 owner group        1024 Jan 01 12:00 a.txt";
    const POSIX_DIR: &str = "drwxr-xr-x   2 owner group        4096 Jan 01 12:00 subdir";
    const GARBAGE: &str = "not a valid listing line !!!";

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_stat_from_listing_finds_the_target_among_posix_lines() {
        let item = stat_from_listing(lines(&[POSIX_DIR, POSIX_FILE]), "/pub", "/pub/a.txt")
            .expect("target is listed");
        assert_eq!(item.name, "a.txt");
        assert_eq!(item.path, PathBuf::from("/pub/a.txt"));
        assert!(!item.is_dir());
        assert_eq!(item.size, 1024);
    }

    /// If there is a matching line, `Ok` even when other lines cannot be parsed (the match takes
    /// priority).
    #[test]
    fn test_stat_from_listing_finds_the_target_even_when_other_lines_are_unparsable() {
        let item = stat_from_listing(lines(&[GARBAGE, POSIX_FILE, GARBAGE]), "/pub", "/pub/a.txt")
            .expect("target is listed");
        assert_eq!(item.path, PathBuf::from("/pub/a.txt"));
    }

    /// "Definitely does not exist" only when every line parsed and the name is absent (the
    /// previous contract).
    #[test]
    fn test_stat_from_listing_reports_not_found_only_when_every_line_parsed() {
        let err = stat_from_listing(lines(&[POSIX_DIR, POSIX_FILE]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        assert!(
            matches!(&err, AppError::PathNotFound(p) if p == "/pub/missing.txt"),
            "{err:?}"
        );
        assert!(!exists_from_lookup::<FileItem>(Err(err)).unwrap());
    }

    /// If even one line cannot be parsed, it does not fall to "does not exist" even when the name
    /// is absent (#2162). `PathNotFound` is the basis for the permanent deletion of the tag
    /// cleanup, so this also pins that `exists_from_lookup` raises it as `Err` as is.
    #[test]
    fn test_stat_from_listing_does_not_fold_unparsable_lines_into_not_found() {
        let err = stat_from_listing(lines(&[POSIX_DIR, GARBAGE]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        match &err {
            AppError::Io(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
                assert_eq!(
                    e.to_string(),
                    ErrorDetail::key_with(
                        "error-detail-existence-unconfirmed",
                        vec![
                            ("path", "/pub/missing.txt".to_string()),
                            ("parent", "/pub".to_string()),
                        ],
                    )
                    .to_string()
                );
            }
            other => panic!("expected Io, got {other:?}"),
        }
        assert!(exists_from_lookup::<FileItem>(Err(err)).is_err());
    }

    /// The leading summary `total N` of `ls -l` and blank lines are non-entry lines in a listing
    /// that has POSIX lines, so they are not counted as unparsable. Counting them would make the
    /// stat of an absent item always `Io` on busybox-like servers, and the cleanup would never take
    /// effect.
    #[test]
    fn test_stat_from_listing_ignores_ls_total_header_and_blank_lines() {
        let err = stat_from_listing(
            lines(&["total 3", "", "   ", POSIX_DIR, POSIX_FILE]),
            "/pub",
            "/pub/missing.txt",
        )
        .expect_err("target is not listed");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// On a server that returns only bare names, when an item that really exists named `total 12`
    /// is the only line, it is not thrown away as a summary line to give `PathNotFound` (PR#2167
    /// P2). A `total N` without POSIX lines cannot be told apart from an empty directory of
    /// `ls -l`, so it is "unknown".
    #[test]
    fn test_stat_from_listing_does_not_treat_a_lone_total_line_as_a_header() {
        for target in ["/pub/total 12", "/pub/missing.txt"] {
            let err = stat_from_listing(lines(&["total 12"]), "/pub", target)
                .expect_err("a bare name cannot be matched");
            assert!(matches!(err, AppError::Io(_)), "{target}: {err:?}");
            assert!(
                exists_from_lookup::<FileItem>(Err(err)).is_err(),
                "{target}"
            );
        }
    }

    /// A `total N` other than the first line is not a summary line but an unparsable line.
    #[test]
    fn test_stat_from_listing_counts_a_total_line_after_entries_as_unparsable() {
        let err = stat_from_listing(lines(&[POSIX_FILE, "total 12"]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        assert!(matches!(err, AppError::Io(_)), "{err:?}");
    }

    /// The leading `total N` of a listing that has only DOS-format lines is not confirmed as a
    /// summary line either (the summary of `ls -l` accompanies only the POSIX format).
    #[test]
    fn test_stat_from_listing_needs_a_posix_entry_to_accept_the_total_header() {
        let dos = "01-01-24  12:00PM                 1024 a.txt";
        assert!(parse_list_line(dos).is_some(), "fixture must parse as DOS");
        let err = stat_from_listing(lines(&["total 12", dos]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        assert!(matches!(err, AppError::Io(_)), "{err:?}");
    }

    #[test]
    fn test_is_ls_total_header() {
        assert!(is_ls_total_header("total 12"));
        assert!(is_ls_total_header("  total 0  "));
        // If digits do not follow, it may be a file name starting with `total`, so do not exclude
        // it.
        assert!(!is_ls_total_header("total"));
        assert!(!is_ls_total_header("total abc"));
        assert!(!is_ls_total_header("total 12 extra"));
        assert!(!is_ls_total_header(""));
        assert!(!is_ls_total_header(GARBAGE));
    }

    /// Record of the scripted mock. The command sequence of each connection (in received order).
    type Commands = Arc<std::sync::Mutex<Vec<Vec<String>>>>;

    /// Cleanup of the scripted mock. Ends the accept loop on drop.
    struct ScriptedServer {
        port: u16,
        commands: Commands,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl ScriptedServer {
        fn connections(&self) -> usize {
            self.commands.lock().unwrap().len()
        }

        fn commands_of(&self, connection: usize) -> Vec<String> {
            self.commands.lock().unwrap()[connection].clone()
        }
    }

    impl Drop for ScriptedServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    /// The script for one connection. For a STOR / RNTO / DELE whose name contains `broken`, it
    /// inserts a broken line `2x` before the completion reply. A STOR containing `aborted` is made
    /// to fail with a complete `426`.
    fn serve_connection(socket: std::net::TcpStream, commands: Commands, index: usize) {
        use std::io::{BufRead, BufReader};
        let _ = socket.set_nonblocking(false);
        let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
        let mut writer = socket.try_clone().unwrap();
        let mut reader = BufReader::new(socket);
        let mut data_listener: Option<std::net::TcpListener> = None;
        let _ = writer.write_all(b"220 ready\r\n");
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let text = line.trim_end().to_string();
            commands.lock().unwrap()[index].push(text.clone());
            let (verb, arg) = match text.split_once(' ') {
                Some((v, a)) => (v.to_ascii_uppercase(), a.to_string()),
                None => (text.to_ascii_uppercase(), String::new()),
            };
            let reply = match verb.as_str() {
                "USER" => "331 password\r\n".to_string(),
                "PASS" => "230 logged in\r\n".to_string(),
                "TYPE" => "200 ok\r\n".to_string(),
                "EPSV" => {
                    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let dport = listener.local_addr().unwrap().port();
                    data_listener = Some(listener);
                    format!("229 Entering Extended Passive Mode (|||{dport}|)\r\n")
                }
                "STOR" => {
                    let _ = writer.write_all(b"150 opening data connection\r\n");
                    if let Some(listener) = data_listener.take()
                        && let Ok((mut data, _)) = listener.accept()
                    {
                        let _ = data.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut sink = Vec::new();
                        let _ = data.read_to_end(&mut sink);
                    }
                    if arg.contains("broken") {
                        "2x\r\n226 ok\r\n".to_string()
                    } else if arg.contains("aborted") {
                        "426 aborted\r\n".to_string()
                    } else {
                        "226 ok\r\n".to_string()
                    }
                }
                "RNFR" => "350 ready\r\n".to_string(),
                "DELE" => {
                    if arg.contains("broken") {
                        "2x\r\n250 deleted\r\n".to_string()
                    } else {
                        "250 deleted\r\n".to_string()
                    }
                }
                "RNTO" => {
                    if arg.contains("broken") {
                        "2x\r\n250 ok\r\n".to_string()
                    } else {
                        "250 ok\r\n".to_string()
                    }
                }
                "MKD" => format!("257 \"{arg}\" created\r\n"),
                "QUIT" => {
                    let _ = writer.write_all(b"221 bye\r\n");
                    break;
                }
                _ => "200 ok\r\n".to_string(),
            };
            if writer.write_all(reply.as_bytes()).is_err() {
                break;
            }
        }
    }

    /// Starts a scripted mock that accepts connections one after another.
    fn scripted_server() -> ScriptedServer {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands: Commands = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let commands = commands.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut workers = Vec::new();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            let index = {
                                let mut guard = commands.lock().unwrap();
                                guard.push(Vec::new());
                                guard.len() - 1
                            };
                            let commands = commands.clone();
                            workers.push(std::thread::spawn(move || {
                                serve_connection(socket, commands, index)
                            }));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
                for worker in workers {
                    let _ = worker.join();
                }
            })
        };
        ScriptedServer {
            port,
            commands,
            stop,
            handle: Some(handle),
        }
    }

    fn mock_profile(port: u16) -> ConnectionProfile {
        ConnectionProfile {
            scheme: "ftp".to_string(),
            host: "127.0.0.1".to_string(),
            port: Some(port),
            username: Some("tester".to_string()),
            path: None,
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    fn mock_credential() -> Credential {
        Credential::UsernamePassword {
            username: "tester".to_string(),
            domain: None,
            password: "secret".to_string(),
        }
    }

    fn mock_provider(dir: &Path) -> FtpProvider {
        FtpProvider::new(
            Arc::new(TrustedCertsStore::with_path(dir.join("certs.json"))),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
    }

    fn mock_pool(
        server: &ScriptedServer,
        dir: &Path,
    ) -> crate::infrastructure::connection_filesystem::ConnectionPool<FtpProvider> {
        crate::infrastructure::connection_filesystem::ConnectionPool::with_config(
            mock_provider(dir),
            mock_profile(server.port),
            Some(mock_credential()),
            Duration::from_secs(5),
            4,
        )
    }

    fn assert_io_kind(result: Result<impl std::fmt::Debug, AppError>, kind: std::io::ErrorKind) {
        match result {
            Err(AppError::Io(e)) => assert_eq!(e.kind(), kind),
            other => panic!("expected Io({kind:?}), got {other:?}"),
        }
    }

    /// The session of a `create_file` where a broken line came before the completion reply does not
    /// return to the pool (#2908).
    ///
    /// Fails when: the broken session returns and the next MKD fails by reading the previous `226`.
    #[test]
    fn broken_reply_to_create_file_does_not_return_the_session_to_the_pool() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let pool = mock_pool(&server, dir.path());
        let provider = mock_provider(dir.path());

        let result =
            pool.with_session_write(|s| provider.create_file(s, Path::new("/"), "broken.txt"));
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        pool.with_session_write(|s| provider.create_dir(s, Path::new("/d")))
            .expect("MKD on the new connection succeeds");
        assert_eq!(server.connections(), 2);
    }

    /// The session of an RNTO where a broken line came before the completion reply also does not
    /// return to the pool (#2908).
    ///
    /// Fails when: the broken session returns and the next MKD fails by reading the previous `250`.
    #[test]
    fn broken_reply_to_rename_does_not_return_the_session_to_the_pool() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let pool = mock_pool(&server, dir.path());
        let provider = mock_provider(dir.path());

        let result =
            pool.with_session_write(|s| provider.rename(s, Path::new("/a.txt"), "broken.txt"));
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        pool.with_session_write(|s| provider.create_dir(s, Path::new("/d")))
            .expect("MKD on the new connection succeeds");
        assert_eq!(server.connections(), 2);
    }

    /// A complete failure reply (`426`) does not break the synchronization, so the session returns
    /// (#2908).
    ///
    /// Fails when: even `UnexpectedResponse` is treated as broken (the check is too broad and
    /// reconnects every time).
    #[test]
    fn complete_failure_reply_keeps_the_session() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let pool = mock_pool(&server, dir.path());
        let provider = mock_provider(dir.path());

        let result =
            pool.with_session_write(|s| provider.create_file(s, Path::new("/"), "aborted.txt"));
        assert!(result.is_err(), "426 is returned as a failure");
        pool.with_session_write(|s| provider.create_dir(s, Path::new("/d")))
            .expect("MKD on the same session succeeds");
        assert_eq!(server.connections(), 1);
    }

    /// No further commands are sent to a broken session (#2908).
    ///
    /// Fails when: `run` sends commands even on a broken session (MKD shows up in the server's
    /// command sequence).
    #[test]
    fn broken_session_sends_no_further_commands() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let provider = mock_provider(dir.path());
        let session = provider
            .connect(
                &mock_profile(server.port),
                Some(&mock_credential()),
                Duration::from_secs(5),
            )
            .expect("can connect to the mock");

        let result = provider.create_file(&session, Path::new("/"), "broken.txt");
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        assert!(!provider.is_reusable(&session));
        let result = provider.create_dir(&session, Path::new("/d"));
        assert_io_kind(result, std::io::ErrorKind::NotConnected);
        assert!(
            !server.commands_of(0).iter().any(|c| c.starts_with("MKD")),
            "MKD must not be sent to a broken session: {:?}",
            server.commands_of(0)
        );
    }

    /// A deletion whose `DELE` failed with a broken reply does not go on to LIST as a directory and
    /// returns the original error (#2908).
    ///
    /// Fails when: `delete_recursive` reads every `DELE` failure as "a directory" and overwrites
    /// the original cause with `run`'s `NotConnected` (treated as a disconnect).
    #[test]
    fn broken_reply_to_dele_returns_the_original_error() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let provider = mock_provider(dir.path());
        let session = provider
            .connect(
                &mock_profile(server.port),
                Some(&mock_credential()),
                Duration::from_secs(5),
            )
            .expect("can connect to the mock");

        let result = provider.delete_one(&session, Path::new("/broken.txt"));
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        assert!(!provider.is_reusable(&session));
        assert!(
            !server.commands_of(0).iter().any(|c| c.starts_with("LIST")),
            "must not go on to LIST on a broken session: {:?}",
            server.commands_of(0)
        );
    }
}
