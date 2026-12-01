//! The WPD (MTP/PTP) provider (#1401). It implements the [`ConnectionProvider`] of the connection
//! file system foundation (#890) with the WPD COM API.
//!
//! One provider = one device. A session is an opened `IPortableDevice` ([`WpdSession`]), and no
//! credentials are used. A path inside the device is looked up to an object ID with
//! [`ObjectIdCache`] (how IDs are looked up and how stale IDs are handled are in
//! [`super::object_tree`]).
//!
//! # Why native transfer is not opted into
//!
//! WPD's `Copy` / `Move` (`IPortableDeviceContent::Copy`/`Move`) are supported by few devices, and
//! Android's MTP does not accept them. With the default (`false`) kept, copy/move within the same
//! device is also left to the common layer's cross-file-system streaming (copy = download +
//! upload, move = copy + delete).
//!
//! In streaming within the same device, calling `begin_upload` or the set-aside rename of an
//! overwrite while the source's download is still open is refused with `ERROR_BUSY`. So
//! [`needs_source_closed_before_write`](ConnectionProvider::needs_source_closed_before_write) is
//! set to `true`, and the common layer is made to read the source through into a temporary file and
//! close it before writing (#2796).

use super::com::WpdSession;
use super::object_tree::{
    ObjectIdCache, ObjectSource, Resolved, WpdObject, WpdObjectKind, segments,
};
use super::transfer::{
    UploadTarget, WpdReader, WpdWriter, finish_replacement, is_fatal_device_error, set_aside,
    undo_replacement,
};
use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{EmptyDirRemoval, FileItem, FileType};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The scheme name of `wpd://`.
pub const WPD_SCHEME: &str = "wpd";

/// The WPD implementation of [`ConnectionProvider`] (for one device).
pub(crate) struct WpdProvider {
    /// The PnP ID of the device to open.
    pnp_id: String,
    /// The device name for the user (for error messages).
    display_name: String,
    /// Path → object ID. Shared by the sessions (several opened on the same device).
    cache: Arc<Mutex<ObjectIdCache>>,
}

impl WpdProvider {
    pub(crate) fn new(pnp_id: String, display_name: String) -> Self {
        Self {
            pnp_id,
            display_name,
            cache: Arc::new(Mutex::new(ObjectIdCache::default())),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, ObjectIdCache> {
        // Poisoning only means "panicked in the middle of a resolution", and the record is a table
        // of ID mappings, so it may keep being used.
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn resolve(&self, session: &WpdSession, path: &Path) -> Result<Resolved, AppError> {
        self.cache().resolve(session, path)
    }

    /// Runs `op` with the ID of `path`. If the cached ID is stale and gives `PathNotFound`, looks
    /// it up again and redoes it exactly once (an operation that failed because of absence caused
    /// nothing, so it may be repeated even for a write).
    fn with_object<T>(
        &self,
        session: &WpdSession,
        path: &Path,
        op: impl Fn(&str) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let resolved = self.resolve(session, path)?;
        match op(&resolved.id) {
            Err(AppError::PathNotFound(_)) if resolved.from_cache => {
                let fresh = self.cache().resolve_fresh(session, path)?;
                op(&fresh.id)
            }
            other => other,
        }
    }

    /// Splits into the parent path and the last name. The root cannot be split (a storage cannot be
    /// created).
    fn split(path: &Path) -> Result<(PathBuf, String), AppError> {
        let mut segs = segments(path);
        let name = segs
            .pop()
            .ok_or_else(|| AppError::InvalidPath(path.to_string_lossy().into_owned().into()))?;
        Ok((PathBuf::from(device_path(&segs)), name))
    }

    /// Nothing can be created directly under the root (the row of storages).
    fn ensure_inside_storage(parent: &Path) -> Result<(), AppError> {
        if segments(parent).is_empty() {
            return Err(AppError::Unsupported);
        }
        Ok(())
    }

    /// The ID of an existing object of the same name (`None` if there is none).
    fn existing(&self, session: &WpdSession, path: &Path) -> Result<Option<String>, AppError> {
        match self.resolve(session, path) {
            Ok(r) => Ok(Some(r.id)),
            Err(AppError::PathNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The ID of an existing object that may be replaced by a file (`None` if there is none).
    fn existing_file(&self, session: &WpdSession, path: &Path) -> Result<Option<String>, AppError> {
        replaceable_existing(&self.cache, session, |id| session.object(id), path)
    }
}

/// The ID of the object a file write to `path` replaces (`None` if the name is free).
///
/// Replacement is "commit the new file, then delete the old one", and the deletion is recursive.
/// If the same name is a folder, the folder would be deleted **together with its contents** after
/// the file is written (SFTP and local fail and stop at the point where a directory is opened for
/// writing). The kind is checked before writing, and it stops.
///
/// A cached ID whose object was deleted on the phone after the listing answers `PathNotFound`
/// (#3347). As in `with_object`, the name is then looked up again once: gone means the name is
/// free (a new file is written), and an object made again under the name (the phone replaced the
/// file) is the one replaced. Passing the dead ID on would fail the overwrite with "not found".
fn replaceable_existing(
    cache: &Mutex<ObjectIdCache>,
    source: &dyn ObjectSource,
    object: impl Fn(&str) -> Result<WpdObject, AppError>,
    path: &Path,
) -> Result<Option<String>, AppError> {
    let resolved = absent_is_none(lock(cache).resolve(source, path))?;
    let Some(resolved) = resolved else {
        return Ok(None);
    };
    match object(&resolved.id) {
        Err(AppError::PathNotFound(_)) if resolved.from_cache => {
            fresh_replaceable(cache, source, object, path)
        }
        found => {
            ensure_replaceable(&found?, path)?;
            Ok(Some(resolved.id))
        }
    }
}

/// [`replaceable_existing`] looked up on the device without the record (the lookup again after a
/// dead ID). It also records the IDs met on the way, the parent's included.
pub(super) fn fresh_replaceable(
    cache: &Mutex<ObjectIdCache>,
    source: &dyn ObjectSource,
    object: impl Fn(&str) -> Result<WpdObject, AppError>,
    path: &Path,
) -> Result<Option<String>, AppError> {
    let fresh = absent_is_none(lock(cache).resolve_fresh(source, path))?;
    let Some(fresh) = fresh else {
        return Ok(None);
    };
    ensure_replaceable(&object(&fresh.id)?, path)?;
    Ok(Some(fresh.id))
}

/// The ID of the parent of `path`, from the record when it holds it.
pub(super) fn recorded_parent_id(
    cache: &Mutex<ObjectIdCache>,
    source: &dyn ObjectSource,
    path: &Path,
) -> Result<String, AppError> {
    let (parent, _) = WpdProvider::split(path)?;
    Ok(lock(cache).resolve(source, &parent)?.id)
}

fn lock(cache: &Mutex<ObjectIdCache>) -> std::sync::MutexGuard<'_, ObjectIdCache> {
    cache.lock().unwrap_or_else(|p| p.into_inner())
}

/// Absence as `None`, for a lookup that asks whether a name is taken.
fn absent_is_none(result: Result<Resolved, AppError>) -> Result<Option<Resolved>, AppError> {
    match result {
        Ok(r) => Ok(Some(r)),
        Err(AppError::PathNotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Passes `result` through; on an error for which the provider's
/// [`is_fatal_disconnect`](ConnectionProvider::is_fatal_disconnect) holds, poisons `lease` first so
/// that the broken session is discarded instead of going back to the pool (#3331). A transfer's
/// start does not go through the pool's read retry, so this is the only place its session can be
/// let go.
fn discard_if_fatal<P: ConnectionProvider, S: Send, T>(
    provider: &P,
    lease: &mut SessionLease<S>,
    result: Result<T, AppError>,
) -> Result<T, AppError> {
    if let Err(e) = &result
        && provider.is_fatal_disconnect(e)
    {
        lease.poison();
    }
    result
}

/// Whether the object may be replaced by writing a file (a folder or storage may not).
fn ensure_replaceable(existing: &WpdObject, path: &Path) -> Result<(), AppError> {
    if existing.kind.is_container() {
        return Err(AppError::AlreadyExists(path.to_string_lossy().into_owned()));
    }
    Ok(())
}

/// Builds an in-device path of the form `/a/b` from a sequence of names (the same notation as the
/// `FileItem::path` of a listing).
fn device_path(segs: &[String]) -> String {
    format!("/{}", segs.join("/"))
}

fn to_file_item(parent: &Path, object: &WpdObject) -> FileItem {
    let mut segs = segments(parent);
    segs.push(object.name.clone());
    let file_type = if object.kind.is_container() {
        FileType::Directory
    } else {
        FileType::File
    };
    FileItem::new(
        object.name.clone(),
        PathBuf::from(device_path(&segs)),
        file_type,
        object.size,
        object.modified,
        0,
    )
}

impl ConnectionProvider for WpdProvider {
    type Session = WpdSession;

    /// The device accepts requests only one at a time, and refuses starting a write or a rename
    /// while a download is still open with `ERROR_BUSY` (#2796).
    fn needs_source_closed_before_write(&self) -> bool {
        true
    }

    fn scheme(&self) -> &str {
        WPD_SCHEME
    }

    fn default_port(&self) -> u16 {
        0
    }

    /// Opens the device. The profile and credentials are not used (the device is determined by the
    /// PnP ID).
    ///
    /// When it cannot be opened, the absence family (a PnP ID after unplugging) is steered to
    /// [`AppError::DeviceNotConnected`] — returned as `PathNotFound`, `try_exists` would assert
    /// "that place does not exist". Occupied or unresponsive (`ERROR_BUSY` etc.) becomes
    /// [`AppError::DeviceUnresponsive`] (#2760. The mapping is in `WpdSession::open`).
    ///
    /// Once opened, the path → ID record is discarded. There is no guarantee that an MTP object
    /// handle is kept across sessions (Android reassigns them on every connection), and an ID from
    /// before unplugging and replugging can point to **a different object that really exists**. In
    /// that case the operation succeeds, and the `PathNotFound` signal to look up again does not
    /// come. After unplugging and replugging, the old session becomes a disconnection error and the
    /// pool opens a new one, so this place is always passed through.
    fn connect(
        &self,
        _profile: &ConnectionProfile,
        _credential: Option<&Credential>,
        _timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        let session = WpdSession::open(&self.pnp_id, &self.display_name)?;
        self.cache().clear();
        Ok(session)
    }

    /// A read on a jammed device, or one the driver gave up waiting for
    /// ([`AppError::DeviceUnresponsive`], #3331 / #3330), also discards the session and reopens
    /// once, like a disconnection.
    ///
    /// Reopening does not clear the jam itself (measured on a real device, wpd.md §7), so the
    /// error returned after the second round is still the guidance. But the dead session must not
    /// stay in the pool: after the user replugs as the guidance says, a kept session could keep
    /// answering `ERROR_DEVICE_UNREACHABLE`, and the pool would never reopen (nor clear the path →
    /// ID record, see [`Self::connect`]). If the cable was pulled, the reopening fails and
    /// [`AppError::DeviceNotConnected`] wins over this guidance (wpd.md §3.1).
    fn is_fatal_disconnect(&self, error: &AppError) -> bool {
        is_fatal_device_error(error)
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        // A listing is always enumerated again and the record is replaced (changes on the device
        // side are picked up with F5).
        let fetch = |id: &str| session.children(id);
        let children = self.with_object(session, path, fetch)?;
        self.cache().record_children(path, &children);
        // Items whose names cannot be read are not listed (`WpdObjectKind::Unreadable`. The ID
        // appears instead of the name).
        Ok(children
            .iter()
            .filter(|c| c.kind != WpdObjectKind::Unreadable)
            .map(|c| to_file_item(path, c))
            .collect())
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        let segs = segments(path);
        if segs.is_empty() {
            return Ok(FileItem::new(
                "/".to_string(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
        let object = self.with_object(session, path, |id| session.object(id))?;
        let (parent, _) = Self::split(path)?;
        Ok(to_file_item(&parent, &object))
    }

    fn create_dir(&self, session: &Self::Session, path: &Path) -> Result<PathBuf, AppError> {
        let (parent, name) = Self::split(path)?;
        Self::ensure_inside_storage(&parent)?;
        if self.existing(session, path)?.is_some() {
            return Err(AppError::AlreadyExists(path.to_string_lossy().into_owned()));
        }
        let id = self.with_object(session, &parent, |pid| session.create_folder(pid, &name))?;
        self.cache().insert(path, id);
        Ok(path.to_path_buf())
    }

    /// Creates an empty file. If one exists, replaces it with an empty one (the same as the
    /// `create_file` of the other connection file systems).
    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        Self::ensure_inside_storage(parent)?;
        let mut segs = segments(parent);
        segs.push(base_name.to_string());
        let path = PathBuf::from(device_path(&segs));
        let replaces = self.existing_file(session, &path)?;
        // Replacement follows the same order as an overwrite (the module doc of `transfer`): set
        // the old one aside, then create, and delete the set-aside copy once committed. On failure,
        // the set-aside copy is returned to its original name.
        let replacement = match &replaces {
            Some(old) => {
                // The parent's ID is taken by `with_object` below, which looks a dead one up
                // again by itself, so the one `set_aside` may refresh is not needed here.
                let mut parent_id = String::new();
                let r = set_aside(session, &self.cache, &path, old, base_name, &mut parent_id)?;
                self.cache().invalidate(&path);
                r
            }
            None => None,
        };
        let created = self.with_object(session, parent, |pid| {
            session.begin_upload(pid, base_name, 0)?.commit()
        });
        let new_id = match created {
            Ok(id) => {
                if let Some(r) = replacement {
                    finish_replacement(session, r);
                }
                id
            }
            Err(e) => {
                if let Some(r) = replacement {
                    undo_replacement(session, r, base_name, &self.cache, &path);
                }
                return Err(e);
            }
        };
        self.cache().insert(&path, new_id);
        Ok(path)
    }

    fn rename(
        &self,
        session: &Self::Session,
        target: &Path,
        new_name: &str,
    ) -> Result<(), AppError> {
        let (parent, _) = Self::split(target)?;
        let mut segs = segments(&parent);
        segs.push(new_name.to_string());
        let renamed = PathBuf::from(device_path(&segs));
        // MTP can create objects of the same name side by side, so leaving it to the device would
        // make two with the same name, of which only one can be looked up by path. As with
        // `create_dir`, it is stopped beforehand.
        if renamed != target && self.existing(session, &renamed)?.is_some() {
            return Err(AppError::AlreadyExists(
                renamed.to_string_lossy().into_owned(),
            ));
        }
        let id = self.with_object(session, target, |id| {
            session.rename(id, new_name).map(|()| id.to_string())
        })?;
        let mut cache = self.cache();
        cache.invalidate(target);
        cache.insert(&renamed, id);
        Ok(())
    }

    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError> {
        if segments(path).len() <= 1 {
            // A storage itself cannot be deleted.
            return Err(AppError::Unsupported);
        }
        self.with_object(session, path, |id| session.delete(id))?;
        self.cache().invalidate(path);
        Ok(())
    }

    /// Nothing is deleted if there is even one child (the contract of
    /// `WritableFileSystem::remove_empty_dir`).
    fn remove_empty_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        if segments(path).len() <= 1 {
            return Err(AppError::Unsupported);
        }
        self.with_object(session, path, |id| {
            if !session.children(id)?.is_empty() {
                return Err(AppError::Io(
                    ErrorDetail::key_with(
                        "error-detail-folder-not-empty",
                        vec![("path", path.to_string_lossy().into_owned())],
                    )
                    .into_io(io::ErrorKind::DirectoryNotEmpty),
                ));
            }
            session.delete_single(id)
        })?;
        self.cache().invalidate(path);
        Ok(EmptyDirRemoval::Removed)
    }

    /// A failed start does not retry (a transfer's lease has no second round); a session that
    /// failed with a disconnection or a jam is discarded instead of going back to the pool
    /// ([`discard_if_fatal`], #3331). The next transfer's lease comes from the pool's `checkout`:
    /// another idle session if there is one (it may have died at the same time), and a new
    /// connection only when none is idle (#3335).
    fn open_read(
        &self,
        mut lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let download = {
            let session = lease.get();
            self.with_object(session, path, |id| session.open_download(id))
        };
        let download = discard_if_fatal(self, &mut lease, download)?;
        Ok(Box::new(WpdReader::new(download, lease)))
    }

    fn open_write(
        &self,
        mut lease: SessionLease<Self::Session>,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let (parent, name) = Self::split(path)?;
        Self::ensure_inside_storage(&parent)?;
        // The lookups before the write are reads: a jammed or lost session is not returned to
        // the pool (#3331).
        //
        // The file is looked up before the parent's ID is taken: a fresh lookup after a dead ID
        // (#3347) also records the parent again, so a folder the phone made again under the same
        // name is written into through its current ID, not the dead one (PR #3349 review).
        let looked_up = {
            let session = lease.get();
            self.existing_file(session, path).and_then(|replaces| {
                let parent_id = self.with_object(session, &parent, |id| Ok(id.to_string()))?;
                Ok((parent_id, replaces))
            })
        };
        let (parent_id, replaces) = discard_if_fatal(self, &mut lease, looked_up)?;
        let target = UploadTarget {
            path: path.to_path_buf(),
            parent_id,
            name,
            replaces,
        };
        let writer = WpdWriter::new(
            lease,
            target,
            size_hint,
            self.cache.clone(),
            progress_callback,
            cancellation_token,
        )?;
        Ok(Box::new(writer))
    }

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // Folders first, then ascending by name (ignoring case). The same as the other connection
        // file systems.
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::wpd_filesystem::object_tree::WpdObjectKind;

    fn object(kind: WpdObjectKind) -> WpdObject {
        WpdObject {
            id: "o1".into(),
            name: "Camera".into(),
            kind,
            size: 0,
            modified: None,
        }
    }

    /// A jammed read discards the session and reopens once, like a disconnection (#3331): a kept
    /// dead session would answer the same after the user replugs. Busy is not a disconnection.
    #[test]
    fn jammed_device_discards_the_session() {
        let provider = WpdProvider::new("pnp".into(), "Pixel 8".into());
        assert!(provider.is_fatal_disconnect(&AppError::DeviceUnresponsive("Pixel 8".into())));
        assert!(
            provider
                .is_fatal_disconnect(&AppError::Io(io::Error::from(io::ErrorKind::NotConnected)))
        );
        assert!(!provider.is_fatal_disconnect(&AppError::DeviceBusy("Pixel 8".into())));
        assert!(!provider.is_fatal_disconnect(&AppError::PathNotFound("x".into())));
    }

    /// A transfer that fails to start on a jammed or lost device does not return its session to
    /// the pool; any other failure (busy, absent) does (#3331, PR review).
    #[test]
    fn failed_transfer_start_discards_only_a_broken_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let provider = WpdProvider::new("pnp".into(), "Pixel 8".into());
        let cases = [
            (AppError::DeviceUnresponsive("Pixel 8".into()), 0),
            (
                AppError::Io(io::Error::from(io::ErrorKind::NotConnected)),
                0,
            ),
            (AppError::DeviceBusy("Pixel 8".into()), 1),
            (AppError::PathNotFound("x".into()), 1),
        ];
        for (error, returned) in cases {
            let released = Arc::new(AtomicUsize::new(0));
            let counter = released.clone();
            let mut lease = SessionLease::new(
                (),
                Box::new(move |_| {
                    counter.fetch_add(1, Ordering::SeqCst);
                }),
            );
            let label = format!("{error:?}");
            let result: Result<(), AppError> = discard_if_fatal(&provider, &mut lease, Err(error));
            assert!(result.is_err());
            drop(lease);
            assert_eq!(released.load(Ordering::SeqCst), returned, "{label}");
        }
        let mut lease = SessionLease::new((), Box::new(|_| {}));
        assert_eq!(discard_if_fatal(&provider, &mut lease, Ok(7)).unwrap(), 7);
    }

    /// A device tree the tests change "on the phone": parent ID → children. An ID no longer in
    /// any listing answers `PathNotFound`, as a deleted MTP object handle does (#3345).
    struct Phone(std::cell::RefCell<std::collections::HashMap<String, Vec<WpdObject>>>);

    impl Phone {
        /// `/S/d/a.txt` is the file `old`.
        fn new() -> Self {
            let mut nodes = std::collections::HashMap::new();
            nodes.insert(
                super::super::object_tree::ROOT_ID.to_string(),
                vec![named("s", "S", WpdObjectKind::Storage)],
            );
            nodes.insert("s".into(), vec![named("d", "d", WpdObjectKind::Folder)]);
            nodes.insert("d".into(), vec![named("old", "a.txt", WpdObjectKind::File)]);
            Self(std::cell::RefCell::new(nodes))
        }

        /// The phone replaces the contents of `d`.
        fn set_folder(&self, children: Vec<WpdObject>) {
            self.0.borrow_mut().insert("d".into(), children);
        }

        fn object(&self, id: &str) -> Result<WpdObject, AppError> {
            self.0
                .borrow()
                .values()
                .flatten()
                .find(|o| o.id == id)
                .cloned()
                .ok_or_else(|| AppError::PathNotFound(id.to_string()))
        }
    }

    impl ObjectSource for Phone {
        fn device_name(&self) -> String {
            "Phone".into()
        }
        fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError> {
            self.0
                .borrow()
                .get(parent_id)
                .cloned()
                .ok_or_else(|| AppError::PathNotFound(parent_id.to_string()))
        }
    }

    fn named(id: &str, name: &str, kind: WpdObjectKind) -> WpdObject {
        WpdObject {
            id: id.into(),
            name: name.into(),
            kind,
            size: 0,
            modified: None,
        }
    }

    const FILE: &str = "/S/d/a.txt";

    /// The listing cached `a.txt` as `old` (the folder is recorded as enumerated).
    fn listed(phone: &Phone) -> Mutex<ObjectIdCache> {
        let mut cache = ObjectIdCache::default();
        cache.resolve(phone, Path::new(FILE)).unwrap();
        Mutex::new(cache)
    }

    fn lookup(cache: &Mutex<ObjectIdCache>, phone: &Phone) -> Result<Option<String>, AppError> {
        replaceable_existing(cache, phone, |id| phone.object(id), Path::new(FILE))
    }

    /// A file the phone replaced after the listing (the cached ID is dead, the name is back under
    /// a new ID) is looked up again, and the current object is the one replaced (#3347).
    ///
    /// **Fails when**: the dead cached ID is returned, or its `PathNotFound` fails the overwrite.
    #[test]
    fn existing_file_looks_up_a_stale_id_again() {
        let phone = Phone::new();
        let cache = listed(&phone);
        phone.set_folder(vec![named("new", "a.txt", WpdObjectKind::File)]);
        assert_eq!(lookup(&cache, &phone).unwrap().as_deref(), Some("new"));
        // The fresh ID is recorded: the next lookup answers from the record.
        let again = cache
            .lock()
            .unwrap()
            .resolve(&phone, Path::new(FILE))
            .unwrap();
        assert_eq!(again.id, "new");
    }

    /// The phone made the folder again under its name, with the file in it: the fresh lookup
    /// finds the new file and records the new folder's ID, which `open_write` takes as the parent
    /// after the file lookup (PR #3349 review).
    ///
    /// **Fails when**: the fresh lookup leaves the dead folder ID in the record — the upload would
    /// then go to a folder that no longer exists.
    #[test]
    fn fresh_lookup_records_the_parent_made_again() {
        let phone = Phone::new();
        let cache = listed(&phone);
        {
            let mut nodes = phone.0.borrow_mut();
            nodes.remove("d");
            nodes.insert("s".into(), vec![named("d2", "d", WpdObjectKind::Folder)]);
            nodes.insert(
                "d2".into(),
                vec![named("new", "a.txt", WpdObjectKind::File)],
            );
        }
        assert_eq!(lookup(&cache, &phone).unwrap().as_deref(), Some("new"));
        let parent = cache
            .lock()
            .unwrap()
            .resolve(&phone, Path::new("/S/d"))
            .unwrap();
        assert_eq!(parent.id, "d2");
    }

    /// A file the phone deleted after the listing leaves the name free: the write creates a new
    /// file (#3347).
    ///
    /// **Fails when**: the `PathNotFound` of the dead cached ID, or of the fresh lookup, is
    /// returned instead of `None`.
    #[test]
    fn existing_file_treats_a_name_deleted_elsewhere_as_free() {
        let phone = Phone::new();
        let cache = listed(&phone);
        phone.set_folder(Vec::new());
        assert_eq!(lookup(&cache, &phone).unwrap(), None);
    }

    /// The kind is checked on the object found by the fresh lookup: a folder the phone made under
    /// the name is not replaced by a file (its contents would be deleted with it).
    ///
    /// **Fails when**: the check is skipped on the fresh object, or made on the dead cached one.
    #[test]
    fn existing_file_checks_the_kind_of_the_current_object() {
        let phone = Phone::new();
        let cache = listed(&phone);
        phone.set_folder(vec![named("dir", "a.txt", WpdObjectKind::Folder)]);
        let err = lookup(&cache, &phone).unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
    }

    /// If the same name is a folder (or storage), it is not replaced by a file. Replacement
    /// recursively deletes the old side after committing, so letting it through would permanently
    /// delete the folder together with its contents.
    #[test]
    fn folder_is_not_replaceable_by_file() {
        let path = Path::new("/S/DCIM/Camera");
        for kind in [WpdObjectKind::Folder, WpdObjectKind::Storage] {
            let err = ensure_replaceable(&object(kind), path).unwrap_err();
            assert!(
                matches!(err, AppError::AlreadyExists(_)),
                "{kind:?}: {err:?}"
            );
        }
        assert!(ensure_replaceable(&object(WpdObjectKind::File), path).is_ok());
    }
}
