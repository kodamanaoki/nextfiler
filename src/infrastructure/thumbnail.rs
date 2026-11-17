//! The thumbnail generation backend (`IShellItemImageFactory::GetImage`).
//!
//! A [`RoleResolver`] implementation that resolves `RoleKind::Thumbnail` of the visible-range role
//! resolution layer ([`crate::application::roles_updater`]). It creates a shell item with
//! `SHCreateItemFromParsingName` and generates an `HBITMAP` with
//! `IShellItemImageFactory::GetImage`. It has no UI parts and only connects to OS functions, so it
//! is placed in infrastructure rather than presentation (the same policy as the default icon
//! resolver [`crate::infrastructure::system_icon::DefaultRoleResolver`]).
//!
//! A virtual path such as cloud falls to an icon, but an image inside an archive is read through
//! `RoleItem::entry_fs`, decoded with WIC, and made into a thumbnail (#1445).
//!
//! COM is already initialized as an STA (`COINIT_APARTMENTTHREADED`) by the Concurrent lane of
//! `JobManager` when each worker thread starts ([`crate::infrastructure::com_scope::ComScope`]), so
//! this module does no additional COM initialization.

use crate::application::icon_tuning::IconTuning;
use crate::application::preview::{MAX_IMAGE_BYTES, PreviewCategory, classify_ext};
use crate::application::roles_updater::{
    RoleEntryFs, RoleItem, RoleKind, RoleResolver, RoleValue, ThumbBitmap,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileSystem;
use crate::infrastructure::system_icon::resolve_icon;
use crate::infrastructure::wic_image;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
    SIIGBF_THUMBNAILONLY,
};
use windows::core::{Interface, PCWSTR};

/// The default thumbnail request size (square, in pixels). This size is passed to `GetImage`.
/// The bitmap actually returned can be larger than this (`SIIGBF_BIGGERSIZEOK`).
pub const DEFAULT_THUMBNAIL_SIZE: i32 = 96;

/// Owns the `HBITMAP` that `IShellItemImageFactory::GetImage` returned and calls `DeleteObject` on
/// Drop.
///
/// It is `Send` because it is passed from a worker thread to the UI thread by move. Handle
/// ownership is unique (no Clone), and it is released on every path on which this value is dropped
/// (discard after a job's cancellation, LRU eviction/clearing on the view side), so it does not
/// leak (#534).
#[derive(Debug)]
struct GdiThumbBitmap(HBITMAP);

// SAFETY: `HBITMAP` is a process-global GDI handle and is not bound to the thread that created it.
// Ownership is made unique by this wrapper (no Clone, move only), so `DeleteObject` on another
// thread is safe too. It is made `Send` so that it can be created on a worker thread and moved into
// the UI thread's LRU cache.
//
// Required by: `ThumbBitmap: Send` (`src/application/roles_updater.rs`). `HBITMAP` wraps a
// `*mut c_void`, so it is not `Send` automatically. The allow list is
// `tests/unsafe_send_sync_test.rs`.
unsafe impl Send for GdiThumbBitmap {}

impl ThumbBitmap for GdiThumbBitmap {
    fn hbitmap(&self) -> isize {
        self.0.0 as isize
    }
}

impl Drop for GdiThumbBitmap {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// The only gateway in the process for reading archive entries (#1445 / #2636).
static ARCHIVE_READS: ArchiveReadCoordinator = ArchiveReadCoordinator::new();

/// The interval at which a waiter re-checks whether it was canceled while waiting.
const ARCHIVE_READ_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// A gateway that **serializes reads of archive entries into one for the whole process while
/// letting the waiting requests ride along** (#2636).
///
/// All the items in the visible range arrive almost simultaneously, one thread per job. Reading one
/// at a time makes a solid 7z decode again from the head of the block every time, which is O(N²)
/// for N items (measured in #1445: 93 seconds for 34 visible items). So the reader (the leader)
/// reads **the requests for the same file system that are waiting at that moment, together** in one
/// pass with [`FileSystem::read_many_bounded`]. Each result is handed over as soon as it arrives,
/// and each waiter decodes it on its own thread (outside the gateway).
///
/// A waiter checks its own cancellation every [`ARCHIVE_READ_POLL`], and if canceled leaves without
/// reading. When the leader is canceled, the **failures** of the other requests are not handed over
/// (a failure of a read stopped by the cancellation must not drop a waiter to an icon). The waiter
/// re-reads under the next leader. The canceled leader's own request is removed under the same
/// lock that lowers "reading", so it does not enter the next batch read (#2670).
///
/// A request carries the waiter's cancel flag ([`CancelRef`]), and the leader that builds a batch
/// read excludes requests that are already canceled. A waiter that was canceled while sleeping on
/// the condition variable does not enter the next batch read before it wakes and removes itself
/// (#2679). A request canceled after the batch read was built is read (its result is discarded).
struct ArchiveReadCoordinator {
    state: std::sync::Mutex<CoordinatorState>,
    changed: std::sync::Condvar,
    /// A seam for tests: called after the leader returns from the batch read and before it retakes
    /// the lock.
    #[cfg(test)]
    after_batch: std::sync::Mutex<Option<CoordinatorHook>>,
}

#[cfg(test)]
type CoordinatorHook = Box<dyn Fn(&ArchiveReadCoordinator) + Send + Sync>;

struct CoordinatorState {
    /// Whether a leader is in the middle of reading.
    reading: bool,
    next_ticket: u64,
    /// The requests waiting for a result (including those being read).
    pending: Vec<PendingRead>,
    /// The results that arrived (ticket → result). Removed when received or when the request goes
    /// away.
    done: std::collections::BTreeMap<u64, Result<Vec<u8>, AppError>>,
}

struct PendingRead {
    ticket: u64,
    fs: std::sync::Arc<dyn FileSystem>,
    path: std::path::PathBuf,
    /// The limit. A batch read reads with a single limit, so requests with different limits are
    /// not mixed into the same batch read.
    limit: u64,
    /// The cancellation of the waiter that made the request. Requests already canceled are
    /// excluded when a batch read is built (#2679).
    cancel: CancelRef,
}

/// A copy of the borrow of the waiter's cancel flag (`&AtomicBool`), for putting it on the waiting
/// queue of the `static` gateway.
///
/// The flag is the job's `cancellation_token` and arrives as a borrow from
/// `RoleResolver::resolve_cancellable`, so it cannot be placed in the `'static` waiting queue as a
/// reference. Making it an `Arc` would spread to the application layer's `JobContext` and the
/// trait, so the lifetime is guaranteed by the following invariants (#2679):
///
/// - The copy enters `pending` inside [`ArchiveReadCoordinator::read`], and is always removed under
///   the gateway's lock before returning from `read` (by the `retain` at the exit of `wait_for`,
///   or by the `Drop` of [`Registration`], which also covers unwinding from a panic).
/// - It is read only while holding the gateway's lock and while the copy is on `pending`
///   ([`Self::is_set`]).
///
/// While it is on the list, the requesting thread is still inside `read`, and the borrow of
/// `cancel` is alive.
struct CancelRef(std::ptr::NonNull<std::sync::atomic::AtomicBool>);

// SAFETY: the pointee is an `AtomicBool` (`Sync`) and may be read from another thread. The lifetime
// is guaranteed by the invariants in the type's doc (it is read only while on `pending`, under the
// gateway's lock).
//
// Required by: `Mutex<CoordinatorState>: Sync` of `static ARCHIVE_READS` (which needs
// `CoordinatorState: Send`). `NonNull` is not `Send` automatically. The allow list is
// `tests/unsafe_send_sync_test.rs`.
unsafe impl Send for CancelRef {}

impl CancelRef {
    fn new(cancel: &std::sync::atomic::AtomicBool) -> Self {
        Self(std::ptr::NonNull::from(cancel))
    }

    /// Whether it is canceled.
    ///
    /// # Safety
    ///
    /// Call it only while holding the gateway's lock and while the request that holds this copy is
    /// on `pending`.
    unsafe fn is_set(&self) -> bool {
        // SAFETY: by the caller's promise, the requesting thread is inside `read` and the borrow is
        // alive.
        unsafe { self.0.as_ref() }.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Removes the registration of a request on whichever path it exits.
struct Registration<'a> {
    coordinator: &'a ArchiveReadCoordinator,
    ticket: u64,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut state = self.coordinator.lock();
        state.pending.retain(|p| p.ticket != self.ticket);
        state.done.remove(&self.ticket);
    }
}

/// When the leader's read ends (even by a panic), lowers "reading" and wakes the waiters. If it
/// were forgotten, later archive thumbnails would keep waiting with nobody reading.
struct ReadingGuard<'a>(&'a ArchiveReadCoordinator);

impl ReadingGuard<'_> {
    /// Lowers "reading" inside the retaken lock. The leader checks its own result and cancellation
    /// under the same lock and removes its registration, so the next leader that saw "reading"
    /// lowered does not re-read the canceled leader's request as a "request that has not arrived
    /// yet" (#2670).
    fn release(self, state: &mut CoordinatorState) {
        state.reading = false;
        self.0.changed.notify_all();
        std::mem::forget(self);
    }
}

impl Drop for ReadingGuard<'_> {
    fn drop(&mut self) {
        self.0.lock().reading = false;
        self.0.changed.notify_all();
    }
}

fn cancelled_read() -> AppError {
    AppError::Io(
        ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            "archive thumbnail job was cancelled",
        )
        .into_io(std::io::ErrorKind::Interrupted),
    )
}

impl ArchiveReadCoordinator {
    const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(CoordinatorState {
                reading: false,
                next_ticket: 0,
                pending: Vec::new(),
                done: std::collections::BTreeMap::new(),
            }),
            changed: std::sync::Condvar::new(),
            #[cfg(test)]
            after_batch: std::sync::Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CoordinatorState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the first `limit` bytes of `path`. `Interrupted` if canceled.
    fn read(
        &self,
        fs: &std::sync::Arc<dyn FileSystem>,
        path: &std::path::Path,
        limit: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u8>, AppError> {
        let ticket = {
            let mut state = self.lock();
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.pending.push(PendingRead {
                ticket,
                fs: fs.clone(),
                path: path.to_path_buf(),
                limit,
                cancel: CancelRef::new(cancel),
            });
            ticket
        };
        let _registration = Registration {
            coordinator: self,
            ticket,
        };
        self.wait_for(ticket, fs, limit, cancel)
    }

    fn wait_for(
        &self,
        ticket: u64,
        fs: &std::sync::Arc<dyn FileSystem>,
        limit: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u8>, AppError> {
        use std::sync::atomic::Ordering;
        let mut state = self.lock();
        loop {
            // When leaving, also remove the registration inside the same lock. If removing it were
            // left to the Drop of `Registration` (after the lock is released), in that gap the next
            // leader would re-read it as a "request that has not arrived yet".
            if let Some(result) = state.done.remove(&ticket) {
                state.pending.retain(|p| p.ticket != ticket);
                return result;
            }
            if cancel.load(Ordering::Relaxed) {
                state.pending.retain(|p| p.ticket != ticket);
                return Err(cancelled_read());
            }
            if !state.reading {
                let batch: Vec<(u64, std::path::PathBuf)> = state
                    .pending
                    .iter()
                    .filter(|p| {
                        std::sync::Arc::ptr_eq(&p.fs, fs)
                            && p.limit == limit
                            && !state.done.contains_key(&p.ticket)
                            // Do not read the request of a waiter that was canceled while sleeping
                            // (#2679).
                            // SAFETY: the lock is held, and `p` is on `pending`.
                            && !unsafe { p.cancel.is_set() }
                    })
                    .map(|p| (p.ticket, p.path.clone()))
                    .collect();
                // Our own request is excluded only when we were canceled after the check above. Do
                // not open the archive for an empty batch read; leave through the cancellation
                // check at the top of the loop.
                if batch.is_empty() {
                    continue;
                }
                state.reading = true;
                drop(state);
                let reading = ReadingGuard(self);
                self.read_batch(fs.as_ref(), &batch, limit, cancel);
                #[cfg(test)]
                if let Some(hook) = self.after_batch.lock().unwrap().as_ref() {
                    hook(self);
                }
                // "Reading" is lowered inside the same lock in which the registration is removed at
                // the top of the loop (#2670).
                state = self.lock();
                reading.release(&mut state);
                continue;
            }
            state = self
                .changed
                .wait_timeout(state, ARCHIVE_READ_POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Reads `batch` in one pass, puts the results into `done` in the order they arrive, and wakes
    /// the waiters. `cancel` is the leader's cancellation.
    fn read_batch(
        &self,
        fs: &dyn FileSystem,
        batch: &[(u64, std::path::PathBuf)],
        limit: u64,
        cancel: &std::sync::atomic::AtomicBool,
    ) {
        use std::sync::atomic::Ordering;
        let paths: Vec<&std::path::Path> = batch.iter().map(|(_, p)| p.as_path()).collect();
        let delivered = vec![std::cell::Cell::new(false); batch.len()];
        let mut deliver = |i: usize, result: Result<Vec<u8>, AppError>| {
            let Some(&(ticket, _)) = batch.get(i) else {
                return;
            };
            delivered[i].set(true);
            // If the leader was canceled, the failure may be that of a read stopped by the
            // cancellation. Do not hand it to the waiter; let it be re-read under the next leader.
            if result.is_err() && cancel.load(Ordering::Relaxed) {
                return;
            }
            let mut state = self.lock();
            if state.pending.iter().any(|p| p.ticket == ticket) {
                state.done.insert(ticket, result);
                self.changed.notify_all();
            }
        };
        fs.read_many_bounded(&paths, limit, Some(cancel), &mut deliver);
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        // Even for a file system that broke the contract (once per index), fill in with a failure
        // so that waiters do not repeat re-reading.
        let missing: Vec<usize> = (0..batch.len()).filter(|&i| !delivered[i].get()).collect();
        for i in missing {
            deliver(
                i,
                Err(AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-unexpected-state",
                        "archive entry was not delivered",
                    )
                    .into_io(std::io::ErrorKind::Other),
                )),
            );
        }
    }
}

/// The thumbnail resolution backend (`IShellItemImageFactory`). When `RoleKind::Thumbnail` is
/// submitted, the submitter (`RolesController::submit_role_jobs`) chooses it by kind (#534). If
/// generation fails, or for a virtual path such as cloud, it falls back to the icon index. An image
/// inside an archive is generated by reading its contents (#1445).
pub struct ThumbnailResolver {
    /// The default request size (square, in pixels). The fallback used when the per-item
    /// [`RoleItem::thumb_size`](crate::application::roles_updater::RoleItem::thumb_size) is
    /// unspecified (`0` or less).
    size: i32,
    /// The tuning used when falling back to an icon (#1374).
    tuning: IconTuning,
    /// Whether to return only real thumbnails (#1435). With `SIIGBF_BIGGERSIZEOK` alone, even for
    /// an item that cannot make a thumbnail the shell returns an image of a large icon as a
    /// success. That is fine for the grid (a picture to fill the frame is needed), but attached to
    /// an info chip it would only show "an enlargement of the same icon", so for the chip
    /// `SIIGBF_THUMBNAILONLY` is added to make it fail and fall back to the icon.
    thumbnail_only: bool,
}

impl ThumbnailResolver {
    pub fn new() -> Self {
        Self::with_tuning(IconTuning::default())
    }

    /// Creates one with the icon acquisition tuning given (#1374).
    pub fn with_tuning(tuning: IconTuning) -> Self {
        Self {
            size: DEFAULT_THUMBNAIL_SIZE,
            tuning,
            thumbnail_only: false,
        }
    }

    /// A resolver that returns only real thumbnails (for info chips, #1435). An item that cannot
    /// make a thumbnail falls back to an icon (the caller reads `RoleValue::Icon` as "no picture").
    pub fn thumbnail_only(tuning: IconTuning) -> Self {
        Self {
            thumbnail_only: true,
            ..Self::with_tuning(tuning)
        }
    }

    /// Generates the thumbnail of a real file. `size` is the request size (square, in real pixels).
    /// On failure it returns `Err`, and the caller falls back to an icon.
    ///
    /// The persistent cache across sessions is created by this `GetImage` in the OS's thumbnail
    /// cache (thumbcache), so the app does not keep one (#1399. Hits from another process, the size
    /// tier and expiry by modification time were measured; see "Thumbnail resolution" in
    /// `docs/dev/specs/ui/listview.md`). When adding a flag other than `SIIGBF_BIGGERSIZEOK`
    /// (`SIIGBF_ICONONLY` / `SIIGBF_MEMORYONLY` / `SIIGBF_INCACHEONLY` etc.), measure this premise
    /// again.
    fn generate(
        &self,
        path: &std::path::Path,
        size: i32,
    ) -> Result<Box<dyn ThumbBitmap>, AppError> {
        let path_str = path.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `path_wide` is null-terminated UTF-16. COM is already STA-initialized on the
        // worker thread. The `HBITMAP` created is immediately stored in the owning wrapper
        // `GdiThumbBitmap` and managed by RAII.
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None)
                .map_err(|e| AppError::Io(e.into()))?;
            let factory: IShellItemImageFactory =
                item.cast().map_err(|e| AppError::Io(e.into()))?;
            let size = SIZE { cx: size, cy: size };
            let flags = if self.thumbnail_only {
                SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY
            } else {
                SIIGBF_BIGGERSIZEOK
            };
            let hbitmap = factory
                .GetImage(size, flags)
                .map_err(|e| AppError::Io(e.into()))?;
            Ok(Box::new(GdiThumbBitmap(hbitmap)))
        }
    }

    /// Reads an image entry inside an archive and generates a thumbnail (#1445). `size` is the
    /// request size (square, in real pixels), and a shrinking decode is done only when the long
    /// side exceeds it. On failure it is `Err` (the caller falls back to an icon).
    ///
    /// The OS's thumbcache does not handle the inside of an archive, so there is no disk cache
    /// (only the view-side LRU). This is an entry point that does not ask for a key
    /// (`read_many_bounded`), so if the archive is encrypted and there is no key, it is `Err` =
    /// icon. Reading goes through [`ArchiveReadCoordinator`], which reads together in one pass with
    /// the requests waiting at the same time (#2636). RAR is serialized by the process-wide unrar
    /// lock.
    fn generate_from_entry(
        &self,
        fs: &std::sync::Arc<dyn FileSystem>,
        path: &std::path::Path,
        size: i32,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Box<dyn ThumbBitmap>, AppError> {
        let bytes = ARCHIVE_READS.read(fs, path, MAX_IMAGE_BYTES + 1, cancel)?;
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err(AppError::Io(
                ErrorDetail::with_diagnostic(
                    "error-detail-unexpected-state",
                    "archive image entry exceeds the size cap",
                )
                .into_io(std::io::ErrorKind::InvalidData),
            ));
        }
        let dib =
            wic_image::decode_image_to_dib(&bytes, Some(size.max(1) as u32)).map_err(|_| {
                AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-unexpected-state",
                        "archive image entry could not be decoded",
                    )
                    .into_io(std::io::ErrorKind::InvalidData),
                )
            })?;
        Ok(Box::new(dib))
    }

    /// The request size for this one item (square, in real pixels, #883).
    ///
    /// If the view's icon size tier is carried in [`RoleItem::thumb_size`], that is used; if it is
    /// not (`0` or less), this resolver's default size is used. A caller that has no tier, such as
    /// the tree's icon resolution, passes `0`, so this is a branch of "default if unspecified"
    /// rather than a simple `max`.
    fn requested_size(&self, item: &RoleItem) -> i32 {
        if item.thumb_size > 0 {
            item.thumb_size
        } else {
            self.size
        }
    }

    /// Returns the fallback value to the icon index. The decision and the acquisition are left to
    /// [`resolve_icon`] (#1374. The icon acquisition tuning applies to the fallback after a
    /// thumbnail generation failure too).
    ///
    /// Not [`resolve_role_icon`](crate::infrastructure::system_icon::resolve_role_icon): the view
    /// discards an icon that answers a thumbnail request, so the Drive API icon of #3067 would
    /// never be shown here, yet its fetch would hold the thumbnail lane for the network timeout.
    fn icon_fallback(&self, item: &RoleItem) -> RoleValue {
        // The chip variant (#1435) reads the icon as "no picture" and throws it away, so it does
        // not go to the shell for it (over a network, an individual `SHGetFileInfoW` would be
        // wasted I/O).
        if self.thumbnail_only {
            return RoleValue::Icon(crate::application::item_model::IconRef::default());
        }
        RoleValue::Icon(resolve_icon(
            &item.path,
            item.file_type,
            &item.name,
            item.is_virtual,
            &self.tuning,
        ))
    }
}

/// Whether the extension of the name (or of the path if the name has none) is an image.
fn is_image_name(name: &str, path: &std::path::Path) -> bool {
    let ext = std::path::Path::new(name)
        .extension()
        .or_else(|| path.extension())
        .and_then(|e| e.to_str());
    classify_ext(ext) == PreviewCategory::Image
}

impl Default for ThumbnailResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl RoleResolver for ThumbnailResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        self.resolve_cancellable(item, kind, &std::sync::atomic::AtomicBool::new(false))
    }

    fn resolve_cancellable(
        &self,
        item: &RoleItem,
        kind: RoleKind,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<RoleValue, AppError> {
        match kind {
            RoleKind::Thumbnail => {
                // A virtual path such as cloud is out of scope (icon). But an image inside an
                // archive (with `entry_fs`) is generated by reading its contents (#1445). An item
                // that is not an image falls to an icon without being read.
                if item.is_virtual {
                    if let Some(RoleEntryFs(fs)) = item.entry_fs.as_ref()
                        && is_image_name(&item.name, &item.path)
                        && let Ok(thumb) = self.generate_from_entry(
                            fs,
                            &item.path,
                            self.requested_size(item),
                            cancel,
                        )
                    {
                        return Ok(RoleValue::Thumbnail(thumb));
                    }
                    return Ok(self.icon_fallback(item));
                }
                match self.generate(&item.path, self.requested_size(item)) {
                    Ok(thumb) => Ok(RoleValue::Thumbnail(thumb)),
                    // A generation failure (unsupported extension, inaccessible, etc.) falls back
                    // to an icon.
                    Err(_) => Ok(self.icon_fallback(item)),
                }
            }
            // An Icon does not come here given the selection wiring, but fall back to an icon
            // defensively.
            RoleKind::Icon => Ok(self.icon_fallback(item)),
            // The cloud sync state (#1105) is handled by `SyncStatusResolver`. If it comes here,
            // "no state".
            RoleKind::SyncStatus => Ok(RoleValue::SyncStatus(None)),
            // The Zone.Identifier zone (#1373) is handled by `ZoneIdResolver`. If it comes here,
            // "no state".
            RoleKind::ZoneId => Ok(RoleValue::ZoneId(None)),
            // The metadata (#1385) is handled by `MetadataResolver`. If it comes here, "no value".
            RoleKind::Metadata => Ok(RoleValue::Metadata(None)),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::io::Write;

    fn make_role_item(path: std::path::PathBuf) -> RoleItem {
        make_role_item_sized(path, 0)
    }

    /// A `RoleItem` with the request size (#883) given explicitly. `0` is an instruction to use the
    /// resolver's default size.
    fn make_role_item_sized(path: std::path::PathBuf, thumb_size: i32) -> RoleItem {
        RoleItem {
            index: 0,
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            file_type: FileType::File,
            is_virtual: false,
            thumb_size,
            entry_fs: None,
            remote_icon_mime: None,
        }
    }

    /// Hand-builds a single-color 24bpp BMP of width and height `n` (a real image is prepared
    /// without an external encoder).
    fn make_bmp(n: i32) -> Vec<u8> {
        let (width, height) = (n, n);
        let row_bytes = (((width * 3) + 3) / 4) * 4; // padded to a 4-byte boundary
        let pixel_bytes = (row_bytes * height) as usize;
        let file_size = 54 + pixel_bytes;
        let mut buf = Vec::with_capacity(file_size);
        // BITMAPFILEHEADER (14 bytes)
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&(file_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved1
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved2
        buf.extend_from_slice(&54u32.to_le_bytes()); // offBits
        // BITMAPINFOHEADER (40 bytes)
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // planes
        buf.extend_from_slice(&24u16.to_le_bytes()); // bitCount
        buf.extend_from_slice(&0u32.to_le_bytes()); // compression = BI_RGB
        buf.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // sizeImage
        buf.extend_from_slice(&2835i32.to_le_bytes()); // xPelsPerMeter (~72dpi)
        buf.extend_from_slice(&2835i32.to_le_bytes()); // yPelsPerMeter
        buf.extend_from_slice(&0u32.to_le_bytes()); // clrUsed
        buf.extend_from_slice(&0u32.to_le_bytes()); // clrImportant
        // Pixels (filled with blue; BGR order)
        for _ in 0..height {
            let mut written = 0;
            for _ in 0..width {
                buf.extend_from_slice(&[0xFF, 0x00, 0x00]); // B, G, R
                written += 3;
            }
            while written < row_bytes {
                buf.push(0);
                written += 1;
            }
        }
        buf
    }

    /// Confirms that `IShellItemImageFactory::GetImage` returns a valid `HBITMAP` for a real image
    /// file (a tempfile BMP) (#534 Phase 2). It needs the Win32 shell API, so it runs only on
    /// Windows.
    #[test]
    fn get_image_returns_valid_hbitmap_for_real_image() {
        // COM initialization equivalent to a worker thread (in production the Concurrent lane of
        // JobManager does it).
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thumb_test.bmp");
        std::fs::File::create(&path)
            .unwrap()
            .write_all(&make_bmp(8))
            .unwrap();

        let resolver = ThumbnailResolver::new();
        let item = make_role_item(path);
        let value = resolver
            .resolve(&item, RoleKind::Thumbnail)
            .expect("resolve should succeed");
        match value {
            RoleValue::Thumbnail(thumb) => {
                assert_ne!(
                    thumb.hbitmap(),
                    0,
                    "generated HBITMAP handle must be non-null"
                );
                // DeleteObject is called on Drop (leak verification is done on the Phase 3 cache
                // side).
            }
            other => {
                panic!("expected a thumbnail HBITMAP for a real BMP, got {other:?}")
            }
        }
    }

    /// For an item that cannot make a thumbnail (text), the default resolver returns an image of an
    /// icon as the thumbnail, and the chip variant (`thumbnail_only`) falls to an icon (#1435). The
    /// former is the very reason `thumbnail_only` is needed, and if the shell's behavior changes
    /// this test reports it.
    #[test]
    fn thumbnail_only_rejects_items_without_a_real_thumbnail() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("note.txt");
        std::fs::write(&text, b"hello").unwrap();
        let image = dir.path().join("pic.bmp");
        std::fs::File::create(&image)
            .unwrap()
            .write_all(&make_bmp(8))
            .unwrap();

        let plain = ThumbnailResolver::new();
        assert!(
            matches!(
                plain.resolve(&make_role_item(text.clone()), RoleKind::Thumbnail),
                Ok(RoleValue::Thumbnail(_))
            ),
            "the default resolver returns an image of an icon even for text (premise)"
        );
        let tip = ThumbnailResolver::thumbnail_only(IconTuning::default());
        assert!(
            matches!(
                tip.resolve(&make_role_item(text), RoleKind::Thumbnail),
                Ok(RoleValue::Icon(_))
            ),
            "the chip variant returns no picture for text"
        );
        assert!(
            matches!(
                tip.resolve(&make_role_item(image), RoleKind::Thumbnail),
                Ok(RoleValue::Thumbnail(_))
            ),
            "even the chip variant returns a thumbnail for an image"
        );
    }

    /// The per-item request size (#883) decides the value passed to `GetImage`, and only an
    /// unspecified one (`0` or less) falls to the default.
    ///
    /// The pixel count of the `HBITMAP` actually returned is not verified. With
    /// `SIIGBF_BIGGERSIZEOK` a cached size "at least the request" can be returned, so pinning a
    /// value whose dimensions change at the shell's convenience would make the test fail depending
    /// on the environment. What is to be protected here is "whether the view's tier reaches the
    /// request" = this branch only.
    #[test]
    fn requested_size_prefers_the_per_item_value() {
        let resolver = ThumbnailResolver::new();
        let path = std::path::PathBuf::from("dummy.bmp");
        for requested in [1, 96, 144, 192, 4096] {
            assert_eq!(
                resolver.requested_size(&make_role_item_sized(path.clone(), requested)),
                requested,
                "the request size {requested} must be used as it is"
            );
        }
        // Unspecified (a tree etc. that has no tier) and invalid values fall to the default.
        for unset in [0, -1] {
            assert_eq!(
                resolver.requested_size(&make_role_item_sized(path.clone(), unset)),
                DEFAULT_THUMBNAIL_SIZE,
                "{unset}"
            );
        }
    }

    /// A virtual path such as cloud (without `entry_fs`) is out of scope for thumbnail generation
    /// and falls back to an icon.
    #[test]
    fn virtual_item_falls_back_to_icon() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let resolver = ThumbnailResolver::new();
        let item = RoleItem {
            index: 0,
            path: "gdrive://some/file_id".into(),
            file_type: FileType::File,
            name: "photo.jpg".into(),
            is_virtual: true,
            thumb_size: 0,
            entry_fs: None,
            remote_icon_mime: None,
        };
        let value = resolver.resolve(&item, RoleKind::Thumbnail).unwrap();
        assert!(
            matches!(value, RoleValue::Icon(_)),
            "virtual items must fall back to an icon"
        );
    }

    // ---- Entries inside an archive (#1445) ----

    use crate::application::roles_updater::RoleEntryFs as EntryFs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn archive_item(name: &str, fs: Arc<dyn FileSystem>) -> RoleItem {
        RoleItem {
            index: 0,
            path: name.into(),
            file_type: FileType::File,
            name: name.rsplit('/').next().unwrap().to_string(),
            is_virtual: true,
            thumb_size: 96,
            entry_fs: Some(EntryFs(fs)),
            remote_icon_mime: None,
        }
    }

    /// A test file system that counts the calls of `open_read_bounded` and returns the result of
    /// `reader`.
    struct CountingFs {
        calls: AtomicUsize,
        /// Whether `open_read_bounded` received `cancel` as `Some`.
        saw_cancel: std::sync::atomic::AtomicBool,
        make: Box<dyn Fn() -> Result<Box<dyn std::io::Read + Send>, AppError> + Send + Sync>,
    }

    impl FileSystem for CountingFs {
        fn list_directory(
            &self,
            _path: &std::path::Path,
            _sink: &mut dyn crate::domain::file_system::ListingSink,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _path: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &std::path::Path) -> Result<crate::domain::FileItem, AppError> {
            Err(AppError::PathNotFound(path.display().to_string()))
        }
        fn open_read(
            &self,
            _path: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            (self.make)()
        }
        fn open_read_bounded(
            &self,
            _path: &std::path::Path,
            limit: u64,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.saw_cancel.store(cancel.is_some(), Ordering::Relaxed);
            Ok(Box::new(std::io::Read::take((self.make)()?, limit)))
        }
    }

    fn counting_fs(
        make: impl Fn() -> Result<Box<dyn std::io::Read + Send>, AppError> + Send + Sync + 'static,
    ) -> Arc<CountingFs> {
        Arc::new(CountingFs {
            calls: AtomicUsize::new(0),
            saw_cancel: std::sync::atomic::AtomicBool::new(false),
            make: Box::new(make),
        })
    }

    /// An image entry inside an archive becomes a thumbnail by reading its contents. It fails if an
    /// implementation that cuts straight to an icon on `is_virtual` remains.
    #[test]
    fn archive_image_entry_yields_thumbnail() {
        use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("pics.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("pics/photo.bmp", options).unwrap();
        zip.write_all(&make_bmp(32)).unwrap();
        zip.finish().unwrap();
        let fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
            zip_path,
            Arc::new(ZipArchiveProvider::default()),
        ));

        let value = ThumbnailResolver::new()
            .resolve(&archive_item("pics/photo.bmp", fs), RoleKind::Thumbnail)
            .unwrap();
        match value {
            RoleValue::Thumbnail(thumb) => assert_ne!(thumb.hbitmap(), 0),
            other => panic!("expected a thumbnail for an archive image, got {other:?}"),
        }
    }

    /// A non-image entry inside an archive falls to an icon without being read (`open_read_bounded`
    /// 0 times).
    #[test]
    fn archive_non_image_entry_is_not_read() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(b"hello".to_vec()))));
        let item = archive_item("readme.txt", fs.clone());
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }

    /// An image inside an archive that exceeds the limit (`MAX_IMAGE_BYTES`) falls to an icon
    /// without being decoded.
    ///
    /// The head is a valid BMP, and the rest is padded with zeros up to the limit + 1. WIC can
    /// decode a BMP while ignoring the leftover after it, so if the limit check were removed a
    /// thumbnail would be returned and the test would fail (with zero-only contents, a decode
    /// failure would also give an icon, and it could not be told whether the limit was honored).
    #[test]
    fn archive_entry_over_cap_falls_back() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| {
            let bmp = make_bmp(8);
            let pad = MAX_IMAGE_BYTES + 1 - bmp.len() as u64;
            Ok(Box::new(std::io::Read::chain(
                std::io::Cursor::new(bmp),
                std::io::Read::take(std::io::repeat(0), pad),
            )))
        });
        let item = archive_item("big.bmp", fs.clone());
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 1);
    }

    /// An encrypted entry with no key (`ArchivePasswordRequired`) falls to an icon instead of
    /// becoming an error.
    #[test]
    fn archive_password_required_falls_back() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Err(AppError::ArchivePasswordRequired("a.zip".into())));
        let item = archive_item("secret.png", fs);
        let value = ThumbnailResolver::new()
            .resolve(&item, RoleKind::Thumbnail)
            .expect("password-less encrypted entry must not error");
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
    }

    /// The job's cancel flag reaches the provider's read as `Some`. It fails if `None` is passed.
    #[test]
    fn archive_read_receives_the_job_cancel_flag() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(make_bmp(8)))));
        let item = archive_item("a.bmp", fs.clone());
        let cancel = std::sync::atomic::AtomicBool::new(false);
        ThumbnailResolver::new()
            .resolve_cancellable(&item, RoleKind::Thumbnail, &cancel)
            .unwrap();
        assert_eq!(fs.calls.load(Ordering::Relaxed), 1);
        assert!(fs.saw_cancel.load(Ordering::Relaxed));
    }

    /// A canceled job falls to an icon without reading the archive. It fails if there is no
    /// cancellation check after acquiring the gate.
    #[test]
    fn cancelled_archive_job_does_not_read() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(make_bmp(8)))));
        let item = archive_item("a.bmp", fs.clone());
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let value = ThumbnailResolver::new()
            .resolve_cancellable(&item, RoleKind::Thumbnail, &cancel)
            .unwrap();
        assert!(matches!(value, RoleValue::Icon(_)), "{value:?}");
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }

    /// The default implementation of `FileSystem::read_many_bounded`, when already canceled, does
    /// not go to read and delivers `OperationCancelled` exactly once to each index (#2636).
    #[test]
    fn default_read_many_bounded_honours_cancel() {
        let fs = counting_fs(|| Ok(Box::new(std::io::Cursor::new(b"x".to_vec()))));
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let mut got: Vec<(usize, bool)> = Vec::new();
        fs.read_many_bounded(
            &[std::path::Path::new("a"), std::path::Path::new("b")],
            16,
            Some(&cancel),
            &mut |i, r| got.push((i, matches!(r, Err(AppError::OperationCancelled)))),
        );
        got.sort();
        assert_eq!(got, vec![(0, true), (1, true)]);
        assert_eq!(fs.calls.load(Ordering::Relaxed), 0);
    }

    /// A file system that records the number and contents of batch reads (`read_many_bounded`) and
    /// stops **only the first one** at a gate. Each item returns the bytes of its path string. If
    /// the leader's cancellation is set, it returns every item as canceled (the same behavior as
    /// the default implementation).
    struct BatchFs {
        batches: std::sync::Mutex<Vec<Vec<String>>>,
        gate: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
    }

    impl FileSystem for BatchFs {
        fn list_directory(
            &self,
            _path: &std::path::Path,
            _sink: &mut dyn crate::domain::file_system::ListingSink,
            _cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _path: &std::path::Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &std::path::Path) -> Result<crate::domain::FileItem, AppError> {
            Err(AppError::PathNotFound(path.display().to_string()))
        }
        fn read_many_bounded(
            &self,
            paths: &[&std::path::Path],
            _limit: u64,
            cancel: Option<&std::sync::atomic::AtomicBool>,
            on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
        ) {
            self.batches
                .lock()
                .unwrap()
                .push(paths.iter().map(|p| p.display().to_string()).collect());
            let _ = self.started.lock().unwrap().send(());
            let gate = self.gate.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv();
            }
            let cancelled = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
            for (i, p) in paths.iter().enumerate() {
                if cancelled {
                    on_entry(i, Err(AppError::OperationCancelled));
                } else {
                    on_entry(i, Ok(p.display().to_string().into_bytes()));
                }
            }
        }
    }

    /// `BatchFs`, the sender that opens its gate, and the receiver that is notified when a batch
    /// read starts.
    fn batch_fs() -> (
        Arc<BatchFs>,
        std::sync::mpsc::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    ) {
        let (open, gate) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let fs = Arc::new(BatchFs {
            batches: std::sync::Mutex::new(Vec::new()),
            gate: std::sync::Mutex::new(Some(gate)),
            started: std::sync::Mutex::new(started_tx),
        });
        (fs, open, started_rx)
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    /// Waits until `n` requests are registered at the gateway (waits on the state, not on a fixed
    /// sleep).
    fn wait_pending(coordinator: &ArchiveReadCoordinator, n: usize) {
        let deadline = std::time::Instant::now() + WAIT;
        while coordinator.lock().pending.len() < n {
            assert!(
                std::time::Instant::now() < deadline,
                "the {n} requests do not all arrive"
            );
            std::thread::yield_now();
        }
    }

    /// Requests that arrive while the leader is reading are gathered into the next single batch
    /// read (#2636). An implementation that reads one at a time (the old gate) would make 6 batch
    /// reads and fail.
    #[test]
    fn coordinator_batches_waiting_requests_into_one_read() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, started) = batch_fs();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        std::thread::scope(|s| {
            let leader = s.spawn(|| {
                coordinator.read(
                    &dyn_fs,
                    std::path::Path::new("a"),
                    16,
                    &std::sync::atomic::AtomicBool::new(false),
                )
            });
            started
                .recv_timeout(WAIT)
                .expect("the first batch read does not start");
            let waiters: Vec<_> = ["b", "c", "d", "e", "f"]
                .into_iter()
                .map(|name| {
                    let (coordinator, dyn_fs) = (&coordinator, &dyn_fs);
                    s.spawn(move || {
                        (
                            name,
                            coordinator.read(
                                dyn_fs,
                                std::path::Path::new(name),
                                16,
                                &std::sync::atomic::AtomicBool::new(false),
                            ),
                        )
                    })
                })
                .collect();
            wait_pending(&coordinator, 6);
            open.send(()).unwrap();
            assert_eq!(leader.join().unwrap().unwrap(), b"a");
            for waiter in waiters {
                let (name, result) = waiter.join().unwrap();
                assert_eq!(result.unwrap(), name.as_bytes());
            }
        });
        let batches = fs.batches.lock().unwrap().clone();
        assert_eq!(batches.len(), 2, "{batches:?}");
        let mut second = batches[1].clone();
        second.sort();
        assert_eq!(second, ["b", "c", "d", "e", "f"]);
        assert!(coordinator.lock().pending.is_empty());
        assert!(coordinator.lock().done.is_empty());
    }

    /// A request canceled while waiting leaves without waiting for the leader's read to finish, and
    /// does not enter the batch read after it left. If it kept waiting on the condition variable
    /// without looking at the cancellation, it would not leave until the gate is opened, and the
    /// test would fail. The window in which it is canceled while asleep and the next batch read is
    /// built before it leaves is covered by
    /// `coordinator_batch_skips_waiter_cancelled_while_asleep`.
    #[test]
    fn coordinator_cancelled_waiter_leaves_without_read() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, started) = batch_fs();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        let waiter_cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let leader = s.spawn(|| {
                coordinator.read(
                    &dyn_fs,
                    std::path::Path::new("a"),
                    16,
                    &std::sync::atomic::AtomicBool::new(false),
                )
            });
            started
                .recv_timeout(WAIT)
                .expect("the first batch read does not start");
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            s.spawn(|| {
                let done_tx = done_tx;
                let result =
                    coordinator.read(&dyn_fs, std::path::Path::new("b"), 16, &waiter_cancel);
                done_tx.send(result).unwrap();
            });
            wait_pending(&coordinator, 2);
            waiter_cancel.store(true, Ordering::Relaxed);
            let result = done_rx
                .recv_timeout(WAIT)
                .expect("the canceled waiter does not leave");
            assert!(
                matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted),
                "{result:?}"
            );
            open.send(()).unwrap();
            assert_eq!(leader.join().unwrap().unwrap(), b"a");
        });
        assert_eq!(*fs.batches.lock().unwrap(), vec![vec!["a".to_string()]]);
        assert!(coordinator.lock().pending.is_empty());
    }

    /// Registers the request of a waiter sleeping on the condition variable, without running a
    /// waiter thread.
    ///
    /// It does not go through `read`, so it is outside the invariant of [`CancelRef`] (removed
    /// before returning from `read`). Keep `cancel` alive longer than `coordinator`, and remove the
    /// registration yourself at the end of the test.
    fn register_sleeping(
        coordinator: &ArchiveReadCoordinator,
        fs: &Arc<dyn FileSystem>,
        path: &str,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> u64 {
        let mut state = coordinator.lock();
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.pending.push(PendingRead {
            ticket,
            fs: fs.clone(),
            path: path.into(),
            limit: 16,
            cancel: CancelRef::new(cancel),
        });
        ticket
    }

    /// The request of a waiter canceled while sleeping on the condition variable does not enter a
    /// batch read built before that waiter wakes and removes itself (#2679). The wake-up order
    /// cannot be decided with threads, so the state "registered, canceled, and not yet awake" is
    /// built directly. If cancellation did not exclude it, `"b"` would be mixed into the batch read
    /// and the test would fail, and if `"d"`, which is not canceled, were excluded too it would be
    /// missing and the test would fail.
    #[test]
    fn coordinator_batch_skips_waiter_cancelled_while_asleep() {
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        let not_cancelled = std::sync::atomic::AtomicBool::new(false);
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, _started) = batch_fs();
        open.send(()).unwrap();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        let asleep = register_sleeping(&coordinator, &dyn_fs, "b", &cancelled);
        let control = register_sleeping(&coordinator, &dyn_fs, "d", &not_cancelled);
        let result = coordinator.read(&dyn_fs, std::path::Path::new("c"), 16, &not_cancelled);
        assert_eq!(result.unwrap(), b"c");
        let mut batches = fs.batches.lock().unwrap().clone();
        batches.iter_mut().for_each(|b| b.sort());
        assert_eq!(batches, vec![vec!["c".to_string(), "d".to_string()]]);
        let mut state = coordinator.lock();
        // The leader does not remove the registration of a sleeping waiter (the waiter removes it
        // itself when it wakes).
        assert!(state.pending.iter().any(|p| p.ticket == asleep));
        assert!(!state.done.contains_key(&asleep));
        assert!(state.done.contains_key(&control));
        state.pending.clear();
        state.done.clear();
    }

    /// Even if the leader is canceled, the waiter does not fail (= icon) and instead re-reads under
    /// the next leader and gets the correct bytes. Handing the failure of a read stopped by the
    /// cancellation to the waiter would fail the test.
    ///
    /// The canceled leader's own request does not enter the next batch read, and the leader returns
    /// with `Interrupted` (#2670). The seam widens the gap "from returning from the batch read
    /// until retaking the lock", and if "reading" has already been lowered at that point, it waits
    /// until the next leader's batch read starts. If lowering "reading" and removing the
    /// registration happened under different locks, the next batch read would be `["a", "b"]` and
    /// the test would fail deterministically.
    #[test]
    fn coordinator_leader_cancel_does_not_fail_others() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs, open, started) = batch_fs();
        let dyn_fs: Arc<dyn FileSystem> = fs.clone();
        let hook_fs = fs.clone();
        *coordinator.after_batch.lock().unwrap() = Some(Box::new(move |c| {
            if c.lock().reading {
                return;
            }
            let deadline = std::time::Instant::now() + WAIT;
            while hook_fs.batches.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline
            {
                std::thread::yield_now();
            }
        }));
        let leader_cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let leader = s
                .spawn(|| coordinator.read(&dyn_fs, std::path::Path::new("a"), 16, &leader_cancel));
            started
                .recv_timeout(WAIT)
                .expect("the first batch read does not start");
            let waiter = s.spawn(|| {
                coordinator.read(
                    &dyn_fs,
                    std::path::Path::new("b"),
                    16,
                    &std::sync::atomic::AtomicBool::new(false),
                )
            });
            wait_pending(&coordinator, 2);
            leader_cancel.store(true, Ordering::Relaxed);
            open.send(()).unwrap();
            let result = leader.join().unwrap();
            assert!(
                matches!(&result, Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted),
                "{result:?}"
            );
            assert_eq!(waiter.join().unwrap().unwrap(), b"b");
        });
        let batches = fs.batches.lock().unwrap().clone();
        assert_eq!(batches, vec![vec!["a".to_string()], vec!["b".to_string()]]);
    }

    /// Requests for another file system (another archive) are not mixed into the same batch read.
    /// If they were, the file system of archive A would read a path of archive B.
    #[test]
    fn coordinator_does_not_mix_filesystems() {
        let coordinator = ArchiveReadCoordinator::new();
        let (fs1, open1, started1) = batch_fs();
        let (fs2, open2, _started2) = batch_fs();
        open2.send(()).unwrap();
        let dyn_fs1: Arc<dyn FileSystem> = fs1.clone();
        let dyn_fs2: Arc<dyn FileSystem> = fs2.clone();
        let no_cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let leader =
                s.spawn(|| coordinator.read(&dyn_fs1, std::path::Path::new("a"), 16, &no_cancel));
            started1
                .recv_timeout(WAIT)
                .expect("the first batch read does not start");
            let same =
                s.spawn(|| coordinator.read(&dyn_fs1, std::path::Path::new("b"), 16, &no_cancel));
            let other =
                s.spawn(|| coordinator.read(&dyn_fs2, std::path::Path::new("x"), 16, &no_cancel));
            wait_pending(&coordinator, 3);
            open1.send(()).unwrap();
            assert_eq!(leader.join().unwrap().unwrap(), b"a");
            assert_eq!(same.join().unwrap().unwrap(), b"b");
            assert_eq!(other.join().unwrap().unwrap(), b"x");
        });
        assert_eq!(
            *fs1.batches.lock().unwrap(),
            vec![vec!["a".to_string()], vec!["b".to_string()]]
        );
        assert_eq!(*fs2.batches.lock().unwrap(), vec![vec!["x".to_string()]]);
    }
}
