//! Writing to the extraction destination (#2081).
//!
//! `ArchiveSource` (`archive_source.rs`, #2074) resumes a transient network error on the
//! **reading side** of an archive (`is_transient_network_error`; measured as os error 59
//! `ERROR_UNEXP_NET_ERR`) with reopen + seek. When the extraction destination is a NAS, the same
//! failure also occurs on the **writing side**, but it carries a different problem from reading.
//! **Even if `write` returns `Ok`, the bytes have not necessarily reached the other end (the SMB
//! server).** The default cached write (buffered I/O) returns success as soon as `WriteFile` has
//! written to the client-side cache, so even if a momentary drop occurs right after, the app
//! cannot see it, and it cannot hold a starting point for resuming ("how far was written for
//! sure").
//!
//! The measurement of #2081 (a check that hit the Win32 API directly against the Buffalo NAS `L:`
//! of the development machine; `extract_nas_probe`, which runs the extraction `L:`→`L:` 6 times on
//! the same NAS, also completed 6/6 with byte-identical output, including 1 resume on the writing
//! side) confirmed that
//!
//! - for a synchronous write on a file opened with `FILE_FLAG_NO_BUFFERING`, the `Ok` of
//!   `WriteFile` means **the server's ack** (the same route as `robocopy /J`). 42 to 62 MiB/s,
//!   with content and length matching in the measurement.
//! - `FILE_FLAG_WRITE_THROUGH` dropped in speed to 0.5 to 3 MiB/s and failed 5 times out of 5
//!   (slower than a cached write and not a basis for resuming). Not adopted.
//!
//! Therefore only for [`OutputMode::Unbuffered`] (aimed at a NAS, decided by `is_network_path`)
//! does [`ExtractOutput`] open with NO_BUFFERING, and it advances the `acked` of [`ExtractOutput`]
//! only by the amount for which the `Ok` of `write` returned, holding it as the position that
//! "surely reached the other end". On a failure it reopens, seeks to `acked` again, and rewrites
//! from there. **`OutputMode::Cached` (aimed at local) does not resume** — the `Ok` of a cached
//! write is no proof of arrival, and resuming by trusting `acked` could cause either a double
//! write or a gap, so the failure is returned to the caller as it is (the entry point of the
//! extraction does "delete the half-written output and redo" as before).
//!
//! NO_BUFFERING has constraints — the address of the write buffer, and the offset and length of
//! each `write`, must be multiples of the sector size (4096 is enough here; the actual sector
//! size of NTFS/SMB is at most this). [`ExtractOutput`] accumulates input in a window
//! ([`AlignedBuffer`]) of 256 KiB aligned to 4096 bytes and writes it out each time the window
//! fills. A fractional length at the end is zero-padded to a 4096 boundary and written, and then
//! truncated to the logical length with `set_len` on the **same handle** (confirmed to work on a
//! real machine).
//!
//! **That the reopened target is the same file is verified not by path but by identity** (the same
//! rule as #2102; review P2 of PR#2123). The reopen does an `open` by path, so if another process
//! renames the output and puts a different file of the same name there while waiting out a
//! momentary drop, the length gate (`len() >= acked`) alone would write the rest into that file
//! and truncate it at `finish`. The [`SourceFileId`] of the first handle is held, and if the
//! identity of the reopened handle (whether for a resume or for redoing `set_len`) differs, it
//! aborts without resuming.

use super::archive_source::{
    MAX_RETRIES, SourceFileId, SourceIdentity, is_transient_network_error, pause_unless_cancelled,
    verify_reopened_identity,
};
use crate::domain::error::ErrorDetail;
use crate::infrastructure::network_path::is_network_path;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::ops::{Deref, DerefMut};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;

/// The size of the window. Any multiple of 4096 is enough (the alignment constraint of
/// NO_BUFFERING).
const WINDOW_SIZE: usize = 256 * 1024;
/// The alignment unit that NO_BUFFERING requires.
const SECTOR: usize = 4096;

/// Rounds `n` up to a multiple of `align`.
fn align_up(n: usize, align: usize) -> usize {
    n.div_ceil(align) * align
}

/// How the extraction destination is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    /// The default cached write. The `Ok` of `write` does not mean arrival at the other end, so it
    /// does not resume.
    Cached,
    /// A synchronous write with `FILE_FLAG_NO_BUFFERING`. The `Ok` of `write` means the server's
    /// ack, so a transient network error is resumed with reopen + seek to `acked`.
    Unbuffered,
}

impl OutputMode {
    /// [`Self::Unbuffered`] if `dest` is a NAS (a network path), otherwise [`Self::Cached`].
    pub fn for_dest(dest: &Path) -> Self {
        if is_network_path(dest) {
            Self::Unbuffered
        } else {
            Self::Cached
        }
    }
}

/// The operations needed on an opened output handle (implemented for `File`; tests use a mock).
///
/// `len` is the byte length of a file, not the number of elements of a collection, so `is_empty`
/// has no meaning (this suppresses `clippy::len_without_is_empty`).
#[allow(clippy::len_without_is_empty)]
pub trait OutputHandle {
    /// The current file length.
    fn len(&self) -> io::Result<u64>;
    /// Truncates / extends the file length.
    fn set_len(&self, len: u64) -> io::Result<()>;
    /// The identity of the file this handle points at. `Ok(None)` means "a file system that
    /// cannot provide it", and no check is done.
    fn identity(&self) -> io::Result<Option<SourceFileId>>;
}

impl OutputHandle for File {
    fn len(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        File::set_len(self, len)
    }

    fn identity(&self) -> io::Result<Option<SourceFileId>> {
        SourceIdentity::identity(self)
    }
}

/// The means of opening an output handle. In production it is [`FileOutputOpener`]; tests use a
/// mock.
pub trait OutputOpener {
    type Output: Write + Seek + OutputHandle;
    /// Creates anew (truncates if one already exists).
    fn create(&mut self) -> io::Result<Self::Output>;
    /// Reopens the existing file (no truncate, no create).
    fn reopen(&mut self) -> io::Result<Self::Output>;
}

/// The [`OutputOpener`] for `File`.
pub struct FileOutputOpener {
    path: PathBuf,
    mode: OutputMode,
}

impl FileOutputOpener {
    pub fn new(path: PathBuf, mode: OutputMode) -> Self {
        Self { path, mode }
    }

    fn open(&self, create: bool) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true);
        if create {
            options.create(true).truncate(true);
        }
        if self.mode == OutputMode::Unbuffered {
            // `.0` is the raw value (u32) of `FILE_FLAGS_AND_ATTRIBUTES`. `custom_flags` takes raw
            // flag bits (`std::os::windows::fs::OpenOptionsExt`).
            options.custom_flags(FILE_FLAG_NO_BUFFERING.0);
        }
        options.open(&self.path)
    }
}

impl OutputOpener for FileOutputOpener {
    type Output = File;

    fn create(&mut self) -> io::Result<File> {
        self.open(true)
    }

    fn reopen(&mut self) -> io::Result<File> {
        self.open(false)
    }
}

/// The retry common to `create` / `set_len` / `create_dir_all` / deleting a half-written output.
///
/// If `op` fails with a transient network error, it waits with [`pause_unless_cancelled`] and
/// retries, up to [`MAX_RETRIES`] times. If the token is set, it neither waits nor retries and
/// returns the last failure as it is. A failure that is not transient is returned immediately.
pub fn retry_transient_io<T>(
    what: &str,
    pause: Duration,
    token: Option<&AtomicBool>,
    mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut retries = 0u32;
    loop {
        let error = match op() {
            Ok(value) => return Ok(value),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => e,
        };
        if !is_transient_network_error(&error) || retries >= MAX_RETRIES {
            return Err(error);
        }
        if token.is_some_and(|t| t.load(Ordering::Relaxed)) {
            return Err(error);
        }
        retries += 1;
        log::warn!(
            "{what} failed with a transient network error; retrying ({retries}/{MAX_RETRIES}): {error}"
        );
        if !pause_unless_cancelled(pause, token, std::thread::sleep) {
            return Err(error);
        }
    }
}

/// A fixed-length buffer allocated with 4096-byte alignment (the NO_BUFFERING window).
struct AlignedBuffer {
    ptr: *mut u8,
    len: usize,
    layout: std::alloc::Layout,
}

impl AlignedBuffer {
    fn new(len: usize, align: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(len, align)
            .expect("the window size and alignment are fixed values and always valid");
        // SAFETY: `layout` is a valid layout with a non-zero size. `alloc_zeroed` returns null on
        // failure, so it is checked right after.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Self { ptr, len, layout }
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` points at the region allocated in `new` for `layout` (size `len`), and is
        // valid while `self` is alive.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl DerefMut for AlignedBuffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: Same grounds as `deref`. It is `&mut self`, so access is exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: `ptr` / `layout` are the same as what was passed to `alloc_zeroed` in `new`.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) }
    }
}

/// Writing to the extraction destination. Only for `OutputMode::Unbuffered` does it resume a
/// transient network error with reopen + seek. For details, see the module doc.
pub struct ExtractOutput<'a, O: OutputOpener = FileOutputOpener> {
    opener: O,
    inner: O::Output,
    mode: OutputMode,
    /// The position that surely reached the other end (where the `write` of `Unbuffered` returned
    /// `Ok`). The origin for resuming.
    acked: u64,
    window: AlignedBuffer,
    filled: usize,
    pause: Duration,
    cancellation_token: Option<&'a AtomicBool>,
    /// The identity of the handle created the first time. A reopened handle is checked against it.
    /// `None` means "identity cannot be obtained for this output", and no check is done.
    identity: Option<SourceFileId>,
}

impl<'a> ExtractOutput<'a, FileOutputOpener> {
    /// For production. Creates anew at `path`, and `pause` is 1 second.
    pub fn create(
        path: &Path,
        mode: OutputMode,
        cancellation_token: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        Self::with_opener(
            FileOutputOpener::new(path.to_path_buf(), mode),
            mode,
            Duration::from_secs(1),
            cancellation_token,
        )
    }
}

impl<'a, O: OutputOpener> ExtractOutput<'a, O> {
    pub fn with_opener(
        mut opener: O,
        mode: OutputMode,
        pause: Duration,
        cancellation_token: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        // `create` is retried only for `Unbuffered` — `Cached` cannot use the `Ok` of `write` as a
        // basis for resuming in the first place, so `create` itself is not retried either and the
        // failure is returned as it is.
        let inner = match mode {
            OutputMode::Unbuffered => {
                retry_transient_io("destination creation", pause, cancellation_token, || {
                    opener.create()
                })?
            }
            OutputMode::Cached => opener.create()?,
        };
        // Failing to obtain the identity is separate from failing to create, and the output is
        // still usable as a writer. Only give up the check, and leave a record of the fact (the
        // same handling as `ArchiveSource::with_opener`).
        let identity = match inner.identity() {
            Ok(identity) => identity,
            Err(e) => {
                log::warn!(
                    "could not obtain the identity of the extraction output; the reopened target will not be checked: {e}"
                );
                None
            }
        };
        Ok(Self {
            opener,
            inner,
            mode,
            acked: 0,
            window: AlignedBuffer::new(WINDOW_SIZE, SECTOR),
            filled: 0,
            pause,
            cancellation_token,
            identity,
        })
    }

    /// Accumulates into the window and writes the window when it fills.
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let mut data = data;
        while !data.is_empty() {
            let space = self.window.len() - self.filled;
            let take = space.min(data.len());
            self.window[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled == self.window.len() {
                self.write_window(self.filled)?;
                self.filled = 0;
            }
        }
        Ok(())
    }

    /// Writes out the rest. For `Unbuffered`, if there is a remainder, it is zero-padded to a 4096
    /// boundary and written, and then truncated to the logical length with `set_len`.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.filled == 0 {
            return Ok(());
        }
        let logical_len = self.acked + self.filled as u64;
        match self.mode {
            OutputMode::Cached => {
                self.write_window(self.filled)?;
            }
            OutputMode::Unbuffered => {
                let aligned = align_up(self.filled, SECTOR);
                if aligned > self.filled {
                    self.window[self.filled..aligned].fill(0);
                }
                self.write_window(aligned)?;
                self.set_len_with_retry(logical_len)?;
            }
        }
        self.filled = 0;
        Ok(())
    }

    /// Writes `window[..len]`. `Cached` does a plain `write_all`; `Unbuffered` applies the resume
    /// rule.
    fn write_window(&mut self, len: usize) -> io::Result<()> {
        match self.mode {
            OutputMode::Cached => {
                self.inner.write_all(&self.window[..len])?;
                self.acked += len as u64;
                Ok(())
            }
            OutputMode::Unbuffered => self.write_window_unbuffered(len),
        }
    }

    /// Window writing under `Unbuffered`. `write` can also be a partial write, so it advances
    /// `acked` only by the returned length and loops by itself (it does not rely on `write_all`).
    fn write_window_unbuffered(&mut self, len: usize) -> io::Result<()> {
        let mut offset = 0usize;
        let mut retries = 0u32;
        loop {
            match self.inner.write(&self.window[offset..len]) {
                Ok(0) if offset < len => {
                    self.recover(
                        &mut retries,
                        ErrorDetail::with_diagnostic(
                            "error-detail-write-incomplete",
                            "failed to write whole buffer",
                        )
                        .into_io(io::ErrorKind::WriteZero),
                    )?;
                }
                Ok(n) => {
                    offset += n;
                    self.acked += n as u64;
                    if offset == len {
                        return Ok(());
                    }
                    // A partial write succeeded. The count starts over (the rule is to start
                    // over on success).
                    retries = 0;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => self.recover(&mut retries, e)?,
            }
        }
    }

    /// Goes back to the position `acked` from a transient network error `error`.
    ///
    /// When it cannot go back (not transient, over the retry count, already canceled), it returns
    /// the last failure. When it returns `Ok(())`, `inner` points at `acked` and `write` may be
    /// redone (the same shape as `ArchiveSource::recover`).
    fn recover(&mut self, retries: &mut u32, mut error: io::Error) -> io::Result<()> {
        loop {
            if !is_transient_network_error(&error) || *retries >= MAX_RETRIES {
                return Err(error);
            }
            if self
                .cancellation_token
                .is_some_and(|t| t.load(Ordering::Relaxed))
            {
                return Err(error);
            }
            *retries += 1;
            log::warn!(
                "writing to the extraction destination failed with a transient network error; reopening and resuming ({retries}/{MAX_RETRIES}): {error}"
            );
            if !pause_unless_cancelled(self.pause, self.cancellation_token, std::thread::sleep) {
                return Err(error);
            }
            match self.reopen_and_seek() {
                Ok(()) => return Ok(()),
                // A failure of the reopen itself (reopen, len, seek) also consumes a retry by the
                // same rule and is redone (it does not return to `write`).
                Err(reopen_err) => error = reopen_err,
            }
        }
    }

    /// Reopens, **checks the identity**, and seeks to `acked`.
    ///
    /// If the reopened target is a different file from the first time
    /// ([`verify_reopened_identity`]), or shorter than `acked` (the other end has lost bytes it
    /// already acked), it aborts without resuming. Both are returned as failures without a
    /// `raw_os_error` — [`recover`](Self::recover) reads that as "not transient" and does not
    /// retry.
    fn reopen_and_seek(&mut self) -> io::Result<()> {
        let reopened = self.reopen_same_file()?;
        let len = reopened.len()?;
        if len < self.acked {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-write-incomplete",
                format!(
                    "destination lost acknowledged bytes: acked {} bytes but reopened file has only {len} bytes",
                    self.acked
                ),
            )
            .into_io(io::ErrorKind::Other));
        }
        self.inner = reopened;
        self.inner.seek(SeekFrom::Start(self.acked))?;
        Ok(())
    }

    /// Reopens and confirms that it is the same file as the first time. Both the resume
    /// ([`reopen_and_seek`]) and the redo of `set_len` ([`set_len_with_retry`]) pass through here —
    /// the truncation must not be applied to a different file either.
    ///
    /// [`reopen_and_seek`]: Self::reopen_and_seek
    /// [`set_len_with_retry`]: Self::set_len_with_retry
    fn reopen_same_file(&mut self) -> io::Result<O::Output> {
        let reopened = self.opener.reopen()?;
        if let Some(expected) = self.identity {
            // Failing to obtain it (`Err`) is handled the same as a reopen failure — if it is
            // transient, reopen once more.
            verify_reopened_identity("extraction output", expected, reopened.identity()?)?;
        }
        Ok(reopened)
    }

    /// The tail truncation of `finish`. If it fails with a transient network error, it reopens and
    /// redoes `set_len` on **the same new handle**.
    fn set_len_with_retry(&mut self, logical_len: u64) -> io::Result<()> {
        let pause = self.pause;
        let token = self.cancellation_token;
        let mut first = true;
        retry_transient_io("destination truncation", pause, token, || {
            if !first {
                self.inner = self.reopen_same_file()?;
            }
            first = false;
            self.inner.set_len(logical_len)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::local_filesystem::archive_source::SourceFileIdKind;
    use std::cell::RefCell;
    use std::rc::Rc;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

    /// A deterministic pseudo-random sequence (LCG). The same generation rule as
    /// `archive_source::tests`.
    fn pseudo_random_bytes(len: usize) -> Vec<u8> {
        let mut state: u64 = 0x1234_5678_9abc_def0;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 56) as u8
            })
            .collect()
    }

    struct MockStore {
        data: Vec<u8>,
        writes: Vec<(u64, usize)>,
        opens: usize,
        /// Fails writes at or after this offset (for the remaining count).
        fail_write_at_or_after: Option<(u64, i32, u32)>,
        fail_set_len: Option<(i32, u32)>,
        fail_create: Option<(i32, u32)>,
        /// On the next reopen, cuts this many bytes off the tail (only once).
        lose_tail_on_reopen: usize,
        mode: OutputMode,
        /// The identity of "the file the path points at now". It advances with
        /// `replace_on_reopen` (the form of being replaced by a different file). `None` means "a
        /// file system that cannot provide identity".
        identity: Option<u64>,
        /// Before the next reopen, replaces what the path points at with a different file (only
        /// once).
        replace_on_reopen: bool,
    }

    impl MockStore {
        fn new(mode: OutputMode) -> Self {
            Self {
                data: Vec::new(),
                writes: Vec::new(),
                opens: 0,
                fail_write_at_or_after: None,
                fail_set_len: None,
                fail_create: None,
                lose_tail_on_reopen: 0,
                mode,
                identity: Some(1),
                replace_on_reopen: false,
            }
        }
    }

    #[derive(Clone)]
    struct MockOpener {
        store: Rc<RefCell<MockStore>>,
    }

    impl MockOpener {
        fn new(store: Rc<RefCell<MockStore>>) -> Self {
            Self { store }
        }
    }

    struct MockOutput {
        store: Rc<RefCell<MockStore>>,
        pos: u64,
        /// The identity at the time of opening (an opened handle is not affected by a
        /// replacement).
        identity: Option<u64>,
    }

    impl Write for MockOutput {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut store = self.store.borrow_mut();
            if store.mode == OutputMode::Unbuffered {
                assert_eq!(
                    self.pos % 4096,
                    0,
                    "offset not sector-aligned: {}",
                    self.pos
                );
                assert_eq!(buf.len() % 4096, 0, "len not sector-aligned: {}", buf.len());
            }
            if let Some((threshold, code, remaining)) = store.fail_write_at_or_after
                && remaining > 0
                && self.pos >= threshold
            {
                store.fail_write_at_or_after = Some((threshold, code, remaining - 1));
                return Err(io::Error::from_raw_os_error(code));
            }
            let end = self.pos as usize + buf.len();
            if store.data.len() < end {
                store.data.resize(end, 0);
            }
            store.data[self.pos as usize..end].copy_from_slice(buf);
            store.writes.push((self.pos, buf.len()));
            self.pos += buf.len() as u64;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for MockOutput {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let data_len = self.store.borrow().data.len() as i64;
            let new_pos = match pos {
                SeekFrom::Start(p) => p as i64,
                SeekFrom::End(offset) => data_len + offset,
                SeekFrom::Current(offset) => self.pos as i64 + offset,
            };
            self.pos = new_pos.max(0) as u64;
            Ok(self.pos)
        }
    }

    impl OutputHandle for MockOutput {
        fn len(&self) -> io::Result<u64> {
            Ok(self.store.borrow().data.len() as u64)
        }

        fn set_len(&self, len: u64) -> io::Result<()> {
            let mut store = self.store.borrow_mut();
            if let Some((code, remaining)) = store.fail_set_len
                && remaining > 0
            {
                store.fail_set_len = Some((code, remaining - 1));
                return Err(io::Error::from_raw_os_error(code));
            }
            store.data.resize(len as usize, 0);
            Ok(())
        }

        fn identity(&self) -> io::Result<Option<SourceFileId>> {
            Ok(self
                .identity
                .map(|index| SourceFileId::for_test(SourceFileIdKind::Extended, index)))
        }
    }

    impl OutputOpener for MockOpener {
        type Output = MockOutput;

        fn create(&mut self) -> io::Result<MockOutput> {
            let mut store = self.store.borrow_mut();
            store.opens += 1;
            if let Some((code, remaining)) = store.fail_create
                && remaining > 0
            {
                store.fail_create = Some((code, remaining - 1));
                return Err(io::Error::from_raw_os_error(code));
            }
            store.data.clear();
            store.writes.clear();
            let identity = store.identity;
            drop(store);
            Ok(MockOutput {
                store: self.store.clone(),
                pos: 0,
                identity,
            })
        }

        fn reopen(&mut self) -> io::Result<MockOutput> {
            let mut store = self.store.borrow_mut();
            store.opens += 1;
            let lose = store.lose_tail_on_reopen;
            if lose > 0 {
                let new_len = store.data.len().saturating_sub(lose);
                store.data.truncate(new_len);
                store.lose_tail_on_reopen = 0;
            }
            if store.replace_on_reopen {
                // A different file of the same name (long enough = it passes the length gate).
                store.identity = store.identity.map(|i| i + 1);
                store.replace_on_reopen = false;
            }
            let identity = store.identity;
            drop(store);
            Ok(MockOutput {
                store: self.store.clone(),
                pos: 0,
                identity,
            })
        }
    }

    #[test]
    fn write_resumes_after_a_transient_failure_and_the_output_is_byte_exact() {
        let data = pseudo_random_bytes(1024 * 1024 + 1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_write_at_or_after =
            Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");

        for chunk in data.chunks(64 * 1024) {
            output.write(chunk).expect("resumes and writes to the end");
        }
        output.finish().expect("finish succeeds");

        let store = store.borrow();
        assert_eq!(store.data, data, "the output is not byte-identical");
        assert_eq!(
            store.opens, 2,
            "the number of reopens differs from expected"
        );
        // The 4 windows (0 / 256K / 512K / 768K) plus the remainder window of finish (1024K) are
        // each written exactly once, with no duplicates or gaps. If it had rewritten from the
        // start, the record for 0 would appear twice, and if it had not resumed from the middle,
        // the record for 256K would be missing or at a different offset.
        let offsets: Vec<u64> = store.writes.iter().map(|&(offset, _)| offset).collect();
        assert_eq!(
            offsets,
            vec![0, 256 * 1024, 512 * 1024, 768 * 1024, 1024 * 1024],
            "it did not rewrite from the acked position at the time of failure (it rewrote from the start, or a window is missing)"
        );
    }

    #[test]
    fn write_refuses_to_resume_when_the_reopened_file_is_shorter_than_acked() {
        // A size that spans 2 windows (0 / 256K). By the time the writing of the second window
        // starts, the position of `self.inner` has reached 256K (= the failure threshold).
        let data = pseudo_random_bytes(600 * 1024);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_write_at_or_after = Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.lose_tail_on_reopen = 4096;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");

        let mut result = Ok(());
        for chunk in data.chunks(64 * 1024) {
            if let Err(e) = output.write(chunk) {
                result = Err(e);
                break;
            }
        }
        let err = result.expect_err("a resume that lost acked bytes is refused");
        assert!(
            err.raw_os_error().is_none(),
            "a loss of acked bytes is not an OS error (it must not look retryable): {err}"
        );
        assert_eq!(store.borrow().opens, 2, "it did not retry any further");
    }

    /// **It does not resume if the reopened target is a different file** (review P2 of PR#2123;
    /// the same rule as #2102). If the output is replaced by a different file of the same name by
    /// a rename while waiting out a momentary drop, the length gate alone would write the rest
    /// there. A mismatch of identity is returned as a failure that is not an OS error, and is not
    /// retried.
    #[test]
    fn write_refuses_to_resume_when_the_reopened_file_is_a_different_file() {
        let data = pseudo_random_bytes(600 * 1024);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_write_at_or_after = Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.replace_on_reopen = true;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");

        let mut result = Ok(());
        for chunk in data.chunks(64 * 1024) {
            if let Err(e) = output.write(chunk) {
                result = Err(e);
                break;
            }
        }
        let err = result.expect_err("a resume into a different file is refused");
        assert!(
            err.raw_os_error().is_none(),
            "it must not look retryable: {err}"
        );
        assert!(
            err.to_string().contains(
                &crate::domain::error::ErrorDetail::key(
                    "error-detail-source-replaced-during-retry"
                )
                .to_string()
            ),
            "it was not returned as an identity mismatch: {err}"
        );
        let store = store.borrow();
        assert_eq!(store.opens, 2, "it did not retry any further");
        // Not a single byte was written to the replacement (the write record is only the first
        // window).
        assert_eq!(
            store.writes,
            vec![(0, 256 * 1024)],
            "it wrote into a different file"
        );
    }

    /// On a file system that cannot provide identity (`None`), it resumes without checking (the
    /// status quo is kept).
    #[test]
    fn write_resumes_without_identity_when_the_filesystem_does_not_provide_one() {
        let data = pseudo_random_bytes(600 * 1024);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_write_at_or_after = Some((256 * 1024, ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.identity = None;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");
        for chunk in data.chunks(64 * 1024) {
            output
                .write(chunk)
                .expect("it can resume even without identity");
        }
        output.finish().expect("finish succeeds");
        assert_eq!(store.borrow().data, data);
    }

    /// The redo of `set_len` also checks the identity of the reopened target — the truncation must
    /// not be applied to a different file.
    #[test]
    fn set_len_retry_refuses_a_different_file() {
        let data = pseudo_random_bytes(1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        {
            let mut store = store.borrow_mut();
            store.fail_set_len = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
            store.replace_on_reopen = true;
        }
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");
        output.write(&data).expect("write succeeds");
        let err = output
            .finish()
            .expect_err("a truncation of a different file is refused");
        assert!(
            err.to_string().contains(
                &crate::domain::error::ErrorDetail::key(
                    "error-detail-source-replaced-during-retry"
                )
                .to_string()
            ),
            "{err}"
        );
        // The different file was not truncated (it stays at the zero-padded 4096 bytes).
        assert_eq!(store.borrow().data.len(), 4096);
    }

    #[test]
    fn write_does_not_resume_in_cached_mode() {
        // Write exactly one window so that a flush actually happens inside `write` (an amount
        // smaller than a window does not touch `inner` until `finish`, so the failure cannot be
        // reproduced).
        let data = pseudo_random_bytes(WINDOW_SIZE);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Cached)));
        store.borrow_mut().fail_write_at_or_after = Some((0, ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Cached, Duration::ZERO, None)
                .expect("create succeeds");

        let err = output
            .write(&data)
            .expect_err("Cached does not resume even on a transient error");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(store.borrow().opens, 1, "it did not reopen");
    }

    #[test]
    fn write_gives_up_after_max_retries() {
        let data = pseudo_random_bytes(WINDOW_SIZE);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_write_at_or_after = Some((0, ERROR_UNEXP_NET_ERR.0 as i32, 100));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");

        let err = output
            .write(&data)
            .expect_err("cannot resume fully and gives up");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(store.borrow().opens, 1 + MAX_RETRIES as usize);
    }

    #[test]
    fn write_stops_retrying_when_cancelled() {
        let data = pseudo_random_bytes(WINDOW_SIZE);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_write_at_or_after = Some((0, ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());
        let token = AtomicBool::new(true);

        let mut output = ExtractOutput::with_opener(
            opener,
            OutputMode::Unbuffered,
            Duration::ZERO,
            Some(&token),
        )
        .expect("create succeeds");

        let err = output
            .write(&data)
            .expect_err("if already canceled, it fails without waiting");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(store.borrow().opens, 1, "it reopened after being stopped");
    }

    #[test]
    fn finish_pads_the_tail_and_trims_to_the_logical_length() {
        let data = pseudo_random_bytes(1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");
        output.write(&data).expect("write succeeds");
        output.finish().expect("finish succeeds");

        let store = store.borrow();
        let last_write = store.writes.last().expect("a write is recorded");
        assert_eq!(last_write.1 % 4096, 0, "the last write is not aligned");
        assert_eq!(
            store.data, data,
            "the content after trimming the remainder does not match the input"
        );
    }

    #[test]
    fn finish_retries_a_transient_set_len_failure() {
        let data = pseudo_random_bytes(1234);
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_set_len = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());

        let mut output =
            ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
                .expect("create succeeds");
        output.write(&data).expect("write succeeds");
        output
            .finish()
            .expect("finish succeeds by retrying set_len");

        let store = store.borrow();
        assert_eq!(store.data, data);
        assert_eq!(store.opens, 2, "it did not reopen when retrying set_len");
    }

    #[test]
    fn create_retries_a_transient_failure_only_in_unbuffered_mode() {
        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Unbuffered)));
        store.borrow_mut().fail_create = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());
        ExtractOutput::with_opener(opener, OutputMode::Unbuffered, Duration::ZERO, None)
            .expect("Unbuffered retries a transient failure of create");
        assert_eq!(store.borrow().opens, 2);

        let store = Rc::new(RefCell::new(MockStore::new(OutputMode::Cached)));
        store.borrow_mut().fail_create = Some((ERROR_UNEXP_NET_ERR.0 as i32, 1));
        let opener = MockOpener::new(store.clone());
        let err = ExtractOutput::with_opener(opener, OutputMode::Cached, Duration::ZERO, None)
            .map(|_| ())
            .expect_err("Cached does not retry create");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(
            store.borrow().opens,
            1,
            "it did not give up after trying once"
        );
    }

    #[test]
    fn retry_transient_io_gives_up_on_a_non_network_error() {
        let mut calls = 0u32;
        let err = retry_transient_io("test operation", Duration::ZERO, None, || {
            calls += 1;
            Err::<(), _>(io::Error::from(io::ErrorKind::NotFound))
        })
        .expect_err("a non-network error is returned after one call");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(calls, 1);
    }

    #[test]
    fn retry_transient_io_gives_up_after_max_retries() {
        let mut calls = 0u32;
        let err = retry_transient_io("test operation", Duration::ZERO, None, || {
            calls += 1;
            Err::<(), _>(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32))
        })
        .expect_err("it returns the failure once the maximum retries are exceeded");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(
            calls,
            1 + MAX_RETRIES,
            "it did not give up after the first try + MAX_RETRIES retries (it may be retrying forever)"
        );
    }

    #[test]
    fn retry_transient_io_stops_when_cancelled() {
        let mut calls = 0u32;
        let token = AtomicBool::new(true);
        let err = retry_transient_io("test operation", Duration::ZERO, Some(&token), || {
            calls += 1;
            Err::<(), _>(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32))
        })
        .expect_err("if already canceled, it returns the failure");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(
            calls, 1,
            "if already canceled, it gives up after one call without waiting"
        );
    }

    #[test]
    fn reopen_keeps_the_existing_content_on_the_real_filesystem() {
        let dir = tempfile::tempdir().expect("tempdir can be created");
        let path = dir.path().join("reopen.bin");
        let mut opener = FileOutputOpener::new(path.clone(), OutputMode::Unbuffered);

        let original = pseudo_random_bytes(4096 * 3);
        {
            let mut handle = opener.create().expect("create succeeds");
            handle.write_all(&original).expect("write_all succeeds");
        }

        // Reopen through the trait (this catches here the mutation where `reopen` falls to the
        // truncate side).
        let mut handle = opener.reopen().expect("reopen succeeds");
        assert_eq!(
            OutputHandle::len(&handle).expect("len can be obtained"),
            original.len() as u64,
            "reopen truncated it (the existing content was lost)"
        );

        let overwrite = vec![0xEEu8; 4096];
        handle.seek(SeekFrom::Start(8192)).expect("seek succeeds");
        handle.write_all(&overwrite).expect("write_all succeeds");
        drop(handle);

        let actual = std::fs::read(&path).expect("read succeeds");
        let mut expected = original.clone();
        expected[8192..12288].copy_from_slice(&overwrite);
        assert_eq!(
            actual, expected,
            "the first 8192 bytes should stay as the original, and the last 4096 bytes should match the added content"
        );
    }

    #[test]
    fn unbuffered_output_writes_a_byte_exact_file_on_the_real_filesystem() {
        let dir = tempfile::tempdir().expect("tempdir can be created");
        for len in [0usize, 1, 4096, 256 * 1024 + 1, 1024 * 1024 + 1234] {
            let data = pseudo_random_bytes(len);
            let path = dir.path().join(format!("out_{len}.bin"));
            let mut output =
                ExtractOutput::<FileOutputOpener>::create(&path, OutputMode::Unbuffered, None)
                    .unwrap_or_else(|e| panic!("create({len}) failed: {e}"));
            for chunk in data.chunks(37 * 1024) {
                output
                    .write(chunk)
                    .unwrap_or_else(|e| panic!("write({len}) failed: {e}"));
            }
            output
                .finish()
                .unwrap_or_else(|e| panic!("finish({len}) failed: {e}"));

            let actual = std::fs::read(&path).unwrap_or_else(|e| panic!("read({len}) failed: {e}"));
            assert_eq!(actual, data, "the content does not match at len={len}");
        }
    }
}
