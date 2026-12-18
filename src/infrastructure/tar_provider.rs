use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::archive_entry_name::normalize_entry_path as normalize_path;
use crate::infrastructure::filetime_utils::unix_to_system_time;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io, io_or_recorded,
};
use crate::infrastructure::transfer_utils::check_cancellation;
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use liblzma::read::XzDecoder;
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// The reader of the archive that `open_tar` returns. The kind of decoder is decided by the
/// extension, so it is boxed.
type TarReader<'a> = Box<dyn Read + 'a>;

#[derive(Default)]
pub struct TarArchiveProvider;

fn ext_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_lowercase();
    for ext in ["tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.lz4"] {
        if name.ends_with(&format!(".{ext}")) {
            return Some(ext.to_string());
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
}

/// Opens the archive. The reader is an `ArchiveSource`, and the record of failures
/// ([`SourceFailure`]) is also returned to the caller.
fn open_tar<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<(tar::Archive<TarReader<'a>>, SourceFailure), AppError> {
    let ext = ext_of(archive_path).ok_or_else(|| {
        AppError::ArchiveError(ErrorDetail::key("error-detail-archive-unknown-extension"))
    })?;
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_tar_with(source, &ext)
}

/// The side that receives the reader. Picks the decoder by extension and puts it on a
/// `tar::Archive`. Tests pass a reader with failures injected (`testing::Script`) here (the same
/// form as `open_archive_with` of zip).
///
/// Before handing the reader to the decoder, takes a cloned handle of `failure()`. It is needed
/// to classify failures during the scan with [`tar_failure_or_io`] (#2120).
fn open_tar_with<'a, O: SourceOpener + 'a>(
    source: ArchiveSource<'a, O>,
    ext: &str,
) -> Result<(tar::Archive<TarReader<'a>>, SourceFailure), AppError> {
    let failure = source.failure();
    let reader: TarReader<'a> = match ext {
        "tar" => Box::new(source),
        "tar.gz" | "tgz" => Box::new(GzDecoder::new(source)),
        "tar.bz2" | "tbz2" => Box::new(BzDecoder::new(source)),
        "tar.xz" | "txz" => Box::new(XzDecoder::new(source)),
        "tar.zst" => Box::new(zstd::Decoder::new(source).map_err(AppError::Io)?),
        "tar.lz4" | "tlz4" => Box::new(lz4_flex::frame::FrameDecoder::new(source)),
        _ => {
            return Err(AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-unsupported-extension",
                vec![("ext", ext.to_string())],
            )));
        }
    };
    Ok((tar::Archive::new(reader), failure))
}

/// Drops a failure of `tar` / the decoder into `ArchiveError` **after looking at the reader's
/// record first** (#2120).
///
/// When the reader uses up its resumptions, `tar` and each decoder return the original I/O
/// failure as an `io::Error`, but `to_string()` drops `raw_os_error`, so a momentary NAS drop
/// shows up as "the archive is corrupt". The body is the format-independent [`failure_or_io`] (the
/// same delegation as `zip_failure_or_io`).
fn tar_failure_or_io(failure: &SourceFailure, e: io::Error) -> AppError {
    failure_or_io(failure, e, |e| AppError::ArchiveError(e.to_string().into()))
}

/// What the last pax `mtime` record of a header says.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PaxMtime {
    /// A date, or `None` for one a `SystemTime` cannot hold.
    Date(Option<SystemTime>),
    /// An empty value: POSIX deletes the keyword, from the global headers and the ustar field too.
    Deleted,
}

/// Reads the modification dates of the entries of one walk, in order (#3415).
///
/// The date of an entry is the `mtime` of its local pax extended header, else the `mtime` of the
/// global pax headers before it, else the ustar `mtime` field (POSIX `pax`, "Extended header
/// keyword precedence").
///
/// The ustar field holds at most 8589934591 seconds (March 2242). For a later date, the
/// `tar.exe` that ships with Windows (bsdtar) writes the right date into the pax header and a
/// base-256 value into the ustar field that decodes to a different, far later date; GNU tar with
/// `--format=posix` writes 0 there. Every other reader takes the pax record, and so does this one.
/// A record that is not a number is skipped. A date a `SystemTime` cannot hold is no date, so one
/// such entry no longer fails the whole listing.
///
/// The tar crate applies local pax headers itself but lists a global one as an entry of its own.
/// That entry keeps its own ustar date; its records apply to the entries after it, until the next
/// global header sets or deletes the date. A global header larger than [`MAX_GLOBAL_PAX_BYTES`] is
/// not read: the tar crate reads a pax body into memory whole, and the listing used to stream past
/// it.
#[derive(Default)]
struct EntryDates {
    global: Option<PaxMtime>,
}

/// The largest global pax header whose records are read (#3415). Real ones hold a few records
/// (`git archive` writes one `comment` of 52 bytes).
const MAX_GLOBAL_PAX_BYTES: u64 = 1 << 20;

impl EntryDates {
    fn mtime_of<R: Read>(&mut self, entry: &mut tar::Entry<'_, R>) -> Option<SystemTime> {
        if entry.header().entry_type().is_pax_global_extensions() {
            let small = entry
                .header()
                .size()
                .is_ok_and(|size| size <= MAX_GLOBAL_PAX_BYTES);
            if let Some(record) = small.then(|| pax_mtime(entry)).flatten() {
                self.global = Some(record);
            }
            return ustar_mtime(entry);
        }
        match pax_mtime(entry).or(self.global) {
            Some(PaxMtime::Date(time)) => time,
            // An empty value, local or global: no date, the ustar field included.
            Some(PaxMtime::Deleted) => None,
            None => ustar_mtime(entry),
        }
    }
}

/// The last `mtime` record in the pax header of `entry` (its local one, or the records of a global
/// header entry).
fn pax_mtime<R: Read>(entry: &mut tar::Entry<'_, R>) -> Option<PaxMtime> {
    let records = entry.pax_extensions().ok().flatten()?;
    records
        .filter_map(Result::ok)
        .filter(|record| record.key_bytes() == b"mtime")
        .filter_map(|record| match record.value().ok()? {
            "" => Some(PaxMtime::Deleted),
            text => parse_pax_time(text).map(PaxMtime::Date),
        })
        .last()
}
fn ustar_mtime<R: Read>(entry: &tar::Entry<'_, R>) -> Option<SystemTime> {
    entry
        .header()
        .mtime()
        .ok()
        .and_then(|secs| i64::try_from(secs).ok())
        .and_then(|secs| unix_to_system_time(secs, 0))
}

/// Reads a pax time record (`[-]seconds[.fraction]`, POSIX `pax` "extended header keyword
/// values"). `None` if it is not such a number; `Some(None)` if it is one that a `SystemTime`
/// cannot hold. Digits past nanoseconds are dropped.
fn parse_pax_time(text: &str) -> Option<Option<SystemTime>> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = body.split_once('.').unwrap_or((body, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    // All digits, so the only failure left is a number too large for any date.
    let Ok(secs) = whole.parse::<i64>() else {
        return Some(None);
    };
    let nanos = fraction
        .bytes()
        .chain(std::iter::repeat(b'0'))
        .take(9)
        .fold(0u32, |acc, digit| acc * 10 + u32::from(digit - b'0'));
    Some(match (negative, nanos) {
        (false, _) => unix_to_system_time(secs, nanos),
        (true, 0) => unix_to_system_time(-secs, 0),
        // -1.25 is 1.75 seconds before -0: one second further back, then forward.
        (true, _) => unix_to_system_time(-secs - 1, 1_000_000_000 - nanos),
    })
}

// The `*_in` functions below are the bodies that walk the entries of the archive returned by
// `open_tar` in order, and they **look at `cancel` at every entry boundary** (#2109). tar is a
// sequential format, and to advance to the next entry it skips the body of the previous entry
// (i.e. passes it through the outer decoder), so even a listing reads through the whole stream.
// The token passed to the reader (`ArchiveSource`) only affects the wait to resume after a
// transient error, and cancellation does not arrive unless the reader fails — for a tar of
// several GB on a NAS, the listing cannot be stopped until it finishes unless it is checked here.
//
// They are kept separate from the opening so that tests with the reader swapped out can call them
// (the same form as `entries_from` of cab). The granularity is one entry, and it does not stop
// while the body of a single huge entry is being skipped.
//
// `failure` is the record that `open_tar_with` took from the reader, and every failure during the
// scan is classified through `tar_failure_or_io` (#2120; `exists_in` was also aligned to the same
// rule in #2127).

/// The body of `list_entries`.
fn list_entries_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    failure: &SourceFailure,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let mut entries = Vec::new();
    let mut dates = EntryDates::default();

    for entry in archive
        .entries()
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let mut entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let path = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
        let name = normalize_path(&path.to_string_lossy());
        // Before any entry is skipped: a global pax header applies to the entries after it.
        let last_modified = dates.mtime_of(&mut entry);
        if name.is_empty() {
            continue;
        }
        let is_dir = entry.header().entry_type().is_dir();
        let size = entry.header().size().unwrap_or(0);

        entries.push(ArchiveEntry {
            name: name.clone(),
            path: name,
            is_dir,
            size,
            compressed_size: 0, // tar compresses as a whole: no per-entry compressed size
            last_modified,
        });
    }
    // A token set while the body of the last entry is being skipped cannot be seen in the loop
    // body, because the next `next()` returns `None`. Unless it is checked here, a canceled
    // listing is treated as a success with `Ok` (the merge point folds only `Err`; PR#2110 review
    // P2).
    check_cancellation(cancel)?;

    Ok(entries)
}

/// The body of `list_directory`.
fn list_directory_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    failure: &SourceFailure,
    internal_path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let target_dir = normalize_path(&internal_path.to_string_lossy());
    let target_prefix = if target_dir.is_empty() {
        String::new()
    } else {
        format!("{}/", target_dir)
    };

    let mut raw_entries: Vec<(String, bool, u64, Option<SystemTime>)> = Vec::new();
    let mut dates = EntryDates::default();
    for entry in archive
        .entries()
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let mut entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let path = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
        let name = normalize_path(&path.to_string_lossy());
        // Before any entry is skipped: a global pax header applies to the entries after it.
        let last_modified = dates.mtime_of(&mut entry);
        if name.is_empty() {
            continue;
        }
        if !target_prefix.is_empty() && !name.starts_with(&target_prefix) {
            continue;
        }
        let is_dir = entry.header().entry_type().is_dir();
        let size = entry.header().size().unwrap_or(0);
        raw_entries.push((name, is_dir, size, last_modified));
    }
    // Same as `list_entries_in` — look at a token set while the last body was being skipped
    // before the post-processing.
    check_cancellation(cancel)?;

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
                        last_modified: None,
                    })
                }
            } else {
                Some(ArchiveEntry {
                    name: relative_path.to_string(),
                    path: full_path,
                    is_dir: is_dir_entry,
                    size,
                    compressed_size: 0,
                    last_modified,
                })
            }
        })
        .fold(
            (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
            |(mut seen, mut acc), entry| {
                if let Some(&pos) = seen.get(&entry.name) {
                    // If an implicit directory was registered first, fill in with the date and
                    // time of the explicit entry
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

/// The body of `exists`. A failure of the reader is returned as `Err` rather than folded into
/// "absent" (#2127).
fn exists_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    failure: &SourceFailure,
    entry_path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<bool, AppError> {
    let path_str = normalize_path(&entry_path.to_string_lossy());
    if path_str.is_empty() {
        return Ok(true);
    }

    let dir_prefix = format!("{}/", path_str);

    for entry in archive
        .entries()
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let entry_path = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
        let name = normalize_path(&entry_path.to_string_lossy());
        if name == path_str || name.starts_with(&dir_prefix) {
            return Ok(true);
        }
    }
    // Even when the end is reached without finding it, look at a token set while the last body was
    // being skipped before answering "absent" (the same as the other 3 scans; #2141). Unless it
    // is checked here, a stopped check becomes `Ok(false)` = "definitely absent", and the side
    // that cannot be undone on that basis (cleaning up tags) acts.
    check_cancellation(cancel)?;

    Ok(false)
}

/// The body of `read_entry` / `read_entry_bounded`. Reads the entry contents up to the first
/// `limit` bytes.
fn read_entry_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    failure: &SourceFailure,
    entry_path: &Path,
    limit: u64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let path_str = normalize_path(&entry_path.to_string_lossy());

    for entry in archive
        .entries()
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let name = {
            let p = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
            normalize_path(&p.to_string_lossy())
        };
        if name == path_str {
            // Reading the body also comes as an `io::Error` that the decoder rewrapped, so look at
            // the reader's record first.
            return io_or_recorded(failure, read_prefix(entry, limit));
        }
    }
    // Even when the end is reached without finding it, look at a token set while the last body was
    // being skipped before answering "absent" (so that "Entry not found" does not appear even
    // though it was stopped).
    check_cancellation(cancel)?;

    Err(AppError::ArchiveError(ErrorDetail::key_with(
        "error-detail-archive-entry-not-found",
        vec![("path", path_str.to_string())],
    )))
}

impl ArchiveProvider for TarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &[
            "tar", "tar.gz", "tgz", "tar.bz2", "tbz2", "tar.xz", "txz", "tar.zst", "tar.lz4",
            "tlz4",
        ]
    }

    // The default implementation looks only at a single extension via path.extension(), so this is
    // overridden for compound extensions
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let file_name = file_name.to_lowercase();
        self.supported_extensions()
            .iter()
            .any(|ext| file_name.ends_with(&format!(".{ext}")))
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        list_entries_in(&mut archive, &failure, cancel)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        list_directory_in(&mut archive, &failure, internal_path, cancel)
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        // The root answers "present" without opening the archive (the contract of
        // `ArchiveProvider::exists`; the same order as 7z / zip). If it answered after opening, a
        // failure of the reader would become `Err` and the resolution of `archive.tar!/` could not
        // reach the listing — classifying the reason is the job of the enumeration.
        if normalize_path(&entry_path.to_string_lossy()).is_empty() {
            return Ok(true);
        }
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        exists_in(&mut archive, &failure, entry_path, cancel)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        read_entry_in(&mut archive, &failure, entry_path, u64::MAX, cancel)
    }

    /// Does not look at the size declared in the tar header, and bounds the number of bytes
    /// actually extracted with `limit` (#1091).
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        read_entry_in(&mut archive, &failure, entry_path, limit, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs::File;
    use std::io::Write;
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    const TEST_MTIME: u64 = 1_700_000_000;

    fn make_raw_tar() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        let data = b"Hello World";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(TEST_MTIME);
        header.set_cksum();
        builder
            .append_data(&mut header, "hello.txt", &data[..])
            .unwrap();

        let mut dir_header = tar::Header::new_gnu();
        dir_header.set_entry_type(tar::EntryType::Directory);
        dir_header.set_size(0);
        dir_header.set_mode(0o755);
        dir_header.set_cksum();
        builder
            .append_data(&mut dir_header, "folder/", std::io::empty())
            .unwrap();

        let inner_data = b"Inner";
        let mut inner_header = tar::Header::new_gnu();
        inner_header.set_size(inner_data.len() as u64);
        inner_header.set_mode(0o644);
        inner_header.set_mtime(TEST_MTIME);
        inner_header.set_cksum();
        builder
            .append_data(&mut inner_header, "folder/inner.txt", &inner_data[..])
            .unwrap();

        builder.into_inner().unwrap()
    }

    /// The same tree as `make_raw_tar()`, spelled the way `tar -cf x.tar -C dir .` writes it:
    /// `./`, `./folder/`, `./hello.txt`, `./folder/inner.txt` (#3050).
    ///
    /// The name is written into the header bytes directly — `Header::set_path` (and so
    /// `append_data`) of the tar crate silently drops a `./` prefix, so going through it would
    /// build the plain tree and the test would pass without exercising anything.
    fn make_raw_tar_dot_prefixed() -> Vec<u8> {
        fn append_raw(
            builder: &mut tar::Builder<Vec<u8>>,
            name: &str,
            entry_type: tar::EntryType,
            data: &[u8],
        ) {
            let mut header = tar::Header::new_gnu();
            let field = &mut header.as_gnu_mut().unwrap().name;
            assert!(
                name.len() <= field.len(),
                "{name:?} does not fit in the 100-byte name field"
            );
            field[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(entry_type);
            header.set_size(data.len() as u64);
            header.set_mode(if entry_type.is_dir() { 0o755 } else { 0o644 });
            header.set_mtime(TEST_MTIME);
            header.set_cksum();
            builder.append(&header, data).unwrap();
        }

        let mut builder = tar::Builder::new(Vec::new());
        append_raw(&mut builder, "./", tar::EntryType::Directory, b"");
        append_raw(&mut builder, "./folder/", tar::EntryType::Directory, b"");
        append_raw(
            &mut builder,
            "./hello.txt",
            tar::EntryType::Regular,
            b"Hello World",
        );
        append_raw(
            &mut builder,
            "./folder/inner.txt",
            tar::EntryType::Regular,
            b"Inner",
        );
        builder.into_inner().unwrap()
    }

    fn make_raw_tar_implicit_dirs() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        let data = b"content";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "a/b/c.txt", &data[..])
            .unwrap();

        builder.into_inner().unwrap()
    }

    fn create_tar_gz(path: &Path, raw_tar: &[u8]) {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = GzEncoder::new(file, Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_bz2(path: &Path, raw_tar: &[u8]) {
        use bzip2::Compression;
        use bzip2::write::BzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = BzEncoder::new(file, Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_xz(path: &Path, raw_tar: &[u8]) {
        use liblzma::write::XzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = XzEncoder::new(file, 6);
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_zst(path: &Path, raw_tar: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = zstd::Encoder::new(file, 0).unwrap();
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_lz4(path: &Path, raw_tar: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = lz4_flex::frame::FrameEncoder::new(file);
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn write_plain_tar(path: &Path, raw_tar: &[u8]) {
        std::fs::write(path, raw_tar).unwrap();
    }

    /// A function that wraps the bytes of a tar into a container format and writes it out.
    type ContainerWriter = fn(&Path, &[u8]);

    /// The list of container formats `open_tar` accepts (extension × encoder).
    ///
    /// The scanning logic of the tar itself is common regardless of format, and only the outer
    /// decompressor differs. So the contract is that the same tree is seen in every format, and
    /// the contents verified by `assert_tar_container` can be identical for every format. When a
    /// branch of `open_tar` is added, add one line here.
    const CONTAINER_FORMATS: &[(&str, ContainerWriter)] = &[
        ("test.tar", write_plain_tar),
        ("test.tar.gz", create_tar_gz),
        ("test.tgz", create_tar_gz),
        ("test.tar.bz2", create_tar_bz2),
        ("test.tbz2", create_tar_bz2),
        ("test.tar.xz", create_tar_xz),
        ("test.txz", create_tar_xz),
        ("test.tar.zst", create_tar_zst),
        ("test.tar.lz4", create_tar_lz4),
        ("test.tlz4", create_tar_lz4),
    ];

    /// For one container format, verifies that the tree structure of `make_raw_tar()` is fully
    /// visible.
    ///
    /// `label` is the file name (= the format). It is attached to every assert so that it is clear
    /// which format failed.
    fn assert_tar_container(archive_path: &Path, label: &str) {
        use std::time::{Duration, UNIX_EPOCH};
        let provider = TarArchiveProvider;
        let expected_mtime = UNIX_EPOCH + Duration::from_secs(TEST_MTIME);

        assert!(
            provider.supports(archive_path),
            "{label}: should handle this extension"
        );

        // list_entries: flat enumeration by full path
        let entries = provider
            .list_entries(archive_path, None)
            .unwrap_or_else(|e| panic!("{label}: list_entries failed: {e}"));
        assert!(
            entries.iter().any(|e| e.name == "hello.txt" && !e.is_dir),
            "{label}: the file directly under the root should be listed"
        );
        assert!(
            entries.iter().any(|e| e.name == "folder" && e.is_dir),
            "{label}: the explicit directory entry should be listed"
        );
        assert!(
            entries
                .iter()
                .any(|e| e.name == "folder/inner.txt" && !e.is_dir),
            "{label}: the file below should be listed by its full path"
        );

        // exists
        assert!(
            provider
                .exists(archive_path, Path::new("hello.txt"), None)
                .unwrap(),
            "{label}: exists(file)"
        );
        assert!(
            provider
                .exists(archive_path, Path::new("folder"), None)
                .unwrap(),
            "{label}: exists(directory)"
        );
        assert!(
            provider
                .exists(archive_path, Path::new("folder/inner.txt"), None)
                .unwrap(),
            "{label}: exists(file below)"
        );
        assert!(
            !provider
                .exists(archive_path, Path::new("nonexistent"), None)
                .unwrap(),
            "{label}: must not return true for a name that does not exist"
        );

        // list_directory(root): returns only the direct children, by name
        let root = provider
            .list_directory(archive_path, Path::new(""), None)
            .unwrap_or_else(|e| panic!("{label}: list_directory(root) failed: {e}"));
        assert_eq!(root.len(), 2, "{label}: 2 entries directly under the root");
        let hello = root
            .iter()
            .find(|e| e.name == "hello.txt")
            .unwrap_or_else(|| panic!("{label}: hello.txt is missing directly under the root"));
        assert!(!hello.is_dir, "{label}: hello.txt is a file");
        assert_eq!(
            hello.last_modified,
            Some(expected_mtime),
            "{label}: the mtime of the tar header should arrive"
        );
        assert!(
            root.iter().any(|e| e.name == "folder" && e.is_dir),
            "{label}: folder should be directly under the root"
        );

        // list_directory(subdirectory)
        let sub = provider
            .list_directory(archive_path, Path::new("folder"), None)
            .unwrap_or_else(|e| panic!("{label}: list_directory(folder) failed: {e}"));
        assert_eq!(sub.len(), 1, "{label}: 1 entry directly under folder");
        let inner = sub
            .iter()
            .find(|e| e.name == "inner.txt")
            .unwrap_or_else(|| panic!("{label}: inner.txt is missing directly under folder"));
        assert!(!inner.is_dir, "{label}: inner.txt is a file");
        assert_eq!(
            inner.last_modified,
            Some(expected_mtime),
            "{label}: the mtime should also arrive for the file below"
        );

        // read_entry
        assert_eq!(
            provider
                .read_entry(archive_path, Path::new("hello.txt"), None)
                .unwrap_or_else(|e| panic!("{label}: read_entry(hello.txt) failed: {e}")),
            b"Hello World",
            "{label}: contents of the file directly under the root"
        );
        assert_eq!(
            provider
                .read_entry(archive_path, Path::new("folder/inner.txt"), None)
                .unwrap_or_else(|e| panic!("{label}: read_entry(folder/inner.txt) failed: {e}")),
            b"Inner",
            "{label}: contents of the file below"
        );
        assert!(
            provider
                .read_entry(archive_path, Path::new("nonexistent"), None)
                .is_err(),
            "{label}: reading an entry that does not exist should be an error"
        );
    }

    /// Every container format exposes the same tree structure (#709).
    ///
    /// Previously there was a separate test per format, and the `*_extension` ones looked only at
    /// `supports` and the existence of one file. Moving to a table-driven form makes the depth of
    /// verification the same for all formats.
    #[test]
    fn all_container_formats_expose_the_same_tree() {
        let temp_dir = tempfile::tempdir().unwrap();
        let raw_tar = make_raw_tar();

        for (file_name, write) in CONTAINER_FORMATS {
            let archive_path = temp_dir.path().join(file_name);
            write(&archive_path, &raw_tar);
            assert_tar_container(&archive_path, file_name);
        }
    }

    /// A tar whose entries start with `./` (`tar -C dir .`) exposes the same tree as the plain
    /// one in every container format, instead of a single `.` row (#3050). Fails with a mutation
    /// that stops dropping the `.` segments in `normalize_path`.
    #[test]
    fn dot_prefixed_entries_expose_the_same_tree() {
        let raw_tar = make_raw_tar_dot_prefixed();

        // Premise: the fixture really carries the `./` spelling (the tar crate's builder would
        // have dropped it, and the test would then prove nothing).
        let names: Vec<String> = tar::Archive::new(&raw_tar[..])
            .entries()
            .unwrap()
            .map(|e| String::from_utf8_lossy(&e.unwrap().path_bytes()).into_owned())
            .collect();
        assert_eq!(
            names,
            ["./", "./folder/", "./hello.txt", "./folder/inner.txt"],
            "the fixture should keep the ./ prefix"
        );

        let temp_dir = tempfile::tempdir().unwrap();
        for (file_name, write) in CONTAINER_FORMATS {
            let archive_path = temp_dir.path().join(file_name);
            write(&archive_path, &raw_tar);
            assert_tar_container(&archive_path, &format!("./-prefixed {file_name}"));
        }
    }

    /// An entry beyond the limit returns only the first `limit` bytes (#1091).
    ///
    /// A tar is an uncompressed concatenation, but the extraction of the outer gz/xz/zst and the
    /// like stops at the limit. Here we confirm that the cutting out of the entry follows the
    /// limit (verification of the boundary itself is the job of the "input with a broken tail"
    /// tests of `gz_provider` / `zip_provider`).
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("prefix.tar.gz");

        let payload: Vec<u8> = std::iter::repeat_n(b'k', 8192).collect();
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.bin", &payload[..])
            .unwrap();
        create_tar_gz(&archive_path, &builder.into_inner().unwrap());

        let provider = TarArchiveProvider;
        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new("big.bin"), 100, None)
            .expect("Failed to read entry");
        assert_eq!(prefix, &payload[..100]);

        // If the limit is larger than the whole entry, nothing is truncated.
        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("big.bin"), 1 << 20, None)
            .expect("Failed to read entry");
        assert_eq!(whole, payload);
    }

    #[test]
    fn test_implicit_directories() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar_implicit_dirs());

        let provider = TarArchiveProvider;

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

        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        let a = provider
            .list_directory(&archive_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    #[test]
    fn test_supports_compound_extensions() {
        let provider = TarArchiveProvider;

        assert!(provider.supports(Path::new("file.tar.gz")));
        assert!(provider.supports(Path::new("file.tgz")));
        assert!(provider.supports(Path::new("file.tar.bz2")));
        assert!(provider.supports(Path::new("file.tbz2")));
        assert!(provider.supports(Path::new("file.tar.xz")));
        assert!(provider.supports(Path::new("file.txz")));
        assert!(provider.supports(Path::new("file.tar.zst")));
        assert!(provider.supports(Path::new("file.tar.lz4")));
        assert!(provider.supports(Path::new("file.tlz4")));

        // Case-insensitive
        assert!(provider.supports(Path::new("file.TAR.GZ")));
        assert!(provider.supports(Path::new("file.TGZ")));
        assert!(provider.supports(Path::new("file.TAR.BZ2")));

        // Non-matching
        assert!(!provider.supports(Path::new("file.zip")));
        assert!(!provider.supports(Path::new("file.gz"))); // a plain .gz is not a tar family
        assert!(provider.supports(Path::new("file.tar")));
        assert!(!provider.supports(Path::new("file.txt")));
    }

    #[test]
    fn test_list_directory_implicit_dir_last_modified_is_none() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar_implicit_dirs());

        let provider = TarArchiveProvider;
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        // An implicit directory has no header, so last_modified is None
        let dir_entry = root.iter().find(|e| e.name == "a" && e.is_dir).unwrap();
        assert_eq!(dir_entry.last_modified, None);
    }

    #[test]
    fn test_explicit_dir_after_file_gets_mtime() {
        use std::time::{Duration, UNIX_EPOCH};

        // Build by hand a tar in which the file comes before the dir entry
        let mut builder = tar::Builder::new(Vec::new());

        // 1. Add folder/inner.txt first
        let inner_data = b"Inner";
        let mut inner_header = tar::Header::new_gnu();
        inner_header.set_size(inner_data.len() as u64);
        inner_header.set_mode(0o644);
        inner_header.set_mtime(TEST_MTIME);
        inner_header.set_cksum();
        builder
            .append_data(&mut inner_header, "folder/inner.txt", &inner_data[..])
            .unwrap();

        // 2. Add the explicit folder/ entry afterwards
        let mut dir_header = tar::Header::new_gnu();
        dir_header.set_entry_type(tar::EntryType::Directory);
        dir_header.set_size(0);
        dir_header.set_mode(0o755);
        dir_header.set_mtime(TEST_MTIME);
        dir_header.set_cksum();
        builder
            .append_data(&mut dir_header, "folder/", std::io::empty())
            .unwrap();

        let raw_tar = builder.into_inner().unwrap();
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.gz");
        create_tar_gz(&archive_path, &raw_tar);

        let provider = TarArchiveProvider;
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        let dir_entry = root
            .iter()
            .find(|e| e.name == "folder" && e.is_dir)
            .unwrap();
        assert_eq!(
            dir_entry.last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(TEST_MTIME)),
            "the date and time of the explicit directory entry should be filled in afterwards"
        );
    }

    // ---- Dates past what the ustar field or a `SystemTime` holds (#3415) ----

    /// 2300-01-01 00:00:00 UTC.
    const YEAR_2300: u64 = 10_413_792_000;
    /// What the Windows `tar.exe` writes into the ustar field (base-256) for a file dated
    /// 2300-01-01, decoded: a date past what a `SystemTime` holds.
    const TAR_EXE_USTAR_2300: u64 = 2_665_930_752_032;

    /// One pax record: `<length> <key>=<value>\n`, where the length counts the whole record.
    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        while format!("{len}").len() + body.len() != len {
            len += 1;
        }
        format!("{len}{body}").into_bytes()
    }

    /// Appends a file whose ustar `mtime` is `ustar_mtime`, preceded by a pax extended header
    /// holding `pax_mtime` when there is one — the layout the Windows `tar.exe` writes.
    fn append_dated(
        builder: &mut tar::Builder<Vec<u8>>,
        name: &str,
        ustar_mtime: u64,
        pax_mtime: Option<&str>,
    ) {
        let records: Vec<&str> = pax_mtime.into_iter().collect();
        append_with_pax_mtimes(builder, name, ustar_mtime, &records);
    }

    /// `append_dated` with any number of `mtime` records in the local pax header (none: no
    /// header).
    fn append_with_pax_mtimes(
        builder: &mut tar::Builder<Vec<u8>>,
        name: &str,
        ustar_mtime: u64,
        pax_mtimes: &[&str],
    ) {
        if !pax_mtimes.is_empty() {
            append_pax_header(builder, tar::EntryType::XHeader, name, 0, pax_mtimes);
        }
        let data = b"dated";
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(ustar_mtime);
        header.set_cksum();
        builder.append_data(&mut header, name, &data[..]).unwrap();
    }

    /// A tar holding `normal.txt` at the root and `folder/dated.txt` written by `append_dated`.
    fn dated_tar_gz(dir: &Path, ustar_mtime: u64, pax_mtime: Option<&str>) -> std::path::PathBuf {
        let mut builder = tar::Builder::new(Vec::new());
        append_dated(&mut builder, "normal.txt", TEST_MTIME, None);
        append_dated(&mut builder, "folder/dated.txt", ustar_mtime, pax_mtime);
        let archive_path = dir.join("dated.tar.gz");
        create_tar_gz(&archive_path, &builder.into_inner().unwrap());
        archive_path
    }

    /// The modification date of `folder/dated.txt` from both listings, after checking that every
    /// item is listed and the normal date is unchanged.
    fn dated_entry_mtime(archive_path: &Path) -> Option<SystemTime> {
        use std::time::UNIX_EPOCH;
        let provider = TarArchiveProvider;
        let all = provider.list_entries(archive_path, None).unwrap();
        let normal = all.iter().find(|e| e.path == "normal.txt").unwrap();
        assert_eq!(
            normal.last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(TEST_MTIME))
        );
        let from_entries = all
            .iter()
            .find(|e| e.path == "folder/dated.txt")
            .unwrap()
            .last_modified;
        let root = provider
            .list_directory(archive_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root.len(), 2, "{root:?}");
        let folder = provider
            .list_directory(archive_path, Path::new("folder"), None)
            .unwrap();
        assert_eq!(folder.len(), 1, "{folder:?}");
        assert_eq!(
            folder[0].last_modified, from_entries,
            "both listings read the same date"
        );
        from_entries
    }

    /// The Windows `tar.exe` case: the pax record (2300-01-01) wins over the base-256 ustar value,
    /// which is past what a `SystemTime` holds and used to fail the whole archive.
    #[test]
    fn tar_exe_pax_mtime_wins_over_base256_ustar() {
        use std::time::UNIX_EPOCH;
        let temp_dir = tempfile::tempdir().unwrap();
        let archive = dated_tar_gz(
            temp_dir.path(),
            TAR_EXE_USTAR_2300,
            Some(&YEAR_2300.to_string()),
        );
        assert_eq!(
            dated_entry_mtime(&archive),
            Some(UNIX_EPOCH + Duration::from_secs(YEAR_2300))
        );
    }

    /// GNU tar `--format=posix`: 0 in the ustar field and the date (with a fraction) only in the
    /// pax record, which is shown instead of 1970.
    #[test]
    fn pax_mtime_is_used_over_a_zero_ustar_field() {
        use std::time::UNIX_EPOCH;
        let temp_dir = tempfile::tempdir().unwrap();
        let archive = dated_tar_gz(temp_dir.path(), 0, Some(&format!("{YEAR_2300}.25")));
        assert_eq!(
            dated_entry_mtime(&archive),
            Some(UNIX_EPOCH + Duration::from_millis(YEAR_2300 * 1000 + 250))
        );
    }

    /// GNU tar `--mtime=@1099511627776`: no pax record and a ustar value past what a `SystemTime`
    /// holds. Only that date is missing; the archive still lists every item.
    #[test]
    fn ustar_mtime_past_limit_without_pax_is_no_date() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive = dated_tar_gz(temp_dir.path(), 1_099_511_627_776, None);
        assert_eq!(dated_entry_mtime(&archive), None);
    }

    /// A pax record past what a `SystemTime` holds is no date too; it does not fall back to the
    /// ustar field, which is only a stand-in for the record.
    #[test]
    fn pax_mtime_past_limit_is_no_date() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive = dated_tar_gz(temp_dir.path(), TEST_MTIME, Some("99999999999999"));
        assert_eq!(dated_entry_mtime(&archive), None);
    }

    /// A pax record that is not a number falls back to the ustar field.
    #[test]
    fn malformed_pax_mtime_falls_back_to_ustar() {
        use std::time::UNIX_EPOCH;
        let temp_dir = tempfile::tempdir().unwrap();
        let archive = dated_tar_gz(temp_dir.path(), TEST_MTIME, Some("soon"));
        assert_eq!(
            dated_entry_mtime(&archive),
            Some(UNIX_EPOCH + Duration::from_secs(TEST_MTIME))
        );
    }

    /// A pax header entry of `kind` holding one `mtime` record per value. A global one is named
    /// `name` (it is listed as an entry); a local one is named after the file it describes.
    fn append_pax_header(
        builder: &mut tar::Builder<Vec<u8>>,
        kind: tar::EntryType,
        name: &str,
        ustar_mtime: u64,
        mtimes: &[&str],
    ) {
        let records: Vec<u8> = mtimes
            .iter()
            .flat_map(|value| pax_record("mtime", value))
            .collect();
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(kind);
        header.set_size(records.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(ustar_mtime);
        header.set_cksum();
        let path = if kind == tar::EntryType::XGlobalHeader {
            name.to_string()
        } else {
            format!("PaxHeader/{name}")
        };
        builder
            .append_data(&mut header, path, &records[..])
            .unwrap();
    }

    /// The dates of every entry from both listings, which must agree.
    fn dates_by_path(
        builder: tar::Builder<Vec<u8>>,
    ) -> std::collections::HashMap<String, Option<SystemTime>> {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dates.tar.gz");
        create_tar_gz(&archive_path, &builder.into_inner().unwrap());
        let all: std::collections::HashMap<_, _> = TarArchiveProvider
            .list_entries(&archive_path, None)
            .unwrap()
            .into_iter()
            .map(|e| (e.path, e.last_modified))
            .collect();
        let folder = TarArchiveProvider
            .list_directory(&archive_path, Path::new("folder"), None)
            .unwrap();
        for entry in folder {
            assert_eq!(all[&entry.path], entry.last_modified, "{}", entry.path);
        }
        all
    }

    /// A global pax `mtime` applies to the entries after it that have no local one, inside a
    /// folder too; a local record wins; an empty global value deletes the date of the entries after it,
    /// the ustar field included. The global header entry
    /// keeps its own ustar date (POSIX `pax`, "Extended header keyword precedence").
    #[test]
    fn global_pax_mtime_applies_to_the_entries_after_it() {
        use std::time::UNIX_EPOCH;
        let at = |secs: u64| Some(UNIX_EPOCH + Duration::from_secs(secs));
        let mut builder = tar::Builder::new(Vec::new());
        append_dated(&mut builder, "before.txt", TEST_MTIME, None);
        let year = YEAR_2300.to_string();
        append_pax_header(
            &mut builder,
            tar::EntryType::XGlobalHeader,
            "pax_global_header",
            TEST_MTIME,
            &[&year],
        );
        append_dated(&mut builder, "folder/zero.txt", 0, None);
        append_dated(&mut builder, "folder/local.txt", 0, Some("1234"));
        append_pax_header(
            &mut builder,
            tar::EntryType::XGlobalHeader,
            "pax_global_header_end",
            TEST_MTIME,
            &[""],
        );
        append_dated(&mut builder, "after.txt", TEST_MTIME + 1, None);

        let dates = dates_by_path(builder);
        assert_eq!(dates["before.txt"], at(TEST_MTIME));
        assert_eq!(dates["pax_global_header"], at(TEST_MTIME));
        assert_eq!(dates["folder/zero.txt"], at(YEAR_2300));
        assert_eq!(dates["folder/local.txt"], at(1234));
        assert_eq!(dates["pax_global_header_end"], at(TEST_MTIME));
        assert_eq!(
            dates["after.txt"], None,
            "an empty global value deletes the date"
        );
    }

    /// A global pax header larger than `MAX_GLOBAL_PAX_BYTES` is not read into memory: its
    /// records do not apply, and the listing still reads past it.
    #[test]
    fn oversized_global_pax_header_is_not_read() {
        use std::time::UNIX_EPOCH;
        let padding = "x".repeat(MAX_GLOBAL_PAX_BYTES as usize);
        let mut records = pax_record("comment", &padding);
        records.extend(pax_record("mtime", &YEAR_2300.to_string()));
        let mut global = tar::Header::new_ustar();
        global.set_entry_type(tar::EntryType::XGlobalHeader);
        global.set_size(records.len() as u64);
        global.set_mode(0o644);
        global.set_mtime(TEST_MTIME);
        global.set_cksum();
        let mut builder = tar::Builder::new(Vec::new());
        builder
            .append_data(&mut global, "pax_global_header", &records[..])
            .unwrap();
        append_dated(&mut builder, "folder/after.txt", TEST_MTIME, None);

        let dates = dates_by_path(builder);
        assert_eq!(
            dates["folder/after.txt"],
            Some(UNIX_EPOCH + Duration::from_secs(TEST_MTIME))
        );
    }
    /// An empty local `mtime` deletes the date: the ustar field and a global record are not used,
    /// and an earlier local record in the same header is overridden.
    #[test]
    fn empty_pax_mtime_deletes_the_date() {
        let mut builder = tar::Builder::new(Vec::new());
        let year = YEAR_2300.to_string();
        append_pax_header(
            &mut builder,
            tar::EntryType::XGlobalHeader,
            "pax_global_header",
            TEST_MTIME,
            &[&year],
        );
        append_with_pax_mtimes(&mut builder, "folder/empty.txt", TEST_MTIME, &[""]);
        append_with_pax_mtimes(&mut builder, "folder/later.txt", TEST_MTIME, &["1234", ""]);

        let dates = dates_by_path(builder);
        assert_eq!(dates["folder/empty.txt"], None);
        assert_eq!(dates["folder/later.txt"], None);
    }
    #[test]
    fn pax_time_records_are_read_as_posix_writes_them() {
        use std::time::UNIX_EPOCH;
        let before = |millis: u64| UNIX_EPOCH.checked_sub(Duration::from_millis(millis));
        assert_eq!(parse_pax_time("-1.25"), Some(before(1250)));
        assert_eq!(parse_pax_time("-0.5"), Some(before(500)));
        assert_eq!(parse_pax_time("-3"), Some(before(3000)));
        assert_eq!(
            parse_pax_time("1.000000001999"),
            Some(Some(UNIX_EPOCH + Duration::new(1, 1)))
        );
        assert_eq!(
            parse_pax_time("12."),
            Some(Some(UNIX_EPOCH + Duration::from_secs(12)))
        );
        assert_eq!(parse_pax_time("99999999999999999999"), Some(None));
        for not_a_number in ["", "-", ".5", "1e5", "+1", " 1", "1.2.3", "１"] {
            assert_eq!(parse_pax_time(not_a_number), None, "{not_a_number:?}");
        }
    }

    // ---- Cancellation at the entry boundary (#2109) ----

    /// The size of the body of one entry. Made a multiple of 512 to eliminate the trailing
    /// padding, so that the byte consumption can be written as an equation of the stride.
    const STRIPE_BODY: u64 = 4096;
    /// The number of bytes one entry occupies (header 512 + body).
    const STRIPE: u64 = 512 + STRIPE_BODY;
    const STRIPE_COUNT: u64 = 8;

    /// A tar of 8 entries `e0.bin` to `e7.bin`, each body 4096 B. With GNU headers and short
    /// names no accompanying long-name entry appears, and the header of the k-th entry is placed
    /// at `k * STRIPE`.
    fn make_striped_tar() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for k in 0..STRIPE_COUNT {
            let body: Vec<u8> = std::iter::repeat_n(k as u8, STRIPE_BODY as usize).collect();
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("e{k}.bin"), &body[..])
                .unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// A reader that sets the token right after the `read` at which the cumulative bytes read
    /// reach `at` or more. The cumulative count can be read from outside via `consumed` (the
    /// amount tar skipped over the bodies = how far it advanced).
    struct CancelAtOffset<'t> {
        inner: std::io::Cursor<Vec<u8>>,
        token: &'t AtomicBool,
        at: u64,
        consumed: Rc<Cell<u64>>,
    }

    impl Read for CancelAtOffset<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.consumed.set(self.consumed.get() + n as u64);
            if self.consumed.get() >= self.at {
                self.token.store(true, Ordering::Relaxed);
            }
            Ok(n)
        }
    }

    /// An archive whose token is set at `at`, and the observation port for its cumulative read
    /// amount.
    fn striped_archive<'t>(
        token: &'t AtomicBool,
        at: u64,
    ) -> (tar::Archive<TarReader<'t>>, Rc<Cell<u64>>) {
        let consumed = Rc::new(Cell::new(0u64));
        let reader = CancelAtOffset {
            inner: std::io::Cursor::new(make_striped_tar()),
            token,
            at,
            consumed: consumed.clone(),
        };
        (tar::Archive::new(Box::new(reader)), consumed)
    }

    /// The 3 operations with a scan whose type is `Result`. `exists` returns `bool`, so it is
    /// looked at separately. The reader is `CancelAtOffset` (not an `ArchiveSource`), so an empty
    /// record is passed.
    type Walk =
        fn(&mut tar::Archive<TarReader<'_>>, Option<&AtomicBool>) -> Result<usize, AppError>;
    const WALKS: &[(&str, Walk)] = &[
        ("list_entries", |a, c| {
            list_entries_in(a, &SourceFailure::new(), c).map(|v| v.len())
        }),
        ("list_directory", |a, c| {
            list_directory_in(a, &SourceFailure::new(), Path::new(""), c).map(|v| v.len())
        }),
        ("read_entry", |a, c| {
            read_entry_in(a, &SourceFailure::new(), Path::new("e7.bin"), u64::MAX, c)
                .map(|v| v.len())
        }),
    ];

    /// The point at which the header of e3 has been fully read (= where the token is set). If it
    /// stops here, the body of e3 is not read and it does not advance to the header of e4.
    const CANCEL_AT: u64 = 3 * STRIPE + 512;

    /// The scan becomes `OperationCancelled` at the next entry boundary after the token is set,
    /// and reads no further (#2109). A mutation that removes the boundary check reads to the end
    /// with `Ok` and fails.
    #[test]
    fn listing_stops_at_the_entry_boundary_when_cancelled() {
        for (label, walk) in WALKS {
            let token = AtomicBool::new(false);
            let (mut archive, consumed) = striped_archive(&token, CANCEL_AT);
            let err = walk(&mut archive, Some(&token))
                .expect_err(&format!("{label}: returned Ok even though it was stopped"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: returned something other than OperationCancelled: {err}"
            );
            assert_eq!(
                consumed.get(),
                CANCEL_AT,
                "{label}: read past the boundary (advanced into the body of e3 or the header of e4)"
            );
        }
    }

    /// A token set while the body of the last entry is being skipped also becomes
    /// `OperationCancelled` (PR#2110 review P2). The following `next()` returns `None` and does
    /// not pass through the check in the loop body, so a mutation that removes the post-scan check
    /// fails with `Ok` (`read_entry` with "Entry not found").
    #[test]
    fn a_cancel_during_the_last_body_is_still_reported() {
        // The token is set at the read right after the header of e7 is fully read (= skipping the
        // body of e7).
        let in_last_body = 7 * STRIPE + 512 + 1;
        let walks: [(&str, Walk); 3] = [
            ("list_entries", |a, c| {
                list_entries_in(a, &SourceFailure::new(), c).map(|v| v.len())
            }),
            ("list_directory", |a, c| {
                list_directory_in(a, &SourceFailure::new(), Path::new(""), c).map(|v| v.len())
            }),
            // Run to the end with a name that is not found.
            ("read_entry", |a, c| {
                read_entry_in(
                    a,
                    &SourceFailure::new(),
                    Path::new("missing.bin"),
                    u64::MAX,
                    c,
                )
                .map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let token = AtomicBool::new(false);
            let (mut archive, consumed) = striped_archive(&token, in_last_body);
            let err = walk(&mut archive, Some(&token)).expect_err(&format!(
                "{label}: returned Ok though stopped in the last body"
            ));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: returned something other than OperationCancelled: {err}"
            );
            assert!(
                consumed.get() >= STRIPE_COUNT * STRIPE,
                "{label}: the premise is broken (did not reach skipping the last body: {})",
                consumed.get()
            );
        }
    }

    /// `exists` does not fold a failure of the reader, so when stopped it is
    /// `Err(OperationCancelled)` (even when looking for an entry that exists; #2127).
    #[test]
    fn exists_reports_cancelled_at_the_entry_boundary() {
        let token = AtomicBool::new(false);
        let (mut archive, consumed) = striped_archive(&token, CANCEL_AT);
        let err = exists_in(
            &mut archive,
            &SourceFailure::new(),
            Path::new("e7.bin"),
            Some(&token),
        )
        .expect_err("returned Ok even though it was stopped");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "returned something other than OperationCancelled: {err}"
        );
        assert_eq!(consumed.get(), CANCEL_AT, "read past the boundary");
    }

    /// `exists` too looks at a token set in the middle of the last body, when it ran to the end
    /// without finding the entry, before answering "absent" (#2141; the other 3 scans were aligned
    /// in PR#2110 review P2). A mutation that removes the post-loop check fails with `Ok(false)`
    /// (= "definitely absent").
    #[test]
    fn exists_reports_a_cancel_during_the_last_body() {
        let in_last_body = 7 * STRIPE + 512 + 1;
        let token = AtomicBool::new(false);
        let (mut archive, consumed) = striped_archive(&token, in_last_body);
        let err = exists_in(
            &mut archive,
            &SourceFailure::new(),
            Path::new("missing.bin"),
            Some(&token),
        )
        .expect_err("returned Ok though stopped in the last body");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "returned something other than OperationCancelled: {err}"
        );
        assert!(
            consumed.get() >= STRIPE_COUNT * STRIPE,
            "the premise is broken (did not reach skipping the last body: {})",
            consumed.get()
        );
    }

    /// Control: if the token is not set, the reader flows to the end and all 3 operations answer
    /// normally (pins that `CancelAtOffset` itself does not break reading).
    #[test]
    fn listing_reads_to_the_end_when_not_cancelled() {
        // Everything up to the bodies of all 8 entries. How many terminating zero blocks are read
        // before cutting off is up to the tar crate (0.4.46 reads one), so check against a lower
        // bound.
        let all_bodies = STRIPE_COUNT * STRIPE;
        for (label, walk) in WALKS {
            let token = AtomicBool::new(false);
            let (mut archive, consumed) = striped_archive(&token, u64::MAX);
            let n = walk(&mut archive, Some(&token))
                .unwrap_or_else(|e| panic!("{label}: failed though not stopped: {e}"));
            let expected = if *label == "read_entry" {
                STRIPE_BODY as usize
            } else {
                STRIPE_COUNT as usize
            };
            assert_eq!(n, expected, "{label}: count / number of bytes");
            assert!(!token.load(Ordering::Relaxed), "{label}: the token is set");
            if *label != "read_entry" {
                assert!(
                    consumed.get() >= all_bodies,
                    "{label}: did not read to the end ({} < {all_bodies})",
                    consumed.get()
                );
            }
        }

        let token = AtomicBool::new(false);
        let (mut archive, _) = striped_archive(&token, u64::MAX);
        assert!(
            exists_in(
                &mut archive,
                &SourceFailure::new(),
                Path::new("e7.bin"),
                Some(&token)
            )
            .unwrap()
        );
    }

    /// The 5 methods of the trait hand the `cancel` they received to the scan (self-review
    /// medium). The 3 above call `*_in` directly, so a mutation that drops `cancel` on the trait
    /// side is caught only here. Even with the token set, `ArchiveSource::open` can open (the
    /// token affects only the wait to resume), so the expectation is that it fails at the check of
    /// the first entry boundary.
    #[test]
    fn trait_methods_hand_the_token_to_the_walk() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("striped.tar.gz");
        create_tar_gz(&archive_path, &make_striped_tar());
        let provider = TarArchiveProvider;
        let cancelled = AtomicBool::new(true);
        let target = Path::new("e7.bin");

        let results: [(&str, Result<usize, AppError>); 4] = [
            (
                "list_entries",
                provider
                    .list_entries(&archive_path, Some(&cancelled))
                    .map(|v| v.len()),
            ),
            (
                "list_directory",
                provider
                    .list_directory(&archive_path, Path::new(""), Some(&cancelled))
                    .map(|v| v.len()),
            ),
            (
                "read_entry",
                provider
                    .read_entry(&archive_path, target, Some(&cancelled))
                    .map(|v| v.len()),
            ),
            (
                "read_entry_bounded",
                provider
                    .read_entry_bounded(&archive_path, target, 16, Some(&cancelled))
                    .map(|v| v.len()),
            ),
        ];
        for (label, result) in results {
            let err = result.expect_err(&format!("{label}: Ok though a set token was passed"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: returned something other than OperationCancelled: {err}"
            );
        }
        let exists_err = provider
            .exists(&archive_path, target, Some(&cancelled))
            .expect_err("exists: Ok though a set token was passed");
        assert!(
            matches!(exists_err, AppError::OperationCancelled),
            "exists: returned something other than OperationCancelled: {exists_err}"
        );

        // Control: if it is not set, the same archive can be read normally.
        let live = AtomicBool::new(false);
        assert_eq!(
            provider
                .list_directory(&archive_path, Path::new(""), Some(&live))
                .unwrap()
                .len(),
            STRIPE_COUNT as usize
        );
        assert!(provider.exists(&archive_path, target, Some(&live)).unwrap());
    }

    // ---- The reader's record (#2120) ----

    /// A deterministic pseudo-random sequence (LCG). The same generator expression as
    /// `archive_source::tests::pseudo_random_bytes`. Makes the body incompressible so that the gz
    /// bytes are of the same order as the body (to fail at the position `len / 2`, a length is
    /// needed at which the reader calls `read` several times).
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

    /// The bytes of `raw_tar` wrapped in gz (for putting on a `Script`).
    fn gz_bytes(raw_tar: &[u8]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap()
    }

    /// Opens with `open_tar_with(…, "tar.gz")`, using a `Script` as the reader.
    fn open_scripted_tar_gz(
        script: crate::infrastructure::local_filesystem::archive_source::testing::Script,
    ) -> (tar::Archive<TarReader<'static>>, SourceFailure) {
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");
        open_tar_with(source, "tar.gz").expect("creating the decoder does not touch the reader")
    }

    /// **If the reader cannot finish resuming during the scan, it comes back as `Io`, not
    /// `ArchiveError`** (#2120). `tar` and the decoders return an I/O failure of the reader as
    /// their own error, so unless the scan looks at the reader's record first, a failure on the
    /// environment's side (a momentary NAS drop) turns into "the archive is corrupt". Fails with a
    /// mutation that turns `map_err` back into `ArchiveError(e.to_string())`.
    #[test]
    fn a_source_failure_while_walking_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = gz_bytes(&make_raw_tar());
        // Keeps failing beyond 3 scans × (first attempt + MAX_RETRIES) — even if it resumes, it
        // gives up in the end.
        type FailingWalk =
            fn(&mut tar::Archive<TarReader<'_>>, &SourceFailure) -> Result<usize, AppError>;
        let walks: [(&str, FailingWalk); 3] = [
            ("list_entries", |a, f| {
                list_entries_in(a, f, None).map(|v| v.len())
            }),
            ("list_directory", |a, f| {
                list_directory_in(a, f, Path::new(""), None).map(|v| v.len())
            }),
            ("read_entry", |a, f| {
                read_entry_in(a, f, Path::new("hello.txt"), u64::MAX, None).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let script = Script::new(bytes.clone());
            for _ in 0..10 {
                script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
            }
            let (mut archive, failure) = open_scripted_tar_gz(script);
            let err = walk(&mut archive, &failure).expect_err(&format!(
                "{label}: the scan succeeded even though the reader keeps failing"
            ));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
                "{label}: came back with a classification other than Io: {err:?}"
            );
        }

        // The form that fails in the middle of the body. Failing at position 0 exits at the header
        // read, so that the body read (`read_prefix`) leaves `raw_os_error` in `Io` can be pinned
        // only here. Note that a mutation that removes `io_or_recorded` is not caught here either —
        // the present decoders (flate2 etc.) return the reader's `io::Error` without wrapping it,
        // and `read_prefix` merely puts it into `AppError::Io`, so the result does not change with
        // or without the record. It is applied to follow the rule of the docs (the classification
        // does not break even if a format whose decoder rewraps arrives).
        let (_content, bytes) = big_tar_gz();
        let script = Script::new(bytes.clone());
        for _ in 0..10 {
            script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let err = read_entry_in(&mut archive, &failure, Path::new("big.bin"), u64::MAX, None)
            .expect_err("read_entry(mid-body): read succeeded though the reader keeps failing");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "read_entry(mid-body): came back with a classification other than Io: {err:?}"
        );
    }

    /// A tar.gz with one 64 KiB pseudo-random body (`big.bin`). `(body, archive bytes)`.
    fn big_tar_gz() -> (Vec<u8>, Vec<u8>) {
        let content = pseudo_random_bytes(64 * 1024);
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.bin", &content[..])
            .unwrap();
        let bytes = gz_bytes(&builder.into_inner().unwrap());
        (content, bytes)
    }

    /// **A transient failure during the scan can be read normally if it is reopened and resumed**
    /// (#2120). Fails with a mutation that exits at the first failure without resuming, and with
    /// one that does not put the reader on an `ArchiveSource`.
    #[test]
    fn a_transient_source_failure_is_retried_while_walking() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let (content, bytes) = big_tar_gz();

        // Listing: one entry is visible and there is one reopen.
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let entries = list_entries_in(&mut archive, &failure, None)
            .expect("a transient failure should be resumed and listed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "big.bin");
        assert_eq!(
            opens.get(),
            2,
            "list_entries: should be the first open + one resume"
        );

        // Body: the decoded result matches and there is one reopen.
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let read = read_entry_in(&mut archive, &failure, Path::new("big.bin"), u64::MAX, None)
            .expect("a transient failure should be resumed and read");
        assert_eq!(read, content);
        assert_eq!(
            opens.get(),
            2,
            "read_entry: should be the first open + one resume"
        );
    }

    /// **`exists` too returns a failure of the reader as `Io` instead of folding it into
    /// `Ok(false)`** (#2127). Fails on a regression that folds it and returns `Ok(false)`.
    #[test]
    fn exists_reports_a_source_failure_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = gz_bytes(&make_raw_tar());
        let script = Script::new(bytes.clone());
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let err = exists_in(&mut archive, &failure, Path::new("hello.txt"), None)
            .expect_err("exists succeeded even though the reader keeps failing");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "came back with a classification other than Io: {err:?}"
        );
    }

    /// **The root answers "present" without opening the archive** (the contract of
    /// `ArchiveProvider::exists`; PR#2137 review P2). Even for an archive that cannot be opened (a
    /// nonexistent path) the root is `Ok(true)`, and a child path tries to open and gets `Err`.
    /// Fails with a mutation that moves the root judgment back after `open_tar`.
    #[test]
    fn the_root_exists_without_opening_the_archive() {
        let provider = TarArchiveProvider;
        let missing = Path::new("C:/nonexistent/archive.tar");
        assert!(
            provider.exists(missing, Path::new(""), None).unwrap(),
            "the root should answer present without opening"
        );
        assert!(
            provider
                .exists(missing, Path::new("hello.txt"), None)
                .is_err(),
            "a child path should try to open and fail"
        );
    }
}
