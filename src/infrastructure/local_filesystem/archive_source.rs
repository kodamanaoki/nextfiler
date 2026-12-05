//! The reader for archive files (#2074).
//!
//! Extraction and verification (`archive.rs`) used to hand a `std::fs::File` directly to
//! `zip::ZipArchive` or `sevenz_rust2::ArchiveReader`. When an archive on a NAS (SMB) is read,
//! a `File::read` in the middle can return **os error 59 (ERROR_UNEXP_NET_ERR)** (measured on
//! the development machine's Buffalo NAS; std maps it to `ErrorKind::Uncategorized`, so the kind
//! alone cannot tell "the archive is corrupt" from "the network dropped transiently").
//!
//! Handing the `File` over directly causes two problems.
//!
//! 1. **The source cannot be classified.** The verification side (`drain_for_verification`)
//!    decides on environmental causes with an allow list of `io::ErrorKind`, but
//!    `Uncategorized` is not on it, so it misdiagnoses the failure as "the archive is corrupt".
//! 2. **It cannot resume.** It has been measured that `reopen` + `seek` on the same NAS reads
//!    everything, and a transient network error is closer to a momentary drop than to a
//!    disconnect. Yet a `File` can only keep using the handle that failed.
//!
//! [`ArchiveSource`] gathers these two points into one reader. The source of a failure is
//! carried back to the caller through [`SourceFailure`], and a transient network error is
//! judged by [`is_transient_network_error`] and automatically reopened and resumed.
//!
//! **That the reopened file is the same file is confirmed by identity, not by path** (#2102).
//! The reopen calls `open` on the path, so if the path is atomically replaced by a B of the
//! **same length** (by sync software or a temp+rename save) between reading part of A and the
//! retry, the prefix of A and the suffix of B flow on as the continuation at the declared
//! length. On a route with neither a length gate (the tar write) nor a checksum (the CRC32 of
//! zip and gz, the CRC64 of xz) — the tar extraction — that goes out as `Ok`. The reader keeps
//! the [`SourceFileId`] of the first handle (the 128-bit file ID of `FileIdInfo`; on an FS that
//! does not return it, the legacy 64-bit file index), and if the identity of the reopened
//! handle differs it stops treating the failure as transient and aborts ([`SourceIdentity`]).
//! An FS that yields no identity (`None`) and two values taken with different API shapes are
//! not checked — treated the same whether on the first open or after a reopen, because "can no
//! longer be obtained" is not evidence of a different file (on the Buffalo NAS / SMB of #2074's
//! measurement environment, `FileIdInfo` fails with 87, and the legacy index is nonzero, stable
//! across opens, and measured to change after a replacement).

use super::win32_error_codes;
use crate::domain::error::{AppError, ErrorDetail};
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_BAD_NETPATH, ERROR_CALL_NOT_IMPLEMENTED, ERROR_DEV_NOT_EXIST, ERROR_HOST_UNREACHABLE,
    ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL, ERROR_INVALID_PARAMETER, ERROR_NETNAME_DELETED,
    ERROR_NETWORK_BUSY, ERROR_NETWORK_UNREACHABLE, ERROR_NO_NETWORK, ERROR_NOT_SUPPORTED,
    ERROR_REM_NOT_LIST, ERROR_SEM_TIMEOUT, ERROR_UNEXP_NET_ERR, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};

/// The last failure returned by the reader itself (not by a decoder).
///
/// The verification side (`drain_for_verification`) calls [`clear`](Self::clear) before
/// reading, and on failure calls [`take`](Self::take): if it holds a value, the source is the
/// reader (≈ an environmental cause); if not, the source is the decoder (≈ a corrupt archive).
#[derive(Clone, Default)]
pub struct SourceFailure(Rc<RefCell<Option<io::Error>>>);

impl SourceFailure {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a copy of `e`. `io::Error` does not implement `Clone`, so it is rebuilt from the
    /// same code if `raw_os_error()` exists, otherwise from the kind and the message.
    pub fn record(&self, e: &io::Error) {
        let copy = match e.raw_os_error() {
            Some(code) => io::Error::from_raw_os_error(code),
            None => crate::domain::error::duplicate_io_error(e),
        };
        *self.0.borrow_mut() = Some(copy);
    }

    pub fn take(&self) -> Option<io::Error> {
        self.0.borrow_mut().take()
    }

    pub fn clear(&self) {
        *self.0.borrow_mut() = None;
    }
}

/// Routes a decoder or parser failure to `classify` **after first looking at the reader's
/// record** (#2082 / #2088).
///
/// When the reader has used up its resumes, the decoder on top (`zip` / `sevenz-rust2` / `cab` /
/// `hadris-iso` / each stream decoder) wraps that I/O failure in its own error type and returns
/// it. If that is flattened into a string and dropped into `ArchiveError`, an environmental
/// failure turns into "the archive is corrupt" or "the password is wrong". If the reader has
/// recorded its own failure, the source is the environment, and the cause (`AppError::Io`) is
/// returned as it is.
///
/// The per-format entry points (`zip_failure_or_io` / `sevenz_failure_or_io`) delegate to this.
/// Unless the classification has a single merge point, a rule is left in only one of them each
/// time a format is added.
pub fn failure_or_io<E>(
    source: &SourceFailure,
    error: E,
    classify: impl FnOnce(E) -> AppError,
) -> AppError {
    failure_or(source, error, AppError::Io, classify)
}

/// The body of [`failure_or_io`], in a form that does not fix the return type. It is the entry
/// for a caller without `AppError` (the settings-bundle load `settings_archive`, #2121) to use
/// the same rule with its own error type. If the reader has recorded a failure it is built with
/// `io`, otherwise with `classify`.
pub fn failure_or<E, R>(
    source: &SourceFailure,
    error: E,
    io: impl FnOnce(io::Error) -> R,
    classify: impl FnOnce(E) -> R,
) -> R {
    match source.take() {
        Some(recorded) => io(recorded),
        None => classify(error),
    }
}

/// Applies the same rule as [`failure_or_io`] to a read result that is already an `AppError`
/// (`read_prefix` and the like). If it failed and the reader has a record, the reader's cause
/// is returned instead of the failure the decoder re-wrapped.
pub fn io_or_recorded<T>(
    source: &SourceFailure,
    result: Result<T, AppError>,
) -> Result<T, AppError> {
    result.map_err(|error| failure_or_io(source, error, |error| error))
}

/// Which API a [`SourceFileId`] was taken with. **Only values of the same shape are compared**
/// — the 64-bit volume serial of `FileIdInfo` and the 32-bit serial of legacy are different
/// values even on the same volume, so a mismatch between two values of different shapes is not
/// evidence of a "different file".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceFileIdKind {
    /// `GetFileInformationByHandleEx(FileIdInfo)`: 64-bit volume serial + 128-bit file ID.
    /// Unique even on ReFS (the legacy 64-bit index is not guaranteed unique on ReFS; PR#2103
    /// review).
    Extended,
    /// `GetFileInformationByHandle`: 32-bit volume serial + 64-bit file index.
    /// The fallback for an FS that does not return `FileIdInfo` (the Buffalo NAS / Samba was
    /// measured to return `ERROR_INVALID_PARAMETER` (87)).
    Legacy,
}

/// The identity of the file an open handle points to (#2102).
///
/// It is the identity of the **file object**, not of the path, so a different file written
/// under the same name after the original was moved away by a rename gets a different value,
/// and the original file at its new location keeps the same value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SourceFileId {
    kind: SourceFileIdKind,
    volume_serial: u64,
    file_id: [u8; 16],
}

impl SourceFileId {
    /// A value for tests (puts `index` in the low 8 bytes of the file ID).
    #[cfg(test)]
    pub(super) fn for_test(kind: SourceFileIdKind, index: u64) -> Self {
        let mut file_id = [0u8; 16];
        file_id[..8].copy_from_slice(&index.to_le_bytes());
        Self {
            kind,
            volume_serial: 0,
            file_id,
        }
    }

    /// Takes it from the **open handle itself**. It does not reopen from the path.
    ///
    /// It tries `FileIdInfo` (128-bit) first, and falls to the legacy 64-bit index if the FS
    /// does not return it. How it decides is in [`resolve`](Self::resolve).
    pub fn of(file: &File) -> io::Result<Option<Self>> {
        Self::resolve(Self::extended_of(file), || Self::legacy_of(file))
    }

    /// How the value is taken. It falls to legacy not only when `extended` fails but also when
    /// it **succeeds with an all-zero file ID** — the contract of MS-FSCC's
    /// `FileIdInformation` is "an FS without a 128-bit file ID does not fail and returns
    /// `FileId` as 0" (PR#2103 review P2), and treating a value with only a nonzero volume
    /// serial as valid would make every file on the same volume the same value and miss a
    /// replacement. If the file ID is zero even in legacy, it is taken as "this FS yields no
    /// identity" and returns `None` — checking against an always-equal value is meaningless, and
    /// this lets the caller choose "do not check". The volume serial is not the identity of the
    /// file, so it never makes a `Some` by itself.
    ///
    /// **Only a code that is certain to mean "information class not supported" falls to legacy
    /// on an `extended` failure** ([`is_unsupported_query`]). If even a transient network error
    /// (59 and the like) fell through, the first open would have an `Extended` but the reopen
    /// would get a `Legacy`, and the resume side would pass it with "the shapes differ, so do
    /// not compare" and miss the replacement (PR#2103 review P2). Any other failure is returned
    /// as it is, and `recover` redoes the reopen.
    fn resolve(
        extended: io::Result<Self>,
        legacy: impl FnOnce() -> io::Result<Self>,
    ) -> io::Result<Option<Self>> {
        match extended {
            Ok(identity) if identity.has_file_id() => return Ok(Some(identity)),
            Ok(identity) => log::debug!(
                "The file ID of FileIdInfo is all zero, so falling to the legacy file index: {identity:?}"
            ),
            Err(e) if is_unsupported_query(&e) => {
                log::debug!(
                    "The FS does not support FileIdInfo, so falling to the legacy file index: {e}"
                )
            }
            Err(e) => return Err(e),
        }
        let identity = legacy()?;
        Ok(identity.has_file_id().then_some(identity))
    }

    fn has_file_id(&self) -> bool {
        self.file_id != [0; 16]
    }

    /// Takes it with `GetFileInformationByHandleEx(FileIdInfo)` ([`SourceFileIdKind::Extended`]).
    pub(crate) fn extended_of(file: &File) -> io::Result<Self> {
        let mut info = FILE_ID_INFO::default();
        // SAFETY: while `file` is alive, its raw handle is a valid open file handle.
        // `info` is the very `FILE_ID_INFO` that `FileIdInfo` writes, and the size matches it.
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(file.as_raw_handle()),
                FileIdInfo,
                &mut info as *mut FILE_ID_INFO as *mut core::ffi::c_void,
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        }
        .map_err(win32_to_io)?;
        Ok(Self {
            kind: SourceFileIdKind::Extended,
            volume_serial: info.VolumeSerialNumber,
            file_id: info.FileId.Identifier,
        })
    }

    /// Takes it with `GetFileInformationByHandle` ([`SourceFileIdKind::Legacy`]).
    pub(crate) fn legacy_of(file: &File) -> io::Result<Self> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: while `file` is alive, its raw handle is a valid open file handle.
        // `info` is an initialized structure large enough to be written to.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(win32_to_io)?;
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        let mut file_id = [0u8; 16];
        file_id[..8].copy_from_slice(&index.to_le_bytes());
        Ok(Self {
            kind: SourceFileIdKind::Legacy,
            volume_serial: info.dwVolumeSerialNumber as u64,
            file_id,
        })
    }
}

/// Whether a `FileIdInfo` failure is certain to mean "this FS / redirector does not support the
/// information class".
///
/// The measured one is Samba's (Buffalo NAS) `ERROR_INVALID_PARAMETER` (87) — the kernel's
/// `STATUS_INVALID_INFO_CLASS` maps to it. The others are adjacent codes that can be returned
/// with the same meaning (`ERROR_INVALID_FUNCTION` / `ERROR_NOT_SUPPORTED` /
/// `ERROR_CALL_NOT_IMPLEMENTED` / `ERROR_INVALID_LEVEL`). **A code not listed here does not
/// fall to legacy** — if the failure is transient, `recover` redoes the reopen.
fn is_unsupported_query(e: &io::Error) -> bool {
    let Some(code) = e.raw_os_error() else {
        return false;
    };
    const UNSUPPORTED_CODES: [i32; 5] = [
        ERROR_INVALID_PARAMETER.0 as i32,
        ERROR_INVALID_FUNCTION.0 as i32,
        ERROR_NOT_SUPPORTED.0 as i32,
        ERROR_CALL_NOT_IMPLEMENTED.0 as i32,
        ERROR_INVALID_LEVEL.0 as i32,
    ];
    UNSUPPORTED_CODES.contains(&code)
}

/// When a Win32 code can be obtained, builds the `io::Error` from it (the same rule as
/// `query.rs::to_io_error`; up to windows-rs 0.62, calling `into()` with the HRESULT as it was
/// showed the user the form `os error -2147024891`, and the explicit rule keeps the result
/// independent of the crate's conversion).
fn win32_to_io(e: windows::core::Error) -> io::Error {
    match win32_error_codes::win32_code(&e) {
        Some(code) => io::Error::from_raw_os_error(code as i32),
        None => e.into(),
    }
}

/// The means by which a reader answers "which file am I pointing to now". [`ArchiveSource`]
/// checks it against the first one after a reopen. `Ok(None)` means "no identity can be
/// obtained", and no check is made.
pub trait SourceIdentity {
    fn identity(&self) -> io::Result<Option<SourceFileId>>;
}

impl SourceIdentity for File {
    fn identity(&self) -> io::Result<Option<SourceFileId>> {
        SourceFileId::of(self)
    }
}

/// The means of reopening a reader. In production it is [`FileOpener`] (`File::open`). Tests
/// return a mock that injects failures.
pub trait SourceOpener {
    type Source: Read + Seek + SourceIdentity;
    fn open(&mut self) -> io::Result<Self::Source>;
}

/// The production [`SourceOpener`]. It calls `File::open(path)` on every reopen.
pub struct FileOpener(PathBuf);

impl SourceOpener for FileOpener {
    type Source = File;
    fn open(&mut self) -> io::Result<File> {
        File::open(&self.0)
    }
}

/// The maximum number of resumes (per read / seek). The count restarts after a success.
///
/// `extract_output` (#2081, writing to the extraction destination) shares the same count.
pub(super) const MAX_RETRIES: u32 = 3;

/// The slice of the wait before a resume (#2090). The cancellation token is checked at this
/// interval.
///
/// If the wait is taken as a single `sleep`, it does not stop for up to `pause` (1 second in
/// production) after the token is set — browsing (listing, preview) is an operation expected to
/// have lower latency than extraction, so when another navigation arrives, the previous listing
/// dragging on for 1 second is noticeable.
const PAUSE_SLICE: Duration = Duration::from_millis(50);

/// The reader for archive files. It implements `Read` / `Seek` and automatically reopens and
/// resumes on a transient network error. See the module doc for details.
pub struct ArchiveSource<'a, O: SourceOpener = FileOpener> {
    opener: O,
    inner: O::Source,
    /// The logical position. It advances on a successful read and is replaced on a successful
    /// seek. Used for the `seek(SeekFrom::Start(pos))` after a resume.
    pos: u64,
    /// The wait before a resume. 1 second in production, zero in tests.
    pause: Duration,
    cancellation_token: Option<&'a AtomicBool>,
    failure: SourceFailure,
    /// The identity of the handle opened the first time (#2102). A reopened handle is checked
    /// against it. `None` means "no identity can be obtained with this reader", and no check is
    /// made (status quo).
    identity: Option<SourceFileId>,
}

impl<'a> ArchiveSource<'a, FileOpener> {
    /// Opens `path`. A failure of `File::open` itself is returned as it is (an archive that
    /// cannot be opened is not a target of retry).
    pub fn open(path: &Path, cancellation_token: Option<&'a AtomicBool>) -> io::Result<Self> {
        Self::with_opener(
            FileOpener(path.to_path_buf()),
            Duration::from_secs(1),
            cancellation_token,
        )
    }

    /// The metadata of the **open handle itself**. It is not fetched again from the path.
    ///
    /// The tar write (#2089) must take the header (size / mtime / mode) and the body from the
    /// **same file**. If it is split into two operations, `fs::metadata(path)` → `open(path)`,
    /// and the target is atomically replaced in between (by sync software or a temp+rename
    /// save), a header carrying the old file's size is combined with the new file's body, and
    /// since `tar::Builder::append_data` does not check that, a corrupt archive is produced as
    /// `Ok` (PR#2101 review). The `append_path_with_name` from before the replacement used the
    /// `metadata()` of the same handle after `File::open` (tar 0.4.46 `builder.rs`
    /// `append_file`), so the same identity is provided here.
    pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.inner.metadata()
    }
}

impl<'a, O: SourceOpener> ArchiveSource<'a, O> {
    pub fn with_opener(
        mut opener: O,
        pause: Duration,
        cancellation_token: Option<&'a AtomicBool>,
    ) -> io::Result<Self> {
        let inner = opener.open()?;
        // Failing to obtain an identity is different from failing to open, and the reader is
        // still usable. It only gives up the check (a reopen that hits a different file is
        // still not caught, as before), and that fact is left on record.
        let identity = match inner.identity() {
            Ok(identity) => identity,
            Err(e) => {
                log::warn!(
                    "Could not obtain the identity of the archive reader. Not checking the reopen target: {e}"
                );
                None
            }
        };
        Ok(Self {
            opener,
            inner,
            pos: 0,
            pause,
            cancellation_token,
            failure: SourceFailure::new(),
            identity,
        })
    }

    /// A duplicate handle to hand to the verification side (a clone of the `Rc`).
    pub fn failure(&self) -> SourceFailure {
        self.failure.clone()
    }

    /// The retry logic shared by read / seek. It passes the success value of `op` to `apply`
    /// and leaves the update of `self.pos` to it (read does `pos += n`, seek does
    /// `pos = result`).
    ///
    /// **`op` is redone only when the position could be restored.** If the reopen fails midway
    /// (it opened but the `seek` failed, or it could not open), the reopen is redone rather
    /// than `op`. The state where it opened but the `seek` failed is "a new handle pointing at
    /// the start", so applying a `read` to it makes **the bytes from the start flow on as the
    /// continuation without any error** — the length comes out as declared, so even the check in
    /// `extract_entry` does not catch it (#2074 self-review high).
    fn with_retry<T>(
        &mut self,
        mut op: impl FnMut(&mut O::Source) -> io::Result<T>,
        mut apply: impl FnMut(&mut Self, &T),
    ) -> io::Result<T> {
        let mut retries = 0u32;
        loop {
            let error = match op(&mut self.inner) {
                Ok(value) => {
                    apply(self, &value);
                    return Ok(value);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => e,
            };
            self.recover(&mut retries, error)?;
        }
    }

    /// Brings the state back, from the transient network error `error`, to one with the
    /// position restored.
    ///
    /// When it cannot get back (not transient, the count exceeded, or already canceled), it
    /// records the last failure and returns it. When it returns `Ok(())`, `inner` points at
    /// `pos` and `op` may be redone.
    ///
    /// Even when already canceled, what is returned is the **original failure**, and no
    /// `io::Error` corresponding to "cancellation" is made (`Interrupted` is a kind that the
    /// `with_retry` / `io::copy` on top retries). Emitting it as `OperationCancelled` is the
    /// boundary's job — the browsing side `ArchiveFileSystem` (#2090) and the job side
    /// `archive::compress_items` / `extract_items` (#2126) fold it after checking the token.
    fn recover(&mut self, retries: &mut u32, mut error: io::Error) -> io::Result<()> {
        loop {
            if !is_transient_network_error(&error) || *retries >= MAX_RETRIES {
                self.failure.record(&error);
                return Err(error);
            }
            if self
                .cancellation_token
                .is_some_and(|t| t.load(Ordering::Relaxed))
            {
                self.failure.record(&error);
                return Err(error);
            }
            *retries += 1;
            log::warn!(
                "Reading the archive failed with a transient network error. Reopening and resuming ({retries}/{MAX_RETRIES}): {error}"
            );
            if !pause_unless_cancelled(self.pause, self.cancellation_token, std::thread::sleep) {
                // Stopped while waiting. Handled the same as the "do not wait if it is set"
                // above — do not reopen; record the last failure and return it.
                self.failure.record(&error);
                return Err(error);
            }
            match self.reopen_and_seek() {
                Ok(()) => return Ok(()),
                // A failure of the reopen itself is handled by the same rule — it consumes a
                // count and redoes **the reopen** (it does not go back to `op`).
                Err(reopen_err) => error = reopen_err,
            }
        }
    }

    /// Reopens and returns to `pos`. **Aborts unless the reopened file is the same file as the
    /// first** (#2102).
    ///
    /// Since it reopens by path, if the path was atomically replaced by a different file before
    /// the retry, the `seek` succeeds and the `read` from there flows **the continuation of a
    /// different file without any error**. With the same length it passes the length gate too.
    /// An identity mismatch is returned as a failure without `raw_os_error` —
    /// [`recover`](Self::recover) reads it as "not transient", does not retry, and records it as
    /// a failure of the reader (it does not turn into the decoder side's "the archive is
    /// corrupt").
    fn reopen_and_seek(&mut self) -> io::Result<()> {
        let reopened = self.opener.open()?;
        if let Some(expected) = self.identity {
            // Failing to obtain it (`Err`) is handled the same as a reopen failure — if it is
            // transient, reopen once more.
            verify_reopened_identity("archive", expected, reopened.identity()?)?;
        }
        self.inner = reopened;
        self.inner.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }
}

/// Checks the identity `actual` of a reopened handle against the first one `expected` (#2102).
/// The reader ([`ArchiveSource`]) and the writer of the extraction destination
/// (`extract_output`, #2081 PR review P2) use the same rule — in the writer too, if the output
/// is replaced by a different file of the same name through a rename while waiting out a
/// momentary drop, the length gate alone would write the rest there and truncate it at
/// `finish`.
///
/// A mismatch is returned as a failure without `raw_os_error` — the caller's resume loop reads
/// it as "not transient" and does not retry. `what` is the subject of the log ("archive",
/// "extraction output").
pub(super) fn verify_reopened_identity(
    what: &str,
    expected: SourceFileId,
    actual: Option<SourceFileId>,
) -> io::Result<()> {
    match actual {
        // Two values taken with different APIs become different values even on the same volume
        // (the width of the volume serial differs), so a mismatch cannot be read as a
        // "different file". Give up, the same as the form where it can no longer be obtained.
        Some(actual) if actual.kind != expected.kind => log::warn!(
            "The identity of the {what} reopen target was obtained in a different shape from the first. Resuming without checking (expected {expected:?}, got {actual:?})"
        ),
        Some(actual) if actual != expected => {
            log::warn!(
                "The {what} reopen target is a different file from the first. Aborting without resuming (expected {expected:?}, got {actual:?})"
            );
            return Err(
                ErrorDetail::key("error-detail-source-replaced-during-retry")
                    .into_io(io::ErrorKind::Other),
            );
        }
        Some(_) => {}
        // It was obtained the first time but can no longer be. The same path = the same volume,
        // so the FS has not changed; taking it as the redirector's circumstances, give up the
        // check as with a first-time `None` — falling to an abort here would also kill the
        // resume of a file that was not replaced.
        None => log::warn!(
            "Could not obtain the identity of the {what} reopen target. Resuming without checking (expected {expected:?})"
        ),
    }
    Ok(())
}

/// The wait before a resume. It looks at the cancellation token every [`PAUSE_SLICE`] and cuts
/// the wait short if it is set. Returns `true` if it waited out, `false` if it was stopped.
///
/// **The token is looked at before the deadline** (PR#2105 review P2). If the deadline were
/// looked at first, a token set in the middle of the last slice (up to 50 ms) would lose to
/// "waited out" and `true` would be returned, and a reopen would run once after being stopped.
/// The remainder is kept as a subtraction of the amount slept rather than as an `Instant` — so
/// that a test that swaps `sleep` can aim at the last slice without advancing a clock.
pub(super) fn pause_unless_cancelled(
    pause: Duration,
    token: Option<&AtomicBool>,
    mut sleep: impl FnMut(Duration),
) -> bool {
    let mut remaining = pause;
    loop {
        if token.is_some_and(|t| t.load(Ordering::Relaxed)) {
            return false;
        }
        if remaining.is_zero() {
            return true;
        }
        let slice = remaining.min(PAUSE_SLICE);
        sleep(slice);
        remaining -= slice;
    }
}

impl<'a, O: SourceOpener> Read for ArchiveSource<'a, O> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.with_retry(|s| s.read(buf), |this, n| this.pos += *n as u64)
    }
}

impl<'a, O: SourceOpener> Seek for ArchiveSource<'a, O> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.with_retry(move |s| s.seek(pos), |this, result| this.pos = *result)
    }
}

/// Whether this failure is a transient network error.
///
/// The only one that appeared in measurement was `ERROR_UNEXP_NET_ERR`(59). The others are
/// adjacent codes of the same family (ones that can be observed on a momentary drop of an SMB
/// connection, congestion, or a broken route), judged to be possible when reading an archive
/// over the network, and uniformly made a target of retry.
pub fn is_transient_network_error(e: &io::Error) -> bool {
    let Some(code) = e.raw_os_error() else {
        return false;
    };
    const TRANSIENT_CODES: [i32; 10] = [
        ERROR_REM_NOT_LIST.0 as i32,
        ERROR_BAD_NETPATH.0 as i32,
        ERROR_NETWORK_BUSY.0 as i32,
        ERROR_DEV_NOT_EXIST.0 as i32,
        ERROR_UNEXP_NET_ERR.0 as i32,
        ERROR_NETNAME_DELETED.0 as i32,
        ERROR_SEM_TIMEOUT.0 as i32,
        ERROR_NO_NETWORK.0 as i32,
        ERROR_NETWORK_UNREACHABLE.0 as i32,
        ERROR_HOST_UNREACHABLE.0 as i32,
    ];
    TRANSIENT_CODES.contains(&code)
}

/// A [`SourceOpener`] for tests (`Script`) and the `MockSource` it returns (#2082).
///
/// The `sevenz_provider` tests use it to build an archive with reader failures injected, so it
/// is taken out of `mod tests` and made `pub(crate)`. The behavior of the body is shared with
/// the cases in `mod tests`.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::sync::Arc;

    /// A scheduled failure: returns `code` once at a read/seek at or **after** this position.
    #[derive(Clone, Copy)]
    struct ScheduledFailure {
        at_or_after: u64,
        code: i32,
        for_seek: bool,
    }

    pub(crate) struct Script {
        /// "The current contents of the path". Swapped wholesale by
        /// [`SourceReplacer::replace`]. An opened `MockSource` keeps holding the `Arc` from the
        /// time it was opened (an open handle is unaffected by a replacement, the same as a
        /// real file).
        data: Rc<RefCell<Arc<Vec<u8>>>>,
        /// The identity of "the current file of the path". It advances on every swap.
        identity: Rc<Cell<u64>>,
        /// A `MockSource` opened while this is `true` answers the identity with `None` (an FS
        /// that yields none).
        pub(crate) identity_hidden: Rc<Cell<bool>>,
        /// A `MockSource` opened while this is `true` answers the identity in the `Legacy` shape
        /// (the default is `Extended`).
        pub(crate) identity_legacy: Rc<Cell<bool>>,
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
        /// Failures scheduled by call count
        /// ([`FailureScheduler::schedule_read_failure_on_call`]).
        call_failures: Rc<RefCell<VecDeque<(usize, i32)>>>,
        pub(crate) opens: Rc<Cell<usize>>,
        /// The call count of `read` (counted across reopens).
        pub(crate) reads: Rc<Cell<usize>>,
        /// Makes the next `open` fail with os error 59 (this many times).
        pub(crate) open_failures: Rc<Cell<u32>>,
    }

    impl Script {
        pub(crate) fn new(data: Vec<u8>) -> Self {
            Self {
                data: Rc::new(RefCell::new(Arc::new(data))),
                identity: Rc::new(Cell::new(1)),
                identity_hidden: Rc::new(Cell::new(false)),
                identity_legacy: Rc::new(Cell::new(false)),
                failures: Rc::new(RefCell::new(VecDeque::new())),
                call_failures: Rc::new(RefCell::new(VecDeque::new())),
                opens: Rc::new(Cell::new(0)),
                reads: Rc::new(Cell::new(0)),
                open_failures: Rc::new(Cell::new(0)),
            }
        }

        pub(crate) fn schedule_read_failure(&self, at_or_after: u64, code: i32) {
            self.scheduler().schedule_read_failure(at_or_after, code);
        }

        pub(crate) fn schedule_seek_failure(&self, at_or_after: u64, code: i32) {
            self.scheduler().schedule_seek_failure(at_or_after, code);
        }

        /// A handle that can schedule failures even **after** the `Script` has been handed to
        /// the `ArchiveSource` (PR#2085). Used to make "fails at an entry read after it
        /// opened".
        pub(crate) fn scheduler(&self) -> FailureScheduler {
            FailureScheduler {
                failures: self.failures.clone(),
                call_failures: self.call_failures.clone(),
            }
        }

        /// A handle that "atomically replaces the contents of the path with a different file"
        /// (#2102). Used **after** the `Script` has been handed to the `ArchiveSource` — from
        /// the next `open` the new contents and the new identity are returned, and an
        /// already-open `MockSource` stays the old file.
        pub(crate) fn replacer(&self) -> SourceReplacer {
            SourceReplacer {
                data: self.data.clone(),
                identity: self.identity.clone(),
            }
        }
    }

    /// A duplicate handle to "the current file of the path", returned by [`Script::replacer`].
    #[derive(Clone)]
    pub(crate) struct SourceReplacer {
        data: Rc<RefCell<Arc<Vec<u8>>>>,
        identity: Rc<Cell<u64>>,
    }

    impl SourceReplacer {
        /// Swaps the contents for `data` and advances the identity (the same shape as a
        /// temp+rename save).
        pub(crate) fn replace(&self, data: Vec<u8>) {
            *self.data.borrow_mut() = Arc::new(data);
            self.identity.set(self.identity.get() + 1);
        }
    }

    /// A duplicate handle to the failure schedule, returned by [`Script::scheduler`].
    #[derive(Clone)]
    pub(crate) struct FailureScheduler {
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
        call_failures: Rc<RefCell<VecDeque<(usize, i32)>>>,
    }

    impl FailureScheduler {
        pub(crate) fn schedule_read_failure(&self, at_or_after: u64, code: i32) {
            self.failures.borrow_mut().push_back(ScheduledFailure {
                at_or_after,
                code,
                for_seek: false,
            });
        }

        pub(crate) fn schedule_seek_failure(&self, at_or_after: u64, code: i32) {
            self.failures.borrow_mut().push_back(ScheduledFailure {
                at_or_after,
                code,
                for_seek: true,
            });
        }

        /// Fails the `read` at or **after** the `nth` call overall (1-based, counted the same as
        /// [`Script::reads`]) once with `code` (#2088). Used to fail reads that cannot be aimed
        /// at by position — scattered reads that do not return to the same position, such as the
        /// ICB of a child that comes after the directory body.
        pub(crate) fn schedule_read_failure_on_call(&self, nth: usize, code: i32) {
            self.call_failures.borrow_mut().push_back((nth, code));
        }
    }

    pub(crate) struct MockSource {
        data: Arc<Vec<u8>>,
        /// The [`Script::identity`] at the time of opening (`None` if `identity_hidden`).
        identity: Option<u64>,
        /// The [`Script::identity_legacy`] at the time of opening.
        identity_kind: SourceFileIdKind,
        pos: u64,
        failures: Rc<RefCell<VecDeque<ScheduledFailure>>>,
        call_failures: Rc<RefCell<VecDeque<(usize, i32)>>>,
        reads: Rc<Cell<usize>>,
    }

    impl SourceIdentity for MockSource {
        fn identity(&self) -> io::Result<Option<SourceFileId>> {
            Ok(self.identity.map(|index| {
                let mut file_id = [0u8; 16];
                file_id[..8].copy_from_slice(&index.to_le_bytes());
                SourceFileId {
                    kind: self.identity_kind,
                    volume_serial: 0,
                    file_id,
                }
            }))
        }
    }

    impl MockSource {
        /// Takes out a failure scheduled for this call count (after `reads` was advanced), if
        /// there is one.
        fn take_due_call_failure(&mut self) -> Option<i32> {
            let nth = self.reads.get();
            let mut failures = self.call_failures.borrow_mut();
            if let Some(&(due, code)) = failures.front()
                && due <= nth
            {
                failures.pop_front();
                return Some(code);
            }
            None
        }

        fn take_due_failure(&mut self, for_seek: bool) -> Option<i32> {
            let mut failures = self.failures.borrow_mut();
            if let Some(front) = failures.front()
                && front.for_seek == for_seek
                && self.pos >= front.at_or_after
            {
                let code = front.code;
                failures.pop_front();
                return Some(code);
            }
            None
        }
    }

    impl Read for MockSource {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.set(self.reads.get() + 1);
            if let Some(code) = self.take_due_call_failure() {
                return Err(io::Error::from_raw_os_error(code));
            }
            if let Some(code) = self.take_due_failure(false) {
                return Err(io::Error::from_raw_os_error(code));
            }
            let mut cursor = Cursor::new(self.data.as_slice());
            cursor.set_position(self.pos);
            let n = cursor.read(buf)?;
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl Seek for MockSource {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if let Some(code) = self.take_due_failure(true) {
                return Err(io::Error::from_raw_os_error(code));
            }
            let mut cursor = Cursor::new(self.data.as_slice());
            cursor.set_position(self.pos);
            let new_pos = cursor.seek(pos)?;
            self.pos = new_pos;
            Ok(new_pos)
        }
    }

    impl SourceOpener for Script {
        type Source = MockSource;
        fn open(&mut self) -> io::Result<MockSource> {
            self.opens.set(self.opens.get() + 1);
            let pending = self.open_failures.get();
            if pending > 0 {
                self.open_failures.set(pending - 1);
                return Err(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
            }
            Ok(MockSource {
                data: self.data.borrow().clone(),
                identity: (!self.identity_hidden.get()).then(|| self.identity.get()),
                identity_kind: if self.identity_legacy.get() {
                    SourceFileIdKind::Legacy
                } else {
                    SourceFileIdKind::Extended
                },
                pos: 0,
                failures: self.failures.clone(),
                call_failures: self.call_failures.clone(),
                reads: self.reads.clone(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    /// A deterministic pseudo-random sequence (LCG).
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

    #[test]
    fn retries_a_transient_network_error_and_resumes_at_the_same_offset() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source.read(&mut buf).expect("resumes and reads to the end");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    #[test]
    fn gives_up_after_three_retries() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("fails after exhausting the resumes");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(opens.get(), 4);

        let recorded = source.failure().take().expect("the failure is recorded");
        assert_eq!(recorded.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
    }

    #[test]
    fn does_not_retry_a_non_network_error() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_ACCESS_DENIED.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("a non-network error fails immediately");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(opens.get(), 1);
        assert!(source.failure().take().is_some());
    }

    #[test]
    fn a_seek_failure_is_retried_the_same_way() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data.clone());
        script.schedule_seek_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let pos = source
            .seek(SeekFrom::Start(100))
            .expect("resumes and can seek");
        assert_eq!(pos, 100);

        let mut buf = [0u8; 32];
        let n = source
            .read(&mut buf)
            .expect("reads from the position after the seek");
        assert_eq!(&buf[..n], &data[100..100 + n]);
        assert_eq!(opens.get(), 2);
    }

    #[test]
    fn stops_retrying_when_cancelled() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let opens = script.opens.clone();
        let token = AtomicBool::new(true);

        let mut source = ArchiveSource::with_opener(script, Duration::ZERO, Some(&token))
            .expect("open succeeds");

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("if already canceled, fails without waiting");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(opens.get(), 1);
        assert!(source.failure().take().is_some());
    }

    /// **If stopped partway through the wait, it returns without waiting it out** (#2090). If
    /// the wait is a single `sleep`, it does not stop for `pause` (1 second in production) after
    /// the token is set. This sets pause to 2 seconds, sets the token from another thread after
    /// 50 ms, and pins that it returns with the original error before the pause is waited out
    /// (without the sliced wait, it would wait 2 seconds and then proceed to the reopen, and
    /// `opens` would be 2).
    #[test]
    fn a_cancel_during_the_pause_ends_the_wait_early() {
        use std::sync::Arc;

        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let token = Arc::new(AtomicBool::new(false));

        let mut source = ArchiveSource::with_opener(script, Duration::from_secs(2), Some(&*token))
            .expect("open succeeds");

        let setter = {
            let token = Arc::clone(&token);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                token.store(true, Ordering::Relaxed);
            })
        };
        let started = std::time::Instant::now();
        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("if stopped partway through the wait, it returns a failure");
        let elapsed = started.elapsed();
        setter.join().unwrap();

        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        assert!(
            elapsed < Duration::from_secs(2),
            "it returned only after waiting it out: {elapsed:?}"
        );
        assert_eq!(opens.get(), 1, "it reopened after being stopped");
        assert!(source.failure().take().is_some());
    }

    /// **A token set partway through the last slice does not lose to "waited out" either**
    /// (PR#2105 review P2). In the form that looks at the deadline first, a token set during the
    /// last `sleep` is beaten to it by "0 remaining" on the next round and becomes `true`
    /// (waited out), and a reopen runs once after being stopped. This swaps `sleep`, sets the
    /// token on the last slice (the round where the remainder is less than [`PAUSE_SLICE`]), and
    /// pins that it returns `false`. The clock is not advanced, so it does not depend on real
    /// time.
    #[test]
    fn a_cancel_during_the_last_slice_still_stops_the_wait() {
        let token = AtomicBool::new(false);
        let mut slept = Vec::new();
        let stopped = !pause_unless_cancelled(Duration::from_millis(120), Some(&token), |d| {
            slept.push(d);
            if d < PAUSE_SLICE {
                token.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(
            slept,
            vec![PAUSE_SLICE, PAUSE_SLICE, Duration::from_millis(20)],
            "the slices are not 50 / 50 / 20"
        );
        assert!(
            stopped,
            "a cancel during the last slice loses to waiting it out"
        );
    }

    /// Control: if it is not set, it waits out and returns `true`.
    #[test]
    fn the_pause_completes_when_not_cancelled() {
        let token = AtomicBool::new(false);
        let mut calls = 0;
        assert!(pause_unless_cancelled(
            Duration::from_millis(120),
            Some(&token),
            |_| calls += 1
        ));
        assert_eq!(calls, 3);
    }

    /// **If the `seek` of a reopen fails, the reopen is redone, not `op`** (#2074 self-review
    /// high). The state where it opened but the `seek` failed is a new handle pointing at the
    /// start, and applying a `read` to it makes **the bytes from the start flow on as the
    /// continuation without any error**. This pins it by byte equality — the length alone does
    /// not catch it.
    #[test]
    fn a_failed_seek_during_reopen_reopens_again_instead_of_reading_from_the_start() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        // Fail the `seek(Start(24 KiB))` right after the reopen (a new handle is at position 0,
        // so `at_or_after: 0` hits it).
        script.schedule_seek_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source
                .read(&mut buf)
                .expect("redoes the reopen and reads to the end");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(
            out, data,
            "the bytes from the start flowed on as the continuation"
        );
        assert_eq!(opens.get(), 3, "did not redo the reopen whose seek failed");
        assert!(source.failure().take().is_none());
    }

    /// Even if the `open` of a reopen itself fails transiently, the reopen is redone within the
    /// count.
    #[test]
    fn a_failed_open_during_reopen_is_retried_within_the_limit() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let open_failures = script.open_failures.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        // Let the first open through, and fail only **the reopen**, once.
        open_failures.set(1);

        let mut out = Vec::with_capacity(data.len());
        let mut buf = [0u8; 8 * 1024];
        loop {
            let n = source
                .read(&mut buf)
                .expect("redoes the reopen and reads to the end");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }

        assert_eq!(out, data);
        // The first open + the failed reopen + the reopen that went through.
        assert_eq!(opens.get(), 3);
        assert!(source.failure().take().is_none());
    }

    /// A reopen failure also consumes a count — if `open` keeps failing it gives up after 3 and
    /// records the last failure.
    #[test]
    fn repeated_open_failures_during_reopen_count_toward_the_limit() {
        let data = pseudo_random_bytes(1024);
        let script = Script::new(data);
        script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let open_failures = script.open_failures.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        open_failures.set(10);

        let mut buf = [0u8; 16];
        let err = source
            .read(&mut buf)
            .expect_err("gives up without being able to reopen");
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        // The first open + 3 failed reopens.
        assert_eq!(opens.get(), 4);
        assert!(source.failure().take().is_some());
    }

    /// **If the reopened file is a different file, it aborts without resuming** (#2102 /
    /// PR#2101 review P2). The shape is: 59 occurs after reading part of A, and the path is
    /// replaced by a B of the **same length** before the retry. Without the check, it would open
    /// B and seek to the same position, and the prefix of A + the suffix of B would flow on as
    /// `Ok` at the declared length. This pins it by **the failure**, not by the bytes.
    #[test]
    fn a_reopen_onto_a_different_file_is_refused_instead_of_resumed() {
        let original = pseudo_random_bytes(100 * 1024);
        let replacement: Vec<u8> = original.iter().map(|b| !b).collect();
        assert_eq!(
            original.len(),
            replacement.len(),
            "premise: replaced with the same length"
        );
        let script = Script::new(original.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let replacer = script.replacer();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        // After opening and before the retry, replace the contents of the path with a different
        // file.
        replacer.replace(replacement);

        let mut out = Vec::with_capacity(original.len());
        let mut buf = [0u8; 8 * 1024];
        let err = loop {
            match source.read(&mut buf) {
                Ok(0) => panic!("a resume onto a different file read to the end as Ok"),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => break e,
            }
        };

        assert_eq!(
            err.raw_os_error(),
            None,
            "an identity mismatch is not an OS error (it must not look like a retry target): {err}"
        );
        assert!(
            err.to_string().contains(
                &crate::domain::error::ErrorDetail::key(
                    "error-detail-source-replaced-during-retry"
                )
                .to_string()
            ),
            "the message has no reason: {err}"
        );
        assert_eq!(opens.get(), 2, "it reopened again after the mismatch");
        assert_eq!(
            out,
            &original[..24 * 1024],
            "what was read before the failure stays the prefix of A"
        );
        let recorded = source
            .failure()
            .take()
            .expect("recorded as a reader failure (must not fall to the decoder classification)");
        assert!(
            recorded.to_string().contains(
                &crate::domain::error::ErrorDetail::key(
                    "error-detail-source-replaced-during-retry"
                )
                .to_string()
            )
        );
    }

    /// On an FS that yields no identity (`None` from the first), no check is made and it resumes
    /// as before. If "cannot be obtained" were read as "mismatch", an archive on such an FS would
    /// fail at every momentary drop.
    #[test]
    fn a_source_without_identity_still_resumes() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.identity_hidden.set(true);
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        assert!(
            source.identity.is_none(),
            "premise: the first identity was not obtained"
        );

        let mut out = Vec::with_capacity(data.len());
        source
            .read_to_end(&mut out)
            .expect("resumes and reads to the end even without an identity");
        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    /// Even if an identity obtained the first time can no longer be obtained on the reopen
    /// (`Some → None`), it is not read as a mismatch and it resumes. The same path = the same
    /// volume, so it is not evidence of a different file, and falling to an abort here would
    /// also kill the resume of an archive that was not replaced.
    #[test]
    fn an_identity_that_becomes_unavailable_on_reopen_does_not_abort() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let hidden = script.identity_hidden.clone();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        assert!(
            source.identity.is_some(),
            "premise: the first identity was obtained"
        );
        // After opening and before the retry, the identity can no longer be obtained.
        hidden.set(true);

        let mut out = Vec::with_capacity(data.len());
        source
            .read_to_end(&mut out)
            .expect("an identity that can no longer be obtained is not a mismatch");
        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    /// [`SourceFileId`] is the identity of the **file object, not the path**. If the file is
    /// moved away by a rename while open and rewritten with the same name and length, the
    /// identity from reopening the same path **differs** from the first, and the identity from
    /// opening the original file at its new location is the **same** as the first. If the Win32
    /// wiring is wrong, one of them fails. It measures both the production `of` (the 128-bit
    /// `FileIdInfo` on local NTFS) and the legacy (64-bit index) for an FS that does not return
    /// `FileIdInfo` — legacy is not called directly on NTFS, so the wiring cannot be measured
    /// unless it is called here.
    #[test]
    fn file_identity_distinguishes_a_replaced_file_from_the_original() {
        type Acquire = fn(&File) -> io::Result<Option<SourceFileId>>;
        let acquire: [(&str, Acquire); 2] = [
            ("of", SourceFileId::of),
            ("legacy_of", |f| SourceFileId::legacy_of(f).map(Some)),
        ];
        for (label, acquire) in acquire {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("source.bin");
            std::fs::write(&path, b"original content").unwrap();

            let first = File::open(&path).unwrap();
            let first_identity = acquire(&first)
                .expect("GetFileInformationByHandle(Ex)")
                .expect("local NTFS returns an identity");
            let expected_kind = match label {
                "of" => SourceFileIdKind::Extended,
                _ => SourceFileIdKind::Legacy,
            };
            assert_eq!(first_identity.kind, expected_kind, "{label}: the API used");

            let moved = dir.path().join("moved-away.bin");
            std::fs::rename(&path, &moved).unwrap();
            std::fs::write(&path, b"replaced content").unwrap();
            assert_eq!(
                std::fs::metadata(&path).unwrap().len(),
                b"original content".len() as u64,
                "premise: replaced with the same length"
            );

            let reopened = File::open(&path).unwrap();
            let reopened_identity = acquire(&reopened).unwrap().unwrap();
            assert_ne!(
                reopened_identity, first_identity,
                "{label}: a different file of the same name got the same identity"
            );

            let original_again = File::open(&moved).unwrap();
            let original_identity = acquire(&original_again).unwrap().unwrap();
            assert_eq!(
                original_identity, first_identity,
                "{label}: the identity of the original file moved away changed"
            );
            // The still-open handle itself does not change either.
            assert_eq!(acquire(&first).unwrap().unwrap(), first_identity);
        }
    }

    /// **If `FileIdInfo` succeeds with an all-zero file ID, it falls to legacy** (PR#2103 review
    /// P2). MS-FSCC allows an FS without a 128-bit ID to "not fail and return `FileId` as 0", so
    /// treating a value with only a nonzero volume serial as valid would make every file on the
    /// same volume the same value and miss a replacement. A real FS cannot produce this
    /// response, so a constructed value is passed directly to the deciding function.
    #[test]
    fn a_zero_extended_file_id_falls_back_to_the_legacy_index() {
        let id = |kind, volume_serial: u64, low: u64| SourceFileId {
            kind,
            volume_serial,
            file_id: {
                let mut b = [0u8; 16];
                b[..8].copy_from_slice(&low.to_le_bytes());
                b
            },
        };
        let extended_ok = id(SourceFileIdKind::Extended, 0x1234, 0x99);
        let extended_zero = id(SourceFileIdKind::Extended, 0x1234, 0);
        let legacy_ok = id(SourceFileIdKind::Legacy, 0x1234, 0x42);
        let legacy_zero = id(SourceFileIdKind::Legacy, 0x1234, 0);
        let unreachable = || panic!("legacy is not called when Extended is valid");

        // A valid 128-bit one is used as it is.
        assert_eq!(
            SourceFileId::resolve(Ok(extended_ok), unreachable).unwrap(),
            Some(extended_ok)
        );
        // Success + zero ID + nonzero volume → legacy.
        assert_eq!(
            SourceFileId::resolve(Ok(extended_zero), || Ok(legacy_ok)).unwrap(),
            Some(legacy_ok),
            "an Extended with only a nonzero volume serial is treated as valid"
        );
        // Information class not supported (Samba's 87) → legacy.
        assert_eq!(
            SourceFileId::resolve(Err(io::Error::from_raw_os_error(87)), || Ok(legacy_ok)).unwrap(),
            Some(legacy_ok)
        );
        // **A transient network error (59) is returned as it is, without falling to legacy**
        // (PR#2103 review P2). If it fell through, the check would be passed by the shape
        // difference of first Extended / reopen Legacy.
        let err = SourceFileId::resolve(
            Err(io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32)),
            || panic!("fell to legacy on a transient failure"),
        )
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_UNEXP_NET_ERR.0 as i32));
        // legacy's index is also zero → this FS yields no identity.
        assert_eq!(
            SourceFileId::resolve(Ok(extended_zero), || Ok(legacy_zero)).unwrap(),
            None
        );
        // legacy fails → that failure.
        let err =
            SourceFileId::resolve(Ok(extended_zero), || Err(io::Error::from_raw_os_error(87)))
                .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(87));
    }

    /// Two values whose API shape differs from the first (`Extended` and `Legacy`) are not
    /// compared — the width of the volume serial differs, so they are different values even on
    /// the same volume, and a mismatch is not evidence of a different file. As with the form
    /// that can no longer be obtained (`Some → None`), it warns and resumes.
    #[test]
    fn an_identity_of_a_different_kind_on_reopen_is_not_compared() {
        let data = pseudo_random_bytes(100 * 1024);
        let script = Script::new(data.clone());
        script.schedule_read_failure(24 * 1024, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let legacy = script.identity_legacy.clone();
        let replacer = script.replacer();

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        assert_eq!(
            source.identity.map(|id| id.kind),
            Some(SourceFileIdKind::Extended),
            "premise: Extended the first time"
        );
        // Advance the identity value too — with the same shape it would be a mismatch and abort.
        // The shapes differ, so they are not compared.
        replacer.replace(data.clone());
        legacy.set(true);

        let mut out = Vec::with_capacity(data.len());
        source
            .read_to_end(&mut out)
            .expect("an identity of a different shape is not a mismatch");
        assert_eq!(out, data);
        assert_eq!(opens.get(), 2);
        assert!(source.failure().take().is_none());
    }

    /// `schedule_read_failure_on_call` fails by the overall call count (the means used by the
    /// iso / udf tests of #2088). Unlike a position-based schedule, it can aim at reads that do
    /// not return to the same position.
    #[test]
    fn a_read_failure_scheduled_by_call_count_hits_that_read_and_is_retried() {
        let data = pseudo_random_bytes(64);
        let script = Script::new(data.clone());
        let opens = script.opens.clone();
        let reads = script.reads.clone();
        script
            .scheduler()
            .schedule_read_failure_on_call(2, ERROR_UNEXP_NET_ERR.0 as i32);

        let mut source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let mut buf = [0u8; 16];
        source
            .read_exact(&mut buf)
            .expect("the 1st call goes through");
        assert_eq!(&buf, &data[..16]);
        assert_eq!(reads.get(), 1);
        source
            .read_exact(&mut buf)
            .expect("the 2nd call fails but resumes and reads");
        assert_eq!(
            &buf,
            &data[16..32],
            "did not continue from the same position after the resume"
        );
        assert_eq!(opens.get(), 2);
        assert_eq!(
            reads.get(),
            3,
            "did not count the failed 2nd call and the 3rd call after the resume"
        );
    }

    /// `failure_or_io` falls to the reader as the source if there is a record, and defers to
    /// `classify` if not. `io_or_recorded` follows the same rule and passes a success through
    /// as it is.
    #[test]
    fn failure_or_io_prefers_the_recorded_source_failure() {
        let failure = SourceFailure::new();
        let classified = failure_or_io(&failure, "decoder", |e| {
            AppError::ArchiveError(e.to_string().into())
        });
        assert!(matches!(classified, AppError::ArchiveError(_)));

        failure.record(&io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
        let recorded = failure_or_io(&failure, "decoder", |e| {
            AppError::ArchiveError(e.to_string().into())
        });
        assert!(
            matches!(&recorded, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "fell to the decoder's classification despite a record: {recorded:?}"
        );
        assert!(failure.take().is_none(), "not consumed by take");

        failure.record(&io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
        assert_eq!(io_or_recorded(&failure, Ok(1)).unwrap(), 1);
        assert!(
            failure.take().is_some(),
            "a success must not consume the record"
        );

        failure.record(&io::Error::from_raw_os_error(ERROR_UNEXP_NET_ERR.0 as i32));
        let wrapped = io_or_recorded::<()>(
            &failure,
            Err(AppError::Io(io::Error::other("wrapped by the decoder"))),
        )
        .unwrap_err();
        assert!(
            matches!(&wrapped, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "returned the re-wrapped failure as it is: {wrapped:?}"
        );
    }

    /// **`metadata()` belongs to the open handle, not to the current contents of the path**
    /// (#2089 / PR#2101). Even if the path is atomically replaced by a file of a different
    /// length after opening (moved away by a rename and written anew = the same shape as a
    /// temp+rename save), `metadata().len()` and the body of `read` stay aligned with the file
    /// as it was when opened. With `fs::metadata(path)`, the new length would be returned here.
    #[test]
    fn metadata_comes_from_the_open_handle_not_from_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.bin");
        std::fs::write(&path, b"original content").unwrap();

        let mut source = ArchiveSource::open(&path, None).expect("open");

        // Move it away while open, and put a file of a different length under the same name.
        std::fs::rename(&path, dir.path().join("moved-away.bin")).unwrap();
        std::fs::write(&path, b"new").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            3,
            "the path side has been replaced"
        );

        let meta = source.metadata().expect("handle metadata");
        assert_eq!(meta.len(), b"original content".len() as u64);
        let mut body = Vec::new();
        source.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"original content");
    }

    #[test]
    fn is_transient_network_error_matches_the_listed_codes() {
        for code in [
            ERROR_UNEXP_NET_ERR.0 as i32,
            ERROR_NETNAME_DELETED.0 as i32,
            ERROR_BAD_NETPATH.0 as i32,
        ] {
            assert!(
                is_transient_network_error(&io::Error::from_raw_os_error(code)),
                "code {code} should be treated as a transient network error"
            );
        }

        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};
        for code in [ERROR_ACCESS_DENIED.0 as i32, ERROR_FILE_NOT_FOUND.0 as i32] {
            assert!(
                !is_transient_network_error(&io::Error::from_raw_os_error(code)),
                "code {code} should not be treated as a transient network error"
            );
        }

        assert!(!is_transient_network_error(&io::Error::other(
            "a failure without a raw os error",
        )));
    }
}
