//! The editing synthesizer for ZIP archives (#1477). Adding, deleting, renaming, duplicating and
//! changing the date and time of entries inside an archive is done by **copying the entries it
//! does not touch as their original byte ranges**.
//!
//! # Why not rewrite with the `zip` crate
//!
//! `ZipWriter::raw_copy_file` rebuilds the name from `file.name()` (the name without the UTF-8
//! flag decoded as CP437) and sets the UTF-8 flag when the name is non-ASCII. An archive that
//! holds CP932 names would be irreversibly garbled, so existing entries are handled by **carrying
//! the local block (local header + data + data descriptor) over as it is and rewriting only the
//! relative-offset field of the central directory**. When a name or a date and time changes, only
//! the corresponding header field and the name are replaced, and the data part is copied raw.
//!
//! Only new entries are written to a temporary zip with `ZipWriter`, and the entries of that
//! temporary zip are taken in by the same byte synthesis. The output is written to a temporary
//! file in the same folder and replaced atomically with `ReplaceFileW`. The reader of the archive
//! (and of the source being added) is not a plain `File` but an `ArchiveSource` (resumption after
//! a transient NAS error, cancellation, and identity checking of a reopened handle), aligned with
//! the other archive-reading routes.
//!
//! # Archives it refuses
//!
//! Encrypted ones, ZIP64, those with data prepended (self-extracting) and split ones are refused
//! before writing starts ([`read_index`] makes the same judgment). Archives that look broken
//! (block ranges that overlap, etc.) are refused too.
//!
//! # Callers
//!
//! The plan types ([`ArchiveEditPlan`] and others) live in the domain, and `ArchiveFileSystem`
//! calls through `ArchiveEditor` (implemented by `ZipArchiveProvider`).

use crate::domain::archive_provider::{ArchiveAddSource, ArchiveAddition, ArchiveEditPlan};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::archive_entry_name::spells_dot_segments;
use crate::infrastructure::code_page::CP_UTF8;
use crate::infrastructure::dos_time::system_time_to_dos_local;
use crate::infrastructure::local_filesystem::archive_source::{ArchiveSource, SourceFailure};
use crate::infrastructure::local_filesystem::write_denied::temp_file_denied_or;
use crate::infrastructure::replace_file::{self, ReplaceOps, Win32ReplaceOps};
use crate::infrastructure::zip_provider::zip_failure_or_io;
use crate::infrastructure::zip_utils;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;
use zip::ZipArchive;
use zip::result::ZipError;

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;

const LOCAL_FIXED: usize = 30;
const CENTRAL_FIXED: usize = 46;
const EOCD_FIXED: usize = 22;

const EXTRA_UNICODE_PATH: u16 = 0x7075;
const EXTRA_EXTENDED_TIMESTAMP: u16 = 0x5455;
const EXTRA_NTFS_TIMES: u16 = 0x000a;

const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_UTF8: u16 = 0x0800;

/// The MS-DOS date and time used when a date and time cannot be represented (1980-01-01 00:00:00).
const DOS_EPOCH: (u16, u16) = (0x0021, 0);

/// One entry of the archive (represented by its decoded name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZipIndexEntry {
    /// Decoded, `/`-separated, with no leading `/`, and with the trailing `/` of a directory
    /// dropped.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
}

// ─── Errors ────────────────────────────────────────────────────────────────

fn corrupt(what: &str) -> AppError {
    AppError::ArchiveError(ErrorDetail::key_with(
        "error-detail-archive-write-corrupt",
        vec![("message", what.to_string())],
    ))
}

fn encrypted_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key("error-detail-archive-write-encrypted"))
}

fn zip64_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key("error-detail-archive-write-zip64"))
}

fn layout_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key("error-detail-archive-write-layout"))
}

fn replace_failed_error() -> AppError {
    AppError::ArchiveError(ErrorDetail::key(
        "error-detail-archive-write-replace-failed",
    ))
}

fn zip_error(error: ZipError) -> AppError {
    match error {
        ZipError::Io(e) => AppError::Io(e),
        other => AppError::ArchiveError(other.to_string().into()),
    }
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), AppError> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}

// ─── Small helpers for reading and writing bytes ─────────────────────────

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn put_u16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn read_at(file: &mut dyn ReadSeek, offset: u64, len: usize) -> Result<Vec<u8>, AppError> {
    file.seek(SeekFrom::Start(offset)).map_err(AppError::Io)?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            corrupt("truncated")
        } else {
            AppError::Io(e)
        }
    })?;
    Ok(buf)
}

/// A writer that counts the output position.
struct Counting<W: Write> {
    inner: W,
    pos: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

// ─── Reading side ───────────────────────────────────────────────────────────

/// One entry that was read.
struct SrcEntry {
    /// The name, decoded and normalized, with the leading and trailing `/` dropped.
    path: String,
    is_dir: bool,
    /// The size after extraction.
    size: u64,
    /// The MS-DOS (date, time) of the central record.
    dos: (u16, u16),
    /// The whole central record (fixed part + name + extra + comment).
    central: Vec<u8>,
    header_start: u64,
    data_start: u64,
    /// The end of the local block (the start of the next block or of the central directory).
    block_end: u64,
}

/// A bundle for holding the archive's reader (`ArchiveSource`) with its type erased.
trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// The means of opening one reader of the archive. It returns the opened reader and the
/// recording port for its failures ([`SourceFailure`]).
///
/// Production uses [`open_path`] (`ArchiveSource::open`). Tests pass an `ArchiveSource` with the
/// opener swapped out (`archive_source::testing::Script`) and pin down resumption after a
/// momentary drop, exhaustion of resumptions, and cancellation.
type OpenSource<'o, 'a> =
    &'o mut dyn FnMut() -> io::Result<(Box<dyn ReadSeek + 'a>, SourceFailure)>;

/// The means of opening `path` with `ArchiveSource` (the production form of [`OpenSource`]).
fn open_path<'a>(
    path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> impl FnMut() -> io::Result<(Box<dyn ReadSeek + 'a>, SourceFailure)> + 'a {
    let path = path.to_path_buf();
    move || {
        let source = ArchiveSource::open(&path, cancel)?;
        let failure = source.failure();
        Ok((Box::new(source) as Box<dyn ReadSeek + 'a>, failure))
    }
}

struct Src<'a> {
    file: Box<dyn ReadSeek + 'a>,
    entries: Vec<SrcEntry>,
    comment: Vec<u8>,
}

struct Eocd {
    pos: u64,
    disk: u16,
    cd_disk: u16,
    entries_on_disk: u16,
    entries_total: u16,
    cd_size: u32,
    cd_offset: u32,
    comment: Vec<u8>,
}

/// Looks for the EOCD from the end (takes the one whose comment length is consistent with the
/// end).
fn find_eocd(file: &mut dyn ReadSeek) -> Result<Eocd, AppError> {
    let len = file.seek(SeekFrom::End(0)).map_err(AppError::Io)?;
    if len < EOCD_FIXED as u64 {
        return Err(corrupt("too small"));
    }
    let tail_len = len.min((EOCD_FIXED + u16::MAX as usize) as u64);
    let tail_start = len - tail_len;
    let tail = read_at(file, tail_start, tail_len as usize)?;
    let mut i = tail.len() - EOCD_FIXED;
    loop {
        if u32_at(&tail, i) == SIG_EOCD {
            let comment_len = u16_at(&tail, i + 20) as usize;
            if i + EOCD_FIXED + comment_len == tail.len() {
                return Ok(Eocd {
                    pos: tail_start + i as u64,
                    disk: u16_at(&tail, i + 4),
                    cd_disk: u16_at(&tail, i + 6),
                    entries_on_disk: u16_at(&tail, i + 8),
                    entries_total: u16_at(&tail, i + 10),
                    cd_size: u32_at(&tail, i + 12),
                    cd_offset: u32_at(&tail, i + 16),
                    comment: tail[i + EOCD_FIXED..].to_vec(),
                });
            }
        }
        if i == 0 {
            return Err(corrupt("end of central directory not found"));
        }
        i -= 1;
    }
}

impl<'a> Src<'a> {
    /// Opens the archive, checks that it can be edited, and reads the entries. The conditions for
    /// refusing are gathered here.
    fn load(path: &Path, code_page: u32, cancel: Option<&'a AtomicBool>) -> Result<Self, AppError> {
        Self::load_with(&mut open_path(path, cancel), code_page)
    }

    /// The body of [`load`](Self::load). Two readers are opened with `open` (one for the EOCD
    /// check and the copying of byte ranges, one for `ZipArchive`).
    fn load_with(open: OpenSource<'_, 'a>, code_page: u32) -> Result<Self, AppError> {
        let (mut file, _) = open().map_err(AppError::Io)?;

        // The refusal conditions on the EOCD side (ZIP64 / split).
        let eocd = find_eocd(&mut *file)?;
        if eocd.pos >= 20 {
            let locator = read_at(&mut *file, eocd.pos - 20, 4)?;
            if u32_at(&locator, 0) == SIG_ZIP64_LOCATOR {
                return Err(zip64_error());
            }
        }
        if eocd.disk == 0xFFFF
            || eocd.cd_disk == 0xFFFF
            || eocd.entries_on_disk == 0xFFFF
            || eocd.entries_total == 0xFFFF
            || eocd.cd_size == u32::MAX
            || eocd.cd_offset == u32::MAX
        {
            return Err(zip64_error());
        }
        if eocd.disk != 0 || eocd.cd_disk != 0 || eocd.entries_on_disk != eocd.entries_total {
            return Err(layout_error());
        }

        // `ZipArchive` owns the reader, so the recording port for failures is noted first. So that
        // an I/O failure the reader recorded is not disguised as `ArchiveError`, failures of `zip`
        // are classified with `zip_failure_or_io`.
        let (source, failure) = open().map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(source).map_err(|e| zip_failure_or_io(&failure, e, zip_error))?;
        if archive.offset() != 0 {
            return Err(layout_error());
        }
        if archive.len() != eocd.entries_total as usize {
            // `ZipArchive` folds entries when the same raw name is duplicated, so refuse instead of
            // silently dropping them.
            return Err(corrupt("entry count mismatch"));
        }
        let cd_start = archive.central_directory_start();

        let mut entries = Vec::with_capacity(archive.len());
        // Normalized path → whether its first entry spells `.` segments (#3193).
        let mut dotted_by_path: HashMap<String, bool> = HashMap::with_capacity(archive.len());
        for i in 0..archive.len() {
            let (name_raw, utf8_flag, header_start, central_start) = {
                let f = archive
                    .by_index_raw(i)
                    .map_err(|e| zip_failure_or_io(&failure, e, zip_error))?;
                (
                    f.name_raw().to_vec(),
                    zip_utils::has_utf8_flag(f.flags().as_u16()),
                    f.header_start(),
                    f.central_header_start(),
                )
            };

            let head = read_at(&mut *file, central_start, CENTRAL_FIXED)?;
            if u32_at(&head, 0) != SIG_CENTRAL {
                return Err(corrupt("central record signature"));
            }
            let var = u16_at(&head, 28) as usize
                + u16_at(&head, 30) as usize
                + u16_at(&head, 32) as usize;
            let central = read_at(&mut *file, central_start, CENTRAL_FIXED + var)?;

            if u16_at(&central, 8) & FLAG_ENCRYPTED != 0 {
                return Err(encrypted_error());
            }
            if u32_at(&central, 20) == u32::MAX
                || u32_at(&central, 24) == u32::MAX
                || u32_at(&central, 42) == u32::MAX
                || u16_at(&central, 34) == 0xFFFF
            {
                return Err(zip64_error());
            }
            if u16_at(&central, 34) != 0 {
                return Err(layout_error());
            }

            let local = read_at(&mut *file, header_start, LOCAL_FIXED)?;
            if u32_at(&local, 0) != SIG_LOCAL {
                return Err(corrupt("local header signature"));
            }
            let data_start = header_start
                + LOCAL_FIXED as u64
                + u16_at(&local, 26) as u64
                + u16_at(&local, 28) as u64;

            let decoded = zip_utils::decode_entry_name(&name_raw, utf8_flag, code_page);
            let is_dir = zip_utils::is_dir_entry_name(&decoded);
            // `.` segments are dropped the same way the browsing side drops them (#3193), so a
            // `./hello.txt` written by Windows' `tar.exe -a` is found as the `hello.txt` the
            // listing shows. A bare `./` becomes the empty path (the root itself), which no plan
            // can name, so it is only ever copied verbatim.
            let path = zip_utils::normalize_path(&decoded)
                .trim_matches('/')
                .to_string();
            if let Some(dotted) = dotted_by_path.insert(path.clone(), spells_dot_segments(&decoded))
                && (dotted || spells_dot_segments(&decoded))
            {
                // Two entries that differ only in `.` segments (`./a.txt` and `a.txt`) would both
                // be the target of every edit of that path, and a rename would write two entries
                // of the same name. Refuse it like the raw duplicates above (#3193); browsing
                // still works, the plain spelling winning there.
                return Err(corrupt("entries that differ only in `.` segments"));
            }
            let dos = (u16_at(&central, 14), u16_at(&central, 12));

            entries.push(SrcEntry {
                path,
                is_dir,
                size: u32_at(&central, 24) as u64,
                dos,
                central,
                header_start,
                data_start,
                block_end: 0,
            });
        }
        let comment = eocd.comment;
        drop(archive);

        // Decide the range of each local block (in header_start order, up to the start of the next
        // one or of the central directory).
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| entries[i].header_start);
        if let Some(&first) = order.first()
            && entries[first].header_start != 0
        {
            return Err(layout_error());
        }
        for w in 0..order.len() {
            let end = match order.get(w + 1) {
                Some(&next) => entries[next].header_start,
                None => cd_start,
            };
            let e = &mut entries[order[w]];
            e.block_end = end;
            let csize = u32_at(&e.central, 20) as u64;
            if e.data_start > end || e.data_start + csize > end {
                return Err(corrupt("overlapping or truncated local block"));
            }
        }

        Ok(Src {
            file,
            entries,
            comment,
        })
    }
}

/// Opens the archive, checks that it can be edited, and returns the index. The `__MACOSX`
/// metadata is excluded.
pub(crate) fn read_index(archive: &Path, code_page: u32) -> Result<Vec<ZipIndexEntry>, AppError> {
    // The call port (`ArchiveEditor::check_editable`) has no token, so cancellation cannot be
    // passed. The wait to resume after a momentary drop is at most `MAX_RETRIES` times × 1 second
    // (it runs on a job thread, so the UI does not stop).
    let src = Src::load(archive, code_page, None)?;
    Ok(src
        .entries
        .iter()
        .filter(|e| !zip_utils::is_macosx_metadata(&e.path))
        .map(|e| ZipIndexEntry {
            path: e.path.clone(),
            is_dir: e.is_dir,
            size: e.size,
            last_modified: zip::DateTime::try_from_msdos(e.dos.0, e.dos.1)
                .ok()
                .and_then(zip_utils::zip_datetime_to_system_time),
        })
        .collect())
}

// ─── Resolving the plan ─────────────────────────────────────────────────────

/// An existing entry that goes into the output (including those whose name or date and time
/// changed).
struct Work {
    idx: usize,
    /// The current path (a directory has no trailing `/`).
    path: String,
    renamed: bool,
    dos: Option<(u16, u16)>,
}

impl Work {
    fn is_verbatim(&self) -> bool {
        !self.renamed && self.dos.is_none()
    }
}

struct Resolved {
    works: Vec<Work>,
    additions: Vec<ArchiveAddition>,
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").trim_matches('/').to_string()
}

fn norm_required(p: &str) -> Result<String, AppError> {
    let n = norm(p);
    if n.is_empty() {
        return Err(AppError::InvalidPath(ErrorDetail::key(
            "error-detail-no-folder-name",
        )));
    }
    Ok(n)
}

/// Whether `path` is `base` itself or under `base/`.
fn under(path: &str, base: &str) -> bool {
    path == base
        || (path.len() > base.len()
            && path.starts_with(base)
            && path.as_bytes()[base.len()] == b'/')
}

/// The ancestors of `path` (deepest first; for `a/b/c`, `a/b` then `a`).
fn ancestors_deepest_first(path: &str) -> Vec<&str> {
    let mut v = Vec::new();
    let mut end = path.len();
    while let Some(i) = path[..end].rfind('/') {
        v.push(&path[..i]);
        end = i;
    }
    v
}

fn resolve(
    entries: &[SrcEntry],
    plan: &ArchiveEditPlan,
    now: SystemTime,
) -> Result<Resolved, AppError> {
    let mut works: Vec<Work> = entries
        .iter()
        .enumerate()
        .map(|(idx, e)| Work {
            idx,
            path: e.path.clone(),
            renamed: false,
            dos: None,
        })
        .collect();
    let mut additions: Vec<ArchiveAddition> = Vec::new();
    // The origins from which the ancestors of the entries that went away are preserved later.
    let mut removal_roots: Vec<String> = Vec::new();

    // 1. Deletion (existence is checked against the state before deletion; specifying both a
    //    parent and its child does not make it fail)
    let deletions = plan
        .deletions
        .iter()
        .map(|d| norm_required(d))
        .collect::<Result<Vec<_>, _>>()?;
    for d in &deletions {
        if !works.iter().any(|w| under(&w.path, d)) {
            return Err(AppError::PathNotFound(d.clone()));
        }
    }
    for d in &deletions {
        works.retain(|w| !under(&w.path, d));
        removal_roots.push(d.clone());
    }

    // 2. Rename
    for (from, to) in &plan.renames {
        let from = norm_required(from)?;
        let to = norm_required(to)?;
        let matched: Vec<usize> = works
            .iter()
            .enumerate()
            .filter(|(_, w)| under(&w.path, &from))
            .map(|(i, _)| i)
            .collect();
        if matched.is_empty() {
            return Err(AppError::PathNotFound(from));
        }
        // Do not pay the O(n²) of `matched.contains` when renaming a folder with tens of thousands
        // of entries.
        let mut is_matched = vec![false; works.len()];
        for &i in &matched {
            is_matched[i] = true;
        }
        let clash = works
            .iter()
            .enumerate()
            .any(|(i, w)| !is_matched[i] && under(&w.path, &to));
        if clash {
            return Err(AppError::AlreadyExists(to));
        }
        for &i in &matched {
            let w = &mut works[i];
            w.path = format!("{to}{}", &w.path[from.len()..]);
            w.renamed = true;
        }
        removal_roots.push(from);
    }

    // 3. Duplication
    for (from, to) in &plan.copies {
        let from = norm_required(from)?;
        let to = norm_required(to)?;
        let copies: Vec<Work> = works
            .iter()
            .filter(|w| under(&w.path, &from))
            .map(|w| Work {
                idx: w.idx,
                path: format!("{to}{}", &w.path[from.len()..]),
                renamed: true,
                dos: w.dos,
            })
            .collect();
        if copies.is_empty() {
            return Err(AppError::PathNotFound(from));
        }
        if works.iter().any(|w| under(&w.path, &to)) {
            return Err(AppError::AlreadyExists(to));
        }
        works.extend(copies);
    }

    // 4. Date and time change
    for (path, time) in &plan.retimes {
        let path = norm_required(path)?;
        let dos = system_time_to_dos_local(*time).unwrap_or(DOS_EPOCH);
        let mut hit = false;
        for w in works.iter_mut().filter(|w| w.path == path) {
            w.dos = Some(dos);
            hit = true;
        }
        if hit {
            continue;
        }
        if works.iter().any(|w| under(&w.path, &path)) {
            // An implicit directory: add an explicit entry with that time.
            upsert_addition(
                &mut additions,
                ArchiveAddition {
                    path,
                    source: ArchiveAddSource::Directory,
                    modified: Some(*time),
                },
            );
        } else {
            return Err(AppError::PathNotFound(path));
        }
    }

    // 5. Addition (an existing entry of the same name is replaced)
    for a in &plan.additions {
        let path = norm_required(&a.path)?;
        // If the existing entry of the same name is of a different kind (a folder over a file, or a
        // file over a folder), it is not replaced.
        let is_directory = matches!(a.source, ArchiveAddSource::Directory);
        if works
            .iter()
            .any(|w| w.path == path && entries[w.idx].is_dir != is_directory)
        {
            return Err(AppError::AlreadyExists(path));
        }
        works.retain(|w| w.path != path);
        upsert_addition(
            &mut additions,
            ArchiveAddition {
                path,
                source: a.source.clone(),
                modified: a.modified,
            },
        );
    }

    // 6. Preserving the parent folders (so that deleting the last item does not also delete the
    //    folder that is open)
    for root in &removal_roots {
        for anc in ancestors_deepest_first(root) {
            let remains = works.iter().any(|w| under(&w.path, anc))
                || additions.iter().any(|a| under(&a.path, anc));
            if !remains {
                additions.push(ArchiveAddition {
                    path: anc.to_string(),
                    source: ArchiveAddSource::Directory,
                    modified: Some(now),
                });
            }
        }
    }

    check_kinds(entries, &works, &additions)?;
    Ok(Resolved { works, additions })
}

/// Checks that, in the shape after applying the plan, a file and a folder do not contend for the
/// same name (the last stronghold).
///
/// - Under a path where a file is added, there are remaining entries or other additions.
/// - An ancestor of a path that is added, renamed or duplicated exists as a file.
fn check_kinds(
    entries: &[SrcEntry],
    works: &[Work],
    additions: &[ArchiveAddition],
) -> Result<(), AppError> {
    let mut files: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut parents: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for w in works {
        if !entries[w.idx].is_dir {
            files.insert(w.path.as_str());
        }
        parents.extend(ancestors_deepest_first(&w.path));
    }
    for a in additions {
        if !matches!(a.source, ArchiveAddSource::Directory) {
            files.insert(a.path.as_str());
        }
        parents.extend(ancestors_deepest_first(&a.path));
    }
    let check_ancestors = |path: &str| {
        for anc in ancestors_deepest_first(path) {
            if files.contains(anc) {
                return Err(AppError::AlreadyExists(anc.to_string()));
            }
        }
        Ok(())
    };
    for a in additions {
        if !matches!(a.source, ArchiveAddSource::Directory) && parents.contains(a.path.as_str()) {
            return Err(AppError::AlreadyExists(a.path.clone()));
        }
        check_ancestors(&a.path)?;
    }
    for w in works.iter().filter(|w| w.renamed) {
        check_ancestors(&w.path)?;
    }
    Ok(())
}

/// For additions with the same path, the later one wins.
fn upsert_addition(additions: &mut Vec<ArchiveAddition>, add: ArchiveAddition) {
    additions.retain(|a| a.path != add.path);
    additions.push(add);
}

// ─── The temporary zip for new entries ──────────────────────────────────────

fn dos_datetime(t: SystemTime) -> zip::DateTime {
    let (date, time) = system_time_to_dos_local(t).unwrap_or(DOS_EPOCH);
    zip::DateTime::try_from_msdos(date, time).unwrap_or_default()
}

fn write_additions_zip(
    path: &Path,
    additions: &[ArchiveAddition],
    now: SystemTime,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    let mut writer = zip::ZipWriter::new(File::create(path).map_err(AppError::Io)?);
    for a in additions {
        check_cancel(cancel)?;
        let modified = dos_datetime(a.modified.unwrap_or(now));
        let options = SimpleFileOptions::default()
            .large_file(false)
            .last_modified_time(modified);
        match &a.source {
            ArchiveAddSource::Directory => {
                writer
                    .add_directory(
                        a.path.as_str(),
                        options.compression_method(CompressionMethod::Stored),
                    )
                    .map_err(zip_error)?;
            }
            ArchiveAddSource::Empty => {
                writer
                    .start_file(
                        a.path.as_str(),
                        options.compression_method(CompressionMethod::Stored),
                    )
                    .map_err(zip_error)?;
            }
            ArchiveAddSource::File(source) => {
                let mut input = ArchiveSource::open(source, cancel).map_err(AppError::Io)?;
                let size = input.metadata().map_err(AppError::Io)?.len();
                if size >= u32::MAX as u64 {
                    return Err(zip64_error());
                }
                let method = if size == 0 {
                    CompressionMethod::Stored
                } else {
                    CompressionMethod::Deflated
                };
                writer
                    .start_file(a.path.as_str(), options.compression_method(method))
                    .map_err(zip_error)?;
                io::copy(&mut input, &mut writer).map_err(AppError::Io)?;
            }
        }
    }
    writer.finish().map_err(zip_error)?;
    Ok(())
}

// ─── Rewriting the headers ──────────────────────────────────────────────────

/// Removes the fields with the given IDs from the extra. A broken tail is left as it is.
fn strip_extra(extra: &[u8], drop_ids: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(extra.len());
    let mut i = 0;
    while i + 4 <= extra.len() {
        let id = u16_at(extra, i);
        let end = i + 4 + u16_at(extra, i + 2) as usize;
        if end > extra.len() {
            break;
        }
        if !drop_ids.contains(&id) {
            out.extend_from_slice(&extra[i..end]);
        }
        i = end;
    }
    out.extend_from_slice(&extra[i..]);
    out
}

struct Patch<'a> {
    name: Option<&'a [u8]>,
    dos: Option<(u16, u16)>,
}

/// The layout difference (field offsets) between the local header and the central record.
struct Layout {
    fixed: usize,
    flags: usize,
    time: usize,
    date: usize,
    name_len: usize,
    extra_len: usize,
}

const LOCAL_LAYOUT: Layout = Layout {
    fixed: LOCAL_FIXED,
    flags: 6,
    time: 10,
    date: 12,
    name_len: 26,
    extra_len: 28,
};

const CENTRAL_LAYOUT: Layout = Layout {
    fixed: CENTRAL_FIXED,
    flags: 8,
    time: 12,
    date: 14,
    name_len: 28,
    extra_len: 30,
};

/// Builds a record with the name and date and time replaced. The data part and the comment are
/// not touched.
fn rewrite_record(rec: &[u8], l: &Layout, patch: &Patch<'_>) -> Result<Vec<u8>, AppError> {
    let n = u16_at(rec, l.name_len) as usize;
    let m = u16_at(rec, l.extra_len) as usize;
    let mut head = rec[..l.fixed].to_vec();
    let old_name = &rec[l.fixed..l.fixed + n];
    let extra = &rec[l.fixed + n..l.fixed + n + m];
    let tail = &rec[l.fixed + n + m..];

    let name = patch.name.unwrap_or(old_name);
    let mut drop_ids = Vec::new();
    if patch.name.is_some() {
        // The UTF-8 flag follows the new name. Unicode Path points at the old name, so it is not
        // kept.
        let flags = u16_at(&head, l.flags);
        let flags = if name.is_ascii() {
            flags & !FLAG_UTF8
        } else {
            flags | FLAG_UTF8
        };
        put_u16(&mut head, l.flags, flags);
        drop_ids.push(EXTRA_UNICODE_PATH);
    }
    if let Some((date, time)) = patch.dos {
        put_u16(&mut head, l.time, time);
        put_u16(&mut head, l.date, date);
        // The extended timestamps would disagree with the DOS time, so they are not kept.
        drop_ids.push(EXTRA_EXTENDED_TIMESTAMP);
        drop_ids.push(EXTRA_NTFS_TIMES);
    }
    let extra = if drop_ids.is_empty() {
        extra.to_vec()
    } else {
        strip_extra(extra, &drop_ids)
    };

    let name_len = u16::try_from(name.len()).map_err(|_| corrupt("entry name too long"))?;
    let extra_len = u16::try_from(extra.len()).map_err(|_| corrupt("extra field too long"))?;
    put_u16(&mut head, l.name_len, name_len);
    put_u16(&mut head, l.extra_len, extra_len);

    let mut out = head;
    out.extend_from_slice(name);
    out.extend_from_slice(&extra);
    out.extend_from_slice(tail);
    Ok(out)
}

// ─── Output ─────────────────────────────────────────────────────────────────

/// One entry to output. `src` is 0 = the original archive, 1 = the temporary zip of new entries.
struct OutItem {
    src: usize,
    idx: usize,
    /// When the name is replaced, the new name, with a trailing `/` for a directory.
    name: Option<String>,
    dos: Option<(u16, u16)>,
}

fn copy_range<W: Write>(
    file: &mut dyn ReadSeek,
    start: u64,
    len: u64,
    out: &mut Counting<W>,
) -> Result<(), AppError> {
    file.seek(SeekFrom::Start(start)).map_err(AppError::Io)?;
    let copied = io::copy(&mut (&mut *file).take(len), out).map_err(AppError::Io)?;
    if copied != len {
        return Err(corrupt("truncated"));
    }
    Ok(())
}

fn write_archive<W: Write>(
    srcs: &mut [&mut Src<'_>],
    items: &[OutItem],
    comment: &[u8],
    out: &mut Counting<W>,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let mut centrals: Vec<Vec<u8>> = Vec::with_capacity(items.len());
    for item in items {
        check_cancel(cancel)?;
        let src = &mut *srcs[item.src];
        let e = &src.entries[item.idx];
        let offset = out.pos;
        if offset >= u32::MAX as u64 {
            return Err(zip64_error());
        }
        let mut central = e.central.clone();
        if item.name.is_none() && item.dos.is_none() {
            copy_range(
                &mut *src.file,
                e.header_start,
                e.block_end - e.header_start,
                out,
            )?;
        } else {
            let local = read_at(
                &mut *src.file,
                e.header_start,
                (e.data_start - e.header_start) as usize,
            )?;
            let patch = Patch {
                name: item.name.as_deref().map(str::as_bytes),
                dos: item.dos,
            };
            let local = rewrite_record(&local, &LOCAL_LAYOUT, &patch)?;
            out.write_all(&local).map_err(AppError::Io)?;
            copy_range(
                &mut *src.file,
                e.data_start,
                e.block_end - e.data_start,
                out,
            )?;
            central = rewrite_record(&central, &CENTRAL_LAYOUT, &patch)?;
        }
        put_u32(&mut central, 42, offset as u32);
        centrals.push(central);
    }

    let cd_offset = out.pos;
    for c in &centrals {
        out.write_all(c).map_err(AppError::Io)?;
    }
    let cd_size = out.pos - cd_offset;
    if cd_offset >= u32::MAX as u64 || cd_size >= u32::MAX as u64 || centrals.len() >= 0xFFFF {
        return Err(zip64_error());
    }
    let comment_len = u16::try_from(comment.len()).map_err(|_| corrupt("comment too long"))?;
    let mut eocd = Vec::with_capacity(EOCD_FIXED + comment.len());
    eocd.extend_from_slice(&SIG_EOCD.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes()); // this disk
    eocd.extend_from_slice(&0u16.to_le_bytes()); // disk where the CD starts
    eocd.extend_from_slice(&(centrals.len() as u16).to_le_bytes());
    eocd.extend_from_slice(&(centrals.len() as u16).to_le_bytes());
    eocd.extend_from_slice(&(cd_size as u32).to_le_bytes());
    eocd.extend_from_slice(&(cd_offset as u32).to_le_bytes());
    eocd.extend_from_slice(&comment_len.to_le_bytes());
    eocd.extend_from_slice(comment);
    out.write_all(&eocd).map_err(AppError::Io)?;
    Ok(())
}

// ─── Replacement and locking ────────────────────────────────────────────────

fn lock_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

static ARCHIVE_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn archive_lock(path: &Path) -> Arc<Mutex<()>> {
    let mut map = ARCHIVE_LOCKS.lock().unwrap_or_else(|p| p.into_inner());
    map.entry(lock_key(path)).or_default().clone()
}

/// Replaces `archive` with the contents of `replacement` ([`replace_file::replace_file_with`];
/// when it cannot be replaced, it refuses with the archive's wording).
fn replace_file_with(
    archive: &Path,
    replacement: tempfile::TempPath,
    ops: &dyn ReplaceOps,
) -> Result<(), AppError> {
    replace_file::replace_file_with(archive, replacement, ops, &replace_failed_error)
}

// ─── Entry point ────────────────────────────────────────────────────────────

/// Applies `plan` to the archive (the only writer).
///
/// On failure or cancellation the original archive is not changed by a single byte.
pub(crate) fn apply(
    archive: &Path,
    code_page: u32,
    plan: &ArchiveEditPlan,
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let lock = archive_lock(archive);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    apply_with(
        archive,
        code_page,
        plan,
        cancel,
        &mut open_path(archive, cancel),
    )
}

/// The body of [`apply`]. Opens the reader of the original archive from `open_original` (the port
/// where tests inject a momentary drop).
///
/// After a failure, **look at cancellation first** (the same rule as
/// `local_filesystem::archive::cancelled_or`; #2710 self-review M1). Once the token is set, the
/// reader does not resume but returns the original I/O failure (59 of a NAS, etc.), so raising it
/// as it is would show "I/O error" to the user who stopped it.
fn apply_with(
    archive: &Path,
    code_page: u32,
    plan: &ArchiveEditPlan,
    cancel: Option<&AtomicBool>,
    open_original: OpenSource<'_, '_>,
) -> Result<(), AppError> {
    apply_body(archive, code_page, plan, cancel, open_original).map_err(|e| {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            AppError::OperationCancelled
        } else {
            e
        }
    })
}

fn apply_body(
    archive: &Path,
    code_page: u32,
    plan: &ArchiveEditPlan,
    cancel: Option<&AtomicBool>,
    open_original: OpenSource<'_, '_>,
) -> Result<(), AppError> {
    let mut original = Src::load_with(open_original, code_page)?;
    let now = SystemTime::now();
    let resolved = resolve(&original.entries, plan, now)?;

    // Write the new entries to a temporary zip and read them back.
    let scratch = tempfile::TempDir::new().map_err(AppError::Io)?;
    let mut added = if resolved.additions.is_empty() {
        None
    } else {
        let path = scratch.path().join("additions.zip");
        write_additions_zip(&path, &resolved.additions, now, cancel)?;
        Some(Src::load(&path, CP_UTF8, cancel)?)
    };

    // Output order: untouched existing entries (in their original order) → those rewritten and
    // copied → new ones.
    let mut items: Vec<OutItem> = Vec::new();
    for w in resolved.works.iter().filter(|w| w.is_verbatim()) {
        items.push(OutItem {
            src: 0,
            idx: w.idx,
            name: None,
            dos: None,
        });
    }
    for w in resolved.works.iter().filter(|w| !w.is_verbatim()) {
        let name = w.renamed.then(|| {
            if original.entries[w.idx].is_dir {
                format!("{}/", w.path)
            } else {
                w.path.clone()
            }
        });
        items.push(OutItem {
            src: 0,
            idx: w.idx,
            name,
            dos: w.dos,
        });
    }
    if let Some(added) = &added {
        for idx in 0..added.entries.len() {
            items.push(OutItem {
                src: 1,
                idx,
                name: None,
                dos: None,
            });
        }
    }

    let parent = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // In a protected location (a folder whose ACL refuses creation) this becomes Io(5). Reading
    // the archive is already done, so it is mapped to the dedicated wording as a write denial
    // (elevation.md §6; #2710).
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| temp_file_denied_or(e, archive))?;
    {
        let mut out = Counting {
            inner: BufWriter::new(temp.as_file_mut()),
            pos: 0,
        };
        let comment = original.comment.clone();
        let mut srcs: Vec<&mut Src<'_>> = vec![&mut original];
        if let Some(added) = added.as_mut() {
            srcs.push(added);
        }
        write_archive(&mut srcs, &items, &comment, &mut out, cancel)?;
        out.flush().map_err(AppError::Io)?;
    }
    temp.as_file().sync_all().map_err(AppError::Io)?;
    check_cancel(cancel)?;

    // Close the readers before replacing.
    drop(added);
    drop(original);
    let temp_path = temp.into_temp_path();
    // On failure the Drop of `temp_path` deletes the temporary file (on success it is already
    // gone, so it has been `keep`-ed).
    replace_file_with(archive, temp_path, &Win32ReplaceOps)?;

    #[cfg(test)]
    {
        tests::record_replace(archive);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
