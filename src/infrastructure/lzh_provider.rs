use crate::application::archive_encoding::ArchiveEncoding;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::archive_entry_name::normalize_entry_path as normalize_path;
use crate::infrastructure::code_page::CodePageDecoder;
use crate::infrastructure::dos_time;
use crate::infrastructure::filetime_utils::datetime_to_system_time;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io,
};
use crate::infrastructure::transfer_utils::check_cancellation;
use delharc::{LhaDecodeReader, LhaError};
use std::cell::Cell;
use std::collections::HashSet;
use std::io::{self, Read};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

// delharc extra header type identifiers
const EXT_HEADER_FILENAME: u8 = 0x01;
const EXT_HEADER_PATH: u8 = 0x02;

/// The code page used to read LZH entry names when there is no override (#1633).
///
/// **Do not fall back to the setting `zip_filename_encoding` (= the viewer's ACP).** An LZH
/// header has nothing equivalent to ZIP's UTF-8 flag, and the archives that exist in the wild are
/// almost all CP932, made by tools from Japan. Even if the viewer's environment is 1252, the
/// default is correctly CP932 (see the doc of [`ArchiveProvider::filename_code_page_default`]).
/// An archive made with another character encoding is reread with a per-archive setting (#1502).
pub const LZH_DEFAULT_CODE_PAGE: u32 = 932;

pub struct LzhArchiveProvider {
    /// The decision point of the code page used to decode entry names (#1502 / #1633).
    ///
    /// **It holds a resolver, not a single value.** Because of the per-archive override, the code
    /// page is decided by "which archive is being opened". It receives the app's single
    /// [`ArchiveEncoding`].
    encoding: Arc<ArchiveEncoding>,
    /// The value when there is no override. In production it is [`LZH_DEFAULT_CODE_PAGE`].
    default_code_page: u32,
}

impl LzhArchiveProvider {
    pub fn new(encoding: Arc<ArchiveEncoding>) -> Self {
        Self {
            encoding,
            default_code_page: LZH_DEFAULT_CODE_PAGE,
        }
    }

    /// A provider that reads archives with no override using a fixed code page (a shortcut for
    /// tests).
    ///
    /// The declaration ([`ArchiveProvider::filename_code_page_default`]) returns the same value,
    /// so the decoding and the "default" display match, as in production.
    pub fn with_code_page(code_page: u32) -> Self {
        Self {
            encoding: Arc::new(ArchiveEncoding::default()),
            default_code_page: code_page,
        }
    }

    /// The decoder that decodes the entry names of `archive_path`.
    ///
    /// **Build it only once per call** (not per entry). Fetching the lead-byte range and looking
    /// up the override table are each needed only once per listing.
    ///
    /// The format's default is taken from **the same expression as the declaration**
    /// ([`ArchiveProvider::filename_code_page_default`]). If the field were read directly,
    /// rewriting only the declaration could produce a state that **reads with CP932 while
    /// displaying "Default (1252)"** (actually reproduced with a control build on a real
    /// machine). By going through here, the display and the decoding cannot structurally diverge.
    fn decoder_for(&self, archive_path: &Path) -> CodePageDecoder {
        CodePageDecoder::new(
            self.encoding
                .code_page_for_format(archive_path, self.filename_code_page_default()),
        )
    }
}

impl Default for LzhArchiveProvider {
    /// A fallback for tests and backward compatibility, built without settings. The default is
    /// [`LZH_DEFAULT_CODE_PAGE`].
    fn default() -> Self {
        Self::new(Arc::new(ArchiveEncoding::default()))
    }
}

/// Splits into components at path separators with the code page taken into account, decodes
/// them, and joins them with `/`.
///
/// Separators: `\` (0x5C), `/` (0x2F), `\xFF`.
/// **The one byte right after a lead byte is not treated as a separator** (CP932's `表` =
/// `0x95 0x5C`). Which bytes are lead bytes is held by `decoder` — unless the splitting rule
/// moves together when the code page is swapped, a name containing a character whose 2nd byte is
/// `0x5C` / `0x2F` has its path split wrongly (#1633).
/// `.` / `..` components are excluded to prevent path traversal.
fn decode_path_bytes(data: &[u8], decoder: &CodePageDecoder) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut i = 0;

    while i < data.len() {
        let b = data[i];
        if decoder.is_lead_byte(b) {
            // Lead byte: treated as one character together with the trail byte (the trail byte is
            // not treated as a separator)
            current.push(b);
            if i + 1 < data.len() {
                current.push(data[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
        } else if b == b'/' || b == b'\\' || b == 0xFF {
            let component = std::mem::take(&mut current);
            if !component.is_empty()
                && component.as_slice() != b"."
                && component.as_slice() != b".."
            {
                parts.push(decoder.decode(&component));
            }
            i += 1;
        } else if b == 0x00 {
            // NUL terminator: ignore the rest
            break;
        } else {
            current.push(b);
            i += 1;
        }
    }

    if !current.is_empty() && current.as_slice() != b"." && current.as_slice() != b".." {
        parts.push(decoder.decode(&current));
    }

    parts.join("/")
}

/// Decodes a single file name component with the code page taken into account.
///
/// `EXT_HEADER_FILENAME` stores a file name alone, not a path, so path separators (`\`, `/`,
/// `\xFF`) are replaced with `_` to prevent splitting into components and path traversal.
fn decode_filename_single(data: &[u8], decoder: &CodePageDecoder) -> String {
    let mut sanitized: Vec<u8> = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if decoder.is_lead_byte(b) {
            sanitized.push(b);
            if i + 1 < data.len() {
                sanitized.push(data[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
        } else if b == b'/' || b == b'\\' || b == 0xFF {
            sanitized.push(b'_');
            i += 1;
        } else if b == 0x00 {
            break;
        } else {
            sanitized.push(b);
            i += 1;
        }
    }
    decoder.decode(&sanitized)
}

/// Decodes the archive-internal path from the header, with the specified code page.
///
/// Level 0/1: `header.filename` stores the full path as raw bytes.
/// Level 2/3: the extra headers store the directory in `EXT_HEADER_PATH` (0x02) and the file
///            name in `EXT_HEADER_FILENAME` (0x01).
fn decode_lzh_path(header: &delharc::LhaHeader, decoder: &CodePageDecoder) -> String {
    let mut ext_filename: Option<Vec<u8>> = None;
    let mut ext_path: Option<Vec<u8>> = None;

    for extra in header.iter_extra() {
        match extra {
            [EXT_HEADER_FILENAME, data @ ..] => {
                ext_filename = Some(data.to_vec());
            }
            [EXT_HEADER_PATH, data @ ..] => {
                ext_path = Some(data.to_vec());
            }
            _ => {}
        }
    }

    if let Some(filename_bytes) = ext_filename {
        // Level 2/3: get the file name from the extra header
        // Take it up to the NUL terminator, then decode it as a single component
        let fname = if let Some(nul) = filename_bytes.iter().position(|&b| b == 0) {
            &filename_bytes[..nul]
        } else {
            &filename_bytes[..]
        };

        let mut path = if let Some(ref dir_bytes) = ext_path {
            decode_path_bytes(dir_bytes, decoder)
        } else {
            String::new()
        };

        if !fname.is_empty() && fname != b"." && fname != b".." {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(&decode_filename_single(fname, decoder));
        }

        path
    } else {
        // Level 0/1: header.filename stores the full path
        decode_path_bytes(&header.filename, decoder)
    }
}

/// Whether the entry is a directory. **Decided only by the compression method `-lhd-`** (the same
/// as `LhaHeader::is_directory` up to delharc 0.7).
///
/// For an uncompressed `-lh0-` entry of size 0, delharc 0.8's `is_directory` treats it as a
/// directory if the **last raw byte** of the level 0/1 name is a separator (`\` = 0x5C). In CP932
/// the 2nd byte of `表` (`0x95 0x5C`) and `ソ` (`0x83 0x5C`) is 0x5C, so an empty file ending in
/// them turns into a folder (the same type as ZIP's #1283). Decoding names is the domain of
/// [`decode_lzh_path`], which knows the code page, and is not moved into a check that looks at
/// raw bytes.
fn is_directory_entry(header: &delharc::LhaHeader) -> bool {
    header
        .compression_method()
        .is_ok_and(|method| method.is_directory())
}

/// Converts a `TimestampResult` to an `Option<SystemTime>`.
///
/// The MS-DOS time of level 0/1 is returned as `Naive` (a local time with no time zone
/// information), so it is interpreted as a local time. The Unix time of level 2/3 and the Windows
/// FILETIME of the extension header are returned as `Utc`, so they are used as is. `to_utc()`
/// would collapse the two and treat `Naive` as UTC too, so it is not used (#1154).
fn ts_to_system_time(ts: delharc::TimestampResult) -> Option<SystemTime> {
    match ts {
        delharc::TimestampResult::Naive(naive) => dos_time::dos_local_to_system_time(naive),
        delharc::TimestampResult::Utc(dt) => datetime_to_system_time(&dt),
        delharc::TimestampResult::None => None,
    }
}

/// An observation port for the number of bytes the reader has handed over (the outer handle of
/// [`Counted`], the same shape as [`SourceFailure`]).
///
/// `LhaDecodeReader` does not expose a reference to the inner reader (only `into_inner` /
/// `take_inner`), so to know "how far it has read" in the middle of a scan, the only way is to
/// place a cloned handle outside the reader.
#[derive(Clone, Default)]
struct Consumed(Rc<Cell<u64>>);

impl Consumed {
    fn get(&self) -> u64 {
        self.0.get()
    }

    fn add(&self, n: u64) {
        self.0.set(self.0.get() + n);
    }
}

/// A reader that only counts the bytes `read` returned (#2159).
///
/// It counts only the bytes **actually handed over**. The resume of `ArchiveSource` completes
/// inside `read` and returns the continuation from the same position, so what was reread after a
/// momentary drop is not counted twice.
struct Counted<R> {
    inner: R,
    consumed: Consumed,
}

impl<R> Counted<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            consumed: Consumed::default(),
        }
    }

    /// The cloned handle taken before passing it to the decoder.
    fn consumed(&self) -> Consumed {
        self.consumed.clone()
    }
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.consumed.add(n as u64);
        Ok(n)
    }
}

/// The 4 things a scan of an opened archive needs. The scan loops ([`entries_in`] /
/// [`exists_in`] / [`read_entry_in`]) take this by value and consume the reader.
///
/// `consumed` must be a handle that points at the same thing as the reader inside `reader`
/// (`open_lzh_with` builds it. When a test uses a reader other than `Counted`, pass the handle
/// that reader holds).
struct OpenedLzh<R: Read> {
    /// When `has_header` is false, a `LhaDecodeReader::default()` that holds no reader (the scan
    /// loop never runs, so it is never touched).
    reader: LhaDecodeReader<R>,
    /// The record of reader failures (used to classify `Io` versus `ArchiveError`).
    failure: SourceFailure,
    /// The cumulative number of bytes the reader has handed over (used to detect an archive cut
    /// in the middle of a body).
    consumed: Consumed,
    /// Whether the first header could be read. `false` is an **empty archive** (only the
    /// terminator byte `0x00`, or 0 bytes; #2161), and the scan loop is never run. A form with
    /// something after the terminator marker is made an `ArchiveError` by `open_lzh_with`, so it
    /// does not get this far.
    has_header: bool,
}

/// Opens an archive and reads up to the first header. The reader is `ArchiveSource`, and the
/// record of failures ([`SourceFailure`]) is also returned to the caller (the same shape as
/// tar's `open_tar`, #2149).
///
/// `delharc::parse_file` is merely a convenience function for `File::open` →
/// [`LhaDecodeReader::new`], and `LhaDecodeReader::new` itself accepts any `Read`, so the reader
/// can be put on `ArchiveSource` (the resume from a momentary NAS drop, the cancel token, and the
/// record of where a failure came from ride on it the same as for other formats). Here, instead
/// of `new`, we use [`LhaDecodeReader::begin_new`], which reads the same way (see
/// `open_lzh_with` below).
fn open_lzh<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<OpenedLzh<Counted<ArchiveSource<'a>>>, AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_lzh_with(source)
}

/// The side that receives the reader. Tests pass a reader with failures injected
/// (`testing::Script`) here.
///
/// The first header is read here by `LhaDecodeReader::begin_new`, so open failures are also
/// classified by the same rule as the scan ([`lzh_failure_or_io`]). The cloned handles of
/// `failure()` / `consumed()` are taken before passing it to the decoder.
///
/// **It opens with `default()` + `begin_new` instead of `LhaDecodeReader::new` (#2161).** Both
/// do the same `LhaHeader::read` + decoder construction, but when there is no header at the start
/// (the first byte is the terminator marker `0x00`, or EOF), `new` returns
/// `HeaderParse("a header is missing")` and `begin_new` returns `Ok(false)`. LHA for UNIX's
/// `lha a` (`cmd_add` in `lhadd.c`) writes an archive of only the terminator byte even if it
/// could not read a single input, so an lzh of only the terminator byte is a real "archive with 0
/// entries", and like a zip's empty archive `list_entries` answers `Ok(vec![])` and
/// `exists(child)` answers `Ok(false)` (the same program's `cmd_delete` treats 1 byte or less as
/// "empty" and deletes the whole archive = both 0 bytes and 1 byte are an empty archive). We do
/// not decide by matching the error string because the public API's return value (`Ok(false)` =
/// "there is no header") is documented as a specification, whereas the wording of a message can
/// change between versions.
///
/// **It can be called "empty" only when nothing follows the terminator marker (or EOF).**
/// `begin_new` returns `Ok(false)` if the first byte is `0x00` however many bytes follow, so
/// answering empty as is would make a zero-filled `.lzh` that is mid-copy (`CopyFile` allocates
/// the destination length first, and the unwritten area reads as 0) "certainly empty" =
/// `exists(child)`'s `Ok(false)` (the basis of "certainly not there" for tag cleanup #2138 / Undo
/// #2140). Since this is the same type as "fall to absent when it cannot be told" that was
/// stamped out in #2139 / #2162, when there was no header the reader is probed for just 1 byte
/// ([`ensure_nothing_follows`]), and if anything comes back it is an `ArchiveError` (self-review
/// medium). The empty archive `lha a` makes is exactly 1 byte, and 0 bytes is EOF, so the two
/// legitimate forms pass this gate.
fn open_lzh_with<'a, O: SourceOpener + 'a>(
    source: ArchiveSource<'a, O>,
) -> Result<OpenedLzh<Counted<ArchiveSource<'a, O>>>, AppError> {
    let failure = source.failure();
    let counted = Counted::new(source);
    let consumed = counted.consumed();
    let mut reader = LhaDecodeReader::default();
    let has_header = reader
        .begin_new(counted)
        .map_err(|e| lzh_failure_or_io(&failure, LhaError::from(e)))?;
    let reader = if has_header {
        reader
    } else {
        // The decoder after `Ok(false)` is `UnsupportedDecoder(rd.take(0))`, so `into_inner`
        // returns the reader without panicking (`begin_new` / `into_inner` in
        // `delharc::decode.rs`).
        ensure_nothing_follows(reader.into_inner(), &failure)?;
        LhaDecodeReader::default()
    };
    Ok(OpenedLzh {
        reader,
        failure,
        consumed,
        has_header,
    })
}

/// The gate for an empty archive (see the doc of [`open_lzh_with`]). Reads 1 byte from the reader
/// placed right after the terminator marker (or EOF), and if one comes back it is an
/// `ArchiveError` as "there is no header but something follows". A failure of the reader itself
/// is classified as `Io` by the same rule as the scan (the reader's record is checked first).
fn ensure_nothing_follows<R: Read>(mut rest: R, failure: &SourceFailure) -> Result<(), AppError> {
    let mut probe = [0u8; 1];
    let n = rest
        .read(&mut probe)
        .map_err(|e| failure_or_io(failure, e, AppError::Io))?;
    if n != 0 {
        return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            "archive has no header but data follows the end-of-archive marker",
        )));
    }
    Ok(())
}

/// Drops a `delharc` failure to `ArchiveError`, **after checking the reader's record first**
/// (#2149).
///
/// When the reader has used up its resumes, `delharc` wraps that `io::Error` in `LhaError::Io`
/// and returns it, but `to_string()` loses the `raw_os_error`, so a momentary NAS drop shows up as
/// "the archive is broken". The body is the format-independent [`failure_or_io`] (the same
/// delegation as `tar_failure_or_io`).
///
/// **It is not classified by variant.** `LhaError::Io` is raised not only by a reader failure but
/// also by the `UnexpectedEof` that `delharc` itself synthesizes when the archive is cut in the
/// middle (`bitstream.rs` / `stub_io.rs::read_exact`). An `Io` with no reader record is on the
/// archive side, so it is an `ArchiveError`, like `HeaderParse` / `Decompress` / `Checksum`.
fn lzh_failure_or_io(failure: &SourceFailure, e: LhaError<io::Error>) -> AppError {
    failure_or_io(failure, e, |e| AppError::ArchiveError(e.to_string().into()))
}

/// Applies the same rule to a failure of body reading (`read_prefix`). `std::io::Read for
/// LhaDecodeReader` folds `LhaError` into `io::Error` and returns it (`Decompress` / `Checksum`
/// are `InvalidData`), so `read_prefix`'s `AppError::Io` is on the archive side if there is no
/// reader record — turn it into `ArchiveError`.
fn lzh_read_failure_or_io(failure: &SourceFailure, e: AppError) -> AppError {
    failure_or_io(failure, e, |e| match e {
        AppError::Io(io) => AppError::ArchiveError(io.to_string().into()),
        other => other,
    })
}

/// The position where the current header's body ends (in the reader's cumulative byte count).
/// **Call it right after reading a header.**
///
/// `LhaHeader::read` has its `Parser` `read_exact` exactly the requested amount (no read-ahead;
/// even level 2's 1 padding byte and level 1's extended headers are read through within it), so
/// the cumulative count at the time it returns is the start of the body. From there `delharc`
/// passes a `Take` of `header.compressed_size` (for level 1, the value after subtracting the
/// extended headers) to the decoder. The decoder's `new` does not read ahead (`BitStream::new`
/// creates the buffer empty), so right after `next_file` / `LhaDecodeReader::begin_new` returns,
/// for any level or compression method "cumulative + `compressed_size`" matches the end of the
/// body.
fn body_end_of<R: Read>(reader: &LhaDecodeReader<R>, consumed: &Consumed) -> u64 {
    consumed
        .get()
        .saturating_add(reader.header().compressed_size)
}

/// Called at the end of a scan (right after `next_file` returns `Ok(false)`). The single merge
/// point placed **just before** a negative answer (a listing completing, `exists`'s `Ok(false)`,
/// `read_entry`'s "not found") (#2159).
///
/// 1. A token raised while skipping the last body (`next_file` returns `Ok(false)`, so the loop
///    body cannot see it. The same hole as review P2 of tar's PR#2110).
/// 2. **An archive cut in the middle of a body.** `delharc`'s `next_file` only reads the previous
///    body to EOF with `discard_to_end` without looking at the remainder of the `Take`, and the
///    following `LhaHeader::read` reads EOF as `Ok(None)` = a normal end. As it is, the partial
///    listing up to the cut would be `Ok`, and `exists` would give `Ok(false)` for anything
///    after the cut (= "certainly not there", the basis of tag cleanup #2138 / Undo #2140) (the
///    same shape as rar #2150). At a normal end the cumulative count is "the end of the body"
///    (EOF with no terminator byte) or "the end of the body + 1" (terminator byte `0x00`), so if
///    it has not been reached it is a cut. There is no additional I/O.
///
/// The found side (`exists_in`'s `Ok(true)`, the body read of `read_entry_in`) does not go
/// through it — that the matching header could be read is evidence that the previous bodies were
/// complete (#2160; even for a cut archive, `exists` of an entry before the cut is `Ok(true)`).
/// **A limit that cannot be detected**: an archive cut exactly at the end of a body (missing only
/// the terminator byte) cannot be told apart from a normal archive that does not write a
/// terminator marker (`delharc` also reads EOF as a terminator).
fn end_of_walk(
    consumed: &Consumed,
    body_end: u64,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    check_cancellation(cancel)?;
    let consumed = consumed.get();
    if consumed < body_end {
        return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            format!(
                "archive is truncated: the body of the last entry extends to {body_end} \
                 but the stream ends at {consumed} bytes"
            ),
        )));
    }
    Ok(())
}

/// Lists and returns all entries of an LZH archive.
///
/// `next_file` is a sequential form that skips the previous entry's body and then reads the next
/// header, so even a listing alone reads the entire stream. The reader's token takes effect only
/// on the wait for a resume, so **we look at cancellation ourselves at entry boundaries too**
/// (the same as tar; #2109).
fn entries_in<R: Read>(
    opened: OpenedLzh<R>,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let OpenedLzh {
        mut reader,
        failure,
        consumed,
        mut has_header,
    } = opened;
    let failure = &failure;
    let mut entries = Vec::new();
    // Noted at the top of the loop every time, and read after leaving with `Ok(false)` (the end
    // of the last header's body). An empty archive with no header at all (#2161) has no body
    // either, so it stays 0.
    let mut body_end = 0;

    while has_header {
        check_cancellation(cancel)?;
        body_end = body_end_of(&reader, &consumed);
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

        if !path_str.is_empty() {
            let is_dir = is_directory_entry(reader.header());
            let size = reader.header().original_size;
            let compressed_size = reader.header().compressed_size;
            let last_modified = ts_to_system_time(reader.header().parse_last_modified());

            entries.push(ArchiveEntry {
                name: path_str.clone(),
                path: path_str,
                is_dir,
                size,
                compressed_size,
                last_modified,
            });
        }

        has_header = reader
            .next_file()
            .map_err(|e| lzh_failure_or_io(failure, LhaError::from(e)))?;
    }
    // A listing completing is a negative answer ("that is all"), so cancellation and truncation
    // are checked first. An empty archive also passes through here (`Ok(vec![])` is also a
    // negative answer).
    end_of_walk(&consumed, body_end, cancel)?;

    Ok(entries)
}

// This provider's reader is `ArchiveSource` (`open_lzh`). `cancel` is looked at in the reader's
// wait for a resume and at the scan's entry boundaries (`entries_in` / `exists_in` /
// `read_entry_in`) (#2149).
impl ArchiveProvider for LzhArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["lzh", "lha"]
    }

    /// An LZH header has nothing equivalent to ZIP's UTF-8 flag, so the character encoding of
    /// entry names has to be given from outside. The second format on which the per-archive
    /// setting (#1502) takes effect (#1633).
    fn uses_filename_code_page(&self) -> bool {
        true
    }

    /// When there is no override, [`LZH_DEFAULT_CODE_PAGE`] (not the setting
    /// `zip_filename_encoding`).
    fn filename_code_page_default(&self) -> Option<u32> {
        Some(self.default_code_page)
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        list_all_entries(archive_path, &self.decoder_for(archive_path), cancel)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let target_dir = normalize_path(&internal_path.to_string_lossy().replace('\\', "/"));
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let all_entries = list_all_entries(archive_path, &self.decoder_for(archive_path), cancel)?;
        let mut seen = HashSet::new();
        let mut entries: Vec<ArchiveEntry> = all_entries
            .into_iter()
            .filter_map(|entry| {
                let full = &entry.path;
                if !target_prefix.is_empty() && !full.starts_with(&target_prefix) {
                    return None;
                }

                let relative = &full[target_prefix.len()..];
                if relative.is_empty() {
                    return None;
                }

                if let Some(slash_pos) = relative.find('/') {
                    let dir_name = &relative[..slash_pos];
                    if dir_name.is_empty() {
                        return None;
                    }
                    Some(ArchiveEntry {
                        name: dir_name.to_string(),
                        path: format!("{}{}", target_prefix, dir_name),
                        is_dir: true,
                        size: 0,
                        compressed_size: 0,
                        last_modified: None,
                    })
                } else {
                    Some(ArchiveEntry {
                        name: relative.to_string(),
                        path: full.clone(),
                        is_dir: entry.is_dir,
                        size: entry.size,
                        compressed_size: entry.compressed_size,
                        last_modified: entry.last_modified,
                    })
                }
            })
            .filter(|e| seen.insert(e.name.clone()))
            .collect();

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        // The root answers "exists" without opening the archive (the contract of
        // `ArchiveProvider::exists`; the same order as tar / zip). If it answered after opening,
        // a reader failure would become `Err` and the resolution of `archive.lzh!/` could not
        // reach the listing — classifying the reason is the job of the listing.
        if normalize_path(&entry_path.to_string_lossy().replace('\\', "/")).is_empty() {
            return Ok(true);
        }
        let opened = open_lzh(archive_path, cancel)?;
        exists_in(opened, entry_path, &self.decoder_for(archive_path), cancel)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(
            archive_path,
            entry_path,
            u64::MAX,
            &self.decoder_for(archive_path),
            cancel,
        )
    }

    /// Without looking at the size declared in the header, caps the number of bytes actually
    /// extracted with `limit` (#1091).
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(
            archive_path,
            entry_path,
            limit,
            &self.decoder_for(archive_path),
            cancel,
        )
    }
}

/// Reads the entry's contents up to the first `limit` bytes. The substance of `read_entry` /
/// `read_entry_bounded`.
///
/// What is searched for is **the same decoding result that appeared in the listing**, so pass
/// the same `decoder` as the listing side. Looking up with a different code page cannot open a
/// name visible in the listing.
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: u64,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let opened = open_lzh(archive_path, cancel)?;
    read_entry_in(opened, entry_path, limit, decoder, cancel)
}

/// Opens an archive and lists all entries. The substance of `list_entries` /
/// `list_directory`.
fn list_all_entries(
    archive_path: &Path,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let opened = open_lzh(archive_path, cancel)?;
    entries_in(opened, decoder, cancel)
}

/// The scan side of `exists` (the same shape as tar's `exists_in`, #2160). **It returns
/// `Ok(true)` the moment it matches and does not read to the end.** `next_file` skips the
/// previous body, so searching after listing everything reads the whole archive even if the 1st
/// entry matches (on a large lzh on a NAS, the existence check for tab restore, tag cleanup and
/// Undo had cost the same as a listing).
///
/// A match is a "file match" or a "directory prefix match". An implicit directory (only
/// `subdir/inner.txt` exists and there is no `subdir` entry) is also decided during the scan by
/// `starts_with("subdir/")`, so a full listing is not needed. The root (an empty `target`) is
/// `Ok(true)` without scanning, as in tar — `exists` answers before opening the archive so this
/// is never reached, but the form where `dir_prefix` becomes `"/"` and answers `Ok(false)`
/// ("certainly not there") for the root of a non-empty archive is also closed inside the
/// function.
///
/// The found side does **not** go through [`end_of_walk`] (that the matching header could be
/// read is evidence that the bodies before it were complete. Even if the matching entry's own
/// body is cut it is "there" — only when `read_entry` reads the same entry does it become an
/// `ArchiveError`). The not-found side is a negative answer like `entries_in` /
/// `read_entry_in`, so it goes through `end_of_walk` (cancellation and truncation) just before
/// `Ok(false)`.
fn exists_in<R: Read>(
    opened: OpenedLzh<R>,
    entry_path: &Path,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<bool, AppError> {
    let OpenedLzh {
        mut reader,
        failure,
        consumed,
        mut has_header,
    } = opened;
    let failure = &failure;
    let target = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));
    if target.is_empty() {
        return Ok(true);
    }
    let dir_prefix = format!("{}/", target);
    // Noted at the top of the loop every time, and read after leaving with `Ok(false)` (the end
    // of the last header's body). An empty archive with no header at all (#2161) has no body
    // either, so it stays 0.
    let mut body_end = 0;

    while has_header {
        check_cancellation(cancel)?;
        body_end = body_end_of(&reader, &consumed);
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

        if path_str == target || path_str.starts_with(&dir_prefix) {
            return Ok(true);
        }

        has_header = reader
            .next_file()
            .map_err(|e| lzh_failure_or_io(failure, LhaError::from(e)))?;
    }
    // "Not there" is a negative answer (the basis of "certainly not there" for tag cleanup #2138
    // / Undo #2140) — cancellation and truncation are checked first.
    end_of_walk(&consumed, body_end, cancel)?;

    Ok(false)
}

/// The scan side of [`read_entry_limited`]. It skips the previous bodies up to the target
/// entry, so like [`entries_in`] it looks at cancellation at entry boundaries.
fn read_entry_in<R: Read>(
    opened: OpenedLzh<R>,
    entry_path: &Path,
    limit: u64,
    decoder: &CodePageDecoder,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let OpenedLzh {
        mut reader,
        failure,
        consumed,
        mut has_header,
    } = opened;
    let failure = &failure;
    let target = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));
    // Noted at the top of the loop every time, and read after leaving with `Ok(false)` (the end
    // of the last header's body). An empty archive with no header at all (#2161) has no body
    // either, so it stays 0.
    let mut body_end = 0;

    while has_header {
        check_cancellation(cancel)?;
        body_end = body_end_of(&reader, &consumed);
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

        if path_str == target {
            return read_prefix(reader, limit).map_err(|e| lzh_read_failure_or_io(failure, e));
        }

        has_header = reader
            .next_file()
            .map_err(|e| lzh_failure_or_io(failure, LhaError::from(e)))?;
    }
    // "Not found" is also a negative answer — it first goes through the same end-of-walk check as
    // `entries_in` (a cut archive does not say "Entry not found").
    end_of_walk(&consumed, body_end, cancel)?;

    Err(AppError::ArchiveError(ErrorDetail::key_with(
        "error-detail-archive-entry-not-found",
        vec![("path", target.to_string())],
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::archive_entry_test_support::summarize;
    use crate::infrastructure::code_page::CP_UTF8;

    /// A UTC time a `SystemTime` cannot hold is no date (#3415). It used to panic.
    #[test]
    fn utc_timestamp_past_system_time_is_no_date() {
        use chrono::TimeZone;
        let late = chrono::Utc.with_ymd_and_hms(40000, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(ts_to_system_time(delharc::TimestampResult::Utc(late)), None);
    }

    fn fixture_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures/test.lzh");
        path
    }

    // --- The contents of `tests/fixtures/test.lzh` (committed statically, so the expected values
    // can be fixed) ---
    //
    // Two level 0 headers. It has no directory entry, and `subdir` is implicitly derived from the
    // path `subdir/inner.txt` (`test_lzh_implicit_directories`). The compression method is the
    // uncompressed `-lh0-`, so `compressed_size` equals `size`.

    const ROOT_FILE: &str = "hello.txt";
    const ROOT_FILE_CONTENT: &[u8] = b"Hello LZH World\n";
    const SUBDIR: &str = "subdir";
    const INNER_FILE: &str = "inner.txt";
    const INNER_PATH: &str = "subdir/inner.txt";
    const INNER_CONTENT: &[u8] = b"Inner file content\n";

    /// A name that does not exist in the fixture. Used for the negative checks.
    const MISSING: &str = "NONEXISTENT_XYZ.TXT";

    fn root_file_size() -> u64 {
        ROOT_FILE_CONTENT.len() as u64
    }

    fn inner_file_size() -> u64 {
        INNER_CONTENT.len() as u64
    }

    /// An entry over the limit extracts only the first `limit` bytes (#1091).
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let archive_path = fixture_path();
        let provider = LzhArchiveProvider::default();
        let entry = provider
            .list_entries(&archive_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| !e.is_dir && e.size > 2)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&archive_path, Path::new(&entry.path), None)
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new(&entry.path), 2, None)
            .expect("read_entry_bounded");

        assert_eq!(prefix, whole[..2]);
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new(&entry.path), 1 << 20, None)
                .expect("read_entry_bounded"),
            whole
        );
    }

    /// The MS-DOS time of LZH level 0/1 is interpreted as a local time (#1154).
    ///
    /// In `tests/fixtures/test.lzh` the MS-DOS time field is `00 00 00 00` and
    /// `parse_last_modified()` returns `None`, so a time regression cannot be detected as is.
    /// Here we rewrite only the first entry's time fields, and verify with a temporary file whose
    /// level 0 header checksum has been recomputed.
    ///
    /// Tests run only in the time zone of the machine running them
    /// (docs/dev/development/testing_strategy.md, "Time zone and code page"), so instead of
    /// "what time in UTC", we verify that when converted back to the same `DateTime<Local>` as
    /// the display side, it gives **the same wall clock as the input**.
    #[test]
    fn list_entries_reads_dos_timestamp_as_local_wall_clock() {
        // 2026-07-30 18:45:00 in MS-DOS format (the seconds field is in 2-second units, so 0)
        const DOS_TIME: u16 = (18 << 11) | (45 << 5);
        const DOS_DATE: u16 = ((2026 - 1980) << 9) | (7 << 5) | 30;

        // level 0 header: [0]=header size [1]=checksum [15..17]=time [17..19]=date.
        // The checksum is the low 8 bits of the byte sum over [2, 2+header size).
        let mut raw = std::fs::read(fixture_path()).expect("fixture");
        raw[15..17].copy_from_slice(&DOS_TIME.to_le_bytes());
        raw[17..19].copy_from_slice(&DOS_DATE.to_le_bytes());
        let header_size = raw[0] as usize;
        raw[1] = raw[2..2 + header_size]
            .iter()
            .fold(0u8, |acc, b| acc.wrapping_add(*b));

        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("stamped.lzh");
        std::fs::write(&archive_path, &raw).unwrap();

        let entry = LzhArchiveProvider::default()
            .list_entries(&archive_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "hello.txt")
            .expect("entry not found");

        let local: chrono::DateTime<chrono::Local> =
            entry.last_modified.expect("no modification time").into();
        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-07-30 18:45:00"
        );
    }

    // --- Unit tests of decode_path_bytes ---

    /// The default (CP932) decoder. The same value the provider uses when there is no
    /// per-archive setting.
    fn cp932() -> CodePageDecoder {
        CodePageDecoder::new(LZH_DEFAULT_CODE_PAGE)
    }

    /// CP932's `表` (`0x95 0x5C`). Material whose **2nd byte has the same value as the path
    /// separator**.
    const SJIS_HYOU: &[u8] = &[0x95, 0x5C];

    #[test]
    fn test_decode_path_bytes_ascii() {
        assert_eq!(decode_path_bytes(b"hello.txt", &cp932()), "hello.txt");
    }

    #[test]
    fn test_decode_path_bytes_backslash_separator() {
        assert_eq!(
            decode_path_bytes(b"subdir\\hello.txt", &cp932()),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_slash_separator() {
        assert_eq!(
            decode_path_bytes(b"subdir/hello.txt", &cp932()),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_0xff_separator() {
        assert_eq!(
            decode_path_bytes(b"dir\xFFfile.txt", &cp932()),
            "dir/file.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_cp932_0x5c_trail() {
        // CP932's `表` = 0x95 0x5C: the trail byte 0x5C must not be mistaken for a path separator
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // `表.txt`
        assert_eq!(decode_path_bytes(bytes, &cp932()), "表.txt");
    }

    #[test]
    fn test_decode_path_bytes_cp932_dir_with_0x5c() {
        // CP932's `表\hello.txt`: it splits into the directory `表` and the file `hello.txt`
        // `表` = 0x95 0x5C, `\` = 0x5C (path separator)
        // But the 0x5C after the lead byte 0x95 is a trail byte, so it does not split
        // The next 0x5C is a standalone ASCII backslash, so it is a separator
        let bytes: &[u8] = &[
            0x95, 0x5C, // `表` (CP932)
            0x5C, // \ (ASCII path separator)
            b'h', b'e', b'l', b'l', b'o', b'.', b't', b'x', b't',
        ];
        assert_eq!(decode_path_bytes(bytes, &cp932()), "表/hello.txt");
    }

    /// **The splitting rule follows the chosen code page** (the non-obvious point of #1633).
    ///
    /// `0xA8` is a standalone half-width katakana in CP932 and a lead byte in GBK (936). The same
    /// `0xA8 0x5C` splits into 2 components as "`¨` + separator" in the former, and is 1
    /// character in the latter. If only the decoder is swapped and the lead-byte range stays
    /// fixed to CP932, then in a GBK archive **a name containing a character whose 2nd byte is
    /// `0x5C` is wrongly split as a path** (the same shape ZIP stepped into in #1283).
    #[test]
    fn test_decode_path_bytes_split_follows_the_code_page() {
        let bytes: &[u8] = &[0xA8, 0x5C, b'a', b'.', b't', b'x', b't'];

        let via_cp932 = decode_path_bytes(bytes, &cp932());
        assert!(
            via_cp932.contains('/'),
            "in CP932 0xA8 is not a lead byte, so 0x5C becomes a separator: {via_cp932}"
        );

        let via_gbk = decode_path_bytes(bytes, &CodePageDecoder::new(936));
        assert!(
            !via_gbk.contains('/'),
            "in GBK 0xA8 0x5C is 1 character, so it must not be split: {via_gbk}"
        );
    }

    /// In a single-byte code page, a CP932 two-byte character is also read as two characters, and
    /// if the 2nd byte is `0x5C` it splits there. That `表.txt` becomes something else is correct
    /// behavior, and the user sees it and chooses another candidate.
    #[test]
    fn test_decode_path_bytes_single_byte_code_page_splits_at_0x5c() {
        let mut bytes = SJIS_HYOU.to_vec();
        bytes.extend_from_slice(b".txt");

        assert_eq!(decode_path_bytes(&bytes, &cp932()), "表.txt");
        assert_eq!(
            decode_path_bytes(&bytes, &CodePageDecoder::new(1252)),
            "•/.txt",
            "in CP1252 0x95 is 1 character and 0x5C is a separator"
        );
    }

    /// **Even if it happens to be valid UTF-8, it is read with the configured code page**
    /// (#1633).
    ///
    /// The old implementation was "use it if it can first be read as UTF-8", so even in a CP932
    /// archive only the byte sequences valid as UTF-8 were read differently. LZH has nothing
    /// equivalent to ZIP's UTF-8 flag, and "it could be read" is no grounds (the conclusion
    /// #1283 reached for ZIP).
    #[test]
    fn test_decode_path_bytes_prefers_the_code_page_over_valid_utf8() {
        // CP932's `あ` = 0x82 0xA0. That is not a valid 2-byte UTF-8 sequence, so use one that is
        // valid as UTF-8 and also readable in CP932: 0xC2 0xA9 (© in UTF-8).
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "premise: raw happens to be valid UTF-8"
        );

        assert_eq!(
            decode_path_bytes(raw, &cp932()),
            "ﾂｩ.txt",
            "with CP932 specified, 0xC2 0xA9 is read as 2 half-width katakana"
        );
        assert_eq!(
            decode_path_bytes(raw, &CodePageDecoder::new(CP_UTF8)),
            "©.txt",
            "it is read as UTF-8 only when UTF-8 is chosen"
        );
    }

    #[test]
    fn test_decode_path_bytes_percent_literal() {
        // When the file name contains %: it must pass through as is (no percent decoding)
        assert_eq!(decode_path_bytes(b"a%2Fb.txt", &cp932()), "a%2Fb.txt");
    }

    #[test]
    fn test_decode_path_bytes_dotdot_stripped() {
        // `..` components are excluded to prevent path traversal
        assert_eq!(decode_path_bytes(b"../etc/passwd", &cp932()), "etc/passwd");
    }

    #[test]
    fn test_decode_path_bytes_dot_stripped() {
        assert_eq!(decode_path_bytes(b"./hello.txt", &cp932()), "hello.txt");
    }

    // --- Unit tests of decode_filename_single ---

    #[test]
    fn test_decode_filename_single_plain() {
        assert_eq!(decode_filename_single(b"hello.txt", &cp932()), "hello.txt");
    }

    #[test]
    fn test_decode_filename_single_separator_replaced() {
        // When it contains a path separator it is replaced with _ (to prevent path traversal)
        assert_eq!(decode_filename_single(b"a/b.txt", &cp932()), "a_b.txt");
        assert_eq!(decode_filename_single(b"a\\b.txt", &cp932()), "a_b.txt");
        assert_eq!(decode_filename_single(b"a\xFFb.txt", &cp932()), "a_b.txt");
    }

    #[test]
    fn test_decode_filename_single_cp932_0x5c_preserved() {
        // The trail byte 0x5C of CP932 `表` (0x95 0x5C) must not be replaced with _
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // `表.txt`
        assert_eq!(decode_filename_single(bytes, &cp932()), "表.txt");
    }

    /// The replacement rule for a lone file name also follows the chosen code page (the same hole
    /// as `decode_path_bytes`).
    ///
    /// **Do not measure by whether it contains `'_'`.** If a replaced `0x5F` becomes a different
    /// single character as the trail of a lead byte, no `'_'` appears in the result and it cannot
    /// be told apart from "not replaced" (it actually passed green under mutation testing). That
    /// no replacement happened is checked by **whether it matches the result of decoding the byte
    /// sequence as is**.
    #[test]
    fn test_decode_filename_single_replacement_follows_the_code_page() {
        let bytes: &[u8] = &[0xA8, 0x5C, b'a'];

        let via_cp932 = decode_filename_single(bytes, &cp932());
        assert_eq!(
            via_cp932,
            format!(
                "{}_a",
                crate::infrastructure::code_page::decode(&[0xA8], 932)
            ),
            "in CP932 0x5C is a standalone separator = replaced with _"
        );

        let gbk = CodePageDecoder::new(936);
        assert_eq!(
            decode_filename_single(bytes, &gbk),
            gbk.decode(bytes),
            "in GBK 0xA8 0x5C is 1 character = it should be decoded as is without replacement"
        );
    }

    // --- Per-archive encoding setting (#1633) ---

    /// The CRC16 of MS-DOS / LZH (polynomial 0xA001). An implementation only for putting the
    /// correct value in assembled headers, so that `delharc` does not skip them.
    fn crc16(data: &[u8]) -> u16 {
        let mut crc: u16 = 0;
        for &byte in data {
            crc ^= byte as u16;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xA001
                } else {
                    crc >> 1
                };
            }
        }
        crc
    }

    /// Builds a level 0 (uncompressed `-lh0-`) LZH that has just one **raw-byte name**.
    ///
    /// The committed `test.lzh` has only ASCII names, and the display does not change even when
    /// the code page is changed — to see name decoding through the provider, an archive with a
    /// name containing two-byte characters is needed here.
    ///
    /// level 0 header: `[0]`=header size (the length from `[2]` on) `[1]`=checksum
    /// `[2..7]`=compression method `[7..11]`=compressed size `[11..15]`=original size
    /// `[15..19]`=MS-DOS date-time `[19]`=attributes `[20]`=level `[21]`=name length
    /// `[22..]`=name + the data's CRC16.
    fn build_lzh_with_raw_name(raw_name: &[u8], body: &[u8]) -> Vec<u8> {
        build_lzh(&[(raw_name, body)])
    }

    /// Builds an LZH lining up level 0 (uncompressed `-lh0-`) entries (the multi-entry version).
    /// Tests of scan failures and cancel boundaries need an archive of 2 or more entries with a
    /// body skip in between.
    fn build_lzh(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut archive: Vec<u8> = Vec::new();
        for (raw_name, body) in entries {
            let mut header: Vec<u8> = Vec::new();
            header.extend_from_slice(b"-lh0-");
            header.extend_from_slice(&(body.len() as u32).to_le_bytes());
            header.extend_from_slice(&(body.len() as u32).to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes()); // time
            header.extend_from_slice(&0u16.to_le_bytes()); // date
            header.push(0x20); // attributes
            header.push(0x00); // level 0
            header.push(raw_name.len() as u8);
            header.extend_from_slice(raw_name);
            header.extend_from_slice(&crc16(body).to_le_bytes());

            archive.push(header.len() as u8);
            archive.push(header.iter().fold(0u8, |acc, b| acc.wrapping_add(*b)));
            archive.extend_from_slice(&header);
            archive.extend_from_slice(body);
        }
        archive.push(0x00); // terminator (header size 0)
        archive
    }

    /// Builds an LZH with level 1 / level 2 headers (#2159). `method` is the identifier of the
    /// compression method (such as `b"-lh5-"`), and **the body is not decoded, so its contents
    /// can be anything** — the listing scan only skips `Take(compressed_size)` regardless of the
    /// compression method, and the decoder is created right after the header but does not read
    /// ahead. That premise (the equation of `body_end_of`) is checked on archives that declare a
    /// compression method.
    ///
    /// Laid out in the order `delharc`'s `LhaHeader::read` reads (`header/parser.rs`):
    /// - level 1: `[0]`=header size `[1]`=checksum `[2..21]`=the basic 19 B (compression method,
    ///   compressed size, original size, date-time, attributes, level) `[21]`=name length, name,
    ///   CRC16, OS type, **next-header size u16** (the header size counts up to here), and the
    ///   sequence of extended headers (each: type 1 B + data + next size u16). **The compressed
    ///   size includes the total bytes of the extended headers** (the skip size; `delharc` passes
    ///   the value after subtracting them to `Take`). The checksum covers from `[2..]` to the
    ///   next-header size u16 (not including the extended headers).
    /// - level 2: `[0..2]`=total header length u16, the basic 19 B, CRC16, OS type, next-header
    ///   size u16, the sequence of extended headers, and **1 B of padding** (making the total
    ///   length "amount read + 1" takes the branch where `delharc` reads 1 B there). The name goes
    ///   in extended header `0x01` (the basic header has no name field).
    fn build_lzh_at(level: u8, method: &[u8; 5], entries: &[(&[u8], &[u8])]) -> Vec<u8> {
        assert!(
            level == 1 || level == 2,
            "use build_lzh for level 0; level 3 is unsupported"
        );
        let mut archive: Vec<u8> = Vec::new();
        for (raw_name, body) in entries {
            // Extended header: for level 1 the MS-DOS attributes (0x40), for level 2 the file
            // name (0x01).
            let mut ext: Vec<u8> = Vec::new();
            if level == 1 {
                ext.push(0x40);
                ext.extend_from_slice(&0x20u16.to_le_bytes());
            } else {
                ext.push(0x01);
                ext.extend_from_slice(raw_name);
            }
            ext.extend_from_slice(&0u16.to_le_bytes()); // next-header size 0 (the last)

            let compressed = if level == 1 {
                body.len() + ext.len()
            } else {
                body.len()
            };
            let mut base: Vec<u8> = Vec::new();
            base.extend_from_slice(method);
            base.extend_from_slice(&(compressed as u32).to_le_bytes());
            base.extend_from_slice(&(body.len() as u32).to_le_bytes());
            base.extend_from_slice(&0u32.to_le_bytes()); // date-time
            base.push(0x20); // attributes
            base.push(level);
            if level == 1 {
                base.push(raw_name.len() as u8);
                base.extend_from_slice(raw_name);
            }
            base.extend_from_slice(&crc16(body).to_le_bytes());
            base.push(b'M'); // OS type
            base.extend_from_slice(&(ext.len() as u16).to_le_bytes());

            if level == 1 {
                // Header size = the length of the basic part from `[2..]` (including up to the
                // next-header size u16). `delharc` compares it with "the amount read including
                // the first 2 B", so if this is 2 short it gives "wrong header size".
                archive.push(base.len() as u8);
                archive.push(base.iter().fold(0u8, |acc, b| acc.wrapping_add(*b)));
                archive.extend_from_slice(&base);
                archive.extend_from_slice(&ext);
            } else {
                let total = 2 + base.len() + ext.len() + 1;
                archive.extend_from_slice(&(total as u16).to_le_bytes());
                archive.extend_from_slice(&base);
                archive.extend_from_slice(&ext);
                archive.push(0x00); // padding
            }
            archive.extend_from_slice(body);
        }
        archive.push(0x00); // terminator
        archive
    }

    /// Writes an archive with the name `表.txt` (CP932) to a temporary directory.
    fn sjis_archive(dir: &std::path::Path) -> (std::path::PathBuf, Vec<u8>) {
        let mut raw = SJIS_HYOU.to_vec();
        raw.extend_from_slice(b".txt");
        let path = dir.join("jp.lzh");
        std::fs::write(&path, build_lzh_with_raw_name(&raw, b"body")).expect("write archive");
        (path, raw)
    }

    fn listed_paths(provider: &LzhArchiveProvider, archive: &std::path::Path) -> Vec<String> {
        provider
            .list_entries(archive, None)
            .expect("list_entries")
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    /// **An empty file ending in CP932 `表` stays a file** (delharc 0.8, #2767).
    ///
    /// Level 0, `-lh0-`, size 0, and the last raw byte of the name is 0x5C (the 2nd byte of `表`).
    /// delharc 0.8's `LhaHeader::is_directory` answers that this is a directory (asserted as a
    /// premise), so this test fails if the decision is moved back to it.
    #[test]
    fn an_empty_file_ending_in_a_0x5c_trail_byte_stays_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("hyou.lzh");
        std::fs::write(&archive, build_lzh_with_raw_name(SJIS_HYOU, b"")).unwrap();

        let reader = delharc::parse_file(&archive).expect("parse archive");
        assert!(
            reader.header().is_directory(),
            "premise: delharc judges this entry to be a directory"
        );

        let provider =
            LzhArchiveProvider::new(Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE)));
        let entries = provider.list_entries(&archive, None).expect("list_entries");
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].path, "表");
        assert!(!entries[0].is_dir, "the empty file turned into a directory");
    }

    /// **The LZH default is CP932, not the setting `zip_filename_encoding`** (#1633 / option A).
    ///
    /// Even if the viewer's environment is CP1252, LZH names are read as CP932. If this fell back
    /// to the setting value, then in a non-Japanese environment archives that used to be readable
    /// (with Shift_JIS hardcoded) would be garbled by default.
    #[test]
    fn the_setting_does_not_override_the_lzh_default() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = sjis_archive(dir.path());

        let provider = LzhArchiveProvider::new(Arc::new(ArchiveEncoding::new(1252)));
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()]
        );
        assert_eq!(
            provider.filename_code_page_default(),
            Some(LZH_DEFAULT_CODE_PAGE)
        );
    }

    /// A per-archive setting reaches the listing, and clearing it returns to the default (the
    /// foundation of #1502 × LZH).
    #[test]
    fn a_per_archive_override_changes_the_listed_names() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, raw) = sjis_archive(dir.path());

        let encoding = Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE));
        let provider = LzhArchiveProvider::new(encoding.clone());
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()]
        );

        encoding.set_override(&archive, Some(950));
        let via_big5 = listed_paths(&provider, &archive);
        assert_eq!(
            via_big5,
            vec![decode_path_bytes(&raw, &CodePageDecoder::new(950))]
        );
        assert_ne!(
            via_big5,
            vec!["表.txt".to_string()],
            "the setting has no effect"
        );
        assert!(
            !via_big5[0].contains('/'),
            "in Big5 too 0x95 is a lead byte = it must not be split: {via_big5:?}"
        );

        encoding.set_override(&archive, None);
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()],
            "clearing it returns to the LZH default"
        );
    }

    /// **The declared default and the value actually used for decoding are the same** (#1633).
    ///
    /// The popup's "Default" display shows this declaration. If only one side saw a different
    /// value, it would read with another code page while showing "Default (932)", and the user
    /// could not judge what to choose again.
    #[test]
    fn the_declared_default_is_the_one_actually_used() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, raw) = sjis_archive(dir.path());

        for code_page in [932, 950, 1252] {
            let provider = LzhArchiveProvider::with_code_page(code_page);
            assert_eq!(provider.filename_code_page_default(), Some(code_page));
            assert_eq!(
                listed_paths(&provider, &archive),
                vec![decode_path_bytes(&raw, &CodePageDecoder::new(code_page))],
                "the declaration and the decoding of CP{code_page} have diverged"
            );
        }
    }

    /// Reading can look up **the name that appeared in the listing** (the listing and
    /// `read_entry` use the same decoder).
    #[test]
    fn read_entry_finds_the_name_as_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = sjis_archive(dir.path());

        let encoding = Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE));
        let provider = LzhArchiveProvider::new(encoding.clone());
        let listed = listed_paths(&provider, &archive);
        assert_eq!(
            provider
                .read_entry(&archive, Path::new(&listed[0]), None)
                .expect("read_entry"),
            b"body"
        );

        encoding.set_override(&archive, Some(950));
        let listed = listed_paths(&provider, &archive);
        assert_eq!(
            provider
                .read_entry(&archive, Path::new(&listed[0]), None)
                .expect("should open by the listed name even after the setting"),
            b"body"
        );
    }

    // --- Integration tests of LzhArchiveProvider ---

    /// LZH does not hold the file name encoding inside the archive, so the per-archive setting
    /// takes effect (#1633).
    #[test]
    fn test_lzh_uses_filename_code_page() {
        assert!(LzhArchiveProvider::default().uses_filename_code_page());
    }

    #[test]
    fn test_supports() {
        let provider = LzhArchiveProvider::default();
        assert!(provider.supports(Path::new("archive.lzh")));
        assert!(provider.supports(Path::new("archive.lha")));
        assert!(provider.supports(Path::new("ARCHIVE.LZH")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    /// Lists all entries flat. In the header storage order as is, and directory entries are not
    /// included (see `test_lzh_implicit_directories`).
    #[test]
    fn test_lzh_list_entries() {
        let entries = LzhArchiveProvider::default()
            .list_entries(&fixture_path(), None)
            .unwrap();

        // The name of list_entries is the full path from the root (the same value as path).
        assert_eq!(
            summarize(&entries),
            vec![
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
                (
                    INNER_PATH,
                    INNER_PATH,
                    false,
                    inner_file_size(),
                    inner_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_lzh_list_directory_root() {
        let entries = LzhArchiveProvider::default()
            .list_directory(&fixture_path(), Path::new(""), None)
            .unwrap();

        // Directly under the root, directories come first, and by name within each.
        assert_eq!(
            summarize(&entries),
            vec![
                (SUBDIR, SUBDIR, true, 0, 0),
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_lzh_list_directory_subdir() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        let sub = provider
            .list_directory(&path, Path::new(SUBDIR), None)
            .unwrap();

        // The name of list_directory is only the entry name directly under it; path is the full
        // path from the root.
        assert_eq!(
            summarize(&sub),
            vec![(
                INNER_FILE,
                INNER_PATH,
                false,
                inner_file_size(),
                inner_file_size()
            )]
        );

        // LZH only narrows the paths of all entries by prefix match, so a nonexistent directory
        // becomes empty (it is not an error as in ISO). Matching is case-sensitive.
        assert!(
            provider
                .list_directory(&path, Path::new("no_such_dir"), None)
                .unwrap()
                .is_empty()
        );
        assert!(
            provider
                .list_directory(&path, Path::new(&SUBDIR.to_uppercase()), None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_lzh_exists_root() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();
        assert!(provider.exists(&path, Path::new(""), None).unwrap());
    }

    #[test]
    fn test_lzh_exists_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        // Look explicitly at a file directly under the root, an implicit directory, and a file
        // inside it.
        for entry_path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&path, Path::new(entry_path), None).unwrap(),
                "{entry_path} exists in the fixture"
            );
        }

        assert!(!provider.exists(&path, Path::new(MISSING), None).unwrap());
        assert!(
            !provider
                .exists(&path, Path::new(&format!("{SUBDIR}/{MISSING}")), None)
                .unwrap(),
            "a name that is not under an existing parent directory does not exist"
        );
        assert!(
            !provider
                .exists(&path, Path::new(&SUBDIR[..SUBDIR.len() - 1]), None)
                .unwrap(),
            "a path should match by component, not by prefix"
        );
    }

    /// LZH has no directory entries, so parent directories are derived from the paths of their
    /// children. The content of this contract is "it does not appear in the listing, but it is
    /// visible as a directory".
    #[test]
    fn test_lzh_implicit_directories() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        let entries = provider.list_entries(&path, None).unwrap();
        assert!(
            !entries.iter().any(|e| e.is_dir || e.path == SUBDIR),
            "the fixture has no explicit directory entry: {:?}",
            summarize(&entries)
        );

        let root = provider.list_directory(&path, Path::new(""), None).unwrap();
        let dirs: Vec<_> = root
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(
            dirs,
            vec![SUBDIR],
            "{SUBDIR} should be derived from the path {INNER_PATH}"
        );

        assert!(
            provider.exists(&path, Path::new(SUBDIR), None).unwrap(),
            "an implicit directory should also be treated as existing"
        );
    }

    /// Extracts the entry's contents to the end.
    ///
    /// This test used to be wrapped in `feature = "file-viewer"`, but `read_entry` is also used
    /// to take out nested archives, so it is always compiled (see the doc of
    /// `ArchiveProvider::read_entry`). CI runs with the default features, so it would not be
    /// verified if it stayed gated (#709).
    #[test]
    fn test_lzh_read_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        assert_eq!(
            provider
                .read_entry(&path, Path::new(ROOT_FILE), None)
                .unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(&path, Path::new(INNER_PATH), None)
                .unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider
                .read_entry(&path, Path::new(MISSING), None)
                .is_err(),
            "reading a nonexistent entry should be an error"
        );
        assert!(
            provider.read_entry(&path, Path::new(SUBDIR), None).is_err(),
            "an implicit directory cannot be read as a file"
        );
    }

    // --- Classification of reader (`ArchiveSource`) failures and cancel boundaries (#2149) ---

    use crate::infrastructure::local_filesystem::archive_source::testing::Script;
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

    /// An uncompressed LZH with one 64 KiB body (`big.bin`). `(body, the archive's bytes)`.
    /// The body takes up most of the archive, so the position `len / 2` falls inside the body.
    fn big_lzh() -> (Vec<u8>, Vec<u8>) {
        let content: Vec<u8> = (0..64 * 1024u32).map(|i| (i % 251) as u8).collect();
        let bytes = build_lzh(&[(b"big.bin", &content[..])]);
        (content, bytes)
    }

    /// Opens with `open_lzh_with` using a `Script` as the reader (the same shape as tar's
    /// `open_scripted_tar_gz`).
    fn open_scripted_lzh(script: Script) -> OpenedLzh<Counted<ArchiveSource<'static, Script>>> {
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");
        open_lzh_with(source).expect("the first header can be read before the reader fails")
    }

    /// An operation that involves a scan. It consumes the reader, so it is held as a function
    /// pointer that takes it by value.
    type ScriptedWalk =
        fn(OpenedLzh<Counted<ArchiveSource<'static, Script>>>) -> Result<usize, AppError>;

    /// **An archive that cannot be opened is returned as `Io` (with `raw_os_error`), not
    /// `ArchiveError`.** The failure of `ArchiveSource::open` is `File::open`'s `io::Error`
    /// itself. Checked at all 5 entry points.
    #[test]
    fn opening_a_missing_archive_is_reported_as_io() {
        let provider = LzhArchiveProvider::default();
        let missing = Path::new("C:/nonexistent/archive.lzh");
        let child = Path::new("hello.txt");
        let attempts: [(&str, Result<(), AppError>); 5] = [
            (
                "list_entries",
                provider.list_entries(missing, None).map(|_| ()),
            ),
            (
                "list_directory",
                provider
                    .list_directory(missing, Path::new(""), None)
                    .map(|_| ()),
            ),
            ("exists", provider.exists(missing, child, None).map(|_| ())),
            (
                "read_entry",
                provider.read_entry(missing, child, None).map(|_| ()),
            ),
            (
                "read_entry_bounded",
                provider
                    .read_entry_bounded(missing, child, 16, None)
                    .map(|_| ()),
            ),
        ];
        for (label, result) in attempts {
            let err = result.expect_err(&format!("{label}: succeeded on a nonexistent archive"));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error().is_some()),
                "{label}: returned something other than an Io with raw_os_error: {err:?}"
            );
        }
    }

    /// **Even if the reader cannot fully resume at the stage of reading the first header, `Io`
    /// is returned.** tar's `open_tar_with` only builds the decoder and does not read, but in lzh
    /// `LhaDecodeReader::begin_new` reads the first header here, so the `map_err` of
    /// `open_lzh_with` is a classification point separate from the scan loop (self-review
    /// medium). It fails under a mutation that returns only this one to
    /// `ArchiveError(e.to_string())`.
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io() {
        let (_content, bytes) = big_lzh();
        let script = Script::new(bytes);
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open itself succeeds (what fails is read)");
        let err = open_lzh_with(source)
            .err()
            .expect("the first header could be read though the reader keeps failing");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "returned with a class other than Io(59): {err:?}"
        );
    }

    /// Control: **a file that is not an lzh is `ArchiveError`.** In the days of going through
    /// `delharc::parse_file`, `HeaderParse` was folded into `io::Error(InvalidData)` and came out
    /// as `Io` (the same control as rar's `a_non_rar_file_is_still_an_archive_error`). It fails
    /// under a mutation that makes a failure with no reader record `Io`.
    #[test]
    fn a_non_lzh_file_is_an_archive_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_lzh = dir.path().join("plain.lzh");
        // Make it long enough that reading the first byte as the header length is not short, so
        // that it fails in parsing rather than at EOF.
        std::fs::write(&not_lzh, vec![b'x'; 512]).expect("write");

        let err = LzhArchiveProvider::default()
            .exists(&not_lzh, Path::new("hello.txt"), None)
            .expect_err("succeeded on a file that is not an lzh");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "returned something other than ArchiveError: {err:?}"
        );
    }

    // --- Empty archives (#2161) ---

    /// Places `bytes` as a `.lzh` and checks that all 5 entry points answer as an "archive with 0
    /// entries". `label` shows, on failure, which form it was (terminator byte only / 0 bytes).
    fn assert_empty_archive(label: &str, bytes: &[u8]) {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.lzh");
        std::fs::write(&path, bytes).expect("write");
        let child = Path::new("hello.txt");

        let listed = provider
            .list_entries(&path, None)
            .unwrap_or_else(|e| panic!("{label}: list_entries failed: {e:?}"));
        assert!(
            listed.is_empty(),
            "{label}: an item appeared in an empty archive: {listed:?}"
        );
        let root = provider
            .list_directory(&path, Path::new(""), None)
            .unwrap_or_else(|e| panic!("{label}: list_directory failed: {e:?}"));
        assert!(
            root.is_empty(),
            "{label}: an item appeared in the root of an empty archive: {root:?}"
        );
        assert!(
            provider
                .exists(&path, Path::new(""), None)
                .unwrap_or_else(|e| panic!("{label}: exists(root) failed: {e:?}")),
            "{label}: the archive's root exists"
        );
        assert!(
            !provider
                .exists(&path, child, None)
                .unwrap_or_else(|e| panic!("{label}: exists(child) failed: {e:?}")),
            "{label}: answered that a child exists in an empty archive"
        );
        for (entry, result) in [
            ("read_entry", provider.read_entry(&path, child, None)),
            (
                "read_entry_bounded",
                provider.read_entry_bounded(&path, child, 16, None),
            ),
        ] {
            let err = result.expect_err(&format!("{label}: {entry} succeeded on an empty archive"));
            assert!(
                matches!(&err, AppError::ArchiveError(m) if m.to_string().contains(&crate::domain::error::ErrorDetail::key("error-detail-archive-entry-not-found").to_string())),
                "{label}: {entry} returned something other than \"not found\": {err:?}"
            );
        }
    }

    /// **An lzh of only the terminator byte `0x00` can be opened as an "archive with 0 entries".**
    /// LHA for UNIX's `lha a` (`cmd_add` in `lhadd.c`) writes only the terminator byte even if it
    /// could not read a single input, so it is a form that exists. `LhaDecodeReader::new` turns
    /// this into `HeaderParse("a header is missing")`, so it fails under a mutation that returns
    /// `open_lzh_with` to `new`, by becoming an `ArchiveError`.
    #[test]
    fn an_empty_lzh_is_a_listing_of_zero_entries() {
        assert_empty_archive("terminator byte only", &[0x00]);
    }

    /// **A 0-byte lzh is also an empty archive.** `LhaHeader::read` makes an EOF at the start
    /// `Ok(None)` like the terminator marker (the same reading as `end_of_walk` accepting an EOF
    /// with no terminator byte as a normal end), and LHA for UNIX's `cmd_delete` also treats
    /// `new_archive_size <= 1` as "empty". It fails under a change that separates only 0 bytes
    /// into `ArchiveError` (if you do separate it, rewrite the grounds here).
    #[test]
    fn a_zero_byte_lzh_is_also_an_empty_archive() {
        assert_empty_archive("0 bytes", &[]);
    }

    /// **Control: a file with something after the terminator marker is an `ArchiveError`, not
    /// "empty".** A zero-filled `.lzh` that is mid-copy is this form (leading `0x00` + the rest
    /// 0), and `begin_new` returns `Ok(false)` without looking at what follows. Answering empty as
    /// is would make `exists(child)`'s `Ok(false)` the basis of "certainly not there" (the same
    /// type as #2139 / #2162, self-review medium). It fails under a mutation that removes
    /// `ensure_nothing_follows`, by becoming `Ok(vec![])` / `Ok(false)`.
    #[test]
    fn a_zero_filled_lzh_is_not_an_empty_archive() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("copying.lzh");
        std::fs::write(&path, [0u8; 512]).expect("write");

        let err = provider
            .list_entries(&path, None)
            .expect_err("opened as an empty listing though data follows the leading 0x00");
        assert!(
            matches!(&err, AppError::ArchiveError(m) if m.to_string().contains("follows")),
            "returned something other than ArchiveError: {err:?}"
        );
        let err = provider
            .exists(&path, Path::new("hello.txt"), None)
            .expect_err("exists answered for a file that cannot be told apart");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "returned something other than ArchiveError: {err:?}"
        );
    }

    /// **Even for an empty archive, the scan's end `end_of_walk` is passed through.** A token that
    /// is raised comes back as `OperationCancelled`. It fails under a mutation that skips
    /// `end_of_walk` when `has_header` is false and returns `Ok(vec![])` / "not found" first (both
    /// are negative answers).
    #[test]
    fn an_empty_lzh_still_honours_cancellation() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.lzh");
        std::fs::write(&path, [0x00]).expect("write");
        let token = AtomicBool::new(true);

        for (label, result) in [
            (
                "list_entries",
                provider.list_entries(&path, Some(&token)).map(|_| ()),
            ),
            (
                "read_entry",
                provider
                    .read_entry(&path, Path::new("hello.txt"), Some(&token))
                    .map(|_| ()),
            ),
        ] {
            let err = result.expect_err(&format!("{label}: succeeded with a canceled token"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: returned something other than OperationCancelled: {err:?}"
            );
        }
    }

    /// **If the reader cannot fully resume during a scan, `Io` is returned instead of
    /// `ArchiveError`.** `delharc` wraps the reader's `io::Error` in `LhaError::Io` and, for body
    /// reads, folds it back into an `io::Error` and returns it, so without checking the reader's
    /// record first a momentary NAS drop turns into "the archive is broken". It fails under a
    /// mutation that returns `map_err` to `ArchiveError(e.to_string())`, and one that returns the
    /// body read's `Io` as is (removing `lzh_read_failure_or_io`).
    #[test]
    fn a_source_failure_while_walking_is_reported_as_io() {
        let (_content, bytes) = big_lzh();
        let walks: [(&str, ScriptedWalk); 4] = [
            // Fails while skipping a body (`discard_to_end` of `next_file`).
            ("list_entries", |o| {
                entries_in(o, &cp932(), None).map(|v| v.len())
            }),
            // Run to the end with a name that is not found — likewise fails while skipping.
            ("exists", |o| {
                exists_in(o, Path::new("missing.bin"), &cp932(), None).map(usize::from)
            }),
            ("read_entry(scan)", |o| {
                read_entry_in(o, Path::new("missing.bin"), u64::MAX, &cp932(), None)
                    .map(|v| v.len())
            }),
            // Fails in reading the body itself (`read_prefix`).
            ("read_entry(body)", |o| {
                read_entry_in(o, Path::new("big.bin"), u64::MAX, &cp932(), None).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let script = Script::new(bytes.clone());
            // Keep failing beyond (first attempt + MAX_RETRIES) — even resuming, it gives up in
            // the end.
            for _ in 0..10 {
                script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
            }
            let opened = open_scripted_lzh(script);
            let err = walk(opened).expect_err(&format!(
                "{label}: could scan though the reader keeps failing"
            ));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
                "{label}: returned with a class other than Io(59): {err:?}"
            );
        }
    }

    /// **A transient failure during a scan can be read normally by reopening and resuming.**
    /// It fails under a mutation that does not put the reader on `ArchiveSource` (reading the
    /// `File` directly).
    #[test]
    fn a_transient_source_failure_is_retried_while_walking() {
        let (content, bytes) = big_lzh();

        // Listing: 1 entry is visible, and there is 1 reopen.
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let opened = open_scripted_lzh(script);
        let entries = entries_in(opened, &cp932(), None)
            .expect("a transient failure should list by resuming");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "big.bin");
        assert_eq!(
            opens.get(),
            2,
            "list_entries: should be the first open + 1 resume"
        );

        // Body: the read result matches, and there is 1 reopen.
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let opened = open_scripted_lzh(script);
        let read = read_entry_in(opened, Path::new("big.bin"), u64::MAX, &cp932(), None)
            .expect("a transient failure should read by resuming");
        assert_eq!(read, content);
        assert_eq!(
            opens.get(),
            2,
            "read_entry: should be the first open + 1 resume"
        );
    }

    /// Control: **if the archive is cut in the middle, `ArchiveError`.** `delharc` **synthesizes**
    /// an EOF into `LhaError::Io(UnexpectedEof)` by itself (`stub_io::read_exact` / `bitstream`),
    /// so routing `Io → AppError::Io` by variant would turn a cut archive into an I/O error. It
    /// fails under a mutation that makes an `Io` with no reader record an `AppError::Io`. Two
    /// routes: the scan (cut in the middle of the 2nd header) and the body read (cut in the
    /// middle of a body).
    #[test]
    fn a_truncated_archive_is_still_an_archive_error() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");

        // Scan: cut in the middle of the 2nd header (the 1st header 29 B + body 100 B + 10 B of
        // the 2nd).
        let two = build_lzh(&[(b"a.bin", &[1u8; 100]), (b"b.bin", &[2u8; 100])]);
        let cut_in_header = dir.path().join("header.lzh");
        std::fs::write(&cut_in_header, &two[..2 + 22 + 5 + 100 + 10]).expect("write");
        let err = provider
            .list_entries(&cut_in_header, None)
            .expect_err("the scan of an archive cut in the middle of a header succeeded");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "scan: returned something other than ArchiveError: {err:?}"
        );

        // Body read: cut in the middle of a body. The found side (`Ok(true)`) does not go through
        // the scan's end check, so all that is looked at here is the classification of the
        // `read_prefix` failure (the truncation detection on the listing side is in the 2 below).
        let (_content, bytes) = big_lzh();
        let cut_in_body = dir.path().join("body.lzh");
        std::fs::write(&cut_in_body, &bytes[..bytes.len() / 2]).expect("write");
        let err = provider
            .read_entry(&cut_in_body, Path::new("big.bin"), None)
            .expect_err("reading an entry cut in the middle of a body succeeded");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "body read: returned something other than ArchiveError: {err:?}"
        );
    }

    // --- Detecting an archive cut in the middle of a body (same shape as rar's #2150, #2159) ---

    /// A 2-entry archive of `a.bin` (100 B) / `b.bin` (100 B). A level 0 header is 2 + 22 + name
    /// length (5) = 29 B, so each entry is 129 B, the end of the bodies is 258, and adding the
    /// terminator byte gives 259 B.
    const TWO_ENTRY_HEADER: usize = 2 + 22 + 5;
    const TWO_ENTRY_BODY: usize = 100;
    const TWO_ENTRY_STRIDE: usize = TWO_ENTRY_HEADER + TWO_ENTRY_BODY;

    fn two_entry_lzh() -> Vec<u8> {
        let bytes = build_lzh(&[
            (b"a.bin", &[1u8; TWO_ENTRY_BODY]),
            (b"b.bin", &[2u8; TWO_ENTRY_BODY]),
        ]);
        assert_eq!(
            bytes.len(),
            2 * TWO_ENTRY_STRIDE + 1,
            "the fixture's premise has broken down"
        );
        bytes
    }

    /// **An archive cut in the middle of a body does not become a partial listing `Ok`, and
    /// `exists` does not become `Ok(false)` either.** `delharc`'s `next_file` reads an EOF hit
    /// while skipping a body as `Ok(false)` = a normal end, so under a mutation that removes the
    /// `end_of_walk` check, `list_entries` gives the listing up to the cut as `Ok`,
    /// `exists(a name after the cut)` gives `Ok(false)` ("certainly not there"), and
    /// `read_entry(the same)` gives "Entry not found", and it fails. Two positions: in the middle
    /// of the 1st body and in the middle of the 2nd (last) body. The name searched for is one
    /// after the cut (`b.bin` if cut in the 1st, a name that does not exist if cut in the 2nd) —
    /// the side found before the cut is `Ok(true)` / the body read's `UnexpectedEof` (#2149) and
    /// is not the subject here.
    #[test]
    fn a_body_truncated_lzh_is_an_archive_error_not_a_partial_listing() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = two_entry_lzh();
        let cuts = [
            (
                "1st entry's body",
                TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                "b.bin",
            ),
            (
                "2nd entry's body",
                TWO_ENTRY_STRIDE + TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                "c.bin",
            ),
        ];
        for (label, cut, beyond) in cuts {
            let path = dir.path().join(format!("cut{cut}.lzh"));
            std::fs::write(&path, &whole[..cut]).expect("write");

            let attempts: [(&str, Result<(), AppError>); 4] = [
                (
                    "list_entries",
                    provider.list_entries(&path, None).map(|_| ()),
                ),
                (
                    "list_directory",
                    provider
                        .list_directory(&path, Path::new(""), None)
                        .map(|_| ()),
                ),
                (
                    "exists",
                    provider
                        .exists(&path, Path::new(beyond), None)
                        .map(|found| assert!(!found, "{beyond} after the cut was found")),
                ),
                (
                    "read_entry",
                    provider
                        .read_entry(&path, Path::new(beyond), None)
                        .map(|_| ()),
                ),
            ];
            for (entry, result) in attempts {
                let err = result.err().unwrap_or_else(|| {
                    panic!("{entry} of the archive cut at the {label} returned Ok (partial listing / certainly not there)")
                });
                assert!(
                    matches!(&err, AppError::ArchiveError(m) if m.to_string().contains("archive is truncated")),
                    "{entry} of the archive cut at the {label}: returned something other than a truncated ArchiveError: {err:?}"
                );
            }
        }
    }

    /// **`exists` of an entry that is before the cut is `Ok(true)`** (#2160). The found side does
    /// not go through `end_of_walk` — that the matching header could be read is evidence that the
    /// previous bodies were complete, and even if the matching entry's own body is cut it is
    /// "there" (only when `read_entry` reads the same entry does it become an `ArchiveError`). The
    /// old form that lists everything and then searches (`list_all_entries` → `any`), and a
    /// mutation that also passes the matching side through `end_of_walk`, give `Err(truncated)` and
    /// fail. The counterpart of `exists(after the cut)` → `Err` in the test above.
    #[test]
    fn exists_of_an_entry_before_the_cut_is_true() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = two_entry_lzh();
        let cuts: [(&str, usize, &[&str]); 2] = [
            // In the middle of the 1st body: a.bin's header is readable (the body is cut).
            (
                "1st entry's body",
                TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                &["a.bin"],
            ),
            // In the middle of the 2nd body: a.bin's body is complete, and only b.bin's header is
            // readable.
            (
                "2nd entry's body",
                TWO_ENTRY_STRIDE + TWO_ENTRY_HEADER + TWO_ENTRY_BODY / 2,
                &["a.bin", "b.bin"],
            ),
        ];
        for (label, cut, before) in cuts {
            let path = dir.path().join(format!("cut{cut}.lzh"));
            std::fs::write(&path, &whole[..cut]).expect("write");
            for name in before {
                let found = provider
                    .exists(&path, Path::new(name), None)
                    .unwrap_or_else(|e| {
                        panic!(
                            "exists({name}) of the archive cut at the {label} returned Err: {e:?}"
                        )
                    });
                assert!(
                    found,
                    "{name} of the archive cut at the {label} was not found"
                );
            }
        }
    }

    /// Control: **an archive cut exactly at the end of a body (missing only the terminator byte
    /// `0x00`) passes as normal.** It cannot be told apart from a normal archive that does not
    /// write a terminator marker, so it is not detected (the "limit that cannot be detected" in the
    /// docs). At the same time it stops an off-by-one in the check (a mutation making it `<=`) —
    /// that would make every normal archive without a terminator byte "cut".
    #[test]
    fn a_lzh_cut_exactly_at_the_body_end_is_accepted() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = two_entry_lzh();
        let path = dir.path().join("no-terminator.lzh");
        std::fs::write(&path, &whole[..2 * TWO_ENTRY_STRIDE]).expect("write");

        let listed: Vec<String> = provider
            .list_entries(&path, None)
            .expect("an archive missing only the terminator byte should list as normal")
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(listed, ["a.bin", "b.bin"]);
        assert!(
            !provider.exists(&path, Path::new("c.bin"), None).expect(
                "exists on an archive missing only the terminator byte should be decidable"
            ),
            "a name that does not exist was found"
        );
    }

    /// **"The cumulative count right after a header + `compressed_size` = the end of the body"
    /// holds for level 1 / level 2 and with a declared compression method.** `end_of_walk` has
    /// become a gate that every normal listing passes through, so if the equation held only for
    /// level 0 `-lh0-`, most archives that exist (level 2, `-lh5-`) would fail to open with
    /// "truncated" (self-review M1). Level 1 is the branch where `delharc` passes to `Take` a
    /// `compressed_size` minus the extended headers, and level 2 is the branch where 1 B of
    /// padding is read through inside `LhaHeader::read`. A body that declares `-lh5-` is not
    /// decoded in a listing (the decoder is created right after the header but does not read
    /// ahead), so its contents can be anything. If the equation is off by even 1 B, (a) a complete
    /// archive becomes `Err`, or (c) an archive cut exactly at the end becomes `Err`.
    #[test]
    fn the_body_end_equation_holds_for_level_1_and_2_headers() {
        let provider = LzhArchiveProvider::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let a: &[u8] = &[1u8; TWO_ENTRY_BODY];
        let b: &[u8] = &[2u8; TWO_ENTRY_BODY];
        for level in [1u8, 2u8] {
            let whole = build_lzh_at(level, b"-lh5-", &[(b"a.bin", a), (b"b.bin", b)]);
            // The length of the 1st header is found by subtracting the body and the terminator
            // byte from the length of an archive with just one entry.
            let first_header = build_lzh_at(level, b"-lh5-", &[(b"a.bin", a)]).len() - a.len() - 1;
            let label = format!("level {level}");

            // (a) A complete archive lists 2 entries (this also confirms the premise that the
            // assembled headers pass delharc).
            let complete = dir.path().join(format!("l{level}-complete.lzh"));
            std::fs::write(&complete, &whole).expect("write");
            let listed: Vec<String> = provider
                .list_entries(&complete, None)
                .unwrap_or_else(|e| panic!("{label}: a complete archive cannot be listed: {e:?}"))
                .into_iter()
                .map(|e| e.path)
                .collect();
            assert_eq!(
                listed,
                ["a.bin", "b.bin"],
                "{label}: listing of a complete archive"
            );

            // (b) Cutting in the middle of the 1st body gives truncated.
            let cut = dir.path().join(format!("l{level}-cut.lzh"));
            std::fs::write(&cut, &whole[..first_header + a.len() / 2]).expect("write");
            let err = provider.list_entries(&cut, None).expect_err(&format!(
                "{label}: an archive cut in the middle of a body listed as Ok"
            ));
            assert!(
                matches!(&err, AppError::ArchiveError(m) if m.to_string().contains("archive is truncated")),
                "{label}: returned something other than a truncated ArchiveError: {err:?}"
            );

            // (c) An archive missing only the terminator byte is normal (the equation's
            // off-by-one is stopped here).
            let exact = dir.path().join(format!("l{level}-exact.lzh"));
            std::fs::write(&exact, &whole[..whole.len() - 1]).expect("write");
            assert_eq!(
                provider
                    .list_entries(&exact, None)
                    .unwrap_or_else(|e| panic!(
                        "{label}: an archive missing only the terminator byte is Err: {e:?}"
                    ))
                    .len(),
                2,
                "{label}: listing of an archive missing only the terminator byte"
            );
        }
    }

    // --- Cancellation at entry boundaries (the same shape as tar's #2109) ---

    /// A striped archive: 8 entries `e0.bin` … `e7.bin`, each with `STRIPE_BODY` bytes of body. A
    /// level 0 header is 2 + 22 + name length (6) = 30 bytes, so the k-th header is placed at
    /// `k * STRIPE`.
    const STRIPE_COUNT: u64 = 8;
    const STRIPE_HEADER: u64 = 2 + 22 + 6;
    const STRIPE_BODY: u64 = 4096;
    const STRIPE: u64 = STRIPE_HEADER + STRIPE_BODY;

    fn make_striped_lzh() -> Vec<u8> {
        let bodies: Vec<Vec<u8>> = (0..STRIPE_COUNT)
            .map(|k| vec![k as u8; STRIPE_BODY as usize])
            .collect();
        let names: Vec<Vec<u8>> = (0..STRIPE_COUNT)
            .map(|k| format!("e{k}.bin").into_bytes())
            .collect();
        let entries: Vec<(&[u8], &[u8])> = names
            .iter()
            .zip(&bodies)
            .map(|(n, b)| (n.as_slice(), b.as_slice()))
            .collect();
        build_lzh(&entries)
    }

    /// A reader that raises the token right after a `read` that brings the cumulative bytes read
    /// to `at` or more. The cumulative count can be read from outside through `consumed` (how far
    /// it skipped). It is held in the same handle type as production's `Counted`, and passed as is
    /// to `OpenedLzh::consumed` too.
    struct CancelAtOffset<'t> {
        inner: std::io::Cursor<Vec<u8>>,
        token: &'t AtomicBool,
        at: u64,
        consumed: Consumed,
    }

    impl Read for CancelAtOffset<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.consumed.add(n as u64);
            if self.consumed.get() >= self.at {
                self.token.store(true, Ordering::Relaxed);
            }
            Ok(n)
        }
    }

    /// An archive whose token is raised at `at`, and the observation port of its cumulative read
    /// amount. The reader is `CancelAtOffset` (not `ArchiveSource`), so an empty failure record is
    /// passed.
    fn striped_archive<'t>(
        token: &'t AtomicBool,
        at: u64,
    ) -> (OpenedLzh<CancelAtOffset<'t>>, Consumed) {
        let consumed = Consumed::default();
        let reader = CancelAtOffset {
            inner: std::io::Cursor::new(make_striped_lzh()),
            token,
            at,
            consumed: consumed.clone(),
        };
        let reader = LhaDecodeReader::new(reader).unwrap_or_else(|e| panic!("open: {e}"));
        let opened = OpenedLzh {
            reader,
            failure: SourceFailure::new(),
            consumed: consumed.clone(),
            has_header: true,
        };
        (opened, consumed)
    }

    type CancelWalk =
        fn(OpenedLzh<CancelAtOffset<'_>>, Option<&AtomicBool>) -> Result<usize, AppError>;

    /// The point where e3's header has been read through (= the position where the token is
    /// raised). If it stops here, e3's body is not read and it does not advance to e4's header.
    const CANCEL_AT: u64 = 3 * STRIPE + STRIPE_HEADER;

    /// A scan becomes `OperationCancelled` at the next entry boundary after the token is raised,
    /// and reads no further. Under a mutation that removes the boundary check, it reads to the end
    /// with `Ok` and fails.
    #[test]
    fn walking_stops_at_the_entry_boundary_when_cancelled() {
        let walks: [(&str, CancelWalk); 3] = [
            ("list_entries", |o, c| {
                entries_in(o, &cp932(), c).map(|v| v.len())
            }),
            // The match is after the boundary (e7) — if it did not stop, it would return
            // `Ok(true)`.
            ("exists", |o, c| {
                exists_in(o, Path::new("e7.bin"), &cp932(), c).map(usize::from)
            }),
            ("read_entry", |o, c| {
                read_entry_in(o, Path::new("e7.bin"), u64::MAX, &cp932(), c).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let token = AtomicBool::new(false);
            let (opened, consumed) = striped_archive(&token, CANCEL_AT);
            let err = walk(opened, Some(&token))
                .expect_err(&format!("{label}: returned Ok though it was stopped"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: returned something other than OperationCancelled: {err}"
            );
            assert_eq!(
                consumed.get(),
                CANCEL_AT,
                "{label}: read past the boundary (advanced into e3's body or e4's header)"
            );
        }
    }

    /// A token raised while skipping the last entry's body also becomes `OperationCancelled`.
    /// The following `next_file` returns `Ok(false)` and does not pass the loop body's check, so
    /// under a mutation that removes the check after the scan it fails with `Ok` (`exists` gives
    /// `Ok(false)` = "certainly not there", `read_entry` gives "Entry not found").
    #[test]
    fn a_cancel_during_the_last_body_is_still_reported() {
        // The token is raised on the read right after e7's header was read through (= skipping
        // e7's body).
        let in_last_body = 7 * STRIPE + STRIPE_HEADER + 1;
        let walks: [(&str, CancelWalk); 3] = [
            ("list_entries", |o, c| {
                entries_in(o, &cp932(), c).map(|v| v.len())
            }),
            // Run to the end with a name that is not found.
            ("exists", |o, c| {
                exists_in(o, Path::new("missing.bin"), &cp932(), c).map(usize::from)
            }),
            ("read_entry", |o, c| {
                read_entry_in(o, Path::new("missing.bin"), u64::MAX, &cp932(), c).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let token = AtomicBool::new(false);
            let (opened, consumed) = striped_archive(&token, in_last_body);
            let err = walk(opened, Some(&token)).expect_err(&format!(
                "{label}: returned Ok though stopped in the middle of the last body"
            ));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: returned something other than OperationCancelled: {err}"
            );
            assert!(
                consumed.get() >= STRIPE_COUNT * STRIPE,
                "{label}: the premise has broken down (it did not reach skipping the last body: {})",
                consumed.get()
            );
        }
    }

    /// `exists` does not fold failures, so when stopped it is `Err(OperationCancelled)` (even when
    /// looking for an entry that exists). Confirms that the token reaches the scan from the
    /// provider's entry point.
    #[test]
    fn exists_reports_cancelled_at_the_entry_boundary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("striped.lzh");
        std::fs::write(&path, make_striped_lzh()).expect("write");
        let raised = AtomicBool::new(true);
        let err = LzhArchiveProvider::default()
            .exists(&path, Path::new("e0.bin"), Some(&raised))
            .expect_err("returned Ok though it was stopped");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "returned something other than OperationCancelled: {err}"
        );
    }

    // --- `exists` stops reading the moment it matches (#2160) ---

    /// Wraps an in-memory archive in production's `Counted` and reads up to the first header with
    /// `LhaDecodeReader::new`. The reader is not `ArchiveSource`, so an empty failure record is
    /// passed (the same shape as `striped_archive`).
    fn counted_archive(bytes: Vec<u8>) -> (OpenedLzh<Counted<std::io::Cursor<Vec<u8>>>>, Consumed) {
        let counted = Counted::new(std::io::Cursor::new(bytes));
        let consumed = counted.consumed();
        let reader = LhaDecodeReader::new(counted).unwrap_or_else(|e| panic!("open: {e}"));
        let opened = OpenedLzh {
            reader,
            failure: SourceFailure::new(),
            consumed: consumed.clone(),
            has_header: true,
        };
        (opened, consumed)
    }

    /// **`exists_in` returns `Ok(true)` the moment it matches, and reads neither the matching
    /// entry's body nor the next header** (an equation on the consumed byte count). `next_file`
    /// skips the previous body, so the old form that lists everything and then searches
    /// (`list_all_entries` → `any`) makes the cumulative count the whole archive length and fails.
    /// Two forms, file match and implicit-directory prefix match — a mutation that defers only the
    /// prefix match until after a full listing also fails on the latter.
    #[test]
    fn exists_stops_reading_at_the_first_match() {
        // A level 0 header is 2 + 22 + name length. `sub/x.bin` is 9 characters, so 33 B.
        let nested = build_lzh(&[(b"sub/x.bin", &[1u8; 100]), (b"y.bin", &[2u8; 100])]);
        let nested_len = nested.len() as u64;
        let cases: [(&str, Vec<u8>, &str, u64); 2] = [
            // Stops at the position where e3's header has been read through (it advances neither
            // into e3's body nor into e4's header).
            (
                "file match",
                make_striped_lzh(),
                "e3.bin",
                3 * STRIPE + STRIPE_HEADER,
            ),
            // There is no `sub` entry, and it is decided by the prefix of `sub/x.bin` from just the
            // 1st header.
            ("implicit directory", nested, "sub", 2 + 22 + 9),
        ];
        for (label, bytes, target, expected) in cases {
            let whole = bytes.len() as u64;
            let (opened, consumed) = counted_archive(bytes);
            let found = exists_in(opened, Path::new(target), &cp932(), None)
                .unwrap_or_else(|e| panic!("{label}: exists_in({target}) is Err: {e:?}"));
            assert!(found, "{label}: {target} was not found");
            assert_eq!(
                consumed.get(),
                expected,
                "{label}: kept reading after the match (archive total length {whole})"
            );
        }
        // Control: a name that is not found reads to the end (up to the terminator byte) —
        // confirming that the early return does not amount to "not searching".
        let (opened, consumed) = counted_archive(build_lzh(&[
            (b"sub/x.bin", &[1u8; 100]),
            (b"y.bin", &[2u8; 100]),
        ]));
        assert!(
            !exists_in(opened, Path::new("z.bin"), &cp932(), None).expect("exists_in(z.bin)"),
            "a name that does not exist was found"
        );
        assert_eq!(
            consumed.get(),
            nested_len,
            "a name that does not exist reads to the end"
        );
        // The root (an empty name) is `Ok(true)` without scanning (the same as tar's `exists_in`).
        // It fails in the form where `dir_prefix` becomes `"/"` and `Ok(false)` is returned.
        let (opened, consumed) = counted_archive(make_striped_lzh());
        assert!(
            exists_in(opened, Path::new(""), &cp932(), None).expect("exists_in(root)"),
            "the root became \"does not exist\""
        );
        assert_eq!(consumed.get(), STRIPE_HEADER, "the root is not scanned");
    }

    /// Entries written with a `./` prefix show the same tree as the plain spelling (#3078).
    /// `decode_path_bytes` already drops the `.` components, so this guards that layer: it fails
    /// if both the decoder and `normalize_entry_path` stop dropping them.
    #[test]
    fn dot_prefixed_entries_expose_the_same_tree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let archive_path = dir.path().join("dot.lzh");
        std::fs::write(
            &archive_path,
            build_lzh(&[
                (b"./hello.txt", b"Hello World"),
                (b"./folder/inner.txt", b"Inner"),
            ]),
        )
        .expect("write");

        let provider = LzhArchiveProvider::default();
        let mut root: Vec<(String, bool)> = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list_directory(root)")
            .into_iter()
            .map(|e| (e.name, e.is_dir))
            .collect();
        root.sort();
        assert_eq!(
            root,
            vec![
                ("folder".to_string(), true),
                ("hello.txt".to_string(), false)
            ]
        );

        let sub: Vec<(String, bool)> = provider
            .list_directory(&archive_path, Path::new("folder"), None)
            .expect("list_directory(folder)")
            .into_iter()
            .map(|e| (e.name, e.is_dir))
            .collect();
        assert_eq!(sub, vec![("inner.txt".to_string(), false)]);

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("list_entries");
        assert!(entries.iter().any(|e| e.path == "hello.txt"));
        assert!(entries.iter().any(|e| e.path == "folder/inner.txt"));
        assert!(
            entries
                .iter()
                .all(|e| !e.path.is_empty() && e.path != "." && !e.path.starts_with("./")),
            "a `.` segment leaked into the listing: {:?}",
            entries.iter().map(|e| &e.path).collect::<Vec<_>>()
        );

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("hello.txt"), None)
                .expect("read_entry"),
            b"Hello World"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder/inner.txt"), None)
                .expect("exists")
        );
    }
}
