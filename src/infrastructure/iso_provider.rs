use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::filetime_utils::datetime_to_system_time;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, failure_or_io,
};
use hadris_iso::directory::{DirDateTime, DirectoryRef};
use hadris_iso::file::EntryType;
use hadris_iso::io::LogicalSector;
use hadris_iso::joliet::{JolietLevel, decode_joliet_name};
use hadris_iso::read::{DirEntry, IsoImage};
use hadris_iso::volume::VolumeDescriptor;
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

mod udf;

#[derive(Default)]
pub struct IsoArchiveProvider;

/// A `Read + Seek` reader (the type [`SharedSource`] puts in a box).
trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// The single reader **shared** by the UDF attempt and the ISO 9660 attempt (#2088).
///
/// Both `UdfVolume::open` and `IsoImage::open` take the reader by value and own it, so written
/// naively, when UDF cannot be opened the file would be opened once more for ISO 9660 (that is
/// what was done before). Passing a clone of `Rc<RefCell<_>>` to both needs only one open, and the
/// record of reader failures ([`SourceFailure`]) is likewise a single one covering both attempts.
/// Nobody borrows it at the same time — `IsoView` holds only one of UDF or ISO 9660, and borrows
/// only inside a `read` / `seek` call.
#[derive(Clone)]
struct SharedSource<'a>(Rc<RefCell<dyn ReadSeek + 'a>>);

impl<'a> SharedSource<'a> {
    fn new(source: impl ReadSeek + 'a) -> Self {
        Self(Rc::new(RefCell::new(source)))
    }
}

impl Read for SharedSource<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().read(buf)
    }
}

impl Seek for SharedSource<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.borrow_mut().seek(pos)
    }
}

/// Removes the version-number suffix (such as `;1`) of an ISO 9660 file name.
/// It is removed only when everything after the `;` is ASCII digits, and semicolons contained
/// in Rock Ridge names (such as `foo;bar.txt`) are kept.
fn strip_version(name: &str) -> &str {
    if let Some(idx) = name.rfind(';')
        && name[idx + 1..].chars().all(|c| c.is_ascii_digit())
    {
        return &name[..idx];
    }
    name
}

/// Converts a `DirDateTime` (the 7-byte date-time format of ISO 9660) to a `SystemTime`.
/// DirDateTime is `repr(C)` and stores year/month/day/hour/min/sec/tz_offset in that order.
fn dir_datetime_to_system_time(dt: &DirDateTime) -> Option<SystemTime> {
    // SAFETY: DirDateTime is #[repr(C)] + bytemuck::Pod, with a fixed 7-byte layout.
    let bytes = unsafe { std::slice::from_raw_parts(dt as *const DirDateTime as *const u8, 7) };
    let year = 1900i32 + bytes[0] as i32;
    // bytes[6] is the GMT offset in 15-minute units (signed i8)
    let gmt_offset = bytes[6] as i8;
    let datetime = datetime_with_offset(
        year,
        bytes[1] as u32,
        bytes[2] as u32,
        bytes[3] as u32,
        bytes[4] as u32,
        bytes[5] as u32,
        gmt_offset,
    )?;
    datetime_to_system_time(&datetime)
}

/// Builds a date and time from its fields and a GMT offset (a signed i8 in 15-minute units).
/// `None` if the fields are not a date. Whether a `SystemTime` can hold it is a separate question,
/// which [`datetime_to_system_time`] answers.
fn datetime_with_offset(
    year: i32,
    month: u32,
    day: u32,
    h: u32,
    m: u32,
    s: u32,
    gmt_offset: i8,
) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    use chrono::{FixedOffset, TimeZone};
    let offset_secs = gmt_offset as i32 * 15 * 60;
    let tz = FixedOffset::east_opt(offset_secs)?;
    tz.with_ymd_and_hms(year, month, day, h, m, s).single()
}

/// The namespace that listing, existence checks and reading all use.
///
/// An ISO can hold the same contents in several namespaces (UDF / the raw ISO 9660 names / Rock
/// Ridge / Joliet). **Decide which one to look at in a single place and distribute it to every
/// route** — if each route chose for itself, a name that appeared in the listing could not be
/// looked up by `exists` or could not be read. That single place is [`IsoView::open`].
enum IsoView<'a> {
    /// The UDF namespace (#1856). Scanning and reading are done by [`udf`].
    Udf(udf::UdfView<'a>),
    /// ISO 9660 family. `namespace` says which of raw names / Rock Ridge / Joliet is read.
    Iso9660 {
        image: IsoImage<SharedSource<'a>>,
        namespace: IsoNamespace,
        /// The record of reader failures. It is checked before a scan or read failure is treated
        /// as "broken" or "one unreadable entry" (#2088).
        failure: SourceFailure,
    },
}

/// Whether **an entry the scan could not read may be skipped** (#2088; the same rule as zip's
/// `skip_or_io`).
///
/// A broken record is skipped as before, but if the reader has recorded a failure of its own, the
/// source is the environment, and skipping it would turn a momentary drop into an "incomplete
/// listing" or "does not exist". In that case it returns `Err(Io)`.
fn skip_or_io(failure: &SourceFailure) -> Result<(), AppError> {
    match failure.take() {
        Some(io) => Err(AppError::Io(io)),
        None => Ok(()),
    }
}

/// Which ISO 9660-family namespace is read.
#[derive(Clone, Copy)]
struct IsoNamespace {
    /// The root directory of this namespace.
    root: DirectoryRef,
    /// Entry names are written in UCS-2BE (Joliet).
    joliet: bool,
}

/// What a directory points at, independent of the namespace.
#[derive(Clone, Copy)]
enum DirRef {
    Udf(udf::IcbRef),
    Iso9660(DirectoryRef),
}

impl DirRef {
    /// The identity of this directory. Used to notice that a scan has come back to the same
    /// directory.
    fn id(&self) -> u64 {
        match self {
            DirRef::Udf(icb) => icb.logical_block_num as u64,
            DirRef::Iso9660(dir) => dir.extent.0 as u64,
        }
    }
}

/// One entry, independent of the namespace.
struct ViewEntry {
    name: String,
    is_dir: bool,
    size: u64,
    last_modified: Option<SystemTime>,
    body: EntryBody,
}

/// The per-namespace clue for reaching an entry's contents.
///
/// The ISO 9660 side is boxed because `DirEntry` holds the RRIP metadata and a `Vec` of
/// additional extents, which makes it much larger than the UDF side (a 16-byte ICB).
enum EntryBody {
    Udf(udf::IcbRef),
    Iso9660(Box<DirEntry>),
}

impl<'a> IsoView<'a> {
    /// Decides which namespace to use. **This is the only place that spells out the priority
    /// order.**
    ///
    /// The order is **UDF → Rock Ridge → Joliet → the raw ISO 9660 names**.
    ///
    /// UDF comes first because that is how Windows behaves — for an ISO that has UDF, Windows
    /// shows the UDF names whatever is written on the ISO 9660 side (measured by making three
    /// kinds of `Fs=4/5/7` with IMAPI2FS and matching them against the `Mount-DiskImage`
    /// listing). UDF names are also free of Joliet's 64-character limit. **An ISO that has only
    /// UDF cannot even be opened unless it goes through here** — `IsoImage::open` requires
    /// `CD001` at LBA 16, but UDF puts `BEA01` there.
    ///
    /// The following three are the same ranking that `hadris-iso`'s `RootDirs::best_choice()`
    /// has, but **the conditions are spelled out here** — its ranking is decided by an
    /// unpublished coefficient table (`EntryType::usefulness`), so leaving it to `Ord` would
    /// silently move to a different namespace when upstream changes the coefficients. For the
    /// same reason we do not rely on `hadris-optical`'s `OpenPolicy::PreferUdf` either.
    ///
    /// Rock Ridge is placed above Joliet because NM is normally present on every entry and is
    /// free of Joliet's 64-character limit (measured on an ISO that has both).
    fn open(archive_path: &Path, cancel: Option<&'a AtomicBool>) -> Result<Self, AppError> {
        // Open `archive_path` through [`ArchiveSource`] (#2088). A transient network error on a
        // NAS is reopened and resumed automatically by `ArchiveSource`. Both the UDF attempt and
        // the ISO 9660 attempt ride on this single open ([`SharedSource`]).
        let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
        let failure = source.failure();
        Self::open_with(source, failure)
    }

    /// Opens from a reader (the substance of `open`; split out so tests that swap the reader can
    /// call it).
    ///
    /// **Check the reader's record first** (#2088). `UdfVolume::open`, `IsoImage::open` and the
    /// namespace selection all read from the reader. A failure there that used up the resume is
    /// taken by the UDF side as "not UDF" and falls back to ISO 9660, and the ISO 9660 side
    /// flattens it into a string and makes it "broken" — either way a failure on the environment
    /// side is turned into a different answer.
    fn open_with(source: impl ReadSeek + 'a, failure: SourceFailure) -> Result<Self, AppError> {
        let mut source = SharedSource::new(source);

        // If it cannot be opened as UDF, silently fall back to ISO 9660. Most ISOs have no UDF,
        // and a failure there is itself the answer "there is none" — `parse_vrs` scans only 16
        // sectors from LBA 16, so a miss is cheap. An ISO that has a volume recognition sequence
        // but a broken structure is also read, if the ISO 9660 side can read it.
        // **Only a reader failure is not swallowed** — because it is not "there is none" but
        // "could not be read".
        match udf::UdfView::open_with(source.clone(), failure.clone()) {
            Ok(view) => return Ok(IsoView::Udf(view)),
            Err(AppError::Io(e)) => return Err(AppError::Io(e)),
            Err(_) => {}
        }

        source.seek(SeekFrom::Start(0)).map_err(AppError::Io)?;
        let image = IsoImage::open(source).map_err(|e| {
            failure_or_io(&failure, e, |e| {
                AppError::ArchiveError(e.to_string().into())
            })
        })?;
        let namespace = IsoNamespace::select(&image);
        // The namespace selection (the SVD scan) cuts off when it can no longer read, and falls
        // back to the raw names. If that was a reader failure, fail instead of silently opening
        // with a different namespace.
        if let Some(io) = failure.take() {
            return Err(AppError::Io(io));
        }
        Ok(IsoView::Iso9660 {
            image,
            namespace,
            failure,
        })
    }

    /// The root directory.
    fn root(&self) -> DirRef {
        match self {
            IsoView::Udf(view) => DirRef::Udf(view.root()),
            IsoView::Iso9660 { namespace, .. } => DirRef::Iso9660(namespace.root),
        }
    }

    /// Returns the entries directly under a directory, in the order recorded on the image.
    ///
    /// One entry that could not be read is skipped (the ISO 9660 side has always done so). `Err`
    /// if the directory itself cannot be opened.
    fn read_dir(&self, dir: DirRef) -> Result<Vec<ViewEntry>, AppError> {
        match (self, dir) {
            (IsoView::Udf(view), DirRef::Udf(icb)) => Ok(view
                .read_dir(&icb)?
                .into_iter()
                .map(|entry| ViewEntry {
                    name: entry.name,
                    is_dir: entry.is_dir,
                    size: entry.size,
                    last_modified: entry.last_modified,
                    body: EntryBody::Udf(entry.icb),
                })
                .collect()),
            (
                IsoView::Iso9660 {
                    image,
                    namespace,
                    failure,
                },
                DirRef::Iso9660(dir_ref),
            ) => {
                let mut entries = Vec::new();
                for item in image.open_dir(dir_ref).entries() {
                    let item = match item {
                        Ok(item) => item,
                        // One broken record does not make the listing impossible (skipped as
                        // before), but **a reader failure is not skipped** (#2088) — skipping it
                        // would turn a momentary NAS drop into an "incomplete listing".
                        Err(_) => {
                            skip_or_io(failure)?;
                            continue;
                        }
                    };
                    if item.is_special() {
                        continue;
                    }
                    entries.push(ViewEntry {
                        name: namespace.display_name(&item),
                        is_dir: item.is_directory(),
                        size: item.total_size(),
                        last_modified: entry_last_modified(&item),
                        body: EntryBody::Iso9660(Box::new(item)),
                    });
                }
                Ok(entries)
            }
            // A `DirRef` is always handed back to the `IsoView` that returned it (it is not let
            // out of this type).
            _ => Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "iso: namespace and directory reference do not match",
            ))),
        }
    }

    /// Turns a directory entry into a reference for descending into it.
    ///
    /// Returns `None` for a file. In UDF both directories and files are pointed at by the same
    /// ICB, so unless it is cut off here it would **answer with a "directory" that is really a
    /// file** (the ISO 9660 side is rejected by `as_dir_ref` itself). Do not rely on the caller's
    /// `is_dir` decision.
    ///
    /// `Ok(None)` means "cannot descend" (a file, a broken record). On the ISO 9660 side,
    /// `DirEntry::as_dir_ref` reads the image when there is a Rock Ridge CL (relocated
    /// directory), so only a failure there that used up the reader's resume is reported as
    /// `Err(Io)` (self-review of #2088).
    fn as_dir_ref(&self, entry: &ViewEntry) -> Result<Option<DirRef>, AppError> {
        if !entry.is_dir {
            return Ok(None);
        }
        match (self, &entry.body) {
            (_, EntryBody::Udf(icb)) => Ok(Some(DirRef::Udf(*icb))),
            (IsoView::Iso9660 { image, failure, .. }, EntryBody::Iso9660(item)) => {
                match item.as_dir_ref(image) {
                    Ok(dir) => Ok(Some(DirRef::Iso9660(dir))),
                    Err(_) => skip_or_io(failure).map(|()| None),
                }
            }
            _ => Ok(None),
        }
    }

    /// Reads the entry's contents. If `limit` is `Some`, up to the first `limit` bytes.
    fn read_entry(&self, entry: &ViewEntry, limit: Option<u64>) -> Result<Vec<u8>, AppError> {
        match (self, &entry.body) {
            (IsoView::Udf(view), EntryBody::Udf(icb)) => view.read_file(icb, limit),
            (IsoView::Iso9660 { image, failure, .. }, EntryBody::Iso9660(item)) => match limit {
                None => image.read_file(item).map_err(|e| {
                    failure_or_io(failure, e, |e| AppError::ArchiveError(e.to_string().into()))
                }),
                Some(limit) => read_entry_prefix(image, item, limit, failure),
            },
            _ => Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "iso: namespace and entry do not match",
            ))),
        }
    }
}

impl IsoNamespace {
    /// Decides which of the ISO 9660 family is read. The grounds for the order are in
    /// [`IsoView::open`].
    fn select(image: &IsoImage<SharedSource<'_>>) -> Self {
        let best = image.root_dir();
        let entry_type = best.entry_type();

        // If the crate detected it as Joliet, only the way names are read changes.
        if matches!(entry_type, EntryType::Joliet { .. }) {
            return Self {
                root: best.dir_ref(),
                joliet: true,
            };
        }
        if entry_type.supports_rrip() {
            return Self {
                root: best.dir_ref(),
                joliet: false,
            };
        }

        match find_joliet_root(image) {
            Some(root) => Self { root, joliet: true },
            None => Self {
                root: best.dir_ref(),
                joliet: false,
            },
        }
    }

    /// Returns the display name of an entry.
    ///
    /// If there is a RRIP alternate name (NM entry) it is returned as is. A name containing a
    /// semicolon is also valid, so `strip_version` is not applied. Only for a raw name is the
    /// version-number suffix removed.
    ///
    /// A RRIP name never gets mixed in when `joliet` is set — `hadris-iso` builds
    /// `DirEntry::rrip` only when it detects SUSP, and [`Self::select`] chooses Joliet only when
    /// there is no RRIP. So there is no room for a Joliet record's system use area to be misread
    /// as SUSP and produce a false name.
    fn display_name(&self, entry: &DirEntry) -> String {
        if let Some(ref rrip) = entry.rrip
            && let Some(ref nm) = rrip.alternate_name
        {
            return nm.clone();
        }
        let raw = if self.joliet {
            // Joliet names are UCS-2BE. `decode_joliet_name` drops `;1` **on the byte sequence
            // before decoding**, so by the time we get here only other version numbers remain.
            decode_joliet_name(entry.record.name())
        } else {
            String::from_utf8_lossy(entry.record.name()).into_owned()
        };
        strip_version(&raw).to_string()
    }
}

/// Finds the Joliet SVD ourselves from the volume descriptors and returns its root directory.
///
/// The detection in `hadris-iso` 2.1 compared the whole raw 32 bytes against
/// `JolietLevel::escape_sequence()` — which returned 32 bytes **padded with spaces**. But real
/// ISOs write the same field **padded with NULs** (measured on one made by Windows' IMAPI2FS:
/// `25 2f 45 00 00 …`). So it never matched, and Joliet was always overlooked (#1842). In 2.5 the
/// writer was changed to NUL padding and the detection to compare the first 3 bytes, but so as
/// not to leave a decision that is independent of the padding to the crate's version, we keep
/// searching ourselves with `JolietLevel::from_escape_sequence()`, which looks only at the first
/// 3 bytes.
///
/// If there are several SVDs, the one with the higher level is taken.
fn find_joliet_root(image: &IsoImage<SharedSource<'_>>) -> Option<DirectoryRef> {
    let mut best: Option<(JolietLevel, DirectoryRef)> = None;

    for descriptor in image.read_volume_descriptors() {
        // Cut off when it can no longer be read. `VolumeDescriptorIter` does not set its end flag
        // even on failure, so with `continue` it would keep looping while advancing sectors.
        let Ok(descriptor) = descriptor else { break };
        let VolumeDescriptor::Supplementary(svd) = descriptor else {
            continue;
        };
        // Version 2 is the enhanced volume descriptor (EVD) of ISO 9660:1999 and is not Joliet.
        if svd.header.version != 1 {
            continue;
        }
        let Some(level) = JolietLevel::from_escape_sequence(&svd.escape_sequences) else {
            continue;
        };
        if best.is_some_and(|(current, _)| current >= level) {
            continue;
        }
        best = Some((
            level,
            DirectoryRef {
                extent: LogicalSector(
                    svd.dir_record.header.extent.read() as usize
                        + svd.dir_record.header.extended_attr_record as usize,
                ),
                size: svd.dir_record.header.data_len.read() as usize,
            },
        ));
    }

    best.map(|(_, root)| root)
}

/// Returns the entry's last modification time. A RRIP TF timestamp is preferred if there is one.
///
/// A TF timestamp that is not a date gives way to the one of the directory record. One that a
/// `SystemTime` cannot hold does not: its long form has a four-digit year, so it can be before
/// 1601, and the entry then has no date (#3448).
fn entry_last_modified(entry: &DirEntry) -> Option<SystemTime> {
    if let Some(ref rrip) = entry.rrip
        && let Some(ref ts) = rrip.timestamps
        && let Some(ref mtime) = ts.modify
        && let Some(datetime) = datetime_with_offset(
            mtime.year as i32,
            mtime.month as u32,
            mtime.day as u32,
            mtime.hour as u32,
            mtime.minute as u32,
            mtime.second as u32,
            mtime.gmt_offset,
        )
    {
        return datetime_to_system_time(&datetime);
    }
    dir_datetime_to_system_time(&entry.header().date_time)
}

/// Walks directories recursively and collects all entries flat.
///
/// `visited` holds the identities of the directories already descended into. **In either
/// namespace, what a directory points at is only a position inside the image**, so a naive
/// recursion never comes back if an image that points at its own ancestor is built (a UDF ICB is
/// especially easy to craft).
///
/// It stops not only when it returns to an ancestor but at **every directory seen a second
/// time**. A UDF directory can have only one parent (the `..` FID is a single pointer), so if the
/// same directory is seen twice the image is broken. If only ancestors were checked, a crafted
/// image pointing at the same directory many times would make the number of routes grow
/// exponentially.
///
/// An unreadable directory is skipped (one broken directory does not make the listing
/// impossible), but **a reader failure (`AppError::Io`) is not skipped and is propagated**
/// (#2088) — skipping it would turn a momentary NAS drop into an "incomplete listing".
fn collect_entries_recursive(
    entries: &mut Vec<ArchiveEntry>,
    view: &IsoView<'_>,
    dir: DirRef,
    parent_path: &str,
    visited: &mut HashSet<u64>,
) -> Result<(), AppError> {
    let items = match view.read_dir(dir) {
        Ok(items) => items,
        Err(AppError::Io(e)) => return Err(AppError::Io(e)),
        Err(_) => return Ok(()),
    };
    for item in items {
        let path = if parent_path.is_empty() {
            item.name.clone()
        } else {
            format!("{}/{}", parent_path, item.name)
        };

        if item.is_dir {
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: true,
                size: 0,
                compressed_size: 0,
                last_modified: item.last_modified,
            });
            if let Some(sub) = view.as_dir_ref(&item)?
                && visited.insert(sub.id())
            {
                collect_entries_recursive(entries, view, sub, &path, visited)?;
            }
        } else {
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: false,
                size: item.size,
                compressed_size: item.size,
                last_modified: item.last_modified,
            });
        }
    }
    Ok(())
}

/// All entries of an opened image (the substance of `list_entries`). Split from the opening so
/// that tests that swap the reader can call it.
fn entries_of(view: &IsoView<'_>) -> Result<Vec<ArchiveEntry>, AppError> {
    let root = view.root();
    let mut entries = Vec::new();
    let mut visited = HashSet::from([root.id()]);
    collect_entries_recursive(&mut entries, view, root, "", &mut visited)?;
    Ok(entries)
}

/// Normalizes an internal path string (`/`-separated) and returns a slice of components.
/// An empty string means the root and returns an empty Vec.
fn path_components(internal_path: &str) -> Vec<&str> {
    let trimmed = internal_path.trim_matches('/');
    if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    }
}

/// Opens the directory at the given path. An empty path points at the root.
/// Returns `Ok(None)` if it is not found.
///
/// A directory along the way that is broken and unreadable is also "not found", but **only a
/// reader failure (`AppError::Io`) is propagated** (self-review of #2088) — flattening it would
/// turn a momentary NAS drop into "Directory not found" or "Entry not found".
fn open_dir_at(view: &IsoView<'_>, internal_path: &str) -> Result<Option<DirRef>, AppError> {
    let mut current = view.root();
    for component in path_components(internal_path) {
        let items = match view.read_dir(current) {
            Ok(items) => items,
            Err(AppError::Io(e)) => return Err(AppError::Io(e)),
            Err(_) => return Ok(None),
        };
        let Some(found) = items
            .iter()
            .find(|item| item.is_dir && item.name.eq_ignore_ascii_case(component))
        else {
            return Ok(None);
        };
        let Some(next) = view.as_dir_ref(found)? else {
            return Ok(None);
        };
        current = next;
    }
    Ok(Some(current))
}

/// Splits an internal path into the "parent directory" and the "last name". Directly under the
/// root, the parent is empty.
fn split_parent(path_str: &str) -> Option<(&str, &str)> {
    let components = path_components(path_str);
    let target = *components.last()?;
    match path_str.rfind('/') {
        Some(idx) if components.len() > 1 => Some((&path_str[..idx], target)),
        _ => Some(("", target)),
    }
}

/// Normalizes the spelling of an internal path (separators become `/`, leading and trailing `/`
/// are dropped).
fn normalize_internal_path(internal_path: &Path) -> String {
    internal_path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string()
}

impl ArchiveProvider for IsoArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["iso"]
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        entries_of(&IsoView::open(archive_path, cancel)?)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let path_str = normalize_internal_path(internal_path);

        let view = IsoView::open(archive_path, cancel)?;
        let dir = open_dir_at(&view, &path_str)?.ok_or_else(|| {
            AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-entry-not-found",
                vec![("path", path_str.to_string())],
            ))
        })?;

        let parent_prefix = if path_str.is_empty() {
            String::new()
        } else {
            format!("{}/", path_str)
        };

        let mut seen = HashSet::new();
        let mut entries = Vec::new();

        for item in view.read_dir(dir)? {
            if !seen.insert(item.name.clone()) {
                continue;
            }
            entries.push(ArchiveEntry {
                path: format!("{}{}", parent_prefix, item.name),
                name: item.name,
                is_dir: item.is_dir,
                size: if item.is_dir { 0 } else { item.size },
                compressed_size: if item.is_dir { 0 } else { item.size },
                last_modified: item.last_modified,
            });
        }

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
        let path_str = normalize_internal_path(entry_path);
        if path_str.is_empty() {
            return Ok(true);
        }

        let view = IsoView::open(archive_path, cancel)?;
        let Some((parent_path, target_name)) = split_parent(&path_str) else {
            return Ok(false);
        };
        let Some(dir) = open_dir_at(&view, parent_path)? else {
            return Ok(false);
        };
        let items = view.read_dir(dir)?;

        Ok(items
            .iter()
            .any(|item| item.name.eq_ignore_ascii_case(target_name)))
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, None, cancel)
    }

    /// An ISO is uncompressed, so there is no amplification by an extraction ratio, but there is
    /// a route that **allocates a buffer of the declared size before reading** (the ISO 9660
    /// side's `read_file()` is `vec![0u8; total_size()]`). A false `data_len` /
    /// `information_length` can trigger a huge allocation, so nothing past `limit` is allocated
    /// or read (#1091). In either namespace it follows the extents and reads only the needed
    /// range.
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, Some(limit), cancel)
    }
}

/// Reads the entry's contents. If `limit` is `Some`, up to the first `limit` bytes.
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let path_str = normalize_internal_path(entry_path);
    let not_found = || {
        AppError::ArchiveError(ErrorDetail::key_with(
            "error-detail-archive-entry-not-found",
            vec![("path", path_str.to_string())],
        )) as AppError
    };

    let view = IsoView::open(archive_path, cancel)?;
    let (parent_path, target_name) = split_parent(&path_str).ok_or_else(not_found)?;
    let dir = open_dir_at(&view, parent_path)?.ok_or_else(not_found)?;

    let items = view.read_dir(dir)?;
    let entry = items
        .iter()
        .find(|item| !item.is_dir && item.name.eq_ignore_ascii_case(target_name))
        .ok_or_else(not_found)?;

    view.read_entry(entry, limit)
}

/// The logical sector length of ISO 9660 (in bytes). The same value `hadris_iso` uses to compute
/// file data positions.
const ISO_SECTOR_SIZE: u64 = 2048;

/// Converts a `hadris_iso` I/O error back to a `std::io::Error`.
///
/// `read_bytes_at` returned `std::io::Error` as is in `hadris-iso` 1.x, but 2.x returns its own
/// error type, flattened into a portable `ErrorKind` (`Error::erase`; the original error is not
/// kept so that it also works in no_std). Here we turn it back into the corresponding
/// `std::io::ErrorKind` and take the message from `Display` — to **keep this route's error
/// surface as `AppError::Io`**. The `read_file` on the [`read_entry_limited`] side returns
/// `AppError::ArchiveError` because that route has always mixed in archive parse errors, so it
/// is not something to align.
fn iso_io_error(error: hadris_iso::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::from(error.kind()), error.to_string())
}

/// Reads up to the first `limit` bytes of an entry by following its extents (the ISO 9660 side).
///
/// Only `min(declared size, limit)` is allocated, so even a false `data_len` does not lead to an
/// oversized allocation (multi-extent files are supported too).
///
/// **Check the reader's record first** (#2088). `hadris-iso` 2.x does not keep the original
/// `io::Error` (`Error::erase`), so even after converting back with [`iso_io_error`] the raw os
/// error is gone. If the reader has recorded one, return that cause (os error 59 and so on) as
/// is.
fn read_entry_prefix(
    image: &IsoImage<SharedSource<'_>>,
    entry: &DirEntry,
    limit: u64,
    failure: &SourceFailure,
) -> Result<Vec<u8>, AppError> {
    let wanted = entry.total_size().min(limit);
    let wanted = usize::try_from(wanted).map_err(|_| {
        AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-archive-damaged",
            "iso entry prefix does not fit in memory",
        ))
    })?;
    let mut buffer = vec![0u8; wanted];
    let mut offset = 0usize;
    for extent in entry.extents() {
        if offset >= buffer.len() {
            break;
        }
        let take = (extent.length as usize).min(buffer.len() - offset);
        image
            .read_bytes_at(
                extent.sector.0 as u64 * ISO_SECTOR_SIZE,
                &mut buffer[offset..offset + take],
            )
            .map_err(|e| failure_or_io(failure, e, |e| AppError::Io(iso_io_error(e))))?;
        offset += take;
    }
    // If the real extents are shorter than declared, return only what could be read.
    buffer.truncate(offset);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::archive_entry_test_support::summarize;
    use std::fs::File;

    /// The path of an ISO placed in `tests/fixtures/`.
    fn fixture(name: &str) -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures");
        path.push(name);
        path
    }

    fn fixture_path() -> std::path::PathBuf {
        fixture("test.iso")
    }

    // --- The contents of `tests/fixtures/test.iso` (committed statically, so the expected values
    // can be fixed) ---
    //
    // It has no Rock Ridge alternate names, so the display name goes through the raw ISO 9660
    // name side: it stays uppercase and only the version-number suffix (the `;1` of
    // `HELLO.TXT;1`) is dropped.
    // An ISO holds directories as explicit records, so `SUBDIR` itself is also an entry.
    // It is an uncompressed format, so `compressed_size` equals `size`.

    const ROOT_FILE: &str = "HELLO.TXT";
    const ROOT_FILE_CONTENT: &[u8] = b"Hello, ISO 9660!\n";
    const SUBDIR: &str = "SUBDIR";
    const INNER_FILE: &str = "INNER.TXT";
    const INNER_PATH: &str = "SUBDIR/INNER.TXT";
    const INNER_CONTENT: &[u8] = b"Inner file content.\n";

    /// A name that does not exist in the fixture. Used for the negative checks.
    const MISSING: &str = "NONEXISTENT_XYZ.TXT";

    fn root_file_size() -> u64 {
        ROOT_FILE_CONTENT.len() as u64
    }

    fn inner_file_size() -> u64 {
        INNER_CONTENT.len() as u64
    }

    #[test]
    fn test_supports() {
        let provider = IsoArchiveProvider;
        assert!(provider.supports(Path::new("image.iso")));
        assert!(provider.supports(Path::new("IMAGE.ISO")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    /// Lists all entries flat. It does not sort but follows the image's record order, and a
    /// directory pushes itself before recursing into it. In this fixture the root's records are
    /// in the order `SUBDIR` → `HELLO.TXT`, so the contents of `SUBDIR` come in between.
    #[test]
    fn test_iso_list_entries() {
        let entries = IsoArchiveProvider
            .list_entries(&fixture_path(), None)
            .unwrap();

        // The name of list_entries is the full path from the root (the same value as path).
        assert_eq!(
            summarize(&entries),
            vec![
                (SUBDIR, SUBDIR, true, 0, 0),
                (
                    INNER_PATH,
                    INNER_PATH,
                    false,
                    inner_file_size(),
                    inner_file_size()
                ),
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
    fn test_iso_list_directory_root() {
        let entries = IsoArchiveProvider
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
    fn test_iso_list_directory_subdir() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        let sub = provider
            .list_directory(&iso_path, Path::new(SUBDIR), None)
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

        // Matching directories ignores case (the raw ISO 9660 names are uppercase, but the
        // spelling of the internal paths users type is not uniform).
        let lowercase = provider
            .list_directory(&iso_path, Path::new(&SUBDIR.to_lowercase()), None)
            .unwrap();
        assert_eq!(
            lowercase
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            vec![INNER_FILE]
        );

        assert!(
            provider
                .list_directory(&iso_path, Path::new("NO_SUCH_DIR"), None)
                .is_err(),
            "listing a nonexistent directory should be an error"
        );
    }

    #[test]
    fn test_iso_exists_root() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        assert!(provider.exists(&iso_path, Path::new(""), None).unwrap());
    }

    #[test]
    fn test_iso_exists_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        // Look explicitly at a file directly under the root, a directory, and a file inside it.
        for path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&iso_path, Path::new(path), None).unwrap(),
                "{path} exists in the fixture"
            );
        }

        assert!(
            !provider
                .exists(&iso_path, Path::new(MISSING), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&iso_path, Path::new(&format!("{SUBDIR}/{MISSING}")), None)
                .unwrap(),
            "a name that is not under an existing parent directory does not exist"
        );
        assert!(
            !provider
                .exists(
                    &iso_path,
                    Path::new(&format!("{MISSING}/{INNER_FILE}")),
                    None
                )
                .unwrap(),
            "it does not exist either when the parent directory cannot be resolved"
        );
    }

    /// An entry over the limit returns only the first `limit` bytes (#1091).
    ///
    /// `read_file()` allocates a buffer of the declared size before reading, so the bounded route
    /// follows the extents and reads only what is needed. We check that it matches the head of a
    /// whole read.
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let entries = provider.list_entries(&iso_path, None).unwrap();
        let file_entry = entries
            .iter()
            .find(|e| !e.is_dir && e.size > 4)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&iso_path, Path::new(&file_entry.path), None)
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 4, None)
            .expect("read_entry_bounded");

        assert_eq!(prefix.len(), 4);
        assert_eq!(prefix, whole[..4]);

        // If the limit is larger than the whole entry, nothing is truncated.
        let all = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 1 << 20, None)
            .expect("read_entry_bounded");
        assert_eq!(all, whole);
    }

    /// Reads the entry's contents to the end.
    ///
    /// This test used to be wrapped in `feature = "file-viewer"`, but `read_entry` is also used
    /// to take out nested archives, so it is always compiled (see the doc of
    /// `ArchiveProvider::read_entry`). CI runs with the default features, so it would not be
    /// verified if it stayed gated (#709).
    #[test]
    fn test_iso_read_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        assert_eq!(
            provider
                .read_entry(&iso_path, Path::new(ROOT_FILE), None)
                .unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(&iso_path, Path::new(INNER_PATH), None)
                .unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider
                .read_entry(&iso_path, Path::new(MISSING), None)
                .is_err(),
            "reading a nonexistent entry should be an error"
        );
        assert!(
            provider
                .read_entry(&iso_path, Path::new(SUBDIR), None)
                .is_err(),
            "a directory cannot be read as a file"
        );
    }

    // --- The Joliet namespace (#1842) ---
    //
    // The fixtures are not kept in the repository but built on the spot with the writer of
    // `hadris-iso` (`write` in its default features; the policy of
    // `docs/dev/development/archive_providers.md`). There are two ways it breaks, and **the only
    // thing that separates them is the padding**, so generating makes it easier to build the
    // controls:
    //
    // 1. If the escape-sequence field is **NUL-padded** (the form of a real ISO), `hadris-iso`
    //    cannot detect Joliet, and names turn into the raw ISO 9660 names = 8.3. Non-ASCII
    //    collapses irrecoverably.
    // 2. If it is **space-padded** (`hadris-iso`'s own output), detection works, but reading the
    //    names with `from_utf8_lossy` turns UCS-2BE into something else mixed with NULs.
    //
    // Both ISOs must look the same, so the expected values are held in one place,
    // [`assert_joliet_view`].

    use hadris_iso::file::JOLIET_MAX_NAME_CHARS;
    use hadris_iso::read::PathSeparator;
    use hadris_iso::write::options::{BaseIsoLevel, CreationFeatures, IsoFormatOptions};
    use hadris_iso::write::{File as IsoFile, InputFiles, IsoImageWriter};
    use std::sync::Arc;

    const JOLIET_LONG: &str = "Long File Name With Spaces.txt";
    const JOLIET_LONG_CONTENT: &[u8] = b"long ascii";
    /// A name that becomes **irrecoverable** like `______~1.TXT` if it falls to 8.3.
    const JOLIET_JA: &str = "日本語ファイル名.txt";
    const JOLIET_JA_CONTENT: &[u8] = b"japanese";
    /// A name that survives even as 8.3. The control showing that Joliet decoding does not harm
    /// short names.
    const JOLIET_PLAIN: &str = "SHORT.TXT";
    const JOLIET_PLAIN_CONTENT: &[u8] = b"short";
    const JOLIET_DIR: &str = "Sub Folder With Long Name";
    const JOLIET_INNER: &str = "Inner Long Name.txt";
    const JOLIET_INNER_CONTENT: &[u8] = b"inner";

    /// A Joliet identifier is cut at 64 characters, but a Rock Ridge NM is not. **A name over 64
    /// characters is the only observation point that tells the two namespaces apart**; without
    /// it, a mutation that "fell back to Joliet" would return the same name and slip through.
    const RRIP_LONG: &str =
        "Rock Ridge keeps this whole name while Joliet would truncate it at 64.txt";
    const RRIP_LONG_CONTENT: &[u8] = b"rrip";

    fn joliet_inner_path() -> String {
        format!("{JOLIET_DIR}/{JOLIET_INNER}")
    }

    fn joliet_input_files() -> Vec<IsoFile> {
        vec![
            IsoFile::File {
                name: Arc::new(JOLIET_LONG.to_string()),
                contents: JOLIET_LONG_CONTENT.to_vec(),
            },
            IsoFile::File {
                name: Arc::new(JOLIET_JA.to_string()),
                contents: JOLIET_JA_CONTENT.to_vec(),
            },
            IsoFile::File {
                name: Arc::new(JOLIET_PLAIN.to_string()),
                contents: JOLIET_PLAIN_CONTENT.to_vec(),
            },
            IsoFile::Directory {
                name: Arc::new(JOLIET_DIR.to_string()),
                children: vec![IsoFile::File {
                    name: Arc::new(JOLIET_INNER.to_string()),
                    contents: JOLIET_INNER_CONTENT.to_vec(),
                }],
            },
        ]
    }

    /// Builds an ISO with Joliet. Setting `rock_ridge` adds Rock Ridge at the same time.
    fn build_iso(files: Vec<IsoFile>, rock_ridge: bool) -> Vec<u8> {
        let options = IsoFormatOptions {
            volume_name: "TESTVOL".to_string(),
            system_id: None,
            volume_set_id: None,
            publisher_id: None,
            preparer_id: None,
            application_id: None,
            sector_size: 2048,
            path_separator: PathSeparator::ForwardSlash,
            strict_charset: false,
            features: CreationFeatures {
                filenames: BaseIsoLevel::Level1 {
                    supports_lowercase: false,
                    supports_rrip: rock_ridge,
                },
                long_filenames: false,
                joliet: Some(JolietLevel::Level3),
                rock_ridge: rock_ridge.then(Default::default),
                el_torito: None,
                hybrid_boot: None,
            },
        };

        let input = InputFiles {
            path_separator: PathSeparator::ForwardSlash,
            files,
        };
        IsoImageWriter::create(std::io::Cursor::new(Vec::new()), input, options)
            .expect("an ISO with Joliet can be generated")
            .into_inner()
    }

    /// The position, among ISO 9660 logical sectors, where the volume descriptor sequence starts.
    const FIRST_DESCRIPTOR_SECTOR: usize = 16;
    /// The number of bytes from the start of a volume descriptor to the escape-sequence field
    /// (header 7 + flags 1 + system_id 32 + volume_id 32 + unused 8 + volume_space_size 8).
    const ESCAPE_SEQUENCES_OFFSET: usize = 88;

    /// Rewrites the padding of the SVD's escape-sequence field from `from` to `to` and returns
    /// the number rewritten.
    ///
    /// The output of `hadris-iso` 2.5 is NUL-padded, like a real ISO (measuring one made by
    /// Windows' IMAPI2FS in raw bytes gives `25 2f 45 00 00 …`); up to 2.1 it was space-padded
    /// (#2767). This is the only place that builds the space-padded control. With `from == to`
    /// it checks the padding without rewriting.
    fn repad_escape_sequences(image: &mut [u8], from: u8, to: u8) -> usize {
        let mut patched = 0usize;
        let mut sector = FIRST_DESCRIPTOR_SECTOR;
        loop {
            let base = sector * ISO_SECTOR_SIZE as usize;
            assert!(
                base + ISO_SECTOR_SIZE as usize <= image.len(),
                "the image ran out before reaching the terminator descriptor"
            );
            assert_eq!(
                &image[base + 1..base + 6],
                b"CD001",
                "sector {sector} is not a volume descriptor"
            );
            // 0xFF = terminator descriptor, 0x02 = SVD. The version is the 7th byte of an SVD.
            match image[base] {
                0xFF => break,
                0x02 if image[base + 6] == 1 => {
                    let field = base + ESCAPE_SEQUENCES_OFFSET;
                    // If the padding is not what was expected, this rewrite has not built a
                    // control — if upstream changed its output, the two ISOs would become the
                    // same thing and the check for one of the paddings would silently vanish
                    // (it actually changed from 2.1 to 2.5).
                    assert!(
                        image[field + 3..field + 32].iter().all(|b| *b == from),
                        "the escape-sequence field is not written with {from:#04x} padding"
                    );
                    // Keep the first 3 bytes (such as `%/E`) and replace only the remaining
                    // padding.
                    image[field + 3..field + 32].fill(to);
                    patched += 1;
                }
                _ => {}
            }
            sector += 1;
        }
        patched
    }

    fn write_iso(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).expect("the ISO can be written out");
        path
    }

    /// What should be seen when the Joliet namespace is in use.
    ///
    /// It goes through all four routes — listing, subdirectory, existence check and reading —
    /// because **if any one of them looks at a different namespace, it breaks in the form that a
    /// name shown in the listing cannot be opened**.
    fn assert_joliet_view(iso_path: &Path) {
        let provider = IsoArchiveProvider;
        let inner_path = joliet_inner_path();
        let long_size = JOLIET_LONG_CONTENT.len() as u64;
        let ja_size = JOLIET_JA_CONTENT.len() as u64;
        let plain_size = JOLIET_PLAIN_CONTENT.len() as u64;
        let inner_size = JOLIET_INNER_CONTENT.len() as u64;

        // Directly under the root, directories come first, and by name within each.
        assert_eq!(
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(""), None)
                    .unwrap()
            ),
            vec![
                (JOLIET_DIR, JOLIET_DIR, true, 0, 0),
                (JOLIET_LONG, JOLIET_LONG, false, long_size, long_size),
                (JOLIET_PLAIN, JOLIET_PLAIN, false, plain_size, plain_size),
                (JOLIET_JA, JOLIET_JA, false, ja_size, ja_size),
            ]
        );

        assert_eq!(
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(JOLIET_DIR), None)
                    .unwrap()
            ),
            vec![(
                JOLIET_INNER,
                inner_path.as_str(),
                false,
                inner_size,
                inner_size
            )]
        );

        // The flat listing stays in record order, so sort before matching (the order is a matter
        // of the writer, not a contract on our side).
        let mut flat = provider.list_entries(iso_path, None).unwrap();
        flat.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            summarize(&flat),
            vec![
                (JOLIET_LONG, JOLIET_LONG, false, long_size, long_size),
                (JOLIET_PLAIN, JOLIET_PLAIN, false, plain_size, plain_size),
                (JOLIET_DIR, JOLIET_DIR, true, 0, 0),
                (
                    inner_path.as_str(),
                    inner_path.as_str(),
                    false,
                    inner_size,
                    inner_size
                ),
                (JOLIET_JA, JOLIET_JA, false, ja_size, ja_size),
            ]
        );

        assert!(
            provider
                .exists(iso_path, Path::new(JOLIET_LONG), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(iso_path, Path::new(JOLIET_JA), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(iso_path, Path::new(&inner_path), None)
                .unwrap()
        );

        assert_eq!(
            provider
                .read_entry(iso_path, Path::new(JOLIET_JA), None)
                .unwrap(),
            JOLIET_JA_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(iso_path, Path::new(&inner_path), None)
                .unwrap(),
            JOLIET_INNER_CONTENT
        );
    }

    /// Joliet is used even in the form of a real ISO — the escape-sequence field NUL-padded
    /// (#1842).
    ///
    /// The detection in `hadris-iso` 2.1 compared all 32 bytes, so this was always overlooked.
    /// Unless we pick up the SVD ourselves, names turn into 8.3 and non-ASCII becomes
    /// irrecoverable.
    #[test]
    fn joliet_is_used_when_the_escape_field_is_nul_padded() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = build_iso(joliet_input_files(), false);
        assert_eq!(
            repad_escape_sequences(&mut bytes, 0, 0),
            1,
            "unless there is exactly one NUL-padded SVD, this check is not looking at the form of a real ISO"
        );
        let iso_path = write_iso(&dir, "nul_padded.iso", &bytes);

        assert_joliet_view(&iso_path);
    }

    /// If the escape-sequence field is space-padded, even `hadris-iso` 2.1 could detect Joliet,
    /// but the names are UCS-2BE and cannot be read with `from_utf8_lossy` (the 2nd layer of
    /// #1842).
    ///
    /// The only difference is the padding, so the resulting view must be the same.
    #[test]
    fn joliet_names_are_decoded_when_the_crate_detects_the_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = build_iso(joliet_input_files(), false);
        assert_eq!(
            repad_escape_sequences(&mut bytes, 0, b' '),
            1,
            "unless there is exactly one SVD rewritten, this check is looking at a NUL-padded ISO"
        );
        let iso_path = write_iso(&dir, "space_padded.iso", &bytes);

        assert_joliet_view(&iso_path);
    }

    /// An ISO that has both Rock Ridge and Joliet uses Rock Ridge.
    ///
    /// NM is present on every entry and is free of the 64-character limit, so it carries more
    /// information than Joliet. If the name is over 64 characters, a fall back to Joliet returns
    /// the truncated name.
    #[test]
    fn rock_ridge_wins_over_joliet() {
        assert!(
            RRIP_LONG.chars().count() > JOLIET_MAX_NAME_CHARS,
            "if the name is within Joliet's limit, the two namespaces give the same answer and this check spins in vain"
        );

        let dir = tempfile::tempdir().unwrap();
        let bytes = build_iso(
            vec![IsoFile::File {
                name: Arc::new(RRIP_LONG.to_string()),
                contents: RRIP_LONG_CONTENT.to_vec(),
            }],
            true,
        );
        let iso_path = write_iso(&dir, "rock_ridge.iso", &bytes);

        let size = RRIP_LONG_CONTENT.len() as u64;
        assert_eq!(
            summarize(
                &IsoArchiveProvider
                    .list_directory(&iso_path, Path::new(""), None)
                    .unwrap()
            ),
            vec![(RRIP_LONG, RRIP_LONG, false, size, size)]
        );
        assert_eq!(
            IsoArchiveProvider
                .read_entry(&iso_path, Path::new(RRIP_LONG), None)
                .unwrap(),
            RRIP_LONG_CONTENT
        );
    }

    /// Where the Rock Ridge fields of the file `name` are in `image`: the offsets of its PX, TF
    /// and NM entries, which `hadris-iso` writes next to each other in this order.
    fn rrip_fields(image: &[u8], name: &str) -> (usize, usize, usize) {
        let mut nm_entry = vec![b'N', b'M', (5 + name.len()) as u8, 1, 0];
        nm_entry.extend_from_slice(name.as_bytes());
        let nm = image
            .windows(nm_entry.len())
            .position(|w| w == nm_entry)
            .expect("the file has an NM entry");
        // PX is 44 bytes; TF is 5 bytes plus 7 per date (modify and access).
        let (px, tf) = (nm - 19 - 44, nm - 19);
        assert_eq!(
            &image[px..px + 4],
            b"PX\x2c\x01",
            "PX is not where expected"
        );
        assert_eq!(
            &image[tf..tf + 5],
            b"TF\x13\x01\x06",
            "TF is not where expected"
        );
        (px, tf, nm)
    }

    /// Gives the file `name` a modification date in the long form (`YYYYMMDDHHMMSScc` and a GMT
    /// offset), the only one that can hold a year before 1900. It needs more room than the short
    /// form, so it takes the place of PX too, and a padding entry fills the rest.
    fn set_long_rrip_mtime(image: &mut [u8], name: &str, date: &[u8; 16]) {
        let (px, _, nm) = rrip_fields(image, name);
        let mut fields = vec![b'T', b'F', 22, 1, 0x82];
        fields.extend_from_slice(date);
        fields.push(0);
        let padding = nm - px - fields.len();
        fields.extend_from_slice(&[b'P', b'D', padding as u8, 1]);
        fields.resize(nm - px, 0);
        image[px..nm].copy_from_slice(&fields);
    }

    /// The modification time of each file in an ISO with Rock Ridge whose files are `names`,
    /// after `patch` has rewritten the image.
    fn rock_ridge_mtimes(
        names: &[&str],
        patch: impl FnOnce(&mut [u8]),
    ) -> Vec<(String, Option<SystemTime>)> {
        let files = names
            .iter()
            .map(|name| IsoFile::File {
                name: Arc::new(name.to_string()),
                contents: b"x".to_vec(),
            })
            .collect();
        let mut bytes = build_iso(files, true);
        patch(&mut bytes);
        let dir = tempfile::tempdir().unwrap();
        let iso_path = write_iso(&dir, "dates.iso", &bytes);
        let mut mtimes: Vec<_> = IsoArchiveProvider
            .list_directory(&iso_path, Path::new(""), None)
            .expect("the image is listed")
            .into_iter()
            .map(|e| (e.name, e.last_modified))
            .collect();
        mtimes.sort();
        mtimes
    }

    /// An entry dated before 1601, which a `SystemTime` cannot hold, is listed without a date,
    /// and the rest of the image is listed as usual (#3448). The conversion used to panic, which
    /// failed the whole listing. The date of the directory record is not used in its place: the
    /// image does say when the file was modified.
    #[test]
    fn a_rock_ridge_date_before_1601_is_no_date() {
        let mtimes = rock_ridge_mtimes(&["first.txt", "middle.txt", "old.txt"], |image| {
            set_long_rrip_mtime(image, "first.txt", b"1601010200000000");
            set_long_rrip_mtime(image, "old.txt", b"1500010100000000");
        });
        // 1601-01-02T00:00:00Z.
        let first = SystemTime::UNIX_EPOCH
            .checked_sub(std::time::Duration::from_secs(11_644_473_600 - 86_400));
        assert!(first.is_some());
        assert_eq!(mtimes.len(), 3, "{mtimes:?}");
        assert_eq!(mtimes[0], ("first.txt".to_string(), first));
        assert_eq!(mtimes[1].0, "middle.txt");
        assert!(mtimes[1].1.is_some(), "an ordinary date is kept");
        assert_eq!(mtimes[2], ("old.txt".to_string(), None));
    }

    /// A Rock Ridge date that is no date at all (month 0) still gives way to the date of the
    /// directory record: only a date that is out of range means "no date" (#3448).
    #[test]
    fn an_invalid_rock_ridge_date_still_uses_the_directory_record() {
        let mtimes = rock_ridge_mtimes(&["unset.txt"], |image| {
            let (_, tf, _) = rrip_fields(image, "unset.txt");
            image[tf + 5..tf + 12].fill(0);
        });
        assert_eq!(mtimes.len(), 1);
        assert!(mtimes[0].1.is_some(), "{mtimes:?}");
    }

    // --- The UDF namespace (#1856) ---
    //
    // The fixtures are **real ones kept in the repository** — `Fs=4` (UDF only) and `Fs=5`
    // (ISO 9660 + UDF) made by Windows' IMAPI2FS. They are not written on the spot like the
    // Joliet ones above because **code of the same lineage as the reader would be
    // self-consistent** (a mismatch in spelling against a real image could not arise in
    // principle). Each is 1.1 MB but mostly zeros, so the git objects of the two together fit in
    // under 8 KB (measured 5,217 + 2,083 bytes).
    //
    // How to generate them (change only `FileSystemsToCreate` to make the two):
    //
    //   $fsi = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
    //   $fsi.FileSystemsToCreate = 4          # udf_only.iso / for 5, udf_iso9660.iso
    //   $fsi.VolumeName = "TESTVOL"
    //   $fsi.Root.AddTree($src, $false)
    //   # write $fsi.CreateResultImage().ImageStream out to a file with IStream::CopyTo
    //
    // The modification times of the source tree are set to 2026-08-24T12:34:56Z (UDF records them
    // in UTC).

    /// A name too long to be recovered if it falls to 8.3.
    const UDF_LONG: &str = "Long File Name With Spaces.txt";
    const UDF_LONG_CONTENT: &[u8] = b"long ascii";
    /// A name that collapses to `______~1.TXT` in 8.3.
    const UDF_JA: &str = "日本語ファイル名.txt";
    const UDF_JA_CONTENT: &[u8] = b"japanese";
    /// A name that survives even as 8.3. The control showing that decoding does not harm short
    /// names.
    const UDF_PLAIN: &str = "SHORT.TXT";
    const UDF_PLAIN_CONTENT: &[u8] = b"short";
    /// A name containing a character **outside the BMP**. An implementation that converts CS0
    /// UTF-16 to `char` one code unit at a time (`hadris_udf::dir::decode_filename`) turns it
    /// into `emoji-.txt`. The observation point showing that merely reading UDF is not enough.
    const UDF_EMOJI: &str = "emoji-😀.txt";
    const UDF_EMOJI_CONTENT: &[u8] = b"emoji";
    const UDF_DIR: &str = "Sub Folder With Long Name";
    const UDF_INNER: &str = "Inner Long Name.txt";
    const UDF_INNER_CONTENT: &[u8] = b"inner";

    fn udf_inner_path() -> String {
        format!("{UDF_DIR}/{UDF_INNER}")
    }

    /// The modification time given to the fixture's source tree. UDF records it with type = 0
    /// (UTC).
    fn udf_fixture_mtime() -> SystemTime {
        use chrono::TimeZone;
        SystemTime::from(
            chrono::Utc
                .with_ymd_and_hms(2026, 8, 24, 12, 34, 56)
                .single()
                .expect("the fixed time is unique"),
        )
    }

    /// Picks up the raw ISO 9660 names as they are. Used only to confirm that **the two
    /// namespaces give different answers** — with the same answer, a mutation that swaps the
    /// priority order would slip through.
    fn iso9660_raw_names(iso_path: &Path) -> Vec<String> {
        let image = IsoImage::open(File::open(iso_path).expect("the fixture can be opened"))
            .expect("it can be opened as ISO 9660 too");
        let root = image.root_dir().dir_ref();
        image
            .open_dir(root)
            .entries()
            .filter_map(|entry| entry.ok())
            .filter(|entry| !entry.is_special())
            .map(|entry| String::from_utf8_lossy(entry.record.name()).into_owned())
            .collect()
    }

    /// What should be seen when the UDF namespace is in use.
    ///
    /// It goes through all four routes — listing, subdirectory, existence check and reading —
    /// because **if any one of them looks at a different namespace, it breaks in the form that a
    /// name shown in the listing cannot be opened**.
    fn assert_udf_view(iso_path: &Path) {
        let provider = IsoArchiveProvider;
        let inner_path = udf_inner_path();
        let long_size = UDF_LONG_CONTENT.len() as u64;
        let ja_size = UDF_JA_CONTENT.len() as u64;
        let plain_size = UDF_PLAIN_CONTENT.len() as u64;
        let emoji_size = UDF_EMOJI_CONTENT.len() as u64;
        let inner_size = UDF_INNER_CONTENT.len() as u64;

        // Directly under the root, directories come first, and by name within each.
        assert_eq!(
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(""), None)
                    .unwrap()
            ),
            vec![
                (UDF_DIR, UDF_DIR, true, 0, 0),
                (UDF_LONG, UDF_LONG, false, long_size, long_size),
                (UDF_PLAIN, UDF_PLAIN, false, plain_size, plain_size),
                (UDF_EMOJI, UDF_EMOJI, false, emoji_size, emoji_size),
                (UDF_JA, UDF_JA, false, ja_size, ja_size),
            ]
        );

        assert_eq!(
            summarize(
                &provider
                    .list_directory(iso_path, Path::new(UDF_DIR), None)
                    .unwrap()
            ),
            vec![(
                UDF_INNER,
                inner_path.as_str(),
                false,
                inner_size,
                inner_size
            )]
        );

        // The flat listing stays in record order, so sort before matching (the order is a matter
        // of the writer, not a contract on our side).
        let mut flat = provider.list_entries(iso_path, None).unwrap();
        flat.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            summarize(&flat),
            vec![
                (UDF_LONG, UDF_LONG, false, long_size, long_size),
                (UDF_PLAIN, UDF_PLAIN, false, plain_size, plain_size),
                (UDF_DIR, UDF_DIR, true, 0, 0),
                (
                    inner_path.as_str(),
                    inner_path.as_str(),
                    false,
                    inner_size,
                    inner_size
                ),
                (UDF_EMOJI, UDF_EMOJI, false, emoji_size, emoji_size),
                (UDF_JA, UDF_JA, false, ja_size, ja_size),
            ]
        );

        for path in [UDF_LONG, UDF_JA, UDF_EMOJI, UDF_DIR, inner_path.as_str()] {
            assert!(
                provider.exists(iso_path, Path::new(path), None).unwrap(),
                "{path} exists in the fixture"
            );
        }
        assert!(!provider.exists(iso_path, Path::new(MISSING), None).unwrap());

        for (path, content) in [
            (UDF_JA, UDF_JA_CONTENT),
            (UDF_EMOJI, UDF_EMOJI_CONTENT),
            (inner_path.as_str(), UDF_INNER_CONTENT),
        ] {
            assert_eq!(
                provider
                    .read_entry(iso_path, Path::new(path), None)
                    .unwrap(),
                content,
                "contents of {path}"
            );
        }

        assert!(
            provider
                .read_entry(iso_path, Path::new(UDF_DIR), None)
                .is_err(),
            "a directory cannot be read as a file"
        );
    }

    /// Opens an ISO that has only UDF and shows the long names (symptom 1 of #1856).
    ///
    /// This ISO **cannot be opened as ISO 9660** — `IsoImage::open` requires `CD001` at LBA 16,
    /// but the UDF volume recognition sequence puts `BEA01` there. So if UDF could not be read,
    /// it would not turn into 8.3; the listing itself would not appear.
    #[test]
    fn udf_only_iso_is_listed_with_long_names() {
        let iso_path = fixture("udf_only.iso");

        assert!(
            IsoImage::open(File::open(&iso_path).unwrap()).is_err(),
            "if it can be opened as ISO 9660, this fixture is not UDF-only"
        );

        assert_udf_view(&iso_path);
    }

    /// An ISO that has both ISO 9660 and UDF takes UDF (symptom 2 of #1856).
    ///
    /// **First confirm that the two namespaces give different answers** — with an ISO that gives
    /// the same answer, a mutation that swaps the priority order slips through (the same shape as
    /// the hole stepped into in #1842).
    #[test]
    fn udf_wins_over_iso9660() {
        let iso_path = fixture("udf_iso9660.iso");

        let raw = iso9660_raw_names(&iso_path);
        assert!(
            raw.iter().any(|name| name.contains('~')),
            "unless the ISO 9660 side collapses to 8.3, the two namespaces cannot be told apart: {raw:?}"
        );
        assert!(
            !raw.iter().any(|name| name.starts_with(UDF_LONG)),
            "if the ISO 9660 side has the long name, this check does not prove UDF was seen: {raw:?}"
        );

        assert_udf_view(&iso_path);
    }

    /// Reads the modification time from the ICB.
    ///
    /// `UdfDirEntry` of `hadris_udf` has no time, so going straight through it would make **the
    /// dates that were shown so far disappear for an ISO 9660 + UDF ISO**. We check that it is
    /// present on all entries, directories included.
    #[test]
    fn udf_entries_carry_the_modification_time() {
        let expected = udf_fixture_mtime();
        for name in ["udf_only.iso", "udf_iso9660.iso"] {
            let entries = IsoArchiveProvider
                .list_entries(&fixture(name), None)
                .unwrap();
            assert!(!entries.is_empty());
            for entry in &entries {
                assert_eq!(
                    entry.last_modified,
                    Some(expected),
                    "{name}: {} carries no modification time",
                    entry.path
                );
            }
        }
    }

    /// An entry over the limit returns only the first `limit` bytes (#1091).
    ///
    /// `read_file` of `hadris_udf` reads everything, so on the UDF side too we follow the
    /// allocation descriptors and read only what is needed.
    #[test]
    fn udf_bounded_read_returns_only_the_prefix() {
        let iso_path = fixture("udf_only.iso");
        let provider = IsoArchiveProvider;
        let entry = Path::new(UDF_LONG);

        let whole = provider.read_entry(&iso_path, entry, None).unwrap();
        assert_eq!(whole, UDF_LONG_CONTENT);

        let prefix = provider
            .read_entry_bounded(&iso_path, entry, 4, None)
            .unwrap();
        assert_eq!(prefix.len(), 4);
        assert_eq!(prefix, whole[..4]);

        // If the limit is larger than the whole entry, nothing is truncated.
        assert_eq!(
            provider
                .read_entry_bounded(&iso_path, entry, 1 << 20, None)
                .unwrap(),
            whole
        );
    }

    /// Rewrites the ICB of the FID that points at `UDF_DIR` to `block` and returns the number
    /// rewritten.
    ///
    /// The variable-length part of a FID (the name) starts at `38 + implementation_use_length`.
    /// Search for the name's bytes and work backwards from there to the start of the FID — only
    /// one position satisfies the tag identifier, the implementation use length and the name
    /// length together.
    ///
    /// The name is searched for with **CS0 compression ID 16 (UTF-16BE)**. IMAPI2FS writes even
    /// ASCII-only names with 16 (confirmed by scanning this fixture in raw bytes; there is not a
    /// single spelling with ID 8).
    fn repoint_subdir_icb(image: &mut [u8], block: u32) -> usize {
        const FID_BASE_SIZE: usize = 38;
        /// The number of bytes from the start of a FID to the ICB's `logical_block_num`
        /// (tag 16 + version 2 + characteristics 1 + name length 1 + ICB `extent_length` 4).
        const ICB_BLOCK_OFFSET: usize = 24;

        let mut needle = vec![16u8];
        for unit in UDF_DIR.encode_utf16() {
            needle.extend_from_slice(&unit.to_be_bytes());
        }
        let name_len = u8::try_from(needle.len()).unwrap();

        let mut patched = 0usize;
        for pos in 0..image.len().saturating_sub(needle.len()) {
            if &image[pos..pos + needle.len()] != needle.as_slice() {
                continue;
            }
            for impl_use in 0..=64usize {
                let Some(start) = pos.checked_sub(FID_BASE_SIZE + impl_use) else {
                    break;
                };
                let tag = u16::from_le_bytes([image[start], image[start + 1]]);
                let declared_impl_use =
                    u16::from_le_bytes([image[start + 36], image[start + 37]]) as usize;
                if tag != 257 || declared_impl_use != impl_use || image[start + 19] != name_len {
                    continue;
                }
                image[start + ICB_BLOCK_OFFSET..start + ICB_BLOCK_OFFSET + 4]
                    .copy_from_slice(&block.to_le_bytes());
                patched += 1;
                break;
            }
        }
        patched
    }

    /// The scan stops even if a directory points at its own ancestor.
    ///
    /// **What a directory points at is only a position inside the image**, so a cycle is easy to
    /// build by rewriting a UDF ICB. A naive recursion never comes back (it uses up the stack and
    /// takes the whole process down), so directories already descended into are remembered and
    /// the walk stops at the second time.
    #[test]
    fn a_directory_cycle_does_not_recurse_forever() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = std::fs::read(fixture("udf_only.iso")).unwrap();

        // The root's ICB is the one and only counterpart for "coming back to it means a cycle",
        // so do not hardcode it but actually open the image and fetch it.
        let root_block = match IsoView::open(&fixture("udf_only.iso"), None).expect("opens") {
            IsoView::Udf(view) => view.root().logical_block_num,
            IsoView::Iso9660 { .. } => panic!("the fixture should open as UDF"),
        };
        assert_eq!(
            repoint_subdir_icb(&mut bytes, root_block),
            1,
            "unless exactly one FID is rewritten, this check is looking at an image with no cycle"
        );

        let iso_path = write_iso(&dir, "cycle.iso", &bytes);
        let entries = IsoArchiveProvider
            .list_entries(&iso_path, None)
            .expect("the listing is returned even with a cycle");

        // `UDF_DIR` now points at the root itself, so it is not descended into.
        // Only the 5 entries directly under the root appear, and not one `UDF_DIR/…`.
        let mut paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            vec![UDF_LONG, UDF_PLAIN, UDF_DIR, UDF_EMOJI, UDF_JA]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
            "follows the cycle again"
        );
    }

    /// An ISO without UDF is read as ISO 9660 as before.
    ///
    /// The UDF check normally answers "there is none", so this pins **that a miss falls to the
    /// safe side** (`parse_vrs` scans only 16 sectors from LBA 16).
    #[test]
    fn plain_iso9660_is_unaffected_by_the_udf_probe() {
        let entries = IsoArchiveProvider
            .list_entries(&fixture_path(), None)
            .unwrap();
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec![SUBDIR, INNER_PATH, ROOT_FILE]
        );
    }

    // ── The reader's record (#2088) ─────────────────────────────────────────

    use crate::infrastructure::local_filesystem::archive_source::testing::{
        FailureScheduler, Script,
    };
    use std::time::Duration;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

    const NET_ERR: i32 = ERROR_UNEXP_NET_ERR.0 as i32;

    /// Makes the fixture's bytes the reader. The `Script` it returns lets you take `opens` /
    /// `scheduler()` before passing it to `with_opener`.
    fn script_for(name: &str) -> Script {
        Script::new(std::fs::read(fixture(name)).unwrap())
    }

    /// Opens an `IsoView` from `script` (the same route as the production `IsoView::open`, with
    /// only the reader swapped).
    fn open_view(script: Script) -> Result<IsoView<'static>, AppError> {
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let failure = source.failure();
        IsoView::open_with(source, failure)
    }

    fn assert_io_59(err: &AppError) {
        assert!(
            matches!(err, AppError::Io(e) if e.raw_os_error() == Some(NET_ERR)),
            "returned with a class other than Io(59): {err:?}"
        );
    }

    /// The number of failures that uses up the 3 resumes (failing 4 times in one read makes it
    /// give up).
    fn exhaust(scheduler: &FailureScheduler) {
        for _ in 0..10 {
            scheduler.schedule_read_failure(0, NET_ERR);
        }
    }

    /// **If the reader cannot fully resume while opening, `Io` is returned instead of "broken"**
    /// (#2088).
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io() {
        let script = script_for("test.iso");
        exhaust(&script.scheduler());
        let err = open_view(script)
            .map(|_| ())
            .expect_err("should not be able to open");
        assert_io_59(&err);
    }

    /// A transient failure is reopened and resumed, and opens normally. `opens == 2` pins that it
    /// went through `ArchiveSource`.
    #[test]
    fn a_transient_source_failure_is_retried_while_opening() {
        let script = script_for("test.iso");
        script.schedule_read_failure(0, NET_ERR);
        let opens = script.opens.clone();
        let view = open_view(script).expect("resumes and opens");
        assert!(matches!(view, IsoView::Iso9660 { .. }));
        assert_eq!(opens.get(), 2, "should be the first open + 1 resume");
    }

    /// **The UDF attempt and the ISO 9660 attempt ride on a single open** (#2088). Previously
    /// the file was opened one more time when UDF could not be opened.
    #[test]
    fn an_iso_is_opened_once_for_both_namespace_attempts() {
        let script = script_for("test.iso");
        let opens = script.opens.clone();
        let view = open_view(script).expect("opens");
        assert!(matches!(view, IsoView::Iso9660 { .. }));
        assert_eq!(opens.get(), 1, "reopens for ISO 9660 after the UDF miss");
        assert_eq!(
            entries_of(&view)
                .unwrap()
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            vec![SUBDIR, INNER_PATH, ROOT_FILE],
            "reads ISO 9660 without rewinding the shared reader"
        );
    }

    /// **If the reader fails during the UDF attempt, it does not silently fall to ISO 9660**
    /// (#2088). If it did, an ISO that has UDF would open with a different namespace (8.3
    /// names) only during a momentary drop.
    #[test]
    fn a_source_failure_during_the_udf_attempt_is_not_swallowed() {
        let script = script_for("udf_iso9660.iso");
        // Exactly 4 times — the resume is used up on the first read of the UDF attempt, and no
        // failure is left for the ISO 9660 attempt after it (if passed through, it would open as
        // ISO 9660).
        for _ in 0..4 {
            script.schedule_read_failure(0, NET_ERR);
        }
        let err = match open_view(script) {
            Ok(IsoView::Iso9660 { .. }) => {
                panic!("treated the reader failure as \"not UDF\" and opened as ISO 9660")
            }
            Ok(IsoView::Udf(_)) => panic!("opened as UDF though the reader is failing"),
            Err(e) => e,
        };
        assert_io_59(&err);
    }

    /// **If the reader cannot fully resume during a scan, it is not skipped as "one unreadable
    /// entry" and `Io` is returned** (#2088). Skipping it gives `Ok(empty)` — a momentary drop
    /// turns into an "empty directory".
    #[test]
    fn a_source_failure_while_listing_a_directory_is_not_skipped() {
        let script = script_for("test.iso");
        let scheduler = script.scheduler();
        let view = open_view(script).expect("opens");
        exhaust(&scheduler);

        let err = view
            .read_dir(view.root())
            .map(|items| items.len())
            .expect_err("listing returned though the reader keeps failing");
        assert_io_59(&err);
    }

    /// The same for the recursion of `list_entries` — `collect_entries_recursive` skips an
    /// unreadable directory, but propagates a reader failure (#2088).
    #[test]
    fn a_source_failure_while_collecting_entries_is_reported() {
        let script = script_for("test.iso");
        let scheduler = script.scheduler();
        let view = open_view(script).expect("opens");
        exhaust(&scheduler);

        let err = entries_of(&view).expect_err("listing returned though the reader keeps failing");
        assert_io_59(&err);
    }

    /// **If the reader cannot fully resume while descending a path, `Io` is returned instead of
    /// "not found"** (self-review of #2088). `open_dir_at`, which `list_directory` /
    /// `read_entry` use to descend to the parent, flattened an unreadable directory into `None`.
    #[test]
    fn a_source_failure_while_descending_to_a_directory_is_reported() {
        let script = script_for("test.iso");
        let scheduler = script.scheduler();
        let view = open_view(script).expect("opens");
        exhaust(&scheduler);

        let err = open_dir_at(&view, SUBDIR)
            .map(|dir| dir.is_some())
            .expect_err("returned \"not found\" though the reader keeps failing");
        assert_io_59(&err);
    }

    /// **If the reader cannot fully resume while extracting, `Io` is returned with the raw os
    /// error kept** (#2088). The whole read (`read_file`) turned into `ArchiveError`, and the
    /// head-only read (`read_bytes_at`) turned into an `Io` with only the kind, because
    /// `hadris-iso` does not keep the original `io::Error`.
    #[test]
    fn a_source_failure_while_reading_an_entry_keeps_the_os_error() {
        for limit in [None, Some(4u64)] {
            let script = script_for("test.iso");
            let scheduler = script.scheduler();
            let view = open_view(script).expect("opens");
            let items = view.read_dir(view.root()).expect("the root can be read");
            let entry = items
                .iter()
                .find(|item| item.name == ROOT_FILE)
                .expect("the fixture's root file");
            exhaust(&scheduler);

            let err = view
                .read_entry(entry, limit)
                .expect_err("read succeeded though the reader keeps failing");
            assert_io_59(&err);
        }
    }
}
