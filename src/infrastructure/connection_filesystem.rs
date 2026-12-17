//! The common base of connection-type (non-HTTP) protocol file systems (#890).
//!
//! The **third base**, paired with the cloud bases (`RestCloudFileSystem<P>` /
//! `GraphFileSystem<P>`). It gathers the connection lifecycle of stateful connection-type
//! protocols (SFTP #539 / FTP #871) (establishment, pooling, reuse, disconnect detection +
//! reconnection, timeouts) into [`ConnectionPool`], and the bridge to `FileSystem` /
//! [`WritableFileSystem`] (streaming listing, `open_read`/`open_write`, count-based progress,
//! cancel) into [`ConnectionFileSystem`], and cuts out only the protocol-specific points into the
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) trait.
//!
//! Adding a new connection-type protocol boils down to "one [`ConnectionProvider`] implementation
//! + a scheme registration" (see `docs/dev/development/filesystem_requirements.md`).
//!
//! [`ConnectionProvider`]: crate::domain::connection_provider::ConnectionProvider
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem

pub mod pool;

#[cfg(test)]
pub(crate) mod mock;

pub use pool::ConnectionPool;

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::ConnectionProvider;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, EmptyDirRemoval, FileItem, FileSystem, ListingSink,
    NameEquivalence, ProgressInfo, TransferDest, TrashedItem, WritableFileSystem,
    exists_from_lookup,
};
use crate::domain::virtual_path::VirtualPath;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// The registration content that created a cached instance (#2877).
///
/// When the `register` of a connection holder re-registers the same endpoint and this equals the
/// previous one, it returns the instance already handed out instead of creating a new one. If it
/// were replaced and `retire`d, then even a reconnect that changes no credentials would make a
/// running job holding that instance hit `FileSystemRetired` at the next file and fall over
/// midway. The user name and the credentials (`None` if anonymous) decide the instance's
/// communication partner and privileges, so "is it the same registration" is decided by these two.
///
/// MEGA becomes a different session on every login, so it does not use this and decides only by
/// the login name (the key) (`MegaConnections::register`, #2885).
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    pub username: Option<String>,
    pub credential: Option<Credential>,
}

/// The value of a connection holder's cache: the instance to hand out, and the registration
/// content that created it.
pub type CachedFileSystem<F> = (Arc<F>, Registration);

/// The generic file system common to connection-type protocols. It delegates the protocol-specific
/// points to the [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider),
/// and single-handedly takes on unit operations through the connection pool, the count-based
/// progress / cancel loop, and the `FileSystem` / [`WritableFileSystem`] bridge.
pub struct ConnectionFileSystem<P: ConnectionProvider> {
    pool: ConnectionPool<P>,
}

impl<P: ConnectionProvider> ConnectionFileSystem<P> {
    /// Builds a file system from an already built connection pool.
    /// The pool connects lazily, so it does not connect yet at this point.
    pub fn new(pool: ConnectionPool<P>) -> Self {
        Self { pool }
    }

    /// Borrows the contained connection pool.
    pub fn pool(&self) -> &ConnectionPool<P> {
        &self.pool
    }

    /// Builds a [`ProgressInfo`] and passes it to the progress callback (count-based; bytes are 0).
    fn emit_progress(
        &self,
        callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        path: &Path,
        index: usize,
        total: usize,
    ) {
        if let Some(cb) = callback {
            cb(ProgressInfo {
                total_items: total,
                processed_items: index + 1,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: self.pool.provider().progress_name(path),
                byte_scope: ByteProgressScope::Item,
            });
        }
    }
}

/// Whether the user name of an address (`scheme://user@host/`) selects a saved connection whose
/// user name is `saved` (#3337).
///
/// An address without a user name (`address_user` empty) accepts the saved connection whatever its
/// user; otherwise the names must be equal (exact, case-sensitive). An anonymous saved connection
/// (`None`) is therefore only used by an address without a user name.
pub(crate) fn user_matches(address_user: &str, saved: Option<&str>) -> bool {
    address_user.is_empty() || saved == Some(address_user)
}

/// Picks the saved profile of `endpoint` for an address whose user name is `user` (see
/// [`user_matches`]). Shared by the SFTP / FTP / WebDAV holders (#3337).
///
/// `endpoint` is the holder's `endpoint_profile` without a user, and its rows are those that
/// [`ConnectionProfile::same_endpoint`] matches — the same definition `upsert_profile` uses to
/// replace rows, so whatever is counted here is collapsed by re-registering.
///
/// These holders keep **one credential per endpoint** (the user name is not in
/// [`ConnectionProfile::credential_key`]), so several rows for one endpoint — only possible by
/// editing the file by hand — are refused **before** the user name is looked at: narrowing to the
/// row of the address's user would still read the one credential, which may belong to another
/// user. They are refused as **not connected** ([`AppError::ConnectionNotRegistered`]), not as
/// `ConnectionAmbiguous`: that error tells the user to put the user name in the address, which
/// cannot choose a row here, while connecting again (the not-connected guidance, and the dialog
/// that the address bar opens for it) collapses the rows into one. A single row whose user does
/// not match is not connected either.
pub(crate) fn select_endpoint_profile(
    profiles: Vec<ConnectionProfile>,
    endpoint: &ConnectionProfile,
    user: &str,
) -> Result<ConnectionProfile, AppError> {
    let mut rows: Vec<ConnectionProfile> = profiles
        .into_iter()
        .filter(|p| p.same_endpoint(endpoint))
        .collect();
    match (rows.pop(), rows.is_empty()) {
        (Some(profile), true) if user_matches(user, profile.username.as_deref()) => Ok(profile),
        _ => Err(AppError::ConnectionNotRegistered(endpoint.endpoint_url())),
    }
}

fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.map(|t| t.load(Ordering::Relaxed)).unwrap_or(false)
}

// ─── FileSystem trait implementation ───────────────────────────────────────

impl<P: ConnectionProvider> FileSystem for ConnectionFileSystem<P> {
    /// Builds the SFTP / FTP(S) `VirtualPath` from the profile's scheme (#2714). The default port
    /// and scheme pair with each holder's `endpoint_profile` (the inverse mapping of `VirtualPath`
    /// → profile).
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        let profile = self.pool.profile();
        let port = profile.port;
        let user = profile.username.clone().unwrap_or_default();
        let path = path.to_string_lossy().into_owned();
        match profile.scheme.as_str() {
            "sftp" => Some(VirtualPath::Sftp {
                host: profile.host.clone(),
                port: port.unwrap_or(crate::infrastructure::sftp_filesystem::SFTP_DEFAULT_PORT),
                user,
                path,
            }),
            scheme @ ("ftp" | "ftps") => Some(VirtualPath::Ftp {
                host: profile.host.clone(),
                port: port.unwrap_or(crate::infrastructure::ftp_filesystem::FTP_DEFAULT_PORT),
                user,
                path,
                secure: scheme == "ftps",
            }),
            // WPD device (#1401). The host is the device name, and the path is the in-device path
            // (starting with `/`).
            "wpd" => Some(VirtualPath::Wpd {
                device: profile.host.clone(),
                path: if path.starts_with('/') {
                    path
                } else {
                    format!("/{path}")
                },
            }),
            _ => None,
        }
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        // Listing is an idempotent read → on a disconnect, a reconnect retry is allowed.
        let mut items = self
            .pool
            .with_session_read(|s| self.pool.provider().list_dir(s, path))?;
        self.pool.provider().finalize_listing(&mut items);
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.try_exists(path).unwrap_or(false)
    }

    /// A `stat` failure is not folded into "does not exist" (#2139). The provider maps to
    /// `PathNotFound` only SFTP's `NoSuchFile` and, among FTP's 550s, those matching an idiom for
    /// nonexistence and those where the parent's `LIST` parsed fully and the name is absent
    /// (`stat_from_listing`, #2162), so only those are `Ok(false)`. Connection refusal, a
    /// disconnect (not recovered even by one reconnect), permission, an indistinguishable 550, and
    /// a mix of unparsable `LIST` lines are raised as `Err` as they are, so that the tag cleanup
    /// does not count them as "no real entity" on a momentary drop.
    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        exists_from_lookup(
            self.pool
                .with_session_read(|s| self.pool.provider().stat(s, path)),
        )
    }

    /// Case sensitivity is a protocol-specific point, so the provider's declaration is exposed as
    /// is (#970).
    fn name_equivalence(&self) -> NameEquivalence {
        self.pool.provider().name_equivalence()
    }

    /// Checks whether spellings that differ only in case point to the same item, using the real
    /// spelling that the parent's listing returns (#2804).
    ///
    /// Even when the declaration is case-sensitive ([`NameEquivalence::Exact`]), SFTP / FTP servers
    /// on Windows hosts resolve spellings that differ only in case to the same item. `realpath`
    /// returns the spelling as input, so it cannot be used (measured with OpenSSH + drvfs). The
    /// parent is listed for each differing level, and the two are different things only when
    /// **both spellings appear as separate items**. If one of them does not appear although both
    /// resolve, the server folds case.
    ///
    /// If there is a level that differs even when case is ignored, it returns `false` without
    /// listing. A listing failure is raised as is — silently falling to `false` would proceed to an
    /// overwrite onto the source itself.
    ///
    /// With a provider that silently discards lines the listing could not read (FTP's `LIST`), the
    /// real spelling can be counted as "does not appear". That error falls to the "same item" side
    /// (= Skip without overwriting), not to the side that loses the source.
    ///
    /// The listing is paid for each colliding item and not remembered (a collision of spellings
    /// that differ only in case is rare, and what is remembered goes stale through other clients'
    /// changes). Folding a large folder into a destination that differs in case on a server that
    /// does not distinguish case lists the parent as many times as there are collisions below it.
    fn aliases_same_entry(&self, a: &Path, b: &Path) -> Result<bool, AppError> {
        aliases_by_listing(a, b, |parent| {
            self.pool
                .with_session_read(|s| self.pool.provider().list_dir(s, parent))
        })
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.pool
            .with_session_read(|s| self.pool.provider().stat(s, path))
    }

    /// Returns the real path (after symbolic link resolution) if the provider can return it, and
    /// the input as is if it cannot or cannot connect (#2805: so that an alias through a symbolic
    /// link is judged to be the source itself). Called only for colliding items
    /// (`copy_one_item`). It takes one round trip, so do not call it from the UI thread.
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        self.pool
            .with_session_read(|s| self.pool.provider().canonicalize(s, path))
            .ok()
            .flatten()
            .unwrap_or_else(|| path.to_path_buf())
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        // A transfer occupies one connection. On a healthy end, the lease returns the session to
        // the pool.
        let lease = self.pool.acquire_lease()?;
        self.pool.provider().open_read(lease, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    /// Invalidates the whole pool (#1593). From then on every operation through this FS becomes
    /// [`AppError::FileSystemRetired`]. See [`ConnectionPool::retire`] for details.
    fn retire(&self) {
        self.pool.retire();
    }
}

// ─── WritableFileSystem trait implementation ───────────────────────────────

impl<P: ConnectionProvider> WritableFileSystem for ConnectionFileSystem<P> {
    /// The joining is done here, and [`ConnectionProvider::create_dir`] is passed the full path as
    /// before (#1855). All connection-type protocols are path-based with `/` as the real
    /// separator, so even if the name were carried to the provider, each implementation would only
    /// join it again — SFTP's `mkdir` and FTP's `MKD` both take one path as the argument. Passing
    /// the name and the parent separately is needed only for **flat-id systems that can have a
    /// separator in a name**.
    ///
    /// [`ConnectionProvider::create_dir`]: crate::domain::connection_provider::ConnectionProvider::create_dir
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let target = crate::domain::fs_boundary_path::join_child(parent_path, name);
        self.pool
            .with_session_write(|s| self.pool.provider().create_dir(s, &target))
    }

    fn requires_create_before_write(&self) -> bool {
        self.pool.provider().requires_create_before_write()
    }

    fn supports_exclusive_create(&self) -> bool {
        self.pool.provider().supports_exclusive_create()
    }

    fn supports_native_transfer(&self) -> bool {
        self.pool.provider().supports_native_transfer()
    }

    fn needs_source_closed_before_write(&self) -> bool {
        self.pool.provider().needs_source_closed_before_write()
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        _owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.pool
            .with_session_write(|s| self.pool.provider().create_file(s, parent_path, base_name))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        self.pool
            .with_session_write(|s| self.pool.provider().rename(s, target, new_name))
    }

    fn remove_empty_dir(&self, path: &Path) -> Result<EmptyDirRemoval, AppError> {
        self.pool
            .with_session_write(|s| self.pool.provider().remove_empty_dir(s, path))
    }

    /// Forwards the provider's declaration (#3404).
    fn removes_empty_dirs(&self) -> bool {
        self.pool.provider().removes_empty_dirs()
    }

    /// Connection file systems (SFTP / FTP) have no Recycle Bin, and deletion is always permanent
    /// (#862).
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// The protocol has no Recycle Bin and deletion is permanent, so items can be set aside into
    /// the Virtual Trash (#1434).
    fn supports_virtual_trash(&self, _path: &Path) -> bool {
        true
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        // Connection file systems have no Recycle Bin (permanent deletion) → return an empty Vec
        // and treat it as irreversible (not subject to Undo).
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
            .1
            .map(|()| Vec::new())
    }

    /// Returns the results of what could be deleted even on failure (#1764). Items are deleted one
    /// at a time, so **even if it fails midway, everything up to that point is already deleted** —
    /// it is a permanent deletion, so if it were dropped from the history, `Z` would undo the
    /// unrelated previous operation while this stays unrestorable.
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        let mut deleted: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            let total = paths.len();
            for (i, path) in paths.iter().enumerate() {
                if is_cancelled(cancellation_token) {
                    return Err(AppError::OperationCancelled);
                }
                self.pool
                    .with_session_write(|s| self.pool.provider().delete_one(s, path))?;
                deleted.push(path.clone());
                self.emit_progress(progress_callback, path, i, total);
            }
            Ok(())
        })();
        (
            DeleteOutcome::without_material(paths, deleted, false, &result),
            result,
        )
    }

    /// An ordinary deletion is permanent from the start, so this is the same as
    /// [`Self::delete_items_partial`] (#1764).
    ///
    /// The default implementation delegates to the non-partial version and so **drops the partial
    /// results** — the fact that `Shift+Delete` deleted partway would not reach the history, and
    /// the immediately following `Z` would undo the unrelated previous operation. The gate on
    /// whether permanent deletion is declared is passed here just like the default.
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        if !self.supports_permanent_delete() {
            return (
                DeleteOutcome::none(),
                Err(crate::domain::file_system::unsupported_permanent_delete_err()),
            );
        }
        self.delete_items_partial(paths, names, owner, progress_callback, cancellation_token)
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            // The name to go by at the destination (#1479). `None` if it equals the source's name =
            // the request stays as before. The decision is gathered into `dest_rename_at` — if the
            // two-level `Option` were written out here, the comparison "`None` if the same as the
            // source" would be missing at this one place.
            let new_name = crate::domain::file_system::dest_rename_at(
                dest_names,
                i,
                &self.pool.provider().progress_name(src),
            );
            self.pool.with_session_write(|s| {
                self.pool
                    .provider()
                    .copy_one(s, src, dest, new_name.as_deref())
            })?;
            self.emit_progress(progress_callback, src, i, total);
        }
        // The actual destination (auto-rename on conflict) is not captured → empty Vec
        // (irreversible, not subject to Undo).
        Ok(Vec::new())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let total = srcs.len();
        for (i, src) in srcs.iter().enumerate() {
            if is_cancelled(cancellation_token) {
                return Err(AppError::OperationCancelled);
            }
            // The name to go by at the destination (#1479). Handled the same as copy.
            let new_name = crate::domain::file_system::dest_rename_at(
                dest_names,
                i,
                &self.pool.provider().progress_name(src),
            );
            self.pool.with_session_write(|s| {
                self.pool
                    .provider()
                    .move_one(s, src, dest, new_name.as_deref())
            })?;
            self.emit_progress(progress_callback, src, i, total);
        }
        Ok(Vec::new())
    }

    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
        // A duplicate ends in one provider call (a single COPY), so there is no place to look at
        // the flag midway (#2066).
        _cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        // It ends in one round trip, so there is no partial product. On success the destination, on
        // failure nothing was created.
        let res = self.pool.with_session_write(|s| {
            self.pool
                .provider()
                .copy_one(s, src, dest_dir, Some(new_name))
        });
        let made = res
            .is_ok()
            .then(|| crate::domain::fs_boundary_path::join_child(dest_dir, new_name));
        (made, res)
    }

    /// Rewrites only the modified time (`created` / `accessed` are swallowed).
    ///
    /// Whether it is accepted is decided by the provider's declaration
    /// ([`Self::timestamp_change_support`]). For a provider whose declaration is `None`, the
    /// default of [`ConnectionProvider::update_modified_time`] returns [`AppError::Unsupported`],
    /// so even if a call slips past the gatekeeper at the entry point it **does not silently count
    /// as a success** (#1828).
    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        match modified {
            Some(mtime) => self
                .pool
                .with_session_write(|s| self.pool.provider().update_modified_time(s, path, mtime)),
            None => Ok(()),
        }
    }

    /// Returns the provider's declaration as is for the range of timestamp changes supported
    /// (#1828).
    ///
    /// The mechanism differs for each connection-type protocol, so the common layer cannot decide
    /// it uniformly (the reason is in [`ConnectionProvider::timestamp_change_support`]).
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        self.pool.provider().timestamp_change_support()
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        // Connection file systems have no Windows attribute bits → ignore (the default).
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        // A transfer occupies one connection. On a healthy end, the lease returns the session to
        // the pool.
        let lease = self.pool.acquire_lease()?;
        self.pool.provider().open_write(
            lease,
            path,
            size_hint,
            progress_callback,
            cancellation_token,
        )
    }
}

/// The comparison behind `FileSystem::aliases_same_entry` for a server that may ignore case although it
/// does not say so. `list` returns the children of a folder, given with `/` separators. Shared with
/// WebDAV (#3404).
pub(crate) fn aliases_by_listing(
    a: &Path,
    b: &Path,
    list: impl Fn(&Path) -> Result<Vec<FileItem>, AppError>,
) -> Result<bool, AppError> {
    let split = |path: &Path| -> Vec<String> {
        NameEquivalence::Exact
            .key(path)
            .split('/')
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect()
    };
    let (ca, cb) = (split(a), split(b));
    let fold = NameEquivalence::IgnoreCase;
    if ca.len() != cb.len()
        || ca
            .iter()
            .zip(&cb)
            .any(|(x, y)| fold.name_key(x) != fold.name_key(y))
    {
        return Ok(false);
    }
    for (i, (x, y)) in ca.iter().zip(&cb).enumerate() {
        if x == y {
            continue;
        }
        // Look up the parent with the spelling of `a` (the server can resolve it — `a` really exists).
        let names = list(&PathBuf::from(format!("/{}", ca[..i].join("/"))))?;
        let listed = |n: &str| names.iter().any(|item| item.name == n);
        if listed(x) && listed(y) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{TimestampSupport, VecSink, collect_directory};
    use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
    use crate::infrastructure::connection_filesystem::mock::{MockConnectionProvider, MockRemote};
    use std::sync::atomic::AtomicBool;

    fn profile() -> crate::domain::connection_profile::ConnectionProfile {
        crate::domain::connection_profile::ConnectionProfile {
            scheme: "mock".to_string(),
            host: "host".to_string(),
            port: None,
            path: None,
            username: Some("u".to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    fn fs_with(remote: MockRemote) -> ConnectionFileSystem<MockConnectionProvider> {
        ConnectionFileSystem::new(ConnectionPool::new(
            MockConnectionProvider::new(remote),
            profile(),
            None,
        ))
    }

    /// The `Debug` of `Registration` (which also appears in `assert_eq!` failure messages) hides
    /// the password of the embedded credentials (#2888).
    #[test]
    fn test_registration_debug_redacts_password() {
        let reg = Registration {
            username: Some("alice".to_string()),
            credential: Some(Credential::UsernamePassword {
                username: "alice".to_string(),
                domain: None,
                password: "pw-secret".to_string(),
            }),
        };
        for out in [format!("{reg:?}"), format!("{reg:#?}")] {
            assert!(!out.contains("pw-secret"), "{out}");
            assert!(out.contains("alice"), "{out}");
        }
    }

    /// `canonicalize_path` uses the provider's real path, and returns the input as is when it
    /// cannot be resolved (`None`) or cannot connect.
    ///
    /// Fails when: the provider's result is not used, or a failure turns into an empty path or the
    /// like and different things get treated as identical.
    /// `ConnectionFileSystem` forwards the provider's `removes_empty_dirs` declaration (#3404); the
    /// mock provider declares `true`. Fails when: the forwarding is missing (the trait default
    /// `false` is returned).
    #[test]
    fn removes_empty_dirs_forwards_the_provider_declaration() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert!(WritableFileSystem::removes_empty_dirs(&fs));
    }

    #[test]
    fn canonicalize_path_uses_the_provider_and_falls_back_to_the_input() {
        let remote = MockRemote::with_dirs(&["/"]);
        let provider = MockConnectionProvider::new(remote.clone())
            .with_canonical("/link/a.txt", Some(PathBuf::from("/real/a.txt")))
            .with_canonical("/failed/a.txt", None);
        let fs = ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), None));

        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/real/a.txt"),
            "uses the real path the provider returned"
        );
        assert_eq!(
            fs.canonicalize_path(Path::new("/failed/a.txt")),
            PathBuf::from("/failed/a.txt"),
            "the input as is when it cannot be resolved (None)"
        );
        assert_eq!(
            fs.canonicalize_path(Path::new("/unregistered/a.txt")),
            PathBuf::from("/unregistered/a.txt"),
            "the input as is when unregistered too"
        );

        remote.refuse_connections();
        let provider = MockConnectionProvider::new(remote)
            .with_canonical("/link/a.txt", Some(PathBuf::from("/real/a.txt")));
        let fs = ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), None));
        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/link/a.txt"),
            "the input as is when it cannot connect either (it does not become an empty path)"
        );
    }

    /// Even if a session in the pool has dropped, `canonicalize_path` reconnects and returns the
    /// provider's real path (if a disconnect were folded into `Ok(None)`, it would not reconnect
    /// and would return the input as is).
    ///
    /// Fails when: a communication failure of the provider does not reach `with_session_read` as
    /// `Err`, and it neither reconnects nor retries.
    #[test]
    fn canonicalize_path_reconnects_after_a_dropped_session() {
        let remote = MockRemote::with_dirs(&["/"]);
        let provider = MockConnectionProvider::new(remote.clone())
            .with_canonical("/link/a.txt", Some(PathBuf::from("/real/a.txt")));
        let fs = ConnectionFileSystem::new(ConnectionPool::new(provider, profile(), None));
        fs.pool()
            .with_session_read(|s| {
                remote.kill_session(s);
                Ok(())
            })
            .unwrap();

        assert_eq!(
            fs.canonicalize_path(Path::new("/link/a.txt")),
            PathBuf::from("/real/a.txt"),
            "a dropped session reconnects and looks up the real path"
        );
    }

    /// The `item_location` of SFTP / FTP / FTPS, when passed through each holder's
    /// `endpoint_profile`, matches the profile used to build the FS (an identity that can resolve
    /// to the same destination after a restart). An unspecified port goes to each protocol's
    /// default, and an unsupported scheme gives `None`.
    #[test]
    fn item_location_matches_resolver_identity() {
        use crate::infrastructure::{ftp_filesystem, sftp_filesystem};
        let fs_of = |p: crate::domain::connection_profile::ConnectionProfile| {
            ConnectionFileSystem::new(ConnectionPool::new(
                MockConnectionProvider::new(MockRemote::with_dirs(&["/"])),
                p,
                None,
            ))
        };

        let sftp = sftp_filesystem::endpoint_profile("h", 2222, "alice");
        let loc = fs_of(sftp.clone())
            .item_location(Path::new("/home/alice/a.txt"))
            .unwrap();
        let VirtualPath::Sftp {
            host,
            port,
            user,
            path,
        } = loc
        else {
            panic!("sftp is VirtualPath::Sftp");
        };
        assert_eq!(sftp_filesystem::endpoint_profile(&host, port, &user), sftp);
        assert_eq!(path, "/home/alice/a.txt");

        for secure in [false, true] {
            let ftp = ftp_filesystem::endpoint_profile("h", 2121, "bob", secure);
            let loc = fs_of(ftp.clone())
                .item_location(Path::new("/pub/a.txt"))
                .unwrap();
            let VirtualPath::Ftp {
                host,
                port,
                user,
                path,
                secure: loc_secure,
            } = loc
            else {
                panic!("ftp/ftps is VirtualPath::Ftp");
            };
            assert_eq!(loc_secure, secure);
            assert_eq!(
                ftp_filesystem::endpoint_profile(&host, port, &user, loc_secure),
                ftp
            );
            assert_eq!(path, "/pub/a.txt");
        }

        // A profile with no port specified gets each protocol's default port.
        let mut no_port = sftp_filesystem::endpoint_profile("h", 1, "");
        no_port.port = None;
        assert!(matches!(
            fs_of(no_port.clone()).item_location(Path::new("/x")),
            Some(VirtualPath::Sftp { port: 22, ref user, .. }) if user.is_empty()
        ));
        let mut ftp_no_port = ftp_filesystem::endpoint_profile("h", 1, "u", true);
        ftp_no_port.port = None;
        assert!(matches!(
            fs_of(ftp_no_port).item_location(Path::new("/x")),
            Some(VirtualPath::Ftp {
                port: 21,
                secure: true,
                ..
            })
        ));

        // For WPD (#1401), the host is the device name and the path is the in-device path.
        let mut wpd = sftp.clone();
        wpd.scheme = "wpd".to_string();
        wpd.host = "Pixel 8 (2)".to_string();
        assert_eq!(
            fs_of(wpd).item_location(Path::new("/内部共有ストレージ/DCIM")),
            Some(VirtualPath::Wpd {
                device: "Pixel 8 (2)".to_string(),
                path: "/内部共有ストレージ/DCIM".to_string(),
            })
        );

        // An unsupported scheme (the test's "mock") does not denote a location.
        assert_eq!(
            fs_with(MockRemote::with_dirs(&["/"])).item_location(Path::new("/x")),
            None
        );
    }

    #[test]
    fn test_list_directory_streams_children() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"aaa");
        remote.put_dir("/sub");
        let fs = fs_with(remote);

        let mut sink = VecSink::default();
        fs.list_directory(Path::new("/"), &mut sink, None).unwrap();
        let mut names: Vec<_> = sink.items.iter().map(|i| i.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["a.txt", "sub"]);
    }

    /// #970: Connection-type protocols distinguish case by default. If this drifts, the collision
    /// detection of batch rename mistakes `readme.txt` → `README.TXT` for "itself".
    #[test]
    fn test_name_equivalence_follows_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert_eq!(fs.name_equivalence(), NameEquivalence::Exact);
    }

    /// The capability declaration passes straight through from the provider (#1828). A provider
    /// that has not declared it gives [`TimestampSupport::None`].
    #[test]
    fn test_timestamp_change_support_follows_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert_eq!(fs.timestamp_change_support(), TimestampSupport::None);
    }

    /// If a modified time reaches a provider that has not declared support, it **is made an
    /// error** (#1828).
    ///
    /// The entry points (the dialog of #939 / the folder time preservation of #1486) are guarded
    /// by the declaration, so normally it does not reach here. If this were `Ok(())`, a new route
    /// where the gatekeeper was forgotten would say "changed" without changing the value — the
    /// hardest kind of breakage to notice.
    #[test]
    fn test_update_timestamps_fails_when_provider_does_not_declare_support() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        let result = fs.update_timestamps(
            Path::new("/a.txt"),
            None,
            Some(std::time::UNIX_EPOCH),
            None,
            None,
        );
        assert!(matches!(result, Err(AppError::Unsupported)), "{result:?}");
    }

    /// A call that carries no modified time does nothing (connection file systems have no creation
    /// or access times). Even for an unsupported provider it is **not made an error** — there is
    /// simply nothing to write, which is not a failure.
    #[test]
    fn test_update_timestamps_without_modified_is_a_no_op() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        let result = fs.update_timestamps(
            Path::new("/a.txt"),
            Some(std::time::UNIX_EPOCH),
            None,
            Some(std::time::UNIX_EPOCH),
            None,
        );
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn test_list_directory_honors_precheck_cancel() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote);
        let cancel = AtomicBool::new(true);
        let mut sink = VecSink::default();
        let result = fs.list_directory(Path::new("/"), &mut sink, Some(&cancel));
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    #[test]
    fn test_exists_and_get_item() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        assert!(fs.exists(Path::new("/a.txt")));
        assert!(!fs.exists(Path::new("/missing")));
        let item = fs.get_item(Path::new("/a.txt")).unwrap();
        assert_eq!(item.name, "a.txt");
        assert_eq!(item.size, 5);
    }

    /// #2139: Only `PathNotFound` means "definitely does not exist".
    #[test]
    fn test_try_exists_reports_a_missing_path_as_false() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote);

        assert!(fs.try_exists(Path::new("/a.txt")).unwrap());
        assert!(!fs.try_exists(Path::new("/missing")).unwrap());
    }

    /// #2139: Being unable to connect (server down, momentary drop) is "unknown", not "does not
    /// exist". If the override were dropped and it went back to the default (`Ok(exists)`), it
    /// would become `Ok(false)` and the tag cleanup would count the `sftp://` key as having no real
    /// entity. The `bool` `exists` folds it into `false` as before.
    #[test]
    fn test_try_exists_propagates_a_connection_failure_and_exists_folds_it() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        remote.refuse_connections();
        let fs = fs_with(remote);

        let result = fs.try_exists(Path::new("/a.txt"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused),
            "a refusal is raised with its reason: {result:?}"
        );
        assert!(!fs.exists(Path::new("/a.txt")));
    }

    /// A variant of #2139: the branch where a live session drops and the pool's single reconnect is
    /// also refused (the `checkout` failure of the second round of `with_session_read`). It passes
    /// through a different place than the branch that cannot connect from the start, so it is
    /// pinned separately.
    #[test]
    fn test_try_exists_propagates_a_disconnect_that_does_not_recover() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"hello");
        let fs = fs_with(remote.clone());
        // Establish a connection, then kill that session, and refuse reconnection as well.
        fs.pool()
            .with_session_read(|s| {
                remote.kill_session(s);
                Ok(())
            })
            .unwrap();
        remote.refuse_connections();

        let result = fs.try_exists(Path::new("/a.txt"));
        assert!(
            matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused),
            "a reconnect failure is also raised with its reason: {result:?}"
        );
        assert!(!fs.exists(Path::new("/a.txt")));
    }

    #[test]
    fn test_open_read_streams_bytes() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/data.bin", b"payload-bytes");
        let fs = fs_with(remote);

        let mut reader = fs.open_read(Path::new("/data.bin")).unwrap();
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
        assert_eq!(buf, b"payload-bytes");
    }

    #[test]
    fn test_open_write_commits_bytes() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote.clone());

        {
            let mut writer = fs
                .open_write(Path::new("/out.txt"), None, None, None)
                .unwrap();
            writer.write_all(b"written").unwrap();
            writer.flush().unwrap();
        }
        assert_eq!(
            remote.read_file("/out.txt").as_deref(),
            Some(&b"written"[..])
        );
    }

    #[test]
    fn test_create_dir_and_file() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote.clone());

        fs.create_dir(Path::new("/"), "newdir", None).unwrap();
        assert!(fs.exists(Path::new("/newdir")));

        let created = fs.create_file(Path::new("/newdir"), "f.txt", None).unwrap();
        assert_eq!(created, PathBuf::from("/newdir/f.txt"));
        assert!(fs.exists(Path::new("/newdir/f.txt")));
    }

    /// The declaration is delegated to the provider. The default mock is false, and the mock of
    /// `with_exclusive_create` is true. It fails if the delegating override is removed (going back
    /// to the trait default of false) or a fixed value is returned. A provider that has declared it
    /// also makes `create_file` reject an existing file and leaves its contents unchanged.
    #[test]
    fn exclusive_create_is_delegated_to_the_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert!(!fs.supports_exclusive_create());

        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.txt", b"keep");
        let fs = ConnectionFileSystem::new(ConnectionPool::new(
            MockConnectionProvider::new(remote.clone()).with_exclusive_create(),
            profile(),
            None,
        ));
        assert!(fs.supports_exclusive_create());
        let err = fs.create_file(Path::new("/"), "a.txt", None).unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
        assert_eq!(remote.read_file("/a.txt").unwrap(), b"keep");
    }

    /// `needs_source_closed_before_write` is delegated to the provider (#2796). The default mock is
    /// false, and a mock that declares it is true. It fails if the delegating override is removed
    /// (going back to the trait default of false) or a fixed value is returned.
    #[test]
    fn needs_source_closed_before_write_is_delegated_to_the_provider() {
        let fs = fs_with(MockRemote::with_dirs(&["/"]));
        assert!(!fs.needs_source_closed_before_write());

        let fs = ConnectionFileSystem::new(ConnectionPool::new(
            MockConnectionProvider::new(MockRemote::with_dirs(&["/"]))
                .with_needs_source_closed_before_write(),
            profile(),
            None,
        ));
        assert!(fs.needs_source_closed_before_write());
    }

    #[test]
    fn test_rename() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/old.txt", b"x");
        let fs = fs_with(remote);

        fs.rename(Path::new("/old.txt"), "new.txt", None).unwrap();
        assert!(!fs.exists(Path::new("/old.txt")));
        assert!(fs.exists(Path::new("/new.txt")));
    }

    #[test]
    fn test_delete_items_reports_progress() {
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a", b"1");
        remote.put_file("/b", b"2");
        let fs = fs_with(remote);

        let seen = std::sync::Mutex::new(Vec::new());
        let cb = |p: ProgressInfo| seen.lock().unwrap().push(p.processed_items);
        let trashed = fs
            .delete_items(
                &[PathBuf::from("/a"), PathBuf::from("/b")],
                None,
                None,
                Some(&cb),
                None,
            )
            .unwrap();
        assert!(
            trashed.is_empty(),
            "connection file systems are irreversible (empty Vec)"
        );
        assert!(!fs.exists(Path::new("/a")));
        assert!(!fs.exists(Path::new("/b")));
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    }

    #[test]
    fn test_move_items_uses_native_rename() {
        let remote = MockRemote::with_dirs(&["/", "/dst"]);
        remote.put_file("/a.txt", b"data");
        let fs = fs_with(remote);

        let delegate = NoopJobUiDelegate;
        let mut conflict = ConflictResolver::new(&delegate, false);
        fs.move_items(
            &[PathBuf::from("/a.txt")],
            None,
            None,
            Path::new("/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
        assert!(!fs.exists(Path::new("/a.txt")));
        assert!(fs.exists(Path::new("/dst/a.txt")));
    }

    #[test]
    fn test_copy_items_duplicates_bytes() {
        let remote = MockRemote::with_dirs(&["/", "/dst"]);
        remote.put_file("/a.txt", b"data");
        let fs = fs_with(remote.clone());

        let delegate = NoopJobUiDelegate;
        let mut conflict = ConflictResolver::new(&delegate, false);
        fs.copy_items(
            &[PathBuf::from("/a.txt")],
            None,
            None,
            Path::new("/dst"),
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap();
        assert!(fs.exists(Path::new("/a.txt")), "the copy source remains");
        assert_eq!(
            remote.read_file("/dst/a.txt").as_deref(),
            Some(&b"data"[..])
        );
    }

    #[test]
    fn test_copy_items_cancel_before_first_item() {
        let remote = MockRemote::with_dirs(&["/", "/dst"]);
        remote.put_file("/a.txt", b"data");
        let fs = fs_with(remote);

        let cancel = AtomicBool::new(true);
        let delegate = NoopJobUiDelegate;
        let mut conflict = ConflictResolver::new(&delegate, false);
        let result = fs.copy_items(
            &[PathBuf::from("/a.txt")],
            None,
            None,
            Path::new("/dst"),
            None,
            &mut conflict,
            None,
            Some(&cancel),
        );
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    #[test]
    fn test_transfers_reuse_session_via_lease() {
        // P2: When the transfer of open_read ends, the session returns to the pool and is reused by
        // the next transfer.
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/a.bin", b"xy");
        let connects = remote.connect_count();
        let fs = fs_with(remote);

        for _ in 0..3 {
            let mut reader = fs.open_read(Path::new("/a.bin")).unwrap();
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut reader, &mut buf).unwrap();
            drop(reader); // The lease is dropped → the session is returned to the pool
        }
        // Only one connection for 3 transfers (reused through the lease return).
        assert_eq!(connects.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn test_as_writable_capability() {
        let remote = MockRemote::with_dirs(&["/"]);
        let fs = fs_with(remote);
        assert!(fs.as_writable().is_some());
    }

    #[test]
    fn test_collect_directory_helper_bridges() {
        // Listing also works through the generic helper of FileSystem (collect_directory).
        let remote = MockRemote::with_dirs(&["/"]);
        remote.put_file("/x", b"1");
        let fs = fs_with(remote);
        let items = collect_directory(&fs, Path::new("/")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "x");
    }

    /// `remove_empty_dir` (#2029) is delegated to the provider. An empty directory is removed, and
    /// its disappearance from the tree is confirmed through the listing.
    #[test]
    fn test_remove_empty_dir_removes_an_empty_directory() {
        let remote = MockRemote::with_dirs(&["/", "/empty"]);
        let fs = fs_with(remote);

        let outcome = fs
            .remove_empty_dir(Path::new("/empty"))
            .expect("an empty directory must be removable");
        assert_eq!(outcome, EmptyDirRemoval::Removed);

        let items = collect_directory(&fs, Path::new("/")).unwrap();
        assert!(!items.iter().any(|i| i.name == "empty"));
    }

    /// A directory with children is refused by `remove_empty_dir`, and the children remain (#2029).
    #[test]
    fn test_remove_empty_dir_refuses_a_directory_with_children() {
        let remote = MockRemote::with_dirs(&["/", "/sub"]);
        remote.put_file("/sub/a.txt", b"x");
        let fs = fs_with(remote);

        let result = fs.remove_empty_dir(Path::new("/sub"));
        assert!(
            result.is_err(),
            "a non-empty directory must not be removable"
        );
        assert!(fs.exists(Path::new("/sub/a.txt")), "the child was deleted");
    }

    /// On a server that does not distinguish case, spellings that differ only in case are judged to
    /// be the same item (#2804).
    /// Fails when: the judgment stays a string comparison of paths (they do not line up with the
    /// spelling as input, like `realpath`).
    #[test]
    fn aliases_same_entry_folds_case_on_insensitive_remote() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub"]);
        remote.put_file("/upload/sub/a.txt", b"self");
        remote.make_case_insensitive();
        let fs = fs_with(remote);

        assert!(
            fs.exists(Path::new("/upload/SUB/a.txt")),
            "premise: it resolves even with a different case"
        );
        assert!(
            fs.aliases_same_entry(
                Path::new("/upload/SUB/a.txt"),
                Path::new("/upload/sub/a.txt")
            )
            .unwrap()
        );
        // Even for spellings that do not really exist (neither appears in the listing), as long as
        // they resolve they are the same item.
        assert!(
            fs.aliases_same_entry(
                Path::new("/upload/SUB/A.TXT"),
                Path::new("/upload/Sub/a.txt")
            )
            .unwrap()
        );
    }

    /// On a server that distinguishes case, if two items that differ in case really exist, they are
    /// judged to be different things (#2804).
    /// Fails when: the judgment is merely a case-ignoring comparison and mistakes a different file
    /// that really exists for the source itself (silently skipping the overwrite the user asked
    /// for).
    #[test]
    fn aliases_same_entry_keeps_case_variants_apart_on_sensitive_remote() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub", "/upload/SUB"]);
        remote.put_file("/upload/sub/a.txt", b"lower");
        remote.put_file("/upload/SUB/a.txt", b"upper");
        let fs = fs_with(remote);

        assert!(
            !fs.aliases_same_entry(
                Path::new("/upload/SUB/a.txt"),
                Path::new("/upload/sub/a.txt")
            )
            .unwrap()
        );
        // Names that differ even when case is ignored are different things without needing to list.
        assert!(
            !fs.aliases_same_entry(
                Path::new("/upload/sub/a.txt"),
                Path::new("/upload/sub/b.txt")
            )
            .unwrap()
        );
    }

    /// Carries `src` to `dest_dir` with [Overwrite] and returns the kind of the result (a transfer
    /// within the same instance).
    fn copy_overwriting(
        fs: ConnectionFileSystem<MockConnectionProvider>,
        src: &str,
        dest_dir: &str,
    ) -> crate::application::job_manager::ItemOutcomeKind {
        use crate::application::job_manager::cross_fs_copy_items;
        use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
        use crate::tests::mocks::FixedChoiceDelegate;

        let fs: Arc<dyn FileSystem> = Arc::new(fs);
        let delegate = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&delegate, false);
        let progress = |_p: ProgressInfo| {};
        let (mut outcomes, _unfinished, result) = cross_fs_copy_items(
            vec![PathBuf::from(src)],
            None,
            None,
            fs.clone(),
            PathBuf::from(dest_dir),
            fs,
            &progress,
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        result.expect("the transfer itself must not fail");
        assert_eq!(outcomes.len(), 1);
        outcomes.remove(0).kind
    }

    /// On a server that does not distinguish case, even if the destination is opened with a
    /// spelling differing only in case and carried with [Overwrite], the collision partner is the
    /// source itself, so it is skipped (#2804). The `open_write` of a real server is
    /// CREATE|TRUNCATE, so proceeding to the overwrite would make the source 0 bytes before it is
    /// read, and a move would delete the source afterwards.
    /// Fails when: the "source itself" judgment of `copy_one_item` does not consult
    /// `aliases_same_entry`.
    #[test]
    fn copy_within_case_insensitive_remote_skips_the_source_itself() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub"]);
        remote.put_file("/upload/sub/a.txt", b"self");
        remote.make_case_insensitive();
        let kind = copy_overwriting(fs_with(remote.clone()), "/upload/sub/a.txt", "/upload/SUB");

        assert!(
            matches!(
                kind,
                crate::application::job_manager::ItemOutcomeKind::Skipped
            ),
            "Skipped is returned (so a move does not delete the source): {kind:?}"
        );
        assert_eq!(
            remote.read_file("/upload/sub/a.txt").as_deref(),
            Some(&b"self"[..])
        );
    }

    /// On a server that distinguishes case, an [Overwrite] onto a different file that differs only
    /// in case overwrites as before (#2804).
    /// Fails when: the source-itself judgment widens by ignoring case and skips the overwrite onto
    /// a different file.
    #[test]
    fn copy_within_case_sensitive_remote_overwrites_a_case_variant() {
        let remote = MockRemote::with_dirs(&["/", "/upload", "/upload/sub", "/upload/SUB"]);
        remote.put_file("/upload/sub/a.txt", b"lower");
        remote.put_file("/upload/SUB/a.txt", b"upper");
        let kind = copy_overwriting(fs_with(remote.clone()), "/upload/sub/a.txt", "/upload/SUB");

        assert!(
            !matches!(
                kind,
                crate::application::job_manager::ItemOutcomeKind::Skipped
            ),
            "it is a different file so it overwrites: {kind:?}"
        );
        assert_eq!(
            remote.read_file("/upload/SUB/a.txt").as_deref(),
            Some(&b"lower"[..])
        );
        assert_eq!(
            remote.read_file("/upload/sub/a.txt").as_deref(),
            Some(&b"lower"[..])
        );
    }

    fn endpoint(scheme: &str, port: u16, user: Option<&str>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: "host".to_string(),
            port: Some(port),
            path: None,
            username: user.map(str::to_string),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    /// #3337: One saved row is used by an address of its own user or without a user name, and not
    /// by another user's address.
    #[test]
    fn test_select_endpoint_profile_matches_the_user() {
        let profiles = || {
            vec![
                endpoint("sftp", 22, Some("alice")),
                endpoint("sftp", 2222, Some("carol")),
                // Another scheme on the same host and port is another endpoint.
                endpoint("ftp", 22, Some("dave")),
            ]
        };
        for user in ["alice", ""] {
            let alice =
                select_endpoint_profile(profiles(), &endpoint("sftp", 22, None), user).unwrap();
            assert_eq!(alice.username.as_deref(), Some("alice"), "user {user:?}");
        }
        assert!(matches!(
            select_endpoint_profile(profiles(), &endpoint("sftp", 22, None), "carol"),
            Err(AppError::ConnectionNotRegistered(_))
        ));
        let single =
            select_endpoint_profile(profiles(), &endpoint("sftp", 2222, None), "").unwrap();
        assert_eq!(single.username.as_deref(), Some("carol"));
        assert!(matches!(
            select_endpoint_profile(profiles(), &endpoint("sftp", 21, None), ""),
            Err(AppError::ConnectionNotRegistered(_))
        ));
        // An anonymous saved connection is only used by an address without a user name.
        assert!(!user_matches("bob", None));
        assert!(user_matches("", None));
    }

    /// #3337 (review): Several rows for one endpoint share its single credential, so they are
    /// refused whatever the address's user — narrowing to bob's row would read a credential that
    /// may be alice's. They are "not connected", whose guidance (connect again) collapses the rows,
    /// and not `ConnectionAmbiguous`, whose guidance (add the user name) cannot help here. Fails
    /// if the user name is matched before the rows are counted, or if the ambiguity error returns.
    #[test]
    fn test_select_endpoint_profile_refuses_several_rows_for_one_endpoint() {
        let profiles = || {
            vec![
                endpoint("sftp", 22, Some("alice")),
                endpoint("sftp", 22, Some("bob")),
            ]
        };
        for user in ["bob", "alice", "", "carol"] {
            assert!(
                matches!(
                    select_endpoint_profile(profiles(), &endpoint("sftp", 22, None), user),
                    Err(AppError::ConnectionNotRegistered(_))
                ),
                "user {user:?}"
            );
        }
    }

    /// #3337 (review): The rows are counted with `same_endpoint`, the definition `upsert_profile`
    /// replaces rows by, so a hand-edited row with a `path` — which re-registering would not
    /// remove — neither makes the endpoint ambiguous forever nor is used for it. Fails if the rows
    /// are counted by scheme, host and port alone.
    #[test]
    fn test_select_endpoint_profile_counts_rows_as_upsert_replaces_them() {
        let mut with_path = endpoint("sftp", 22, Some("bob"));
        with_path.path = Some("home".to_string());
        let profiles = vec![endpoint("sftp", 22, Some("alice")), with_path];
        let chosen = select_endpoint_profile(profiles, &endpoint("sftp", 22, None), "").unwrap();
        assert_eq!(chosen.username.as_deref(), Some("alice"));
        assert_eq!(chosen.path, None);
    }
}
