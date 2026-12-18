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
    Destination, UploadTarget, WpdReader, WpdWriter, create_replacing, is_fatal_device_error,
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

    /// Where a file write to `path` goes: the parent's ID and the object it replaces.
    fn existing_file(&self, session: &WpdSession, path: &Path) -> Result<Destination, AppError> {
        replaceable_existing(&self.cache, session, path)
    }
}

/// Where a file write to `path` goes: the parent's ID and the ID of the object it replaces (`None`
/// if the name is free).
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
///
/// **The record is held for the whole lookup**, so the parent and the replaced object come from
/// one state of it: the cache is shared by the device's sessions, and another one updating it in
/// between (a folder renamed and made again under its name) could pair the old folder's file with
/// the new folder; the upload would land in one and the deletion after the commit hit the other
/// (PR #3349 review).
///
/// Every recorded level of `path` is confirmed on the device first
/// ([`ObjectIdCache::resolve_current`], #3350): an ID survives a rename, so a folder renamed away
/// by another client would otherwise still be written into. That lookup also reads the final
/// object, so its kind needs no second read, and a dead ID (#3347) is dropped by it and the name
/// is looked up again.
pub(super) fn replaceable_existing(
    cache: &Mutex<ObjectIdCache>,
    source: &dyn ObjectSource,
    path: &Path,
) -> Result<Destination, AppError> {
    let mut record = lock(cache);
    let Some(resolved) = absent_is_none(record.resolve_current(source, path, false))? else {
        return destination(&mut record, source, path, None);
    };
    ensure_replaceable(kind_of(source, &resolved)?, path)?;
    destination(&mut record, source, path, Some(resolved.id))
}

/// The kind of a resolved object: from the lookup when it has it (it always does for a path below
/// a storage), else one read.
fn kind_of(source: &dyn ObjectSource, resolved: &Resolved) -> Result<WpdObjectKind, AppError> {
    match resolved.kind {
        Some(kind) => Ok(kind),
        None => Ok(source.object(&resolved.id)?.kind),
    }
}

/// [`replaceable_existing`] looked up on the device without the record (the lookup again after a
/// dead ID, also when setting aside finds one).
pub(super) fn fresh_replaceable(
    cache: &Mutex<ObjectIdCache>,
    source: &dyn ObjectSource,
    path: &Path,
) -> Result<Destination, AppError> {
    let mut record = lock(cache);
    let replaces = match absent_is_none(record.resolve_fresh(source, path))? {
        Some(fresh) => {
            ensure_replaceable(kind_of(source, &fresh)?, path)?;
            Some(fresh.id)
        }
        None => None,
    };
    destination(&mut record, source, path, replaces)
}

/// The ID of the folder a new folder `path` is made in, or `AlreadyExists` when the name is taken.
/// The recorded levels are confirmed on the device first ([`ObjectIdCache::resolve_current`],
/// #3350), under one hold of the record, so the folder is the one now under the parent path.
fn new_dir_parent(
    cache: &Mutex<ObjectIdCache>,
    source: &dyn ObjectSource,
    path: &Path,
) -> Result<String, AppError> {
    let (parent, _) = WpdProvider::split(path)?;
    let mut record = lock(cache);
    if absent_is_none(record.resolve_current(source, path, true))?.is_some() {
        return Err(AppError::AlreadyExists(path.to_string_lossy().into_owned()));
    }
    Ok(record.resolve(source, &parent)?.id)
}

/// Pairs `replaces` with the parent's ID from the same record (after a fresh walk, which has just
/// recorded the parent, this answers without another round trip).
fn destination(
    record: &mut ObjectIdCache,
    source: &dyn ObjectSource,
    path: &Path,
    replaces: Option<String>,
) -> Result<Destination, AppError> {
    let (parent, _) = WpdProvider::split(path)?;
    Ok(Destination {
        parent_id: record.resolve(source, &parent)?.id,
        replaces,
    })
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
fn ensure_replaceable(kind: WpdObjectKind, path: &Path) -> Result<(), AppError> {
    if kind.is_container() {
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
        let parent_id = new_dir_parent(&self.cache, session, path)?;
        let id = session.create_folder(&parent_id, &name)?;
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
        let new_id = match self.existing_file(session, &path)? {
            // A replacement creates in the folder its lookup paired with the old object (the
            // deletion after the commit must hit the same folder, PR #3349 review).
            Destination {
                parent_id,
                replaces: Some(old),
            } => create_replacing(session, &self.cache, &path, base_name, &old, parent_id)?,
            // Nothing is deleted: create in the parent the lookup just confirmed.
            Destination {
                parent_id,
                replaces: None,
            } => session.begin_upload(&parent_id, base_name, 0)?.commit()?,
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

    /// Has a real `remove_empty_dir` primitive (#3404).
    fn removes_empty_dirs(&self) -> bool {
        true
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
        // The parent's ID comes with the file's from one lookup (`existing_file`): a fresh lookup
        // after a dead ID (#3347) finds a folder the phone made again under the same name, and the
        // write goes into it through its current ID (PR #3349 review).
        let looked_up = self.existing_file(lease.get(), path);
        let Destination {
            parent_id,
            replaces,
        } = discard_if_fatal(self, &mut lease, looked_up)?;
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

        /// The phone renames `d` to `d-old` and makes a new `d` (ID `d2`) holding `children`.
        fn rename_folder_and_make_new(&self, children: Vec<WpdObject>) {
            let mut nodes = self.0.borrow_mut();
            let storage = nodes.get_mut("s").unwrap();
            storage[0].name = "d-old".into();
            storage.push(named("d2", "d", WpdObjectKind::Folder));
            nodes.insert("d2".into(), children);
        }

        /// The phone replaces the contents of `d`.
        fn set_folder(&self, children: Vec<WpdObject>) {
            self.0.borrow_mut().insert("d".into(), children);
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
        /// The object with its parent ID = the ID whose child list holds it.
        fn object(&self, id: &str) -> Result<WpdObject, AppError> {
            self.0
                .borrow()
                .iter()
                .find_map(|(parent, list)| {
                    list.iter().find(|o| o.id == id).map(|o| WpdObject {
                        parent_id: Some(parent.clone()),
                        ..o.clone()
                    })
                })
                .ok_or_else(|| AppError::PathNotFound(id.to_string()))
        }
    }

    fn named(id: &str, name: &str, kind: WpdObjectKind) -> WpdObject {
        WpdObject {
            id: id.into(),
            name: name.into(),
            kind,
            size: 0,
            modified: None,
            parent_id: None,
        }
    }

    const FILE: &str = "/S/d/a.txt";

    /// The listing cached `a.txt` as `old` (the folder is recorded as enumerated).
    fn listed(phone: &Phone) -> Mutex<ObjectIdCache> {
        let mut cache = ObjectIdCache::default();
        cache.resolve(phone, Path::new(FILE)).unwrap();
        Mutex::new(cache)
    }

    fn lookup(cache: &Mutex<ObjectIdCache>, phone: &Phone) -> Result<Destination, AppError> {
        replaceable_existing(cache, phone, Path::new(FILE))
    }

    fn at(parent: &str, replaces: Option<&str>) -> Destination {
        Destination {
            parent_id: parent.into(),
            replaces: replaces.map(String::from),
        }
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
        assert_eq!(lookup(&cache, &phone).unwrap(), at("d", Some("new")));
        // The fresh ID is recorded: the next lookup answers from the record.
        let again = cache
            .lock()
            .unwrap()
            .resolve(&phone, Path::new(FILE))
            .unwrap();
        assert_eq!(again.id, "new");
    }

    /// The phone made the folder again under its name, with the file in it: the fresh lookup
    /// pairs the new file with the new folder's ID, and records that folder (PR #3349 review).
    ///
    /// **Fails when**: the parent comes from the dead record — the upload would then go to a
    /// folder that no longer exists.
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
        assert_eq!(lookup(&cache, &phone).unwrap(), at("d2", Some("new")));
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
        assert_eq!(lookup(&cache, &phone).unwrap(), at("d", None));
    }

    /// A source that asserts the shared record is held at every device question.
    struct Watching<'a> {
        phone: &'a Phone,
        cache: &'a Mutex<ObjectIdCache>,
        asked: std::cell::Cell<usize>,
    }

    impl ObjectSource for Watching<'_> {
        fn device_name(&self) -> String {
            self.phone.device_name()
        }
        fn children(&self, parent_id: &str) -> Result<Vec<WpdObject>, AppError> {
            self.asked.set(self.asked.get() + 1);
            assert!(self.cache.try_lock().is_err(), "the record was released");
            self.phone.children(parent_id)
        }
        fn object(&self, id: &str) -> Result<WpdObject, AppError> {
            self.asked.set(self.asked.get() + 1);
            assert!(self.cache.try_lock().is_err(), "the record was released");
            self.phone.object(id)
        }
    }

    /// The parent and the replaced object are taken under one hold of the shared record: no other
    /// session can update it between the two (a folder renamed and made again in between would
    /// pair the old folder's file with the new folder, and the deletion after the commit would hit
    /// the other folder; PR #3349 review).
    ///
    /// **Fails when**: the record is released anywhere inside the lookup, including while the
    /// device is asked about the object.
    #[test]
    fn existing_file_holds_the_record_through_the_lookup() {
        let phone = Phone::new();
        let cache = listed(&phone);
        // Dead cached ID, so the confirming read fails and the name is enumerated again.
        phone.set_folder(vec![named("new", "a.txt", WpdObjectKind::File)]);
        let watching = Watching {
            phone: &phone,
            cache: &cache,
            asked: std::cell::Cell::new(0),
        };
        let found = replaceable_existing(&cache, &watching, Path::new(FILE)).unwrap();
        assert_eq!(found, at("d", Some("new")));
        // Reads of the storage, of `d` and of the dead `old`, then the enumeration of `d`; the
        // parent then comes from the record without another question.
        assert_eq!(watching.asked.get(), 4);
    }

    /// The phone renamed the destination folder and made a new one under the name (the ID
    /// survives a rename, so no lookup of the recorded one fails, #3350). The write goes to the
    /// folder now under the path, never the renamed one.
    ///
    /// **Fails when**: the recorded folder is used unconfirmed (`parent_id` stays `d`, and the
    /// renamed folder's file is the one replaced).
    #[test]
    fn existing_file_goes_to_the_folder_now_under_the_path() {
        let phone = Phone::new();
        let cache = listed(&phone);
        phone.rename_folder_and_make_new(vec![named("new", "a.txt", WpdObjectKind::File)]);
        assert_eq!(lookup(&cache, &phone).unwrap(), at("d2", Some("new")));
        // The new folder has no such file: a new one is made in it.
        let phone = Phone::new();
        let cache = listed(&phone);
        phone.rename_folder_and_make_new(Vec::new());
        assert_eq!(lookup(&cache, &phone).unwrap(), at("d2", None));
    }

    /// A folder made by `create_dir` goes into the folder now under the parent path, and the
    /// taken-name check looks at that folder.
    ///
    /// **Fails when**: the renamed folder's ID is returned as the parent, or a name taken only in
    /// the renamed folder answers `AlreadyExists`.
    #[test]
    fn create_dir_goes_to_the_folder_now_under_the_path() {
        let phone = Phone::new();
        let cache = listed(&phone);
        let sub = Path::new("/S/d/sub");
        assert_eq!(new_dir_parent(&cache, &phone, sub).unwrap(), "d");
        // `d` is renamed away and a new `d` is made, which already holds a `sub`.
        phone.rename_folder_and_make_new(vec![named("sub1", "sub", WpdObjectKind::Folder)]);
        let err = new_dir_parent(&cache, &phone, sub).unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
        // The new `d` is empty: the folder is made in it, not in the renamed one.
        let phone = Phone::new();
        let cache = listed(&phone);
        phone.rename_folder_and_make_new(Vec::new());
        assert_eq!(new_dir_parent(&cache, &phone, sub).unwrap(), "d2");
    }

    /// A folder name added on the phone after the parent was enumerated is not reported free
    /// (MTP could hold two folders of one name).
    ///
    /// **Fails when**: `create_dir` answers the taken name from the record of the parent's
    /// listing.
    #[test]
    fn create_dir_refuses_a_name_taken_after_the_listing() {
        let phone = Phone::new();
        let cache = listed(&phone);
        phone.set_folder(vec![
            named("old", "a.txt", WpdObjectKind::File),
            named("sub1", "sub", WpdObjectKind::Folder),
        ]);
        let err = new_dir_parent(&cache, &phone, Path::new("/S/d/sub")).unwrap_err();
        assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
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
            let err = ensure_replaceable(kind, path).unwrap_err();
            assert!(
                matches!(err, AppError::AlreadyExists(_)),
                "{kind:?}: {err:?}"
            );
        }
        assert!(ensure_replaceable(WpdObjectKind::File, path).is_ok());
    }
}
