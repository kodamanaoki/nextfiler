//! Bridges the transfer streams of WPD to the synchronous `Read` / `Write` (#1401).
//!
//! # A write is committed by `flush`
//!
//! A WPD object declares its size at creation, and is committed with `Commit` after the data has
//! been written through. The common layer always calls `flush` after a transfer, so it commits
//! there and returns the device-side error. **If it is dropped without `flush`, it does not
//! commit** (cancellation or a mid-way failure. The opposite of FTP's `FtpWriter`, which tries to
//! commit even on drop) — committing would only produce a half-baked object with less data than
//! declared, or end with the device refusing, and the user gains nothing.
//!
//! A write whose size is unknown (`size_hint = None`, the export route) is first accumulated in a
//! temporary file, and sent after the length is settled at the time of `flush`.
//!
//! # An overwrite sets the old one aside before writing
//!
//! MTP has no operation to "replace the contents of an existing object". Moreover, some devices
//! **do not let the same name be created twice in the same folder** (measured on a real machine,
//! A208SH = Android's MTP: starting to create under the same name makes the data write refused
//! with `E_FAIL`, and only the original file remains). So an overwrite ([`Replacement`]) goes in
//! this order:
//!
//! 1. Rename the old object to a set-aside name ([`aside_name`]) — **nothing is deleted up to
//!    here**
//! 2. Write and commit under the vacated original name
//! 3. Delete the set-aside one
//!
//! If 2 fails or is canceled, the set-aside name is returned to the original (the original file
//! remains under its original name). If the set-aside copy cannot be deleted in 3, only a warning
//! log is left and success is returned (the new contents are committed under the correct name).
//!
//! If the device does not accept the rename of 1 (`Unsupported`), it is regarded as a device that
//! allows the same name, and falls back to the conventional "create under the same name, commit,
//! then delete the old one" ([`Replacement::Alongside`]). On either route, the original file is
//! never deleted before the new contents are committed.

use super::com::{WpdDownload, WpdSession, WpdUpload};
use super::object_tree::ObjectIdCache;
use super::provider::{fresh_replaceable, replaceable_existing};
use crate::domain::connection_provider::{SessionLease, is_disconnect_io_error};
use crate::domain::error::{AppError, ErrorDetail};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A download (`open_read`). Returns the session to the pool when reading finishes or on drop.
pub(crate) struct WpdReader {
    download: WpdDownload,
    lease: SessionLease<WpdSession>,
}

impl WpdReader {
    pub(crate) fn new(download: WpdDownload, lease: SessionLease<WpdSession>) -> Self {
        Self { download, lease }
    }
}

impl Read for WpdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.download.read(buf).inspect_err(|e| {
            if e.kind() == ErrorKind::NotConnected {
                // The session of an unplugged device is not returned to the pool.
                self.lease.poison();
            }
        })
    }
}

/// The device-side operations an upload needs (implemented by [`WpdSession`]; tests use a fake).
pub(crate) trait UploadDevice: Send + 'static {
    type Upload: UploadStream;
    fn begin_upload(
        &self,
        parent_id: &str,
        name: &str,
        size: u64,
    ) -> Result<Self::Upload, AppError>;
    fn delete(&self, object_id: &str) -> Result<(), AppError>;
    fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError>;
    /// Looks `path` up again on the device, without the record, as a target a file may replace.
    /// Used when the old object's ID turned out to be dead while setting it aside (#3347).
    fn look_up_again(
        &self,
        cache: &Mutex<ObjectIdCache>,
        path: &Path,
    ) -> Result<Destination, AppError>;
    /// Where a write to `path` goes now, with every recorded level confirmed on the device (#3350).
    /// Used when a spooled write is sent: the destination from open time may be long gone.
    fn look_up_current(
        &self,
        cache: &Mutex<ObjectIdCache>,
        path: &Path,
    ) -> Result<Destination, AppError>;
}

/// Where a file write goes, as one lookup found it. The pair never mixes two states of the record:
/// the upload and the replaced object must be in the same folder (PR #3349 review).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    /// The parent folder's current ID. The phone may have made the folder itself again under its
    /// name, and the upload must go there, not to a dead ID taken before.
    pub parent_id: String,
    /// `None` if the name is free, the ID of the object under it otherwise (a folder is refused).
    pub replaces: Option<String>,
}

/// Whether a device error means the session itself is broken (disconnected, or jammed so that the
/// driver gave up waiting). Such a session must not go back to the pool (#3331).
pub(crate) fn is_fatal_device_error(error: &AppError) -> bool {
    is_disconnect_io_error(error) || matches!(error, AppError::DeviceUnresponsive(_))
}

/// The name to which the old one is temporarily set aside during an overwrite. So as not to
/// collide with other names in the same folder, the process ID is added to the original name (even
/// if it remains after a crash, the original can be told from the name).
pub(crate) fn aside_name(name: &str) -> String {
    format!("{name}.nextfiler-{}.bak", std::process::id())
}

/// How an overwrite is handling the old object (module doc).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Replacement {
    /// The old one has been renamed to the set-aside name. Deleted once committed, and returned to
    /// its original name on failure.
    Aside(String),
    /// A device that cannot rename. Create under the same name, commit, then delete the old one.
    Alongside(String),
}

/// The first stage of an overwrite: renames the old object `old_id` to the set-aside name. On a
/// device that does not accept renaming, returns [`Replacement::Alongside`] (any other failure is
/// returned as it is, and nothing is changed).
///
/// A rename that answers `PathNotFound` means the old object vanished in the moment after it was
/// looked up (deleted on the phone, #3347) — or not: the per-property result of the rename goes
/// through the same mapping, so a device refusing the name property with `ERROR_NOT_FOUND` looks
/// the same while the old object is still there. So the name `path` is looked up again on the
/// device ([`UploadDevice::look_up_again`]):
///
/// - free → `None`: nothing to replace, the file is written as a new one;
/// - still the same object → the rename's error (writing beside it would leave two of one name);
/// - another object (the phone made the file again meanwhile) → that one is set aside instead,
///   once (PR #3349 review: writing as new would duplicate the name, or be refused).
///
/// After a lookup, `parent_id` is set to the parent's current ID (the upload that follows writes
/// there). A failure of the lookup itself (a disconnection) is returned as it is.
pub(crate) fn set_aside<S: UploadDevice + ?Sized>(
    device: &S,
    cache: &Mutex<ObjectIdCache>,
    path: &Path,
    old_id: &str,
    name: &str,
    parent_id: &mut String,
) -> Result<Option<Replacement>, AppError> {
    match rename_aside(device, old_id, name) {
        Err(e @ AppError::PathNotFound(_)) => {
            let again = device.look_up_again(cache, path)?;
            *parent_id = again.parent_id;
            match again.replaces {
                None => Ok(None),
                Some(id) if id == old_id => Err(e),
                Some(id) => rename_aside(device, &id, name).map(Some),
            }
        }
        other => other.map(Some),
    }
}

/// `create_file` over an existing file: an empty file replaces `old_id` in the same order as an
/// overwrite (module doc) — set the old one aside, create, and delete the set-aside copy once
/// committed; on failure the set-aside copy is returned to its original name. The file is created
/// in `parent_id`, the folder the lookup paired with `old_id` (or the one `set_aside` found again),
/// so the creation and the deletion never land in two different folders (PR #3349 review).
pub(crate) fn create_replacing<S: UploadDevice + ?Sized>(
    device: &S,
    cache: &Mutex<ObjectIdCache>,
    path: &Path,
    name: &str,
    old_id: &str,
    mut parent_id: String,
) -> Result<String, AppError> {
    let replacement = set_aside(device, cache, path, old_id, name, &mut parent_id)?;
    if let Ok(mut cache) = cache.lock() {
        cache.invalidate(path);
    }
    match device
        .begin_upload(&parent_id, name, 0)
        .and_then(UploadStream::commit)
    {
        Ok(id) => {
            if let Some(r) = replacement {
                finish_replacement(device, r);
            }
            Ok(id)
        }
        Err(e) => {
            if let Some(r) = replacement {
                undo_replacement(device, r, name, cache, path);
            }
            Err(e)
        }
    }
}

/// Renames `id` to the set-aside name ([`Replacement::Alongside`] on a device that cannot rename).
fn rename_aside<S: UploadDevice + ?Sized>(
    device: &S,
    id: &str,
    name: &str,
) -> Result<Replacement, AppError> {
    match device.rename(id, &aside_name(name)) {
        Ok(()) => Ok(Replacement::Aside(id.to_string())),
        Err(AppError::Unsupported) => Ok(Replacement::Alongside(id.to_string())),
        Err(e) => Err(e),
    }
}

/// The latter stage of an overwrite (after the commit succeeded): deletes the old one. Even if it
/// cannot be deleted, the new contents are committed, so it stops at a warning log and is treated
/// as success.
pub(crate) fn finish_replacement<S: UploadDevice + ?Sized>(device: &S, replacement: Replacement) {
    let (Replacement::Aside(old) | Replacement::Alongside(old)) = replacement;
    if let Err(e) = device.delete(&old) {
        log::warn!("WPD: the new content is in place but the old object {old} remains: {e}");
    }
}

/// When an overwrite is called off: if the old one was set aside, returns it to its original name
/// and returns the record of `path` to the original object.
///
/// At the time of setting aside, the record of `path` was erased, but the parent stays
/// "enumerated". Unless the record is restored, the next resolution returns `PathNotFound` with
/// "the enumerated parent has no such name", and answers that the real file that was returned to
/// its original name is absent (review of PR #2753). If it could not be returned, the parent's
/// "enumerated" mark is also removed, so that the next resolution enumerates again.
pub(crate) fn undo_replacement<S: UploadDevice + ?Sized>(
    device: &S,
    replacement: Replacement,
    name: &str,
    cache: &Mutex<ObjectIdCache>,
    path: &Path,
) {
    let old = match replacement {
        Replacement::Aside(old) => match device.rename(&old, name) {
            Ok(()) => old,
            Err(e) => {
                log::warn!(
                    "WPD: could not restore {old} from {:?} to {name:?}: {e}",
                    aside_name(name)
                );
                if let Ok(mut cache) = cache.lock() {
                    cache.forget_listing_of_parent(path);
                }
                return;
            }
        },
        // Nothing was renamed, so the old one is still there under its original name.
        Replacement::Alongside(old) => old,
    };
    if let Ok(mut cache) = cache.lock() {
        cache.insert(path, old);
    }
}

/// An upload in progress (implemented by [`WpdUpload`]).
pub(crate) trait UploadStream: Send {
    fn buffer_size(&self) -> usize;
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()>;
    fn commit(self) -> Result<String, AppError>;
    fn cancel(self);
}

impl UploadDevice for WpdSession {
    type Upload = WpdUpload;
    fn begin_upload(&self, parent_id: &str, name: &str, size: u64) -> Result<WpdUpload, AppError> {
        WpdSession::begin_upload(self, parent_id, name, size)
    }
    fn delete(&self, object_id: &str) -> Result<(), AppError> {
        WpdSession::delete(self, object_id)
    }
    fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError> {
        WpdSession::rename(self, object_id, new_name)
    }
    fn look_up_again(
        &self,
        cache: &Mutex<ObjectIdCache>,
        path: &Path,
    ) -> Result<Destination, AppError> {
        fresh_replaceable(cache, self, path)
    }
    fn look_up_current(
        &self,
        cache: &Mutex<ObjectIdCache>,
        path: &Path,
    ) -> Result<Destination, AppError> {
        replaceable_existing(cache, self, path)
    }
}

impl UploadStream for WpdUpload {
    fn buffer_size(&self) -> usize {
        WpdUpload::buffer_size(self)
    }
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        WpdUpload::write_all(self, buf)
    }
    fn commit(self) -> Result<String, AppError> {
        WpdUpload::commit(self)
    }
    fn cancel(self) {
        WpdUpload::cancel(self)
    }
}

/// The information needed to commit a write destination.
pub(crate) struct UploadTarget {
    /// The in-device path of the destination (used for the cache record).
    pub path: PathBuf,
    pub parent_id: String,
    pub name: String,
    /// For an overwrite, the ID of the existing object to be replaced.
    pub replaces: Option<String>,
}

enum Body<U> {
    /// The size has been declared and the data is written directly to the device.
    Direct { upload: U, remaining: u64 },
    /// The size is unknown, so the data is being accumulated in a temporary file.
    Spool(File),
    /// Committed or discarded.
    Done,
}

/// An upload (`open_write`). Committed by `flush`, and discarded if only dropped.
pub(crate) struct WpdWriter<S: UploadDevice = WpdSession> {
    body: Body<S::Upload>,
    target: UploadTarget,
    /// How the old object during an overwrite is handled (consumed exactly once, by commit or by
    /// calling off).
    replacement: Option<Replacement>,
    lease: SessionLease<S>,
    cache: Arc<Mutex<ObjectIdCache>>,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl<S: UploadDevice> WpdWriter<S> {
    /// If there is a `size_hint`, starts creating with that length; if not, accumulates in a
    /// temporary file.
    pub(crate) fn new(
        mut lease: SessionLease<S>,
        mut target: UploadTarget,
        size_hint: Option<u64>,
        cache: Arc<Mutex<ObjectIdCache>>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, AppError> {
        let replacement = match (&target.replaces, size_hint) {
            (Some(old), Some(_)) => match set_aside(
                lease.get(),
                &cache,
                &target.path,
                old,
                &target.name,
                &mut target.parent_id,
            ) {
                Ok(r) => r,
                Err(e) => {
                    // A transfer's lease has no retry of its own: a broken session is let go here
                    // instead of going back to the pool (#3331, PR #3349 review).
                    if is_fatal_device_error(&e) {
                        lease.poison();
                    }
                    return Err(e);
                }
            },
            _ => None,
        };
        // Do not leave a record under the name the old one was set aside from (looking that name up
        // afterwards would find something else), nor the ID of an old one that is already gone.
        if target.replaces.is_some()
            && size_hint.is_some()
            && let Ok(mut cache) = cache.lock()
        {
            cache.invalidate(&target.path);
        }
        let body = match size_hint {
            Some(size) => match lease
                .get()
                .begin_upload(&target.parent_id, &target.name, size)
            {
                Ok(upload) => Body::Direct {
                    upload,
                    remaining: size,
                },
                Err(e) => {
                    if let Some(r) = replacement {
                        undo_replacement(lease.get(), r, &target.name, &cache, &target.path);
                    }
                    return Err(e);
                }
            },
            None => Body::Spool(tempfile::tempfile().map_err(AppError::Io)?),
        };
        Ok(Self {
            body,
            target,
            replacement,
            lease,
            cache,
            written: 0,
            progress,
            cancel,
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// Discards the write in progress. During an overwrite, returns the set-aside old one to its
    /// original name.
    fn abort(&mut self) {
        if let Body::Direct { upload, .. } = std::mem::replace(&mut self.body, Body::Done) {
            upload.cancel();
        }
        self.restore();
    }

    /// Calls off the overwrite (if it was set aside, returns it to its original name).
    fn restore(&mut self) {
        if let Some(r) = self.replacement.take() {
            undo_replacement(
                self.lease.get(),
                r,
                &self.target.name,
                &self.cache,
                &self.target.path,
            );
        }
    }

    /// Commits (after sending, if it had been accumulated). For an overwrite, deletes the old
    /// object after committing, and on failure returns the set-aside old one to its original name.
    fn finish(&mut self) -> io::Result<()> {
        let result = self.commit_body();
        match &result {
            Ok(()) => {
                if let Some(r) = self.replacement.take() {
                    finish_replacement(self.lease.get(), r);
                }
            }
            Err(_) => self.restore(),
        }
        result
    }

    fn commit_body(&mut self) -> io::Result<()> {
        let upload = match std::mem::replace(&mut self.body, Body::Done) {
            Body::Done => return Ok(()),
            Body::Direct { upload, remaining } => {
                if remaining != 0 {
                    upload.cancel();
                    return Err(ErrorDetail::with_diagnostic(
                        "error-detail-device-failed",
                        format!("WPD upload ended {remaining} bytes short of the declared size"),
                    )
                    .into_io(ErrorKind::UnexpectedEof));
                }
                upload
            }
            Body::Spool(mut file) => self.send_spooled(&mut file)?,
        };
        let new_id = upload.commit().map_err(to_io)?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(&self.target.path, new_id);
        }
        Ok(())
    }

    fn send_spooled(&mut self, file: &mut File) -> io::Result<S::Upload> {
        let size = file.seek(SeekFrom::End(0))?;
        file.seek(SeekFrom::Start(0))?;
        self.look_up_destination_now()?;
        let mut upload = self
            .lease
            .get()
            .begin_upload(&self.target.parent_id, &self.target.name, size)
            .map_err(to_io)?;
        let mut buf = vec![0u8; upload.buffer_size()];
        loop {
            if self.is_cancelled() {
                upload.cancel();
                return Err(
                    ErrorDetail::key("error-detail-upload-cancelled").into_io(ErrorKind::Other)
                );
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Err(e) = upload.write_all(&buf[..n]) {
                upload.cancel();
                self.poison_if_disconnected(&e);
                return Err(e);
            }
        }
        Ok(upload)
    }

    /// For a spooled write (unknown size), where the data goes is decided only now: the folder may
    /// have been renamed by another client while the data was being collected (#3350). Looks the
    /// destination up again, then sets the current object aside as `new` does for a known size.
    ///
    /// A write opened onto a free name was never confirmed as an overwrite: an object that appeared
    /// under the name meanwhile is a new conflict, and the write stops with `AlreadyExists` instead
    /// of replacing (and then deleting) it (PR #3351 review). A write opened as an overwrite
    /// replaces whatever is under the name now, as `set_aside` does for a replaced file (#3347).
    fn look_up_destination_now(&mut self) -> io::Result<()> {
        let result = self.set_aside_current();
        if let Err(e) = &result
            && is_fatal_device_error(e)
        {
            self.lease.poison();
        }
        result.map_err(to_io)
    }

    fn set_aside_current(&mut self) -> Result<(), AppError> {
        let dest = self
            .lease
            .get()
            .look_up_current(&self.cache, &self.target.path)?;
        if self.target.replaces.is_none() && dest.replaces.is_some() {
            // Kept as `AlreadyExists` through the writer's `io::Error`.
            let taken = AppError::AlreadyExists(self.target.path.to_string_lossy().into_owned());
            return Err(AppError::Io(taken.to_io_error(ErrorKind::AlreadyExists)));
        }
        self.target.parent_id = dest.parent_id;
        self.target.replaces = dest.replaces;
        if let Some(old) = self.target.replaces.clone() {
            self.replacement = set_aside(
                self.lease.get(),
                &self.cache,
                &self.target.path,
                &old,
                &self.target.name,
                &mut self.target.parent_id,
            )?;
            if let Ok(mut cache) = self.cache.lock() {
                cache.invalidate(&self.target.path);
            }
        }
        Ok(())
    }

    fn poison_if_disconnected(&mut self, e: &io::Error) {
        if e.kind() == ErrorKind::NotConnected {
            self.lease.poison();
        }
    }
}

impl<S: UploadDevice> Write for WpdWriter<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `Interrupted` is not used, because `write_all` would retry and loop forever.
            return Err(ErrorDetail::key("error-detail-upload-cancelled").into_io(ErrorKind::Other));
        }
        let result = match &mut self.body {
            Body::Done => Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "WPD upload already finished",
            )
            .into_io(ErrorKind::Other)),
            Body::Spool(file) => file.write_all(buf),
            Body::Direct { upload, remaining } => {
                if buf.len() as u64 > *remaining {
                    Err(ErrorDetail::with_diagnostic(
                        "error-detail-device-failed",
                        "WPD upload exceeds the declared size",
                    )
                    .into_io(ErrorKind::InvalidInput))
                } else {
                    upload
                        .write_all(buf)
                        .map(|()| *remaining -= buf.len() as u64)
                }
            }
        };
        if let Err(e) = result {
            self.poison_if_disconnected(&e);
            self.abort();
            return Err(e);
        }
        self.written += buf.len() as u64;
        if matches!(self.body, Body::Direct { .. })
            && let Some(cb) = &self.progress
        {
            cb(self.written);
        }
        Ok(buf.len())
    }

    /// The common layer always calls this after a transfer. It commits and returns the device-side
    /// error.
    fn flush(&mut self) -> io::Result<()> {
        self.finish()
    }
}

impl<S: UploadDevice> Drop for WpdWriter<S> {
    fn drop(&mut self) {
        // Dropped without flush = canceled or failed midway. Discard without committing (module
        // doc).
        self.abort();
    }
}

fn to_io(e: AppError) -> io::Error {
    match e {
        AppError::Io(e) => e,
        other => other.to_io_error(io::ErrorKind::Other),
    }
}

#[cfg(test)]
mod tests {
    use super::super::object_tree::{ObjectSource, WpdObject};
    use super::*;

    /// A record of what happened on the device.
    #[derive(Default)]
    struct Log {
        events: Mutex<Vec<String>>,
    }

    impl Log {
        fn push(&self, e: impl Into<String>) {
            self.events.lock().unwrap().push(e.into());
        }
        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
    }

    /// The stages to make fail.
    #[derive(Clone, Copy, Default)]
    struct Faults {
        commit: bool,
        delete_old: bool,
        /// A device that does not accept renaming (`Unsupported`).
        no_rename: bool,
        /// The rename of `old-id` answers `PathNotFound` (the old object vanished, or the device
        /// refuses the name property with `ERROR_NOT_FOUND`); `relookup` says which.
        old_rename_not_found: bool,
        relookup: Relookup,
        current: Current,
    }

    /// What `look_up_current` (the lookup when a spooled write is sent) finds.
    #[derive(Clone, Copy, Default)]
    enum Current {
        /// What the writer was opened with.
        #[default]
        Keep,
        /// The folder was renamed meanwhile: it is `d2` now.
        RenamedFolder,
        /// An object `new` is under the name now.
        Overwrite,
        /// The device stopped answering.
        Fatal,
        /// The lookup fails with a plain error.
        Refused,
    }

    /// What looking the name up again on the device finds.
    #[derive(Clone, Copy, Default)]
    enum Relookup {
        /// The name is free (the old object was deleted on the phone).
        #[default]
        Free,
        /// Still `old-id` (the rename was refused, the object is there).
        Same,
        /// `other-id` (the phone made the file again under the name).
        Other,
        /// `other-id` in `parent2` (the phone made the folder again, with the file in it).
        OtherInNewFolder,
        /// The device stopped answering.
        Fails,
    }

    struct FakeDevice {
        log: Arc<Log>,
        faults: Faults,
        /// The object the writer was opened to replace (what `Current::Keep` finds again).
        opened_replaces: Option<String>,
    }

    struct FakeUpload {
        log: Arc<Log>,
        faults: Faults,
    }

    impl UploadDevice for FakeDevice {
        type Upload = FakeUpload;
        fn look_up_current(
            &self,
            _cache: &Mutex<ObjectIdCache>,
            path: &Path,
        ) -> Result<Destination, AppError> {
            self.look_up_current_impl(path)
        }
        fn begin_upload(
            &self,
            parent: &str,
            name: &str,
            size: u64,
        ) -> Result<FakeUpload, AppError> {
            // The usual parent is left out of the record to keep it short.
            match parent {
                "parent" => self.log.push(format!("begin {name} {size}")),
                other => self.log.push(format!("begin {name} {size} in {other}")),
            }
            Ok(FakeUpload {
                log: self.log.clone(),
                faults: self.faults,
            })
        }
        fn delete(&self, object_id: &str) -> Result<(), AppError> {
            self.log.push(format!("delete {object_id}"));
            if self.faults.delete_old && object_id == "old-id" {
                return Err(AppError::PermissionDenied("old".into()));
            }
            Ok(())
        }
        fn rename(&self, object_id: &str, new_name: &str) -> Result<(), AppError> {
            if self.faults.no_rename {
                self.log.push(format!("rename refused {object_id}"));
                return Err(AppError::Unsupported);
            }
            if self.faults.old_rename_not_found && object_id == "old-id" {
                self.log.push(format!("rename not found {object_id}"));
                return Err(AppError::PathNotFound(object_id.to_string()));
            }
            self.log.push(format!("rename {object_id} {new_name}"));
            Ok(())
        }
        fn look_up_again(
            &self,
            _cache: &Mutex<ObjectIdCache>,
            path: &Path,
        ) -> Result<Destination, AppError> {
            self.log.push(format!("look up {}", path.display()));
            let (replaces, parent_id) = match self.faults.relookup {
                Relookup::Free => (None, "parent"),
                Relookup::Same => (Some("old-id"), "parent"),
                Relookup::Other => (Some("other-id"), "parent"),
                Relookup::OtherInNewFolder => (Some("other-id"), "parent2"),
                Relookup::Fails => return Err(AppError::DeviceUnresponsive("Phone".into())),
            };
            Ok(Destination {
                replaces: replaces.map(String::from),
                parent_id: parent_id.into(),
            })
        }
    }

    impl FakeDevice {
        fn look_up_current_impl(&self, path: &Path) -> Result<Destination, AppError> {
            self.log.push(format!("look up current {}", path.display()));
            let (replaces, parent_id) = match self.faults.current {
                Current::Keep => (self.opened_replaces.clone(), "parent"),
                Current::RenamedFolder => (self.opened_replaces.clone(), "d2"),
                Current::Overwrite => (Some("new".to_string()), "parent"),
                Current::Fatal => return Err(AppError::DeviceUnresponsive("Phone".into())),
                Current::Refused => return Err(AppError::PermissionDenied("x".into())),
            };
            Ok(Destination {
                replaces,
                parent_id: parent_id.into(),
            })
        }
    }

    impl UploadStream for FakeUpload {
        fn buffer_size(&self) -> usize {
            4
        }
        fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
            self.log.push(format!("write {}", buf.len()));
            Ok(())
        }
        fn commit(self) -> Result<String, AppError> {
            if self.faults.commit {
                self.log.push("commit failed");
                return Err(AppError::Io(io::Error::other("device refused")));
            }
            self.log.push("commit");
            Ok("new-id".into())
        }
        fn cancel(self) {
            self.log.push("cancel");
        }
    }

    /// An enumeration source that panics if it is enumerated (to confirm that the cache alone can
    /// answer).
    struct NoSource;

    impl ObjectSource for NoSource {
        fn device_name(&self) -> String {
            "NoSource".to_string()
        }

        fn children(&self, _: &str) -> Result<Vec<WpdObject>, AppError> {
            panic!("must not enumerate");
        }

        fn object(&self, _: &str) -> Result<WpdObject, AppError> {
            panic!("must not read");
        }
    }

    type Fixture = (WpdWriter<FakeDevice>, Arc<Log>, Arc<Mutex<ObjectIdCache>>);

    fn writer(faults: Faults, size_hint: Option<u64>, replaces: Option<&str>) -> Fixture {
        let log = Arc::new(Log::default());
        let device = FakeDevice {
            log: log.clone(),
            faults,
            opened_replaces: replaces.map(String::from),
        };
        let cache = Arc::new(Mutex::new(ObjectIdCache::default()));
        let target = UploadTarget {
            path: PathBuf::from("/S/a.jpg"),
            parent_id: "parent".into(),
            name: "a.jpg".into(),
            replaces: replaces.map(String::from),
        };
        let w = WpdWriter::new(
            SessionLease::detached(device),
            target,
            size_hint,
            cache.clone(),
            None,
            None,
        )
        .unwrap();
        (w, log, cache)
    }

    fn aside() -> String {
        format!("rename old-id {}", aside_name("a.jpg"))
    }

    /// A new file is simply created under its real name (neither setting aside nor renaming is
    /// used).
    #[test]
    fn new_file_is_written_under_its_name() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), None);
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(log.events(), vec!["begin a.jpg 3", "write 3", "commit"]);
    }

    /// An overwrite sets the old one aside, writes under the real name, and deletes the set-aside
    /// copy once committed. The device refuses when creation starts under the same name (real
    /// machine A208SH), so creation must not start before setting aside.
    #[test]
    fn overwrite_sets_old_aside_then_writes() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(
            log.events(),
            vec![
                aside(),
                "begin a.jpg 3".into(),
                "write 3".into(),
                "commit".into(),
                "delete old-id".into(),
            ]
        );
    }

    /// When it is called off and returned to the original name, the record is also returned to the
    /// original object (so that, even if the parent stays enumerated, the original file is not
    /// answered as "absent").
    #[test]
    fn restored_object_is_recorded_again() {
        let (mut w, _, cache) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"ab").unwrap();
        drop(w);
        let got = cache
            .lock()
            .unwrap()
            .resolve(&NoSource, Path::new("/S/a.jpg"))
            .unwrap();
        assert_eq!(got.id, "old-id");
    }

    /// If the commit fails, the old one is not deleted and is returned to its original name (the
    /// original file remains under its original name).
    #[test]
    fn failed_commit_restores_old_object() {
        let faults = Faults {
            commit: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        drop(w);
        let events = log.events();
        assert!(
            !events.iter().any(|e| e.starts_with("delete")),
            "{events:?}"
        );
        assert_eq!(events.last().unwrap(), "rename old-id a.jpg");
    }

    /// A device that does not accept renaming falls back to the old method (create under the same
    /// name, commit, then delete the old one). **The original file must not be deleted first** —
    /// at the point where the rename failed, nothing has been deleted.
    #[test]
    fn device_without_rename_falls_back_to_writing_alongside() {
        let faults = Faults {
            no_rename: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(
            log.events(),
            vec![
                "rename refused old-id",
                "begin a.jpg 3",
                "write 3",
                "commit",
                "delete old-id",
            ]
        );
    }

    /// Even if the commit fails on a device that does not accept renaming, the old one is not
    /// deleted.
    #[test]
    fn device_without_rename_keeps_old_on_failure() {
        let faults = Faults {
            no_rename: true,
            commit: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        drop(w);
        let events = log.events();
        assert!(
            !events.iter().any(|e| e.starts_with("delete")),
            "{events:?}"
        );
    }

    /// An old object that is already gone when it is set aside (deleted on the phone in the moment
    /// after the lookup, #3347) leaves nothing to replace: the file is written as a new one, and
    /// nothing is deleted or renamed back.
    ///
    /// **Fails when**: the `PathNotFound` of the rename fails the overwrite, or the dead ID is
    /// still carried as a replacement (a delete or a rename back of it would follow).
    #[test]
    fn vanished_old_object_is_written_as_new() {
        let faults = Faults {
            old_rename_not_found: true,
            ..Faults::default()
        };
        let (mut w, log, cache) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        drop(w);
        assert_eq!(
            log.events(),
            vec![
                "rename not found old-id",
                "look up /S/a.jpg",
                "begin a.jpg 3",
                "write 3",
                "commit"
            ]
        );
        let got = cache
            .lock()
            .unwrap()
            .resolve(&NoSource, Path::new("/S/a.jpg"))
            .unwrap();
        assert_eq!(got.id, "new-id");
    }

    /// A rename that answers `PathNotFound` while the old object is still there is not taken as
    /// "gone": the overwrite fails before anything is written (self-review of #3347).
    ///
    /// **Fails when**: every `PathNotFound` of the rename is read as a vanished object — the new
    /// file would be written beside the old one, leaving two of the same name.
    #[test]
    fn rename_not_found_on_a_live_object_is_an_error() {
        let (log, device) = device(Relookup::Same);
        let cache = Mutex::new(ObjectIdCache::default());
        let mut parent = "parent".to_string();
        let err = set_aside(
            &device,
            &cache,
            Path::new("/S/a.jpg"),
            "old-id",
            "a.jpg",
            &mut parent,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
        assert_eq!(
            log.events(),
            vec!["rename not found old-id", "look up /S/a.jpg"]
        );
    }

    /// The phone deleted the old file and made it again in the moment before the set-aside: the
    /// object now under the name is the one set aside, replaced and deleted (PR #3349 review).
    ///
    /// **Fails when**: a dead old ID is taken as "the name is free" without looking the name up
    /// again — the new file would be written beside the phone's one (or refused by the device).
    #[test]
    fn object_made_again_under_the_name_is_set_aside() {
        let faults = Faults {
            old_rename_not_found: true,
            relookup: Relookup::Other,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(
            log.events(),
            vec![
                "rename not found old-id".to_string(),
                "look up /S/a.jpg".into(),
                format!("rename other-id {}", aside_name("a.jpg")),
                "begin a.jpg 3".into(),
                "write 3".into(),
                "commit".into(),
                "delete other-id".into(),
            ]
        );
    }

    /// The phone made the destination folder itself again, with the file in it, in the moment
    /// before the set-aside: the file in the new folder is set aside, and the upload goes to the
    /// new folder — directly and through the spool alike (PR #3349 re-review).
    ///
    /// **Fails when**: the parent ID found by the lookup again is not handed to the upload, which
    /// would then go to the dead folder and fail.
    #[test]
    fn upload_goes_to_the_folder_made_again() {
        let faults = Faults {
            old_rename_not_found: true,
            relookup: Relookup::OtherInNewFolder,
            ..Faults::default()
        };
        for size_hint in [Some(3), None] {
            let (mut w, log, _) = writer(faults, size_hint, Some("old-id"));
            w.write_all(b"abc").unwrap();
            w.flush().unwrap();
            let events = log.events();
            assert!(
                events.contains(&"begin a.jpg 3 in parent2".to_string()),
                "{size_hint:?}: {events:?}"
            );
            assert_eq!(events.last().unwrap(), "delete other-id", "{size_hint:?}");
        }
    }

    /// `create_file` over a file whose folder the phone made again: the empty file is created in
    /// the folder the lookup paired with the object it replaces, and that object is the one
    /// deleted (PR #3349 review).
    ///
    /// **Fails when**: the creation takes its parent from anywhere but the lookup that found the
    /// replaced object (the creation and the deletion could then hit two different folders).
    #[test]
    fn create_replacing_creates_in_the_paired_folder() {
        let (log, device) = device(Relookup::OtherInNewFolder);
        let cache = Mutex::new(ObjectIdCache::default());
        let id = create_replacing(
            &device,
            &cache,
            Path::new("/S/a.jpg"),
            "a.jpg",
            "old-id",
            "parent".into(),
        )
        .unwrap();
        assert_eq!(id, "new-id");
        assert_eq!(
            log.events(),
            vec![
                "rename not found old-id".to_string(),
                "look up /S/a.jpg".into(),
                format!("rename other-id {}", aside_name("a.jpg")),
                "begin a.jpg 0 in parent2".into(),
                "commit".into(),
                "delete other-id".into(),
            ]
        );
    }

    /// A device that stops answering while the name is looked up again ends the write with that
    /// error, and the session is not returned to the pool (PR #3349 review, #3331).
    ///
    /// **Fails when**: the lookup's failure is hidden behind the rename's `PathNotFound`, or the
    /// broken session goes back to the pool.
    #[test]
    fn failed_lookup_again_discards_the_session() {
        use std::sync::atomic::AtomicUsize;
        let (_, device) = device(Relookup::Fails);
        let released = Arc::new(AtomicUsize::new(0));
        let counter = released.clone();
        let lease = SessionLease::new(
            device,
            Box::new(move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let target = UploadTarget {
            path: PathBuf::from("/S/a.jpg"),
            parent_id: "parent".into(),
            name: "a.jpg".into(),
            replaces: Some("old-id".into()),
        };
        let cache = Arc::new(Mutex::new(ObjectIdCache::default()));
        let err = WpdWriter::new(lease, target, Some(3), cache, None, None)
            .err()
            .expect("the lookup failed");
        assert!(matches!(err, AppError::DeviceUnresponsive(_)), "{err:?}");
        assert_eq!(released.load(Ordering::SeqCst), 0);
    }

    fn device(relookup: Relookup) -> (Arc<Log>, FakeDevice) {
        let log = Arc::new(Log::default());
        let device = FakeDevice {
            log: log.clone(),
            faults: Faults {
                old_rename_not_found: true,
                relookup,
                ..Faults::default()
            },
            opened_replaces: None,
        };
        (log, device)
    }

    /// Even if the set-aside copy cannot be deleted, the new contents are committed, so success is
    /// returned (only the set-aside copy remains).
    #[test]
    fn undeletable_aside_is_only_a_warning() {
        let faults = Faults {
            delete_old: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, Some(3), Some("old-id"));
        w.write_all(b"abc").unwrap();
        w.flush().unwrap();
        assert_eq!(log.events().last().unwrap(), "delete old-id");
    }

    /// A write dropped without flush (canceled or failed midway) is discarded without committing,
    /// and the set-aside copy is returned to its original name.
    #[test]
    fn drop_without_flush_cancels_and_restores() {
        let (mut w, log, _) = writer(Faults::default(), Some(3), Some("old-id"));
        w.write_all(b"ab").unwrap();
        drop(w);
        assert_eq!(
            log.events(),
            vec![
                aside(),
                "begin a.jpg 3".into(),
                "write 2".into(),
                "cancel".into(),
                "rename old-id a.jpg".into(),
            ]
        );
    }

    /// If flushed while still shorter than declared, it does not commit (no half-baked object is
    /// made).
    #[test]
    fn short_upload_is_not_committed() {
        let (mut w, log, _) = writer(Faults::default(), Some(5), None);
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        let events = log.events();
        assert!(!events.iter().any(|e| e == "commit"), "{events:?}");
    }

    /// A write of unknown size is accumulated, and at flush the actual length is declared and
    /// sent. The committed ID is recorded in the cache, and the next resolution does not enumerate
    /// again.
    #[test]
    fn unknown_size_is_spooled_then_sent() {
        let (mut w, log, cache) = writer(Faults::default(), None, Some("old-id"));
        w.write_all(b"hello").unwrap();
        // Nothing is looked up or set aside while the data is collected.
        assert!(log.events().is_empty(), "{:?}", log.events());
        w.flush().unwrap();
        let events = log.events();
        assert_eq!(events[0], "look up current /S/a.jpg");
        assert_eq!(events[1], aside());
        assert_eq!(events[2], "begin a.jpg 5");
        assert_eq!(events.last().unwrap(), "delete old-id");
        drop(w);
        let got = cache
            .lock()
            .unwrap()
            .resolve(&NoSource, Path::new("/S/a.jpg"))
            .unwrap();
        assert_eq!(got.id, "new-id");
    }

    /// A spooled write sends to the folder now under the path, not the one from open time (#3350).
    ///
    /// **Fails when**: the parent ID from open time is used, or anything is renamed (set aside)
    /// before the flush.
    #[test]
    fn spooled_write_looks_up_the_destination_when_sending() {
        let faults = Faults {
            current: Current::RenamedFolder,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, None, None);
        w.write_all(b"hello").unwrap();
        assert!(log.events().is_empty(), "{:?}", log.events());
        w.flush().unwrap();
        assert_eq!(
            log.events(),
            vec![
                "look up current /S/a.jpg",
                "begin a.jpg 5 in d2",
                "write 4",
                "write 1",
                "commit",
            ]
        );
    }

    /// For a write opened as an overwrite, the object found at send time is the one set aside (and
    /// deleted after the commit, restored when the commit fails).
    ///
    /// **Fails when**: the set-aside happens at open, or targets the ID from open time.
    #[test]
    fn spooled_overwrite_sets_aside_the_current_object() {
        let faults = Faults {
            current: Current::Overwrite,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, None, Some("old-id"));
        w.write_all(b"abc").unwrap();
        assert!(log.events().is_empty(), "{:?}", log.events());
        w.flush().unwrap();
        let events = log.events();
        assert_eq!(events[1], format!("rename new {}", aside_name("a.jpg")));
        assert_eq!(events.last().unwrap(), "delete new");
        assert!(!events.iter().any(|e| e.contains("old-id")), "{events:?}");

        let faults = Faults {
            current: Current::Overwrite,
            commit: true,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, None, Some("old-id"));
        w.write_all(b"abc").unwrap();
        assert!(w.flush().is_err());
        drop(w);
        let events = log.events();
        assert!(
            !events.iter().any(|e| e.starts_with("delete")),
            "{events:?}"
        );
        assert_eq!(events.last().unwrap(), "rename new a.jpg", "{events:?}");
    }

    /// A write opened onto a free name (no overwrite was confirmed) stops when an object appeared
    /// under the name while the data was collected, and touches nothing (PR #3351 review).
    ///
    /// **Fails when**: the new copy turns into an overwrite and replaces (then deletes) the object
    /// another client made.
    #[test]
    fn spooled_new_write_stops_on_a_name_taken_meanwhile() {
        let faults = Faults {
            current: Current::Overwrite,
            ..Faults::default()
        };
        let (mut w, log, _) = writer(faults, None, None);
        w.write_all(b"abc").unwrap();
        let err = w.flush().unwrap_err();
        drop(w);
        assert_eq!(err.kind(), ErrorKind::AlreadyExists, "{err:?}");
        assert_eq!(log.events(), vec!["look up current /S/a.jpg"]);
    }

    /// A lookup that fails at send time writes nothing, and a fatal device error does not send the
    /// session back to the pool.
    ///
    /// **Fails when**: the upload begins after a failed lookup, or the broken session is released.
    #[test]
    fn spooled_write_failed_lookup_writes_nothing() {
        use std::sync::atomic::AtomicUsize;
        for (current, poisoned) in [(Current::Refused, false), (Current::Fatal, true)] {
            let log = Arc::new(Log::default());
            let device = FakeDevice {
                log: log.clone(),
                faults: Faults {
                    current,
                    ..Faults::default()
                },
                opened_replaces: None,
            };
            let released = Arc::new(AtomicUsize::new(0));
            let counter = released.clone();
            let lease = SessionLease::new(
                device,
                Box::new(move |_| {
                    counter.fetch_add(1, Ordering::SeqCst);
                }),
            );
            let target = UploadTarget {
                path: PathBuf::from("/S/a.jpg"),
                parent_id: "parent".into(),
                name: "a.jpg".into(),
                replaces: None,
            };
            let cache = Arc::new(Mutex::new(ObjectIdCache::default()));
            let mut w = WpdWriter::new(lease, target, None, cache, None, None).unwrap();
            w.write_all(b"abc").unwrap();
            assert!(w.flush().is_err());
            drop(w);
            assert_eq!(log.events(), vec!["look up current /S/a.jpg"]);
            // A poisoned lease is not handed back to the pool.
            assert_eq!(released.load(Ordering::SeqCst), usize::from(!poisoned));
        }
    }
}
