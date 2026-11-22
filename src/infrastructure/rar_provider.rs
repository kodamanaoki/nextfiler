use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, fail_undelivered};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::archive_entry_name::normalize_entry_path as normalize_path;
use crate::infrastructure::archive_entry_name::spells_dot_segments;
// `unrar`'s `file_time` is an MS-DOS date/time bit string (u32). It is a local time with no
// time zone information, so `dos_bits_to_system_time` interprets it as a local time (#1154).
use crate::infrastructure::dos_time::dos_bits_to_system_time;
use crate::infrastructure::local_filesystem::archive_source::ArchiveSource;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;
use unrar::error::{Code, UnrarError};
use unrar::{Archive, CursorBeforeFile, CursorBeforeHeader, List, OpenArchive, Process};

#[derive(Default)]
pub struct RarArchiveProvider {
    /// The key store for encrypted archives (#1397 / #2151). The **same `Arc`** as the zip / 7z
    /// providers (`archive_wiring`).
    ///
    /// **This does not ask** (the same division of labor as `SevenZArchiveProvider::password`).
    /// Like 7z, rar can **encrypt the headers themselves** (`rar a -hp`), so some archives cannot
    /// even be listed without the key. In that case the prompt is shown by the merge point (the UI
    /// thread) where the user tried to open `archive://` and failed. An archive that encrypts only
    /// its files (`-p`) can be listed, and the key is first needed at `read_entry` — rar is not
    /// extracted (a view-only format), so for now there is no route to put a key into this shape.
    password: Arc<ArchivePassword>,
}

impl RarArchiveProvider {
    /// Hands out the app's single [`ArchivePassword`] (#2151).
    pub fn new(password: Arc<ArchivePassword>) -> Self {
        Self { password }
    }

    /// Opens `archive_path` in listing mode. If there is a stored key, it is passed with
    /// `Archive::with_password` (`RARSetPassword`). This and [`Self::open_for_processing`] are
    /// the only two entry points through which this provider opens an archive.
    ///
    /// The guard it returns is [`UNRAR`]'s. **Hold it until the archive is closed** — the caller
    /// binds as `let (unrar, archive) = …` (they drop in reverse order, so the archive closes
    /// first) and releases it before the cleanup that does not use libunrar
    /// (`ensure_not_truncated`).
    fn open_for_listing(
        &self,
        archive_path: &Path,
    ) -> Result<(UnrarGuard, OpenArchive<List, CursorBeforeHeader>), AppError> {
        let key = self.key(archive_path)?;
        let guard = lock_unrar();
        let archive = self
            .archive(archive_path, key.as_deref())
            .open_for_listing()
            .map_err(|e| classify(e, archive_path))?;
        Ok((guard, archive))
    }

    /// Opens `archive_path` in extraction mode (for `read_entry`). The key is handled the same as
    /// in [`Self::open_for_listing`].
    fn open_for_processing(
        &self,
        archive_path: &Path,
    ) -> Result<(UnrarGuard, OpenArchive<Process, CursorBeforeHeader>), AppError> {
        #[cfg(test)]
        tests::PROCESSING_OPENS.with(|n| n.set(n.get() + 1));
        let key = self.key(archive_path)?;
        let guard = lock_unrar();
        let archive = self
            .archive(archive_path, key.as_deref())
            .open_for_processing()
            .map_err(|e| classify(e, archive_path))?;
        Ok((guard, archive))
    }

    /// Turns the key stored for `archive_path` into bytes that can be passed to libunrar.
    /// `Ok(None)` if none is stored.
    ///
    /// **It must not be passed as UTF-8.** The `unrar` crate's `with_password` turns a `&[u8]`
    /// into a `CString` and passes it to `RARSetPassword(char*)`, and libunrar reads it with
    /// `CharToWide` = `MultiByteToWideChar(CP_ACP, …)` (`unicode.cpp`). The crate does not expose
    /// the wide entry (the `UCM_NEEDPASSWORDW` callback). Passing UTF-8 makes a non-ASCII key be
    /// reread through the ACP and become **a different key**, so the user keeps seeing "Incorrect
    /// password" though they enter the correct key (self-review high). For 7z the crate converts to
    /// UTF-16LE as the specification says, so no conversion is needed; for zip it depends on the
    /// authoring tool, so candidates are tried in turn (`zip_utils::password_candidates`, #2178).
    ///
    /// A key containing characters the ACP cannot represent (such as emoji) cannot in principle
    /// be passed through the `char*` entry. Falling to a similar character by best-fit would
    /// silently become a different key, so it is not converted and is **returned as
    /// `ArchivePasswordIncorrect`** (review P2 of PR#2176). The navigation side stores the input
    /// value before verification, and discards the stored value just before asking again only on
    /// `ArchivePasswordIncorrect` (`open_archive_password`) — it is not discarded on other
    /// failures (`ArchiveError` and so on), so if for an archive whose correct key is ASCII one
    /// mistypes `pass🔑word` once, the unpassable value sticks to that archive for the rest of the
    /// session, fails here every time before reaching libunrar, and the correct key can no longer
    /// be entered again. Returning it as "incorrect" clears the stored value so the next entry
    /// can be retyped. An archive that truly has a character not in the ACP in its key cannot be
    /// opened through this entry (the wording is "Incorrect password" and gives no reason), so
    /// the reason is left in the log.
    fn key(&self, archive_path: &Path) -> Result<Option<Vec<u8>>, AppError> {
        let Some(password) = self.password.password_for(archive_path) else {
            return Ok(None);
        };
        let acp = unsafe { windows::Win32::Globalization::GetACP() };
        match crate::infrastructure::code_page::encode(&password, acp) {
            Some(bytes) => Ok(Some(bytes)),
            None => {
                let name = archive_name(archive_path);
                log::warn!(
                    "rar {name}: the stored password contains characters that cannot be passed \
                     to libunrar through the system code page ({acp}); reporting it as incorrect \
                     so the prompt discards it"
                );
                Err(AppError::ArchivePasswordIncorrect(name))
            }
        }
    }

    /// Builds the `Archive` differently depending on whether there is a key. `with_password`
    /// holds the key by borrow, so the open must finish while the caller keeps the bytes alive
    /// (`OpenArchive` holds no borrow — `RARSetPassword` has finished copying it into a wide
    /// string).
    fn archive<'a>(&self, archive_path: &'a Path, key: Option<&'a [u8]>) -> Archive<'a> {
        match key {
            Some(key) => Archive::with_password(archive_path, key),
            None => Archive::new(archive_path),
        }
    }
}

/// Skips an entry that is not needed in a read (#2640; the single read too since #3078). In a
/// solid archive this means extracting the body, so tests count the calls to confirm that "no
/// unneeded extraction is done".
fn skip_entry(
    header: OpenArchive<Process, CursorBeforeFile>,
) -> Result<OpenArchive<Process, CursorBeforeHeader>, UnrarError> {
    #[cfg(test)]
    tests::SKIPS.with(|n| n.set(n.get() + 1));
    header.skip()
}

/// A lock that narrows the use of libunrar to one at a time within the process (#2451).
///
/// **libunrar's error state exists only once per process** (`ErrHandler` in `global.hpp`).
/// `RAROpenArchiveEx` calls `ErrHandler.Clean()` at the start, and when it finds the file is not
/// a rar it decides `OpenResult` from the `ErrHandler.GetErrorCode()` at that moment
/// (`dll.cpp`). Meanwhile, writes are all over scanning and extraction (a wrong key's
/// `RARReadHeaderEx` sets `RARX_BADPWD` in `arcread.cpp`, for example). When they run in
/// parallel, another thread's failure overwrites this one's "not a rar", and a plain `.rar` is
/// returned as "Incorrect password" (`BadPassword`) or `Io` (`RARX_OPEN`) — it lands on the
/// ask-again route, and never opens with any key.
///
/// The granularity is "from open to close". Taking it per FFI call would shorten the waits, but
/// it would break the scan's `for` into hand-written `next()` everywhere (even narrowing to open
/// only is the same if another thread writes during open, so the writing side would have to be
/// stopped too, and in the end it would surround every call).
///
/// **The cost: all rar operations are serialized, even across different archives.**
/// Not only listing and preview but also copying from an archive (`ArchiveFileSystem::open_read`
/// calls `read_entry` per entry), folder size, and taking out nested archives go through it.
/// While reading a rar on a NAS is stalled, even the listing of an unrelated local rar waits.
/// **The wait for the lock does not look at `cancel`** (it takes effect from
/// `ensure_not_truncated` after the lock is obtained).
static UNRAR: Mutex<()> = Mutex::new(());

type UnrarGuard = MutexGuard<'static, ()>;

/// Takes [`UNRAR`]. Even if the holding thread panicked there is no state in `()` that could be
/// broken, so it continues.
fn lock_unrar() -> UnrarGuard {
    UNRAR.lock().unwrap_or_else(PoisonError::into_inner)
}

// This provider's entry scan (`Archive::new` / `with_password`, opening directly from the path)
// does not go through `ArchiveSource`, and does not use `cancel` there (#2090). The
// classification of reader failures is done by `classify` using `UnrarError::code` (#2141).
// On the other hand, the reader of the truncation detection `ensure_not_truncated` (#2150) rides
// on `ArchiveSource`, so a momentary drop is resumed, and `cancel` takes effect to cut off the
// wait for that resume (#2122).

/// Sorts a `unrar` failure into `AppError` by environment side (I/O), key, or archive side
/// (#2141 / #2151).
///
/// `UnrarError` has only `code` and `when`, and libunrar discards the OS error code (it folds a
/// `CreateFile` failure into `ERAR_EOPEN`, and returns after reopening with a `\\?\` prefix, so
/// even the `GetLastError` right after returning is not a contract). So even as `Io`,
/// `raw_os_error()` is `None` and the kind is `Other`. Still, that is more correct than
/// flattening into `ArchiveError` — an archive that cannot be opened is not shown as "the
/// archive is broken", and reaches the caller (the "unknown" side of `try_exists`) as I/O too.
///
/// **`ERead` is not counted as I/O** (review P2 of PR#2148). libunrar's `RarErrorToDll` folds
/// not only `RARX_READ` (`ErrorHandler::ReadError` = a read failure) but also `RARX_FATAL` into
/// `ERAR_EREAD`, and the latter is also raised by abnormalities on the archive side — the next
/// volume of a split archive is not a RAR (`Archive::CheckArc`), the encryption state changes in
/// the middle of a volume (`volume.cpp`), or an unknown encryption version (`UnkEncVerMsg`,
/// `ERead@Open` at open). They cannot be identified from `code` / `when`, so the ambiguous side
/// is left as `ArchiveError` as before. That a momentary NAS drop during a scan looks like "the
/// archive is broken" cannot be fixed for rar.
///
/// **Key problems are carried in the type** (#2151; the same division of labor as 7z's
/// `password_error`). `MissingPassword` is `ArchivePasswordRequired`, and `BadPassword` is
/// `ArchivePasswordIncorrect`. Mixed into a generic `ArchiveError`, the merge point that failed
/// to open `archive://` could not tell "a key is needed", and it would not land on the route
/// that asks and reopens. `when` is not looked at — a header-encrypted archive succeeds in
/// `RAROpenArchiveEx` by stopping before HEAD_CRYPT when no callback is set, and a key being
/// needed is found at the first `RARReadHeaderEx` (`@Read`); for an archive that encrypts only
/// its files it is `@Process`, which reads the body; both fall to the same two. **A failure of
/// passing a wrong key to RAR4 file encryption is `BadData`** (there is no password check value,
/// so it can only be a CRC mismatch of the decryption result), and it is not blamed on the key
/// here — it cannot be told apart from a broken archive, and if a broken archive with the
/// correct key is made "Incorrect password", it never ends as long as the same key is entered
/// (the rule of #1397). RAR5 has a check value and returns `BadPassword`.
fn classify(e: UnrarError, archive_path: &Path) -> AppError {
    match e.code {
        // libunrar's `RarErrorToDll`: RARX_OPEN → EOpen (a `File::Open` failure, the next volume
        // cannot be opened), RARX_WRITE → EWrite, RARX_CREATE → ECreate. EClose is also a failure
        // on the file side that cannot be closed. None of them is raised by an abnormality on the
        // archive side.
        Code::EOpen | Code::EClose | Code::EWrite | Code::ECreate => {
            AppError::Io(std::io::Error::other(e.to_string()))
        }
        Code::MissingPassword => AppError::ArchivePasswordRequired(archive_name(archive_path)),
        Code::BadPassword => AppError::ArchivePasswordIncorrect(archive_name(archive_path)),
        _ => AppError::ArchiveError(e.to_string().into()),
    }
}

/// The archive name carried in a key error (taken the same way as 7z's `password_error`).
fn archive_name(archive_path: &Path) -> String {
    archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether the end of the archive is cut off in the middle of a block (#2150). The result of
/// [`walk_blocks`].
#[derive(Debug, PartialEq, Eq)]
enum Layout {
    /// The last block is ENDARC, or the file ends exactly on a block boundary.
    Complete,
    /// The block starting at `block_pos` declares that it continues to `block_end`, but the file
    /// ends before that.
    Truncated { block_pos: u64, block_end: u64 },
    /// Whether it is truncated cannot be determined, because the headers are encrypted, the
    /// format is unknown, and so on.
    Unverifiable(&'static str),
}

const RAR4_MARKER: [u8; 7] = *b"Rar!\x1a\x07\x00";
const RAR5_MARKER: [u8; 8] = *b"Rar!\x1a\x07\x01\x00";

/// Walks the archive's block structure from the start and decides whether it is cut off in the
/// middle of a body (#2150).
///
/// When the file ends in the middle of a body, libunrar only raises `RARX_WARNING` with
/// `Archive::UnexpEndArcMsg`, and `RARReadHeaderEx` returns `ERAR_END_ARCHIVE`. The `unrar`
/// crate folds that into a normal end (the iterator's `None`), so the partial listing up to the
/// cut becomes `Ok`, and the entries after the cut become `Ok(false)` ("certainly not there").
/// libunrar's own decision (`UnexpEndArcMsg` in `arcread.cpp`: `NextBlockPos > ArcSize`) is not
/// in the public API, but the same rule can be reproduced from the header size and body size
/// alone — RAR4 is `HEAD_SIZE` + `PACK_SIZE` (plus the upper 32 bits with `LHD_LARGE`), RAR5 is
/// `vint HeadSize` + `vint DataSize`.
///
/// **It assumes it is called only after libunrar's scan finished normally.** libunrar has
/// already checked the header CRC, and this only rereads the same fields, so for an archive
/// libunrar accepted, it does not decide differently from libunrar (a RAR4 archive cut in the
/// middle of a header stops earlier with `BadData`. For RAR5, `ReadHeader50` turns it into
/// `ERAR_END_ARCHIVE` with `UnexpEndArcMsg` before looking at the CRC, so a cut in the middle of
/// a header too is observable only here).
///
/// As with libunrar, **an archive cut exactly on a block boundary cannot be detected** (the form
/// missing only ENDARC; it cannot be told apart from a RAR 1.5 archive with no ENDARC).
/// **Split volumes see only the volume that was passed** (the `unrar` crate scans on into the
/// next volume, but a cut in the 2nd volume or later is not known here). An encrypted header
/// (RAR4 `MHD_PASSWORD`, RAR5's encrypted header) and a file with no signature at the start
/// (including one with an SFX prefix) are `Unverifiable`, and are not judged.
fn walk_blocks<R: Read + Seek>(reader: &mut R, file_len: u64) -> io::Result<Layout> {
    let mut head = [0u8; 8];
    let got = read_at(reader, 0, &mut head)?;
    if got >= RAR5_MARKER.len() && head[..8] == RAR5_MARKER {
        walk_rar5_blocks(reader, RAR5_MARKER.len() as u64, file_len)
    } else if got >= RAR4_MARKER.len() && head[..7] == RAR4_MARKER {
        walk_rar4_blocks(reader, RAR4_MARKER.len() as u64, file_len)
    } else {
        Ok(Layout::Unverifiable("unknown signature"))
    }
}

/// Reads as much as can fill `buf` from `pos` (it comes up short at the end). Returns the
/// number of bytes read.
fn read_at<R: Read + Seek>(reader: &mut R, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
    reader.seek(SeekFrom::Start(pos))?;
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// A RAR4 (`RARFMT15`) block: after `HEAD_CRC u16 / HEAD_TYPE u8 / HEAD_FLAGS u16 /
/// HEAD_SIZE u16`, the file / service headers (0x74 / 0x7a) and the protect / old service
/// headers (0x78 / 0x77) have a body size `u32`, and the others have it only when `LONG_BLOCK`
/// (0x8000) is set. When `LHD_LARGE` (0x0100) is set in a file header, the upper 32 bits follow
/// after the attributes (offset 32) (`ReadHeader15` in `arcread.cpp`).
fn walk_rar4_blocks<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    file_len: u64,
) -> io::Result<Layout> {
    const HEAD_MAIN: u8 = 0x73;
    const HEAD_FILE: u8 = 0x74;
    const HEAD_CMT: u8 = 0x75;
    const HEAD_OLDSERVICE: u8 = 0x77;
    const HEAD_PROTECT: u8 = 0x78;
    const HEAD_SERVICE: u8 = 0x7a;
    const HEAD_ENDARC: u8 = 0x7b;
    const MHD_PASSWORD: u16 = 0x0080;
    const LHD_LARGE: u16 = 0x0100;
    const LONG_BLOCK: u16 = 0x8000;
    const SHORT_BLOCK: usize = 7;
    const HIGH_PACK_SIZE_OFFSET: usize = 32;

    let mut pos = start;
    loop {
        if pos == file_len {
            return Ok(Layout::Complete);
        }
        let mut buf = [0u8; HIGH_PACK_SIZE_OFFSET + 4];
        let got = read_at(reader, pos, &mut buf)?;
        if got < SHORT_BLOCK {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: pos + SHORT_BLOCK as u64,
            });
        }
        let head_type = buf[2];
        let flags = u16::from_le_bytes([buf[3], buf[4]]);
        let head_size = u64::from(u16::from_le_bytes([buf[5], buf[6]]));
        if head_size < SHORT_BLOCK as u64 {
            return Ok(Layout::Unverifiable(
                "rar4 header shorter than the fixed part",
            ));
        }
        if head_type == HEAD_MAIN && flags & MHD_PASSWORD != 0 {
            return Ok(Layout::Unverifiable("rar4 encrypted headers"));
        }

        let is_file = matches!(head_type, HEAD_FILE | HEAD_SERVICE);
        // `LONG_BLOCK` is looked at only for kinds that fall to libunrar's `default` branch. main
        // / ENDARC / the old comment have their own branches and do not add a body size (the
        // main's offset 7 is `PosAV`).
        let has_data_size = match head_type {
            HEAD_FILE | HEAD_SERVICE | HEAD_OLDSERVICE | HEAD_PROTECT => true,
            HEAD_MAIN | HEAD_ENDARC | HEAD_CMT => false,
            _ => flags & LONG_BLOCK != 0,
        };
        let mut data_size = 0u64;
        if has_data_size {
            if got < SHORT_BLOCK + 4 {
                return Ok(Layout::Truncated {
                    block_pos: pos,
                    block_end: pos + head_size,
                });
            }
            data_size = u64::from(u32::from_le_bytes([buf[7], buf[8], buf[9], buf[10]]));
            if is_file && flags & LHD_LARGE != 0 {
                if got < HIGH_PACK_SIZE_OFFSET + 4 {
                    return Ok(Layout::Truncated {
                        block_pos: pos,
                        block_end: pos + head_size,
                    });
                }
                let high = u32::from_le_bytes([
                    buf[HIGH_PACK_SIZE_OFFSET],
                    buf[HIGH_PACK_SIZE_OFFSET + 1],
                    buf[HIGH_PACK_SIZE_OFFSET + 2],
                    buf[HIGH_PACK_SIZE_OFFSET + 3],
                ]);
                data_size |= u64::from(high) << 32;
            }
        }

        let block_end = pos.saturating_add(head_size).saturating_add(data_size);
        if block_end > file_len {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end,
            });
        }
        if head_type == HEAD_ENDARC {
            return Ok(Layout::Complete);
        }
        pos = block_end;
    }
}

/// A RAR5 block: `CRC32 u32 / vint HeadSize / vint HeadType / vint HeadFlags /
/// [vint ExtraSize if 0x1] / [vint DataSize if 0x2]`. The end of the block is
/// `pos + 4 + len(vint HeadSize) + HeadSize + DataSize` (`ReadHeader50` in `arcread.cpp`).
/// libunrar emits `UnexpEndArcMsg` the moment the first 7 bytes cannot be read (even a cut in
/// the middle of ENDARC gives `ERAR_END_ARCHIVE`).
fn walk_rar5_blocks<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    file_len: u64,
) -> io::Result<Layout> {
    const HEAD_CRYPT: u64 = 4;
    const HEAD_ENDARC: u64 = 5;
    const HFL_EXTRA: u64 = 0x1;
    const HFL_DATA: u64 = 0x2;
    const SMALLEST_BLOCK: usize = 7;
    // CRC 4 + 5 vints (each within 10 bytes). Only the first few fields are read here.
    const PREFIX: usize = 4 + 10 * 5;

    let mut pos = start;
    loop {
        if pos == file_len {
            return Ok(Layout::Complete);
        }
        let mut buf = [0u8; PREFIX];
        let got = read_at(reader, pos, &mut buf)?;
        if got < SMALLEST_BLOCK {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: pos + SMALLEST_BLOCK as u64,
            });
        }
        let mut cursor = 4usize;
        let Some(head_size) = read_vint(&buf[..got], &mut cursor) else {
            return Ok(Layout::Unverifiable("rar5 header size vint"));
        };
        let header_end = pos.saturating_add(cursor as u64).saturating_add(head_size);
        let (Some(head_type), Some(flags)) = (
            read_vint(&buf[..got], &mut cursor),
            read_vint(&buf[..got], &mut cursor),
        ) else {
            // Not even the first fields of the header can be read = the block extends beyond the
            // file.
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: header_end,
            });
        };
        if head_type == HEAD_CRYPT {
            return Ok(Layout::Unverifiable("rar5 encrypted headers"));
        }
        if flags & HFL_EXTRA != 0 && read_vint(&buf[..got], &mut cursor).is_none() {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end: header_end,
            });
        }
        let mut data_size = 0u64;
        if flags & HFL_DATA != 0 {
            let Some(size) = read_vint(&buf[..got], &mut cursor) else {
                return Ok(Layout::Truncated {
                    block_pos: pos,
                    block_end: header_end,
                });
            };
            data_size = size;
        }

        let block_end = header_end.saturating_add(data_size);
        if block_end > file_len {
            return Ok(Layout::Truncated {
                block_pos: pos,
                block_end,
            });
        }
        if head_type == HEAD_ENDARC {
            return Ok(Layout::Complete);
        }
        pos = block_end;
    }
}

/// A RAR5 variable-length integer (7 bits at a time, little-endian, the top bit means
/// continuation). `None` if it does not end within `buf` (`cursor` is left as it was).
fn read_vint(buf: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for (i, &byte) in buf[*cursor..].iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            *cursor += i + 1;
            return Some(value);
        }
    }
    None
}

/// Confirms that an archive whose scan finished normally is not cut off in the middle of a body
/// (#2150).
///
/// Call it **just before** a listing completes, `exists` returns `Ok(false)`, and `read_entry`
/// reports "not found". The found side (`Ok(true)`) does not open it, so the cost is added only
/// to negative answers. The reader is `ArchiveSource` (#2122) — a momentary NAS drop is resumed
/// here.
fn ensure_not_truncated(archive_path: &Path, cancel: Option<&AtomicBool>) -> Result<(), AppError> {
    let mut source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    let file_len = source.metadata().map_err(AppError::Io)?.len();
    ensure_not_truncated_in(&mut source, file_len, archive_path)
}

/// The decision part of [`ensure_not_truncated`]. The reader is split out so that it can be
/// tested.
///
/// If it is cut off, `ArchiveError` (the same side as `BadData` when a broken header is hit
/// during the scan); if the archive cannot be read, `Io` — neither is folded into "certainly not
/// there".
fn ensure_not_truncated_in<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    archive_path: &Path,
) -> Result<(), AppError> {
    match walk_blocks(reader, file_len).map_err(AppError::Io)? {
        Layout::Complete => Ok(()),
        Layout::Unverifiable(reason) => {
            log::debug!(
                "rar {}: cannot verify whether the archive is truncated ({reason})",
                archive_path.display()
            );
            Ok(())
        }
        Layout::Truncated {
            block_pos,
            block_end,
        } => Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            format!(
                "archive is truncated: the block at {block_pos} extends to {block_end} \
                 but the file is {file_len} bytes"
            ),
        ))),
    }
}

impl ArchiveProvider for RarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["rar"]
    }

    /// Looks up the key from `ArchivePassword` and decrypts (#2177).
    fn accepts_password(&self) -> bool {
        true
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (unrar, archive) = self.open_for_listing(archive_path)?;

        // The flag marks a dot spelling; plain spellings are put first below (#3078).
        let mut entries: Vec<(bool, ArchiveEntry)> = Vec::new();
        for result in archive {
            let header = result.map_err(|e| classify(e, archive_path))?;
            let raw_name = header.filename.to_string_lossy();
            let name = normalize_path(&raw_name);
            if name.is_empty() {
                continue;
            }
            entries.push((
                spells_dot_segments(&raw_name),
                ArchiveEntry {
                    name: name.clone(),
                    path: name,
                    is_dir: header.is_directory(),
                    size: header.unpacked_size,
                    compressed_size: 0,
                    last_modified: dos_bits_to_system_time(header.file_time),
                },
            ));
        }
        drop(unrar);
        // A normal end of the scan does not mean "read to the end" (a cut in the middle of a body
        // is folded into `None`).
        ensure_not_truncated(archive_path, cancel)?;
        // Plain spellings before dot spellings (stable), so a consumer that takes the first of a
        // duplicated path agrees with the reads (#3078).
        entries.sort_by_key(|(dotted, _)| *dotted);
        Ok(entries.into_iter().map(|(_, entry)| entry).collect())
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (unrar, archive) = self.open_for_listing(archive_path)?;

        let target_dir = normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let mut raw_entries: Vec<(String, bool, u64, Option<SystemTime>)> = Vec::new();
        // Parallel to `raw_entries`: whether the header name spells `.` segments (#3078).
        let mut dotted_flags: Vec<bool> = Vec::new();
        for result in archive {
            let header = result.map_err(|e| classify(e, archive_path))?;
            let raw_name = header.filename.to_string_lossy();
            let path = normalize_path(&raw_name);
            if path.is_empty() {
                continue;
            }
            if !target_prefix.is_empty() && !path.starts_with(&target_prefix) {
                continue;
            }
            dotted_flags.push(spells_dot_segments(&raw_name));
            raw_entries.push((
                path,
                header.is_directory(),
                header.unpacked_size,
                dos_bits_to_system_time(header.file_time),
            ));
        }
        drop(unrar);
        ensure_not_truncated(archive_path, cancel)?;

        // Plain spellings before dot spellings (stable), so the first-wins fold below keeps the
        // entry whose spelling equals the request (#3078).
        let mut order: Vec<usize> = (0..raw_entries.len()).collect();
        order.sort_by_key(|&i| dotted_flags[i]);
        let mut slots: Vec<_> = raw_entries.into_iter().map(Some).collect();
        let raw_entries: Vec<_> = order.into_iter().filter_map(|i| slots[i].take()).collect();

        let mut entries = raw_entries
            .into_iter()
            .filter_map(|(full_path, is_dir_entry, size, last_modified)| {
                let relative_path = &full_path[target_prefix.len()..];
                if relative_path.is_empty() {
                    return None;
                }

                if let Some(idx) = relative_path.find('/') {
                    let entry_name = &relative_path[0..idx];
                    if entry_name.is_empty() {
                        None
                    } else {
                        Some(ArchiveEntry {
                            name: entry_name.to_string(),
                            path: format!("{}{}", target_prefix, entry_name),
                            is_dir: true,
                            size: 0,
                            compressed_size: 0,
                            last_modified: None, // implicit directory: time unknown
                        })
                    }
                } else {
                    Some(ArchiveEntry {
                        name: relative_path.to_string(),
                        path: full_path,
                        is_dir: is_dir_entry,
                        size,
                        compressed_size: 0,
                        last_modified, // direct entry: use the header's time
                    })
                }
            })
            // Deduplicate: fill in the implicit entry with the explicit directory's last_modified
            .fold(
                (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
                |(mut seen, mut acc), entry| {
                    if let Some(&pos) = seen.get(&entry.name) {
                        if acc[pos].last_modified.is_none() && entry.last_modified.is_some() {
                            acc[pos].last_modified = entry.last_modified;
                        }
                    } else {
                        seen.insert(entry.name.clone(), acc.len());
                        acc.push(entry);
                    }
                    (seen, acc)
                },
            )
            .1;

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
        // `ArchiveProvider::exists`).
        let path_str = normalize_path(&entry_path.to_string_lossy());
        if path_str.is_empty() {
            return Ok(true);
        }

        let (unrar, archive) = self.open_for_listing(archive_path)?;

        let dir_prefix = format!("{}/", path_str);

        for result in archive {
            let header = result.map_err(|e| classify(e, archive_path))?;
            let name = normalize_path(&header.filename.to_string_lossy());
            if name == path_str || name.starts_with(&dir_prefix) {
                return Ok(true);
            }
        }

        drop(unrar);
        // Before answering "certainly not there", rule out the possibility that it was there after
        // a cut (#2150).
        ensure_not_truncated(archive_path, cancel)?;
        Ok(false)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, None, cancel)
    }

    /// **Extracting only the head is not supported** (#1091). unrar returns the extraction result
    /// only all at once as a `Vec<u8>`, and does not expose a way to abort midway from the data
    /// callback.
    ///
    /// Instead, it is cut off in advance by the extracted size declared in the header. For RAR
    /// this is a sound limit: libunrar clamps output beyond the declared size (`DestUnpSize`) in
    /// `Unpack::UnpWriteData` (`vendor/unrar/unpack50.cpp` bundled with `unrar_sys`), so **the
    /// number of bytes actually emitted never exceeds the declared value**. This differs from
    /// zip, where "it reads to the end even if the declaration is false".
    ///
    /// An entry over the limit becomes an error (the caller falls back).
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, Some(limit), cancel)
    }

    /// Scans the archive in one pass and reads only the entries that are needed (#2640).
    ///
    /// The default implementation (repeating `read_entry_bounded`) is O(N²) for a solid RAR.
    /// libunrar handles `RAR_SKIP` of a solid archive by extracting without output (`ProcessFile`
    /// in the vendored `dll.cpp`), so each read would re-extract from the start. Here the needed
    /// entries are `read` and the others are `skip`ped, and the archive is normally opened just
    /// once.
    ///
    /// **The handling of the limit is the same as `read_entry_bounded`**: an entry whose declared
    /// extracted size exceeds `limit` is not `read`; [`AppError::ArchiveEntryTooLarge`] is
    /// delivered and it is `skip`ped. A solid `skip` extracts but does not accumulate the output,
    /// so memory stays within the limit.
    ///
    /// The failure rules match 7z. A failure of the whole archive (cannot open, header cannot be
    /// read, key, I/O, cancellation, a `skip` failure) is delivered to all undelivered indices.
    /// **A corruption of one entry's body (`ArchiveError`) is delivered only to that request**,
    /// and the archive is reopened to continue with the rest — the crate's `read` consumes the
    /// cursor along with it when it fails, so the same scan cannot continue. Each reopening
    /// settles at least one entry, so the number of times is bounded by the number of requests.
    /// In a solid archive, everything after the broken entry is delivered to all, because the
    /// reopened scan's `skip` fails on that corruption (a non-solid `skip` only seeks and does
    /// not read the body).
    ///
    /// **`on_entry` is called while holding the [`UNRAR`] lock** (to deliver while the archive is
    /// open). Re-entering a rar operation from the callback deadlocks (a `Mutex` is not
    /// reentrant), and heavy work would make even unrelated rar operations wait. Only note the
    /// delivered value.
    fn read_entries_bounded(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        self.read_wanted_entries(archive_path, entry_paths, limit, cancel, on_entry);
    }
}

impl RarArchiveProvider {
    /// Picks, for each of `names` (normalized), the raw header name a read should take: a plain
    /// spelling wins over a dot spelling (`./a`), and the first of each kind wins otherwise
    /// (#3078, PR #3195). A name with no entry is absent from the result.
    ///
    /// It walks the headers in listing mode, which never extracts a body, so deciding the
    /// spelling costs no decompression even in a solid archive.
    fn resolve_spellings<'n>(
        &self,
        archive_path: &Path,
        names: impl IntoIterator<Item = &'n String>,
    ) -> Result<HashMap<String, String>, AppError> {
        let names: std::collections::HashSet<&str> =
            names.into_iter().map(String::as_str).collect();
        // Normalized name -> (raw name, whether it is a dot spelling).
        let mut picks: HashMap<String, (String, bool)> = HashMap::new();
        let (unrar, archive) = self.open_for_listing(archive_path)?;
        for result in archive {
            let header = result.map_err(|e| classify(e, archive_path))?;
            let raw_name = header.filename.to_string_lossy().into_owned();
            let name = normalize_path(&raw_name);
            if name.is_empty() || !names.contains(name.as_str()) {
                continue;
            }
            let dotted = spells_dot_segments(&raw_name);
            let replace = match picks.get(&name) {
                None => true,
                Some((_, picked_dotted)) => *picked_dotted && !dotted,
            };
            if replace {
                picks.insert(name, (raw_name, dotted));
                // Once every name has a plain pick nothing later can change the answer, so stop:
                // a broken header further on must not fail a read that has its entry (PR #3195
                // P3).
                if picks.len() == names.len() && picks.values().all(|(_, dotted)| !dotted) {
                    break;
                }
            }
        }
        drop(unrar);
        Ok(picks
            .into_iter()
            .map(|(name, (raw_name, _))| (name, raw_name))
            .collect())
    }

    /// Reads the entry's contents. If `limit` is `Some`, an entry whose declared extracted size
    /// exceeds the limit is made an error without being read.
    fn read_entry_limited(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: Option<u64>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let path_str = normalize_path(&entry_path.to_string_lossy());

        // An entry spelled exactly like the request wins over one that matches only after `.`
        // segments are dropped (#3078, PR #3195). The first pass takes only a plain spelling. At
        // the first dot spelling it stops **without skipping it** — a solid skip extracts the
        // body — and the header-only listing decides which spelling to read
        // (`resolve_spellings`); the second pass then matches that raw name exactly, so the size
        // check still runs on the target's header before any extraction.
        let mut target: Option<Option<String>> = None;
        loop {
            let (unrar, mut cursor) = self.open_for_processing(archive_path)?;
            let mut needs_resolve = false;

            loop {
                let header = cursor
                    .read_header()
                    .map_err(|e| classify(e, archive_path))?;

                match header {
                    None => break,
                    Some(header) => {
                        let raw_name = header.entry().filename.to_string_lossy().into_owned();
                        let name = normalize_path(&raw_name);
                        // A bare `./` header normalizes to the root, which is never an entry to
                        // read.
                        if !name.is_empty() && name == path_str {
                            let take = match &target {
                                None => !spells_dot_segments(&raw_name),
                                Some(resolved) => resolved.as_deref() == Some(raw_name.as_str()),
                            };
                            if !take && target.is_none() {
                                needs_resolve = true;
                                drop(header);
                                break;
                            }
                            if take {
                                let unpacked_size = header.entry().unpacked_size;
                                if let Some(limit) = limit
                                    && unpacked_size > limit
                                {
                                    // "Over the limit" is conveyed by type (#1094). Mixed into a
                                    // generic `ArchiveError`, the caller could not tell the
                                    // excess from corruption and so on, and could not convert it
                                    // into wording per use.
                                    log::debug!(
                                        "rar entry {path_str} unpacks to {unpacked_size} bytes, over the {limit} byte limit; \
                                         the unrar crate cannot yield only the first bytes"
                                    );
                                    return Err(AppError::ArchiveEntryTooLarge(path_str));
                                }
                                let (data, _) =
                                    header.read().map_err(|e| classify(e, archive_path))?;
                                return Ok(data);
                            }
                        }
                        cursor = skip_entry(header).map_err(|e| classify(e, archive_path))?;
                    }
                }
            }

            drop(unrar);
            if needs_resolve {
                let mut resolved = self.resolve_spellings(archive_path, [&path_str])?;
                target = Some(resolved.remove(&path_str));
                continue;
            }
            ensure_not_truncated(archive_path, cancel)?;
            return Err(AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-entry-not-found",
                vec![("path", path_str.to_string())],
            )));
        }
    }

    /// The substance of [`ArchiveProvider::read_entries_bounded`] (#2640). The rules are in its
    /// doc.
    ///
    /// If the archive has several entries with the same name, an entry spelled exactly like the
    /// request wins over one that matches only after `.` segments are dropped, and among entries
    /// of the same kind the first wins (the same as `read_entry_limited`; #3078). If there are
    /// several requests for the same path, the same contents are delivered to every index.
    fn read_wanted_entries(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        use std::sync::atomic::Ordering;

        if entry_paths.is_empty() {
            return;
        }
        let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        let mut delivered = vec![false; entry_paths.len()];
        let all: Vec<usize> = (0..entry_paths.len()).collect();

        // Normalized name -> request indices. A settled name is removed, so what remains are the
        // "names still being looked for".
        let mut wanted: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, entry_path) in entry_paths.iter().enumerate() {
            wanted
                .entry(normalize_path(&entry_path.to_string_lossy()))
                .or_default()
                .push(i);
        }

        // Until `resolved` is filled, only plain spellings are taken; the first dot spelling of a
        // wanted name stops the pass without skipping it (a solid skip extracts the body), and
        // the header-only listing then picks the raw name to read for every remaining request
        // (#3078, PR #3195). Afterwards a header is taken only when its raw name is that pick.
        let mut resolved: Option<HashMap<String, String>> = None;
        let mut needs_resolve = false;

        loop {
            if is_cancelled() {
                fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
                return;
            }
            let (unrar, mut cursor) = match self.open_for_processing(archive_path) {
                Ok(opened) => opened,
                Err(e) => {
                    fail_undelivered(on_entry, &mut delivered, &all, e);
                    return;
                }
            };

            // `false` when the scan has finished, `true` when reopening because of one entry's
            // corruption. At every `break` the archive (`cursor`) has already been closed — so
            // that it closes before the lock (`unrar`).
            let reopen = loop {
                if wanted.is_empty() {
                    drop(cursor);
                    break false;
                }
                if is_cancelled() {
                    drop(cursor);
                    drop(unrar);
                    fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
                    return;
                }
                let header = match cursor.read_header() {
                    Ok(Some(header)) => header,
                    Ok(None) => break false,
                    Err(e) => {
                        drop(unrar);
                        let error = classify(e, archive_path);
                        fail_undelivered(on_entry, &mut delivered, &all, error);
                        return;
                    }
                };
                let raw_name = header.entry().filename.to_string_lossy().into_owned();
                let name = normalize_path(&raw_name);
                // A bare `./` header is the root, not an entry a request can name.
                let take = !name.is_empty()
                    && wanted.contains_key(&name)
                    && match &resolved {
                        None => !spells_dot_segments(&raw_name),
                        Some(picks) => picks.get(&name) == Some(&raw_name),
                    };
                if !take && resolved.is_none() && wanted.contains_key(&name) && !name.is_empty() {
                    needs_resolve = true;
                    drop(header);
                    break true;
                }
                let found = if take { wanted.remove(&name) } else { None };
                let Some(indices) = found else {
                    match skip_entry(header) {
                        Ok(next) => cursor = next,
                        Err(e) => {
                            drop(unrar);
                            let error = classify(e, archive_path);
                            fail_undelivered(on_entry, &mut delivered, &all, error);
                            return;
                        }
                    }
                    continue;
                };

                let unpacked_size = header.entry().unpacked_size;
                if unpacked_size > limit {
                    log::debug!(
                        "rar entry {name} unpacks to {unpacked_size} bytes, over the {limit} byte limit; \
                         the unrar crate cannot yield only the first bytes"
                    );
                    for &i in &indices {
                        on_entry(i, Err(AppError::ArchiveEntryTooLarge(name.clone())));
                        delivered[i] = true;
                    }
                    // If there are no remaining requests, do not skip. A solid skip extracts the
                    // body, so we would wait for the whole extraction for the sake of one huge
                    // over-the-limit entry, holding `UNRAR` meanwhile (the single-entry
                    // `read_entry_limited` returned immediately on the header check; PR#2736 P2).
                    if wanted.is_empty() {
                        drop(header);
                        break false;
                    }
                    match skip_entry(header) {
                        Ok(next) => cursor = next,
                        Err(e) => {
                            drop(unrar);
                            let error = classify(e, archive_path);
                            fail_undelivered(on_entry, &mut delivered, &all, error);
                            return;
                        }
                    }
                    continue;
                }

                match header.read() {
                    Ok((data, next)) => {
                        let (last, rest) = indices.split_last().expect("indices is never empty");
                        for &i in rest {
                            on_entry(i, Ok(data.clone()));
                            delivered[i] = true;
                        }
                        on_entry(*last, Ok(data));
                        delivered[*last] = true;
                        cursor = next;
                    }
                    Err(e) => {
                        let error = classify(e, archive_path);
                        // Confine only a body corruption to this request. A key or I/O failure
                        // is the same for other entries, so it goes to all.
                        if !matches!(error, AppError::ArchiveError(_)) {
                            drop(unrar);
                            fail_undelivered(on_entry, &mut delivered, &all, error);
                            return;
                        }
                        fail_undelivered(on_entry, &mut delivered, &indices, error);
                        // If the broken one was the last request, do not reopen (on a NAS, merely
                        // opening makes you wait).
                        break !wanted.is_empty();
                    }
                }
            };
            drop(unrar);

            if needs_resolve {
                needs_resolve = false;
                match self.resolve_spellings(archive_path, wanted.keys()) {
                    Ok(picks) => resolved = Some(picks),
                    Err(e) => {
                        fail_undelivered(on_entry, &mut delivered, &all, e);
                        return;
                    }
                }
            }
            if reopen {
                continue;
            }
            if wanted.is_empty() {
                return;
            }
            // Before answering "not found", rule out the possibility that it was there after a
            // cut (#2150).
            if let Err(e) = ensure_not_truncated(archive_path, cancel) {
                fail_undelivered(on_entry, &mut delivered, &all, e);
                return;
            }
            for (name, indices) in wanted {
                for i in indices {
                    on_entry(
                        i,
                        Err(AppError::ArchiveError(ErrorDetail::key_with(
                            "error-detail-archive-entry-not-found",
                            vec![("path", name.to_string())],
                        ))),
                    );
                }
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    /// RAR cannot "extract only the head", so an entry over the limit is made an **error without
    /// being read** (#1091). The caller receives it and falls back to the previous route.
    ///
    /// An entry within the limit can be read as before.
    #[test]
    fn bounded_read_rejects_entries_over_the_limit() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider::default();

        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("hello.txt"), 1 << 20, None)
            .expect("an entry within the limit should be readable");
        assert!(!whole.is_empty());

        assert!(
            provider
                .read_entry_bounded(&archive_path, Path::new("hello.txt"), 1, None)
                .is_err(),
            "an entry over the limit should be an error without being extracted"
        );
    }

    /// The MS-DOS time of RAR is interpreted as a local time (#1154).
    ///
    /// Unlike ZIP / CAB / LZH, the `file_time` of `unrar` (libunrar) is an MS-DOS bit string in
    /// which the **stored absolute time was converted to the local time of the running
    /// environment**, so the bit string itself depends on the time zone (`hello.txt` in
    /// `tests/fixtures/test.rar` is 09:00 in JST and 00:00 in UTC). By interpreting it as a local
    /// time, **the stored absolute time is restored in any time zone**.
    ///
    /// So the wall clock changes with the time zone and cannot be used for verification. Verify
    /// with the **absolute time** (#1171: it failed on CI (UTC) because the wall clock
    /// `1985-01-01 09:00:00` had been hardcoded).
    #[test]
    fn list_entries_restores_the_stored_instant_from_local_dos_time() {
        let entry = RarArchiveProvider::default()
            .list_entries(&fixture_path("test.rar"), None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "hello.txt")
            .expect("entry not found");

        let utc: chrono::DateTime<chrono::Utc> =
            entry.last_modified.expect("no modification time").into();
        assert_eq!(
            utc.format("%Y-%m-%d %H:%M:%S").to_string(),
            "1985-01-01 00:00:00"
        );
    }

    #[test]
    fn test_rar_provider_integration() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider::default();

        // list_entries
        let entries = provider
            .list_entries(&archive_path, None)
            .expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));
        assert!(
            entries
                .iter()
                .any(|e| e.name == "folder/inner.txt" && !e.is_dir)
        );

        // exists
        assert!(
            provider
                .exists(&archive_path, Path::new("hello.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder/inner.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&archive_path, Path::new("nonexistent"), None)
                .unwrap()
        );

        // list_directory (root)
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list root");
        assert!(root.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(root.iter().any(|e| e.name == "folder" && e.is_dir));
        assert_eq!(root.len(), 2);

        // list_directory (subfolder)
        let sub = provider
            .list_directory(&archive_path, Path::new("folder"), None)
            .expect("list folder");
        assert!(sub.iter().any(|e| e.name == "inner.txt" && !e.is_dir));
        assert_eq!(sub.len(), 1);

        // read_entry
        //
        // This block used to be wrapped in `feature = "file-viewer"`, but `read_entry` is also
        // used to take out nested archives, so it is always compiled (see the doc of
        // `ArchiveProvider::read_entry`). CI runs with the default features, so it would not be
        // verified if it stayed gated (#1230).
        let content = provider
            .read_entry(&archive_path, Path::new("hello.txt"), None)
            .expect("read hello.txt");
        assert_eq!(content, b"Hello World");

        let inner = provider
            .read_entry(&archive_path, Path::new("folder/inner.txt"), None)
            .expect("read folder/inner.txt");
        assert_eq!(inner, b"Inner");
    }

    #[test]
    fn test_rar_provider_last_modified_in_list_directory() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider::default();

        let entries = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list_directory failed");

        let dir_entry = entries.iter().find(|e| e.name == "folder").unwrap();
        assert!(
            dir_entry.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file_entry = entries.iter().find(|e| e.name == "hello.txt").unwrap();
        assert!(
            file_entry.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }

    #[test]
    fn test_rar_provider_implicit_directories() {
        let archive_path = fixture_path("implicit_dirs.rar");
        let provider = RarArchiveProvider::default();

        // exists
        assert!(
            provider
                .exists(&archive_path, Path::new("a"), None)
                .unwrap(),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b"), None)
                .unwrap(),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b/c.txt"), None)
                .unwrap()
        );

        // list_directory - root
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        // list_directory - a
        let a = provider
            .list_directory(&archive_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        // list_directory - a/b
        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    /// **The root answers "exists" without opening the archive** (the contract of
    /// `ArchiveProvider::exists`; review P2 of PR#2137). Even for an archive that cannot be
    /// opened, the root is `Ok(true)` and a child path is `Err`. It fails under a mutation that
    /// moves the root check back after `open_for_listing`.
    #[test]
    fn the_root_exists_without_opening_the_archive() {
        let provider = RarArchiveProvider::default();
        let missing = Path::new("C:/nonexistent/archive.rar");
        assert!(
            provider.exists(missing, Path::new(""), None).unwrap(),
            "the root should answer that it exists without opening"
        );
        assert!(
            provider
                .exists(missing, Path::new("hello.txt"), None)
                .is_err(),
            "a child path should try to open and fail"
        );
    }

    /// **An archive that cannot be opened is returned as `Io`, not `ArchiveError`** (#2141).
    /// `unrar` does not go through `ArchiveSource`, so there is no `SourceFailure` record, and
    /// `UnrarError::code` (`EOpen`) is the only clue. It fails under a mutation that returns
    /// `classify` to `ArchiveError(e.to_string())`. The 4 routes (`open_for_listing` ×3 and
    /// `open_for_processing`) are checked together.
    #[test]
    fn opening_a_missing_archive_is_reported_as_io() {
        let provider = RarArchiveProvider::default();
        let missing = Path::new("C:/nonexistent/archive.rar");
        let child = Path::new("hello.txt");
        let attempts: [(&str, Result<(), AppError>); 4] = [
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
        ];
        for (label, result) in attempts {
            let err = result.expect_err(&format!("{label}: succeeded on a nonexistent archive"));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error().is_none()),
                "{label}: returned something other than Io: {err:?}"
            );
        }
    }

    /// Control: **a file that is not a rar stays `ArchiveError`** (`BadArchive`). It fails under
    /// a mutation that makes every open failure `Io`.
    #[test]
    fn a_non_rar_file_is_still_an_archive_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_rar = dir.path().join("plain.rar");
        std::fs::write(&not_rar, b"this is not a rar archive").expect("write");

        let err = RarArchiveProvider::default()
            .exists(&not_rar, Path::new("hello.txt"), None)
            .expect_err("succeeded on a file that is not a rar");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "returned something other than ArchiveError: {err:?}"
        );
    }

    /// **A failure of another thread's rar operation does not mix into this one's "not a rar"**
    /// (#2451). libunrar's error state is one per process, and the thread that opened a file
    /// that is not a rar reads, as its own result, the `RARX_BADPWD` raised by a thread scanning
    /// a wrong-key archive. Without the lock, a few tens of 2000 times returned
    /// `ArchivePasswordIncorrect` (the cause of `a_non_rar_file_is_still_an_archive_error`
    /// occasionally failing in the full `--lib`). It fails under a mutation that removes
    /// [`UNRAR`].
    ///
    /// The count is **decided by the wrong-key side**, not by this side. If this side's count
    /// were fixed, then without the lock the wrong-key side could finish before it started
    /// running and they would not overlap. If this side keeps opening until the wrong-key side
    /// has finished running, the overlap is guaranteed regardless of the lock.
    #[test]
    fn a_concurrent_wrong_password_does_not_leak_into_another_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_rar = dir.path().join("plain.rar");
        std::fs::write(&not_rar, b"this is not a rar archive").expect("write");

        let hammers: Vec<_> = (0..2)
            .map(|_| {
                std::thread::spawn(|| {
                    let encrypted = fixture_path("rar5_encrypted_headers.rar");
                    let provider = provider_with_key(&encrypted, "wrong");
                    // Premise: the hammering side is on the route that raises `RARX_BADPWD` (if
                    // it were not, it would dirty nothing and stay green even without the lock).
                    for _ in 0..100 {
                        assert!(
                            matches!(
                                provider.list_entries(&encrypted, None),
                                Err(AppError::ArchivePasswordIncorrect(_))
                            ),
                            "the wrong-key scan did not go through the BadPassword route"
                        );
                    }
                })
            })
            .collect();

        let provider = RarArchiveProvider::default();
        let mut opens = 0;
        let mut leaked = Vec::new();
        while opens == 0 || !hammers.iter().all(|h| h.is_finished()) {
            opens += 1;
            match provider.exists(&not_rar, Path::new("hello.txt"), None) {
                Err(AppError::ArchiveError(_)) => {}
                other => leaked.push(other.expect_err("succeeded on a file that is not a rar")),
            }
        }
        for hammer in hammers {
            hammer.join().expect("hammer thread");
        }
        assert!(
            leaked.is_empty(),
            "{} of {opens} were something other than ArchiveError: {:?}",
            leaked.len(),
            leaked.first()
        );
    }

    /// Control: **hitting a broken header during the scan gives `ArchiveError`** (`BadData@Read`).
    /// If the fixture is cut in the middle, it gets through the open and fails at the 2nd
    /// header. It fails under a mutation that makes the scan side's `map_err` always `Io`.
    #[test]
    fn a_damaged_header_while_walking_is_an_archive_error() {
        let whole = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let dir = tempfile::tempdir().expect("tempdir");
        let truncated = dir.path().join("truncated.rar");
        std::fs::write(&truncated, &whole[..whole.len() / 2]).expect("write");

        let provider = RarArchiveProvider::default();
        let err = provider
            .list_entries(&truncated, None)
            .expect_err("the scan of a cut archive succeeded");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "returned something other than ArchiveError: {err:?}"
        );
        // Premise: the open is getting through (if it could not open, the assert above would
        // fail for a different reason with `Io`).
        assert!(
            provider
                .exists(&truncated, Path::new("hello.txt"), None)
                .expect("readable up to the first entry"),
            "the first entry hello.txt is there before the cut"
        );
    }

    /// Pins the sorting of `classify` over every `Code` variant. `EClose` and the like cannot be
    /// made with a real file (the reader cannot be swapped), so this is the only observation
    /// point. **`ERead` is on the `ArchiveError` side because the archive side (`RARX_FATAL`) is
    /// mixed in** (review P2 of PR#2148). It fails under a mutation that adds `ERead` to `Io`.
    ///
    /// The two for keys (`MissingPassword` / `BadPassword`) are a third class (#2151). `when` is
    /// not looked at — header encryption raises the same code at `@Read` and file encryption at
    /// `@Process`, so it also pins that all 3 `When` kinds give the same answer.
    #[test]
    fn classify_maps_file_side_codes_to_io_password_codes_to_password_and_the_rest_to_archive_error()
     {
        use unrar::error::When;
        let io_side = [Code::EOpen, Code::EClose, Code::EWrite, Code::ECreate];
        let password_side = [
            (Code::MissingPassword, "required"),
            (Code::BadPassword, "incorrect"),
        ];
        let archive_side = [
            Code::ERead,
            Code::Success,
            Code::EndArchive,
            Code::NoMemory,
            Code::BadData,
            Code::BadArchive,
            Code::UnknownFormat,
            Code::SmallBuf,
            Code::Unknown,
            Code::EReference,
        ];
        let archive_path = Path::new(r"C:\data\secret.rar");
        for when in [When::Open, When::Read, When::Process] {
            for code in io_side {
                let err = classify(UnrarError::from(code, when), archive_path);
                assert!(matches!(err, AppError::Io(_)), "{code:?}@{when:?}: {err:?}");
            }
            for (code, expected) in password_side {
                let err = classify(UnrarError::from(code, when), archive_path);
                let actual = match &err {
                    AppError::ArchivePasswordRequired(name) if name == "secret.rar" => "required",
                    AppError::ArchivePasswordIncorrect(name) if name == "secret.rar" => "incorrect",
                    _ => "other",
                };
                assert_eq!(actual, expected, "{code:?}@{when:?}: {err:?}");
            }
            for code in archive_side {
                let err = classify(UnrarError::from(code, when), archive_path);
                assert!(
                    matches!(err, AppError::ArchiveError(_)),
                    "{code:?}@{when:?}: {err:?}"
                );
            }
        }
    }

    // ---- #2151: keys for encrypted archives ----
    //
    // The fixtures are copies of `data/` bundled with the `unrar` 0.5.8 crate (because they
    // cannot be made in an environment without WinRAR; the same source as `rar5_single.rar` of
    // #2150). Both have one `.gitignore` (18 B, `target\nCargo.lock\n`):
    //
    // - `rar5_encrypted_headers.rar` = `comment-hpw-password.rar` (RAR5, `-hp`, key `password`).
    //   The headers are encrypted too, so without the key it cannot even be listed.
    // - `rar4_encrypted_files.rar` = `crypted.rar` (RAR4, `-p`, key `unrar`). The headers are
    //   plaintext so listing works, and the key is needed only when reading the body.

    const RAR5_HEADERS_KEY: &str = "password";
    const RAR4_FILES_KEY: &str = "unrar";
    const ENCRYPTED_ENTRY: &str = ".gitignore";
    const ENCRYPTED_ENTRY_BODY: &[u8] = b"target\nCargo.lock\n";

    fn provider_with_key(archive_path: &Path, key: &str) -> RarArchiveProvider {
        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.to_path_buf()),
            Some(key.to_string()),
        );
        RarArchiveProvider::new(store)
    }

    /// **A header-encrypted rar is returned as "a key is needed".**
    ///
    /// Like 7z's `-mhe=on`, it is a form that cannot even be listed. If it stayed mixed into
    /// `ArchiveError` (as `classify` of #2141 did), the merge point that failed to open
    /// `archive://` could not put it on the asking route, and it would end with "Archive error:
    /// Password for encrypted archive not specified". The root's `exists` answers "exists"
    /// without opening the archive, and a child path comes up as "unknown" = `Err` (#2127;
    /// folding it into `Ok(false)` here would make `resolve` flatten it into `PathNotFound`).
    #[test]
    fn a_header_encrypted_rar_reports_that_a_password_is_required() {
        let archive_path = fixture_path("rar5_encrypted_headers.rar");
        let provider = RarArchiveProvider::default();

        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("could list without a key");
        assert!(
            matches!(&err, AppError::ArchivePasswordRequired(name) if name == "rar5_encrypted_headers.rar"),
            "returned something other than ArchivePasswordRequired: {err:?}"
        );
        assert!(matches!(
            provider.list_directory(&archive_path, Path::new(""), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        assert!(
            provider.exists(&archive_path, Path::new(""), None).unwrap(),
            "if the root answers \"does not exist\", it collapses into PathNotFound before the key is asked"
        );
        assert!(matches!(
            provider.exists(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
        assert!(matches!(
            provider.read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **If there is a stored key, both the listing and the contents can be read.** The key is
    /// passed with `Archive::with_password` (`RARSetPassword`). If only the classification were
    /// fixed and the hand-over forgotten, it would ask but have no way to pass the key, and
    /// repeat the same failure (the reason the Issue said "put the classification and the
    /// hand-over in together").
    ///
    /// A stored key is per archive — another archive's key is not used.
    #[test]
    fn a_stored_password_opens_a_header_encrypted_rar() {
        let archive_path = fixture_path("rar5_encrypted_headers.rar");
        let provider = provider_with_key(&archive_path, RAR5_HEADERS_KEY);

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("should list with the stored key");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![ENCRYPTED_ENTRY]
        );
        assert!(
            provider
                .exists(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .unwrap()
        );
        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .expect("should read with the stored key"),
            ENCRYPTED_ENTRY_BODY
        );

        // Even in the same key store, it does not apply to another archive with no stored key.
        let other = fixture_path("rar4_encrypted_files.rar");
        assert!(matches!(
            provider.read_entry(&other, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **A wrong key is returned as "incorrect".** RAR5 has a password check value, so libunrar
    /// distinguishes it with `ERAR_BAD_PASSWORD`. The caller uses this to vary the wording, and
    /// discards the stored key before asking again (`open_archive_password`).
    #[test]
    fn a_wrong_stored_password_reports_that_it_is_incorrect() {
        let archive_path = fixture_path("rar5_encrypted_headers.rar");
        let provider = provider_with_key(&archive_path, "wrong");

        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("could list with a wrong key");
        assert!(
            matches!(&err, AppError::ArchivePasswordIncorrect(name) if name == "rar5_encrypted_headers.rar"),
            "returned something other than ArchivePasswordIncorrect: {err:?}"
        );
        assert!(matches!(
            provider.read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordIncorrect(_))
        ));
    }

    /// **If the headers are plaintext, the listing appears even without a key.** Only reading the
    /// body becomes "a key is needed", and it can be read once a key is stored (the key reaches
    /// the extraction-mode entry `open_for_processing` too).
    ///
    /// A boundary so as not to generalize into "a rar shows nothing without a key". In this form
    /// the listing goes through, so it never reaches the merge point that asks for the key, and
    /// since rar is not extracted there is no route to put a key in (stated in the docs).
    #[test]
    fn a_file_only_encrypted_rar_still_lists_its_entries() {
        let archive_path = fixture_path("rar4_encrypted_files.rar");
        let provider = RarArchiveProvider::default();

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("plaintext headers should list without a key");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![ENCRYPTED_ENTRY]
        );
        assert!(
            provider
                .exists(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .unwrap()
        );
        assert!(matches!(
            provider.read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        let provider = provider_with_key(&archive_path, RAR4_FILES_KEY);
        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
                .expect("should read with the stored key"),
            ENCRYPTED_ENTRY_BODY
        );
    }

    /// **A failure of passing a wrong key to RAR4 file encryption stays on the archive side
    /// (`ArchiveError`).**
    ///
    /// RAR4 has no password check value, and a wrong key can only be a CRC mismatch of the
    /// decryption result = `ERAR_BAD_DATA`. It cannot be told apart from a broken archive, so it
    /// is not made "Incorrect password" — the rule of #1397, "blaming a broken archive with the
    /// correct key on the key never ends as long as the same key is entered". It fails under a
    /// change that reads `BadData` as `ArchivePasswordIncorrect`.
    #[test]
    fn a_wrong_key_on_a_rar4_file_only_archive_reads_as_damage() {
        let archive_path = fixture_path("rar4_encrypted_files.rar");
        let provider = provider_with_key(&archive_path, "wrong");

        let err = provider
            .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
            .expect_err("could read with a wrong key");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "a RAR4 wrong key cannot be told apart from damage, so it stays ArchiveError: {err:?}"
        );
    }

    /// **A key containing a character the ACP cannot represent is returned as "incorrect", and
    /// the UI can discard the stored key and ask again** (review P2 of PR#2176).
    ///
    /// `RARSetPassword(char*)` is read as `CP_ACP` on the libunrar side, so a character that is
    /// not in the ACP, such as emoji, cannot be passed. Falling to a similar character by
    /// best-fit would silently become a different key. If it were `ArchiveError`, it would not
    /// ride on the UI's discard route (`open_archive_password` discards only on
    /// `ArchivePasswordIncorrect`), and the mistyped value would stick to that archive for the
    /// whole session and the correct key could not be entered again.
    ///
    /// The material is **RAR4 file encryption** — with RAR5 header encryption, even a mutation
    /// that passes UTF-8 as is would become libunrar's `BadPassword` → `Incorrect` and could not
    /// be told apart. In RAR4 a wrong key is `BadData` (`ArchiveError`), so it returns
    /// `Incorrect` only when stopped at the conversion step. In an environment where the ACP is
    /// UTF-8 (65001) there is no character that cannot be represented, so this boundary does not
    /// appear (the unit test of `encode` pins the conversion itself).
    #[test]
    fn a_key_the_system_code_page_cannot_carry_is_reported_as_incorrect_so_the_ui_discards_it() {
        let acp = unsafe { windows::Win32::Globalization::GetACP() };
        if acp == crate::infrastructure::code_page::CP_UTF8 {
            return;
        }
        let archive_path = fixture_path("rar4_encrypted_files.rar");
        let provider = provider_with_key(&archive_path, "pass\u{1F511}word");

        let err = provider
            .read_entry(&archive_path, Path::new(ENCRYPTED_ENTRY), None)
            .expect_err("could read with an unrepresentable key");
        assert!(
            matches!(&err, AppError::ArchivePasswordIncorrect(name) if name == "rar4_encrypted_files.rar"),
            "returned something other than ArchivePasswordIncorrect: {err:?}"
        );
        // Header encryption also stops at the same step (the listing entry).
        let header_encrypted = fixture_path("rar5_encrypted_headers.rar");
        let provider = provider_with_key(&header_encrypted, "pass\u{1F511}word");
        assert!(matches!(
            provider.list_entries(&header_encrypted, None),
            Err(AppError::ArchivePasswordIncorrect(_))
        ));
    }

    // ---- #2150: an archive cut in the middle of a body ----
    //
    // Block layout of `test.rar` (RAR4, 170 B):
    //   0x00 marker / 0x07 main / 0x14 hello.txt header (body 0x3d..0x48) / 0x48 folder /
    //   0x6e folder/inner.txt header (body 0x9e..0xa3) / 0xa3 ENDARC (..0xaa)
    // `rar5_single.rar` (RAR5, 100 B; a copy of `data/solid.rar` bundled with the unrar 0.5.8
    // crate):
    //   0x00 marker / 0x08 main / 0x17 .gitignore header (body 0x3c..0x5c) / 0x5c ENDARC (..0x64)

    fn truncated_copy(dir: &Path, name: &str, len: usize) -> PathBuf {
        let whole = std::fs::read(fixture_path(name)).expect("fixture");
        let path = dir.join(format!("{}-{len}.rar", name.trim_end_matches(".rar")));
        std::fs::write(&path, &whole[..len]).expect("write");
        path
    }

    fn layout_of(bytes: &[u8]) -> Layout {
        walk_blocks(&mut std::io::Cursor::new(bytes), bytes.len() as u64).expect("walk")
    }

    /// `walk_blocks` reproduces, for RAR4, the same rule as libunrar's `UnexpEndArcMsg`
    /// (`NextBlockPos > ArcSize`). A cut in the middle of a body (0x42), in the middle of a
    /// header (0x55), with the body missing (0x9e), or in the middle of ENDARC (0xa6) is
    /// `Truncated`, and exactly on a block boundary (0x48 / 0xa3) is `Complete`, as in libunrar.
    /// It fails under a mutation that makes the boundary check `>=` and one that requires ENDARC.
    #[test]
    fn walk_blocks_reproduces_unrar_end_of_archive_rule_for_rar4() {
        let whole = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let truncated = |pos, end| Layout::Truncated {
            block_pos: pos,
            block_end: end,
        };
        let table = [
            (0x42, truncated(0x14, 0x48)),
            (0x48, Layout::Complete),
            (0x55, truncated(0x48, 0x6e)),
            (0x9e, truncated(0x6e, 0xa3)),
            (0xa0, truncated(0x6e, 0xa3)),
            (0xa3, Layout::Complete),
            (0xa6, truncated(0xa3, 0xaa)),
            (whole.len(), Layout::Complete),
        ];
        for (len, expected) in table {
            assert_eq!(layout_of(&whole[..len]), expected, "cut at {len:#x}");
        }
    }

    /// The same rule for RAR5. It fails under a mutation that does not read `vint DataSize` (a
    /// missing body at 0x3c becomes `Complete`) and one that makes fewer than 7 leading bytes
    /// `Complete` (a cut in the middle of ENDARC at 0x60).
    #[test]
    fn walk_blocks_reproduces_unrar_end_of_archive_rule_for_rar5() {
        let whole = std::fs::read(fixture_path("rar5_single.rar")).expect("fixture");
        let truncated = |pos, end| Layout::Truncated {
            block_pos: pos,
            block_end: end,
        };
        let table = [
            (0x25, truncated(0x17, 0x5c)),
            (0x3c, truncated(0x17, 0x5c)),
            (0x50, truncated(0x17, 0x5c)),
            (0x5c, Layout::Complete),
            (0x60, truncated(0x5c, 0x63)),
            (whole.len(), Layout::Complete),
        ];
        for (len, expected) in table {
            assert_eq!(layout_of(&whole[..len]), expected, "cut at {len:#x}");
        }
    }

    /// RAR4's `LHD_LARGE` puts the upper 32 bits of the body size after the attributes. Under a
    /// mutation that ignores the upper bits, `block_end` becomes smaller by `1 << 32` and it
    /// fails.
    #[test]
    fn walk_blocks_counts_the_high_pack_size_of_large_rar4_entries() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        // main header: CRC / 0x73 / flags 0 / size 13 / 6 bytes
        bytes.extend_from_slice(&[0, 0, 0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0]);
        let file_pos = bytes.len() as u64;
        // file header: CRC / 0x74 / flags LHD_LARGE / size 41 / pack 11 / unp 11 / os / crc /
        // time / ver / method / name size 1 / attr / HIGH_PACK 1 / HIGH_UNP 0 / name "a"
        let mut header = vec![0, 0, 0x74, 0x00, 0x01, 41, 0];
        header.extend_from_slice(&11u32.to_le_bytes());
        header.extend_from_slice(&11u32.to_le_bytes());
        header.push(2);
        header.extend_from_slice(&[0; 4]);
        header.extend_from_slice(&[0; 4]);
        header.push(0x14);
        header.push(0x30);
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&[0; 4]);
        assert_eq!(header.len(), 32, "HIGH_PACK_SIZE is at offset 32");
        header.extend_from_slice(&1u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.push(b'a');
        assert_eq!(header.len(), 41);
        bytes.extend_from_slice(&header);

        assert_eq!(
            layout_of(&bytes),
            Layout::Truncated {
                block_pos: file_pos,
                block_end: file_pos + 41 + (1u64 << 32) + 11,
            }
        );
    }

    /// RAR4's `LONG_BLOCK` (0x8000) is added as a body size only for kinds that fall to
    /// libunrar's `default` branch. The main header's offset 7 is `PosAV`, so under a mutation
    /// that reads it as a body size, an archive that has nothing past ENDARC becomes `Truncated`
    /// and fails (pinning that an archive libunrar accepts is not made a false positive).
    #[test]
    fn walk_blocks_ignores_long_block_on_headers_unrar_handles_specially() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        // main header: CRC / 0x73 / flags LONG_BLOCK / size 13 / HighPosAV / PosAV = 0xffffffff
        bytes.extend_from_slice(&[0, 0, 0x73, 0x00, 0x80, 13, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        // ENDARC: CRC / 0x7b / flags LONG_BLOCK / size 7
        bytes.extend_from_slice(&[0, 0, 0x7b, 0x00, 0x80, 7, 0]);
        assert_eq!(layout_of(&bytes), Layout::Complete);
    }

    /// An encrypted header (`MHD_PASSWORD` of the RAR4 main header, RAR5's encrypted header
    /// type 4) makes the following headers unreadable, so it is not judged. Under a mutation
    /// that ignores the encryption and reads on, the following ciphertext could be interpreted
    /// as a header and return `Truncated`, so it fails.
    #[test]
    fn walk_blocks_does_not_judge_encrypted_headers() {
        let mut rar4 = Vec::new();
        rar4.extend_from_slice(&RAR4_MARKER);
        rar4.extend_from_slice(&[0, 0, 0x73, 0x80, 0x00, 13, 0, 0, 0, 0, 0, 0, 0]);
        rar4.extend_from_slice(&[0xff; 24]); // stand-in for the encrypted headers
        assert_eq!(
            layout_of(&rar4),
            Layout::Unverifiable("rar4 encrypted headers")
        );

        let mut rar5 = Vec::new();
        rar5.extend_from_slice(&RAR5_MARKER);
        // CRC / size 4 / type 4 (crypt) / flags 0 / version 0 / enc flags 0, then ciphertext
        rar5.extend_from_slice(&[0, 0, 0, 0, 4, 4, 0, 0, 0]);
        rar5.extend_from_slice(&[0xff; 24]);
        assert_eq!(
            layout_of(&rar5),
            Layout::Unverifiable("rar5 encrypted headers")
        );

        assert_eq!(
            layout_of(b"this is not a rar archive"),
            Layout::Unverifiable("unknown signature")
        );
    }

    /// **An archive cut in the middle of a body does not make a partial listing `Ok`** (#2150).
    /// libunrar ends an archive that stops in the middle of `hello.txt`'s body normally with
    /// `ERAR_END_ARCHIVE`, so `folder/inner.txt` after the cut had turned into `Ok(false)`
    /// ("certainly not there"). If any one call of `ensure_not_truncated` is removed, that route
    /// fails. On the found side, `exists("hello.txt")` stays `Ok(true)` without reopening the
    /// archive.
    #[test]
    fn a_body_truncated_rar_is_an_archive_error_not_a_partial_listing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let truncated = truncated_copy(dir.path(), "test.rar", 0x42);
        let provider = RarArchiveProvider::default();

        let err = provider
            .list_entries(&truncated, None)
            .expect_err("list_entries: a partial listing was returned as Ok");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = provider
            .list_directory(&truncated, Path::new(""), None)
            .expect_err("list_directory: a partial listing was returned as Ok");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = provider
            .exists(&truncated, Path::new("folder/inner.txt"), None)
            .expect_err("exists: an entry after the cut became Ok(false)");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = provider
            .read_entry(&truncated, Path::new("folder/inner.txt"), None)
            .expect_err("read_entry: succeeded on an entry after the cut");
        assert!(
            matches!(&err, AppError::ArchiveError(m) if m.to_string().contains("archive is truncated")),
            "should say truncated, not not found: {err:?}"
        );

        assert!(
            provider
                .exists(&truncated, Path::new("hello.txt"), None)
                .expect("an entry before the cut exists"),
            "hello.txt's header is there before the cut"
        );
    }

    /// The same for RAR5. An archive cut in the middle of a file header (0x25) or in the middle
    /// of ENDARC (0x60) ends normally in libunrar without even a `BadData` (`ReadHeader50`
    /// returns with `UnexpEndArcMsg` before the CRC), so this is the only observation point.
    #[test]
    fn a_body_truncated_rar5_is_an_archive_error() {
        let provider = RarArchiveProvider::default();
        let whole = provider
            .list_entries(&fixture_path("rar5_single.rar"), None)
            .expect("an undamaged RAR5 can be read");
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].name, ".gitignore");

        let dir = tempfile::tempdir().expect("tempdir");
        for len in [0x25, 0x50, 0x60] {
            let truncated = truncated_copy(dir.path(), "rar5_single.rar", len);
            let err = provider
                .list_entries(&truncated, None)
                .err()
                .unwrap_or_else(|| {
                    panic!("cut at {len:#x}: list_entries returned a partial listing as Ok")
                });
            assert!(
                matches!(err, AppError::ArchiveError(_)),
                "cut at {len:#x}: {err:?}"
            );
            let err = provider
                .exists(&truncated, Path::new("missing"), None)
                .err()
                .unwrap_or_else(|| panic!("cut at {len:#x}: exists returned Ok(false)"));
            assert!(
                matches!(err, AppError::ArchiveError(_)),
                "cut at {len:#x}: {err:?}"
            );
        }
    }

    /// **Pinning the limit**: an archive cut exactly on a block boundary (the form missing only
    /// ENDARC) is not distinguished by libunrar from a RAR 1.5 archive with no ENDARC, so we
    /// accept it too. It fails under a mutation that requires ENDARC.
    #[test]
    fn a_rar_cut_exactly_at_a_block_boundary_is_still_accepted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cut = truncated_copy(dir.path(), "test.rar", 0xa3);
        let provider = RarArchiveProvider::default();
        let entries = provider
            .list_entries(&cut, None)
            .expect("an archive cut exactly on a boundary can be read");
        assert_eq!(entries.len(), 3);
        assert!(
            !provider
                .exists(&cut, Path::new("nonexistent"), None)
                .expect("an archive cut exactly on a boundary can answer \"certainly not there\"")
        );
    }

    // ---- #2122: truncation detection (`ensure_not_truncated`) reads via `ArchiveSource` ----

    /// **It fails under a mutation that flattens a reader failure into `ArchiveError` or drops
    /// it to `Unverifiable`.** `ensure_not_truncated_in` wraps the `io::Error` of `walk_blocks`
    /// into `Io` as it is, so the `raw_os_error` of the last failure that `ArchiveSource` returns
    /// after using up its resumes comes out as it is. A mutation where the outer
    /// `ensure_not_truncated` goes back to a bare `File::open` is not caught here — what stops
    /// that is `tests/archive_source_open_scan_test.rs`.
    #[test]
    fn a_source_failure_during_the_truncation_check_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let code = ERROR_UNEXP_NET_ERR.0 as i32;
        let script = Script::new(bytes.clone());
        // More times than MAX_RETRIES (3) — even resuming again and again, it gives up in the end.
        for _ in 0..10 {
            script.schedule_read_failure(0, code);
        }
        let mut source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");

        let err = ensure_not_truncated_in(&mut source, bytes.len() as u64, Path::new("test.rar"))
            .expect_err("could judge though the reader keeps failing");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(code)),
            "returned with a class other than Io: {err:?}"
        );
    }

    /// **A transient failure can be judged normally by reopening and resuming.**
    ///
    /// `walk_blocks` seeks to block boundaries and reads only the small headers, so no read comes
    /// at a position in the middle of a body — schedule it on the first read (the signature check
    /// of the first 8 bytes, position 0).
    #[test]
    fn a_transient_source_failure_during_the_truncation_check_is_retried() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let code = ERROR_UNEXP_NET_ERR.0 as i32;
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(0, code);
        let opens = script.opens.clone();
        let mut source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");

        ensure_not_truncated_in(&mut source, bytes.len() as u64, Path::new("test.rar"))
            .expect("a transient failure should be judged by resuming");
        assert_eq!(opens.get(), 2, "should be the first open + 1 resume");
    }

    // ---- #2640: bulk read (read_entries_bounded) ----
    //
    // The solid, multi-entry fixtures cannot be made in an environment without WinRAR, so they
    // were taken from public test suites:
    //
    // - `rar5_solid_multi.rar` = libarchive's
    //   `libarchive/test/test_read_format_rar5_multiple_files_solid.rar.uu` uudecoded
    //   (BSD-2-Clause). RAR5, solid, 4 entries `test1.bin` to `test4.bin`, 4096 B each, with
    //   contents that differ from one another.
    // - `rar4_solid.rar` = rarfile's `test/files/rar3-solid.rar` (ISC). RAR4, solid, 2 entries
    //   `stest1.txt` / `stest2.txt`, 2048 B each. The 2nd entry's compressed body is 14 B and
    //   can be decoded only from the state after extracting the 1st.

    thread_local! {
        /// The number of times `open_for_processing` opened an archive on this thread (the
        /// observation point for being one pass).
        pub(super) static PROCESSING_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// The number of times the bulk read called `skip_entry` on this thread (in a solid
        /// archive this means extracting the body).
        pub(super) static SKIPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// **If there are no remaining requests, an over-the-limit entry is not skipped** (PR#2736
    /// P2). A solid skip extracts the body, so we would wait for the whole extraction for one huge
    /// entry. It skips only when requests remain after it (the solid dictionary has to advance).
    #[test]
    fn read_entries_bounded_does_not_skip_past_the_last_over_limit_entry() {
        let archive_path = fixture_path("rar5_solid_multi.rar");
        let provider = RarArchiveProvider::default();

        SKIPS.with(|n| n.set(0));
        let (results, _) = read_batch(&provider, &archive_path, &["test1.bin"], 4095, None);
        assert!(
            matches!(&results[0], Err(AppError::ArchiveEntryTooLarge(_))),
            "{:?}",
            results[0]
        );
        assert_eq!(
            SKIPS.with(|n| n.get()),
            0,
            "skipped after settling the last request"
        );

        SKIPS.with(|n| n.set(0));
        let (results, _) = read_batch(
            &provider,
            &archive_path,
            &["test1.bin", "test2.bin"],
            4095,
            None,
        );
        assert!(
            results
                .iter()
                .all(|r| matches!(r, Err(AppError::ArchiveEntryTooLarge(_))))
        );
        assert_eq!(
            SKIPS.with(|n| n.get()),
            1,
            "should skip only test1, which has a request remaining after it"
        );
    }

    type Delivered = Vec<Result<Vec<u8>, AppError>>;

    /// Calls `read_entries_bounded`, confirms it was delivered **exactly once to each index**,
    /// and returns the results in index order and the number of times the archive was opened.
    fn read_batch(
        provider: &RarArchiveProvider,
        archive_path: &Path,
        entries: &[&str],
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> (Delivered, usize) {
        let paths: Vec<&Path> = entries.iter().map(Path::new).collect();
        let mut slots: Vec<Option<Result<Vec<u8>, AppError>>> =
            (0..entries.len()).map(|_| None).collect();
        PROCESSING_OPENS.with(|n| n.set(0));
        provider.read_entries_bounded(archive_path, &paths, limit, cancel, &mut |i, r| {
            assert!(slots[i].is_none(), "delivered twice to index {i}");
            slots[i] = Some(r);
        });
        let opens = PROCESSING_OPENS.with(|n| n.get());
        let results = slots
            .into_iter()
            .enumerate()
            .map(|(i, r)| r.unwrap_or_else(|| panic!("not delivered to index {i}")))
            .collect();
        (results, opens)
    }

    /// **Reads the needed entries of a solid RAR5 by opening the archive just once.** Even if the
    /// request order is the reverse of the order in the archive, and even with the unneeded first
    /// entry (`test1.bin`) skipped, the values match those read one at a time.
    ///
    /// With the default implementation (one at a time) the number of opens would be the number of
    /// requests (3). The match of values breaks unless `skip` advances the solid extraction state
    /// (later bodies depend on the dictionary of earlier entries).
    #[test]
    fn read_entries_bounded_reads_a_solid_rar5_in_one_pass() {
        let archive_path = fixture_path("rar5_solid_multi.rar");
        let provider = RarArchiveProvider::default();
        let wanted = ["test4.bin", "test2.bin", "test3.bin"];

        let (results, opens) = read_batch(&provider, &archive_path, &wanted, 1 << 20, None);

        assert_eq!(opens, 1, "the archive is being reopened (not one pass)");
        let mut seen = Vec::new();
        for (name, result) in wanted.iter().zip(results) {
            let data = result.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let expected = provider
                .read_entry(&archive_path, Path::new(name), None)
                .expect("single read");
            assert_eq!(data.len(), 4096, "{name}");
            assert_eq!(
                data, expected,
                "contents of {name} differ from the single read"
            );
            assert!(
                !seen.contains(&data),
                "{name} was delivered with the same contents as another entry"
            );
            seen.push(data);
        }
    }

    /// With a solid RAR4 too, the 1st entry can be skipped and only the 2nd read (the 2nd body is
    /// 14 B and cannot be decoded without the extraction state of the 1st).
    #[test]
    fn read_entries_bounded_reads_a_solid_rar4_entry_after_a_skipped_one() {
        let archive_path = fixture_path("rar4_solid.rar");
        let provider = RarArchiveProvider::default();

        let (mut results, opens) =
            read_batch(&provider, &archive_path, &["stest2.txt"], 1 << 20, None);

        assert_eq!(opens, 1);
        let data = results.remove(0).expect("stest2.txt");
        assert_eq!(data.len(), 2048);
        assert_eq!(
            data,
            provider
                .read_entry(&archive_path, Path::new("stest2.txt"), None)
                .expect("single read")
        );
    }

    /// **The limit holds in a bulk read too.** An entry whose declared extracted size exceeds
    /// `limit` is not read and gives `ArchiveEntryTooLarge` (the same type as
    /// `read_entry_bounded`), and other entries within the limit can be read. The scan continues
    /// even after skipping an over-the-limit entry in a solid archive.
    #[test]
    fn read_entries_bounded_keeps_the_limit_per_entry() {
        let provider = RarArchiveProvider::default();

        let (results, opens) = read_batch(
            &provider,
            &fixture_path("test.rar"),
            &["hello.txt", "folder/inner.txt"],
            8,
            None,
        );
        assert_eq!(opens, 1);
        assert!(
            matches!(&results[0], Err(AppError::ArchiveEntryTooLarge(name)) if name == "hello.txt"),
            "an 11 B entry exceeds the limit of 8: {:?}",
            results[0]
        );
        assert_eq!(results[1].as_deref().expect("inner.txt"), b"Inner");

        let (results, opens) = read_batch(
            &provider,
            &fixture_path("rar5_solid_multi.rar"),
            &["test1.bin", "test2.bin", "test4.bin"],
            4095,
            None,
        );
        assert_eq!(opens, 1);
        for r in &results {
            assert!(matches!(r, Err(AppError::ArchiveEntryTooLarge(_))), "{r:?}");
        }
    }

    /// An entry not in the archive is "not found", and for duplicate requests of the same path the
    /// same contents are delivered to every index.
    #[test]
    fn read_entries_bounded_reports_missing_entries_and_serves_duplicates() {
        let provider = RarArchiveProvider::default();

        let (results, opens) = read_batch(
            &provider,
            &fixture_path("test.rar"),
            &["hello.txt", "nope.txt", "hello.txt"],
            1 << 20,
            None,
        );

        assert_eq!(opens, 1);
        assert_eq!(results[0].as_deref().expect("hello.txt"), b"Hello World");
        assert!(
            matches!(&results[1], Err(AppError::ArchiveError(m)) if m.to_string().contains(&crate::domain::error::ErrorDetail::key("error-detail-archive-entry-not-found").to_string())),
            "{:?}",
            results[1]
        );
        assert_eq!(
            results[2].as_deref().expect("hello.txt (duplicate)"),
            b"Hello World"
        );
    }

    /// If already canceled, the archive is not opened and `OperationCancelled` goes to every
    /// index.
    #[test]
    fn read_entries_bounded_cancelled_delivers_cancelled_to_every_index() {
        let cancel = AtomicBool::new(true);
        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &fixture_path("rar5_solid_multi.rar"),
            &["test1.bin", "test2.bin"],
            1 << 20,
            Some(&cancel),
        );
        assert_eq!(opens, 0);
        for r in &results {
            assert!(matches!(r, Err(AppError::OperationCancelled)), "{r:?}");
        }
    }

    /// A failure of the whole archive reaches every index with the same classification: an
    /// archive that cannot be opened is `Io`, and a header-encrypted archive with no key is
    /// `ArchivePasswordRequired` (kept as the type that rides on the asking route).
    #[test]
    fn read_entries_bounded_whole_archive_failure_reaches_every_index_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (results, _) = read_batch(
            &RarArchiveProvider::default(),
            &dir.path().join("missing.rar"),
            &["a", "b"],
            1 << 20,
            None,
        );
        for r in &results {
            assert!(matches!(r, Err(AppError::Io(_))), "{r:?}");
        }

        let (results, _) = read_batch(
            &RarArchiveProvider::default(),
            &fixture_path("rar5_encrypted_headers.rar"),
            &[ENCRYPTED_ENTRY, "other"],
            1 << 20,
            None,
        );
        for r in &results {
            assert!(
                matches!(r, Err(AppError::ArchivePasswordRequired(_))),
                "{r:?}"
            );
        }
    }

    /// **In a non-solid archive, even if one entry's body is broken, the others can be read.**
    /// `ArchiveError` is delivered only to the broken one, and the archive is reopened to continue
    /// with the rest (the crate's `read` consumes the cursor on failure).
    ///
    /// `hello.txt` of `test.rar` is uncompressed, and its body `Hello World` is at offset 61.
    /// Rewriting one byte makes the CRC mismatch.
    #[test]
    fn read_entries_bounded_damaged_entry_fails_only_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut bytes = std::fs::read(fixture_path("test.rar")).expect("fixture");
        assert_eq!(
            &bytes[61..72],
            b"Hello World",
            "the fixture's layout changed"
        );
        bytes[61] = b'J';
        let damaged = dir.path().join("damaged.rar");
        std::fs::write(&damaged, &bytes).expect("write");

        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &damaged,
            &["hello.txt", "folder/inner.txt"],
            1 << 20,
            None,
        );

        assert!(
            matches!(&results[0], Err(AppError::ArchiveError(_))),
            "{:?}",
            results[0]
        );
        assert_eq!(results[1].as_deref().expect("inner.txt"), b"Inner");
        assert_eq!(opens, 2, "should reopen only once for one corruption");

        // If all requests are settled by the broken one, do not reopen (the form where the last
        // request in the archive's order is the broken one).
        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &damaged,
            &["hello.txt"],
            1 << 20,
            None,
        );
        assert!(
            matches!(&results[0], Err(AppError::ArchiveError(_))),
            "{:?}",
            results[0]
        );
        assert_eq!(
            opens, 1,
            "reopened the archive though everything was settled"
        );
    }

    /// **When a body is broken in a solid archive, the requests after it also arrive as
    /// failures** (it never becomes an `Ok` with wrong contents).
    ///
    /// The broken one receives the failure of `read`, and in the reopened scan the `skip` of that
    /// entry fails on the same corruption and it reaches all the remaining ones — because
    /// libunrar extracts a solid `RAR_SKIP` and checks the CRC (`extract.cpp` in vendor). If a
    /// libunrar update omitted this check, later entries could receive, as `Ok`, contents
    /// extracted from a broken dictionary, so it is pinned here.
    ///
    /// The compressed body of `test2.bin` in `rar5_solid_multi.rar` is 25 B from offset 489.
    #[test]
    fn read_entries_bounded_damaged_solid_entry_fails_the_entries_after_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut bytes = std::fs::read(fixture_path("rar5_solid_multi.rar")).expect("fixture");
        assert_eq!(
            bytes.len(),
            677,
            "the fixture changed (re-measure the offsets)"
        );
        bytes[489 + 10] ^= 0xFF;
        let damaged = dir.path().join("damaged_solid.rar");
        std::fs::write(&damaged, &bytes).expect("write");

        let (results, opens) = read_batch(
            &RarArchiveProvider::default(),
            &damaged,
            &["test2.bin", "test4.bin"],
            1 << 20,
            None,
        );

        for (name, r) in ["test2.bin", "test4.bin"].iter().zip(&results) {
            assert!(matches!(r, Err(AppError::ArchiveError(_))), "{name}: {r:?}");
        }
        assert_eq!(opens, 2, "should reopen only once for one corruption");
    }

    /// For an archive cut in the middle of a body, entries after the cut are returned as a
    /// truncation, not "not found" (the `ensure_not_truncated` of #2150 is also applied to the
    /// bulk read).
    #[test]
    fn read_entries_bounded_reports_truncation_instead_of_not_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        let truncated = truncated_copy(dir.path(), "test.rar", 0x42);

        let (results, _) = read_batch(
            &RarArchiveProvider::default(),
            &truncated,
            &["folder/inner.txt"],
            1 << 20,
            None,
        );

        assert!(
            matches!(&results[0], Err(AppError::ArchiveError(m)) if m.to_string().contains("archive is truncated")),
            "should say truncated, not not found: {:?}",
            results[0]
        );
    }

    /// Appends one RAR4 stored (method 0x30) file header and its body to `out`. The header CRC is
    /// the low 16 bits of the CRC32 over the header from offset 2.
    fn push_rar4_file(out: &mut Vec<u8>, name: &str, body: &[u8], is_dir: bool) {
        let flags: u16 = if is_dir { 0x80E0 } else { 0x8000 };
        let mut header = vec![0u8, 0, 0x74];
        header.extend_from_slice(&flags.to_le_bytes());
        header.extend_from_slice(&((32 + name.len()) as u16).to_le_bytes());
        header.extend_from_slice(&(body.len() as u32).to_le_bytes()); // pack size
        header.extend_from_slice(&(body.len() as u32).to_le_bytes()); // unpacked size
        header.push(2); // host OS: Win32
        header.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
        header.extend_from_slice(&0x5A21_0000u32.to_le_bytes()); // MS-DOS date-time
        header.push(if is_dir { 20 } else { 29 }); // unpack version
        header.push(0x30); // method: stored
        header.extend_from_slice(&(name.len() as u16).to_le_bytes());
        header.extend_from_slice(&(if is_dir { 0x10u32 } else { 0x20 }).to_le_bytes());
        header.extend_from_slice(name.as_bytes());
        let crc = (crc32fast::hash(&header[2..]) & 0xFFFF) as u16;
        header[..2].copy_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(body);
    }

    /// Entries written with a `./` prefix show the same tree as the plain spelling (#3078).
    /// Fails if the `.` segments are not dropped (everything lands below a `.` directory).
    #[test]
    fn dot_prefixed_entries_expose_the_same_tree() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        // main header: CRC / 0x73 / flags 0 / size 13 / 6 reserved bytes
        let mut main = vec![0u8, 0, 0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0];
        let crc = (crc32fast::hash(&main[2..]) & 0xFFFF) as u16;
        main[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&main);
        // A bare `.` directory, the way `tar -C dir .`-style writers record the root itself.
        push_rar4_file(&mut bytes, ".", b"", true);
        push_rar4_file(&mut bytes, "./folder", b"", true);
        push_rar4_file(&mut bytes, "./hello.txt", b"Hello World", false);
        push_rar4_file(&mut bytes, "./folder/inner.txt", b"Inner", false);
        // ENDARC: CRC / 0x7b / flags 0x4000 / size 7
        let mut end = vec![0u8, 0, 0x7b, 0x00, 0x40, 7, 0];
        let crc = (crc32fast::hash(&end[2..]) & 0xFFFF) as u16;
        end[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&end);

        let dir = tempfile::tempdir().expect("tempdir");
        let archive_path = dir.path().join("dot.rar");
        std::fs::write(&archive_path, &bytes).expect("write");

        // Premise: unrar hands the `.` prefix over (the separator may come back as `\` on Windows).
        {
            let _guard = lock_unrar();
            let raw_names: Vec<String> = Archive::new(&archive_path)
                .open_for_listing()
                .expect("open_for_listing")
                .map(|h| h.expect("header").filename.to_string_lossy().into_owned())
                .collect();
            assert!(
                raw_names
                    .iter()
                    .all(|n| n == "." || n.starts_with("./") || n.starts_with(".\\")),
                "premise: raw names lost the ./ spelling: {raw_names:?}"
            );
            assert_eq!(raw_names.len(), 4, "{raw_names:?}");
            assert_eq!(raw_names[0], ".", "premise: the bare root entry survives");
        }

        let provider = RarArchiveProvider::default();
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

        // The bare `./` entry normalizes to the root, which is not a readable entry.
        let root = provider.read_entry(&archive_path, Path::new(""), None);
        assert!(
            matches!(&root, Err(AppError::ArchiveError(m)) if m.to_string().contains(&ErrorDetail::key("error-detail-archive-entry-not-found").to_string())),
            "reading the root should be not-found: {root:?}"
        );

        // The batch read finds a dot-only entry through its second pass.
        let (got, _) = read_batch(&provider, &archive_path, &["hello.txt"], 1024, None);
        assert_eq!(got[0].as_ref().unwrap(), b"Hello World");
    }

    /// Deciding the spelling stops as soon as every requested name has a plain pick, so a broken
    /// header further on does not fail a read whose entry was found (PR #3195 P3). Fails if
    /// `resolve_spellings` walks to the end.
    #[test]
    fn resolving_the_spelling_stops_before_a_later_broken_header() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        let mut main = vec![0u8, 0, 0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0];
        let crc = (crc32fast::hash(&main[2..]) & 0xFFFF) as u16;
        main[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&main);
        push_rar4_file(&mut bytes, "./report.txt", b"dotted!", false);
        push_rar4_file(&mut bytes, "report.txt", b"plain", false);
        let broken = bytes.len();
        push_rar4_file(&mut bytes, "later.txt", b"later", false);
        bytes[broken] ^= 0xFF; // break the header CRC of `later.txt`
        let mut end = vec![0u8, 0, 0x7b, 0x00, 0x40, 7, 0];
        let crc = (crc32fast::hash(&end[2..]) & 0xFFFF) as u16;
        end[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&end);

        let dir = tempfile::tempdir().expect("tempdir");
        let archive_path = dir.path().join("broken_tail.rar");
        std::fs::write(&archive_path, &bytes).expect("write");
        let provider = RarArchiveProvider::default();

        // Premise: a walk to the end fails on the broken header.
        let listing = provider.list_entries(&archive_path, None);
        assert!(
            listing.is_err(),
            "premise: the broken header should fail a full walk: {listing:?}"
        );

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("report.txt"), None)
                .expect("read_entry"),
            b"plain"
        );
        let (got, _) = read_batch(&provider, &archive_path, &["report.txt"], 1024, None);
        assert_eq!(got[0].as_ref().unwrap(), b"plain");
    }

    /// A dot spelling that is the only match and is over the limit is answered from its header,
    /// without skipping it first (PR #3195 P2): a solid skip extracts the body, holding `UNRAR`
    /// meanwhile. Fails if the first pass skips the dot spelling to look for a plain one.
    #[test]
    fn over_limit_dot_spelling_is_not_skipped_before_the_size_error() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        let mut main = vec![0u8, 0, 0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0];
        let crc = (crc32fast::hash(&main[2..]) & 0xFFFF) as u16;
        main[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&main);
        push_rar4_file(&mut bytes, "./large.bin", &[b'x'; 64], false);
        let mut end = vec![0u8, 0, 0x7b, 0x00, 0x40, 7, 0];
        let crc = (crc32fast::hash(&end[2..]) & 0xFFFF) as u16;
        end[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&end);

        let dir = tempfile::tempdir().expect("tempdir");
        let archive_path = dir.path().join("large.rar");
        std::fs::write(&archive_path, &bytes).expect("write");
        let provider = RarArchiveProvider::default();

        SKIPS.with(|n| n.set(0));
        let single = provider.read_entry_bounded(&archive_path, Path::new("large.bin"), 16, None);
        assert!(
            matches!(&single, Err(AppError::ArchiveEntryTooLarge(_))),
            "{single:?}"
        );
        assert_eq!(SKIPS.with(|n| n.get()), 0, "single read skipped the target");

        SKIPS.with(|n| n.set(0));
        let (results, _) = read_batch(&provider, &archive_path, &["large.bin"], 16, None);
        assert!(
            matches!(&results[0], Err(AppError::ArchiveEntryTooLarge(_))),
            "{:?}",
            results[0]
        );
        assert_eq!(SKIPS.with(|n| n.get()), 0, "batch read skipped the target");
    }

    /// When an archive stores `./report.txt` and then `report.txt`, the entry whose spelling
    /// equals the request wins over the dot spelling in listings and reads (#3078, PR #3195).
    /// Fails if the first-stored dot spelling wins.
    #[test]
    fn plain_spelling_wins_over_dot_spelling() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RAR4_MARKER);
        let mut main = vec![0u8, 0, 0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0];
        let crc = (crc32fast::hash(&main[2..]) & 0xFFFF) as u16;
        main[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&main);
        push_rar4_file(&mut bytes, "./report.txt", b"dotted!", false);
        push_rar4_file(&mut bytes, "report.txt", b"plain", false);
        let mut end = vec![0u8, 0, 0x7b, 0x00, 0x40, 7, 0];
        let crc = (crc32fast::hash(&end[2..]) & 0xFFFF) as u16;
        end[..2].copy_from_slice(&crc.to_le_bytes());
        bytes.extend_from_slice(&end);

        let dir = tempfile::tempdir().expect("tempdir");
        let archive_path = dir.path().join("both.rar");
        std::fs::write(&archive_path, &bytes).expect("write");

        let provider = RarArchiveProvider::default();
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list_directory(root)");
        let reports: Vec<_> = root.iter().filter(|e| e.name == "report.txt").collect();
        assert_eq!(reports.len(), 1, "{root:?}");
        assert_eq!(reports[0].size, 5);

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("report.txt"), None)
                .expect("read_entry"),
            b"plain"
        );
        let (got, _) = read_batch(&provider, &archive_path, &["report.txt"], 1024, None);
        assert_eq!(got[0].as_ref().unwrap(), b"plain");
    }
}
