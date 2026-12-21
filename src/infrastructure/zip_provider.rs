use crate::application::archive_encoding::ArchiveEncoding;
use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{
    ArchiveEditPlan, ArchiveEditor, ArchiveEntry, ArchiveProvider, exists_one_by_one, read_prefix,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::archive_entry_name::spells_dot_segments;
use crate::infrastructure::code_page;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io,
};
use crate::infrastructure::zip_edit;
use crate::infrastructure::zip_utils;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use zip::read::ZipArchive;

/// Opens `archive_path` through an [`ArchiveSource`] (#2082). A transient network error on a NAS
/// is automatically reopened and resumed by `ArchiveSource` (the reader shared with the
/// extraction side [`crate::infrastructure::local_filesystem::archive`]). `cancel` is the token
/// for stopping the wait to resume (#2090).
fn open_archive<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<(ZipArchive<ArchiveSource<'a>>, SourceFailure), AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_archive_with(source)
}

/// Builds a `ZipArchive` from the reader (reading the central directory). The record of the
/// reader's failures ([`SourceFailure`]) is also returned to the caller.
///
/// **Look at the reader's record first** (#2082 self-review). If the reader uses up its
/// resumptions while reading the central directory, `zip` wraps the causing I/O failure in
/// `ZipError::Io` and returns it. Collapsing that into a string and dropping it into
/// `ArchiveError` turns a failure on the environment's side into "the archive is corrupt".
///
/// **The record is needed after opening too** (PR#2085 review P2). `by_index_raw` / `by_index` /
/// `by_index_decrypt` seek / read the local header of each entry from the reader, so a failure
/// that uses up the resumptions there also comes as `ZipError::Io`. If it is passed through, the
/// listing turns into "silently skip the entry" and the extraction into "entry not found" or
/// "corrupt".
pub(crate) fn open_archive_with<'a, O: SourceOpener>(
    source: ArchiveSource<'a, O>,
) -> Result<(ZipArchive<ArchiveSource<'a, O>>, SourceFailure), AppError> {
    let failure = source.failure();
    let archive =
        ZipArchive::new(source).map_err(|e| zip_failure_or_io(&failure, e, archive_error))?;
    Ok((archive, failure))
}

/// Routes a failure of `zip` to `classify` **after looking at the reader's record first** (the
/// same rule as `sevenz_failure_or_io`). If the reader has recorded its own failure, the source is
/// the environment's side and the cause is returned as it is. The body is the format-independent
/// [`failure_or_io`] (#2088).
pub(crate) fn zip_failure_or_io(
    source: &SourceFailure,
    error: zip::result::ZipError,
    classify: impl FnOnce(zip::result::ZipError) -> AppError,
) -> AppError {
    failure_or_io(source, error, classify)
}

/// Drops a failure of `zip` into the generic [`AppError::ArchiveError`] (the `classify` of
/// [`zip_failure_or_io`]).
pub(crate) fn archive_error(error: zip::result::ZipError) -> AppError {
    AppError::ArchiveError(error.to_string().into())
}

/// Whether the enumeration **may skip** a failure of `by_index_raw`.
///
/// The listing does not make the whole archive unlistable because of one broken entry (it skips as
/// before), but it **does not skip a failure of the reader** (PR#2085 review P2) — skipping would
/// turn a momentary NAS drop into an "incomplete listing" or "does not exist". If the reader has
/// recorded it, `Err(Io)` is returned.
fn skip_or_io(source: &SourceFailure) -> Result<(), AppError> {
    match source.take() {
        Some(io) => Err(AppError::Io(io)),
        None => Ok(()),
    }
}

/// All entries of an opened archive (the body of `list_entries`). It is kept separate from the
/// opening so that tests with the reader swapped out can call it.
fn entries_of<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    failure: &SourceFailure,
    code_page: u32,
) -> Result<Vec<ArchiveEntry>, AppError> {
    // The flag marks a dot spelling; plain spellings are put first below (#3193).
    let mut entries: Vec<(bool, ArchiveEntry)> = Vec::new();

    for i in 0..archive.len() {
        // **Read with `by_index_raw` (the entry point that never attempts decryption)** (#1397).
        // `by_index` returns "a key is needed" for an entry with the encryption flag set **before
        // touching the contents**, so using it would make the listing of a password-protected ZIP
        // impossible as a whole, even though the names and sizes are in the central directory in
        // plain text. All that is needed here is the metadata, and that is not encrypted.
        let file = archive
            .by_index_raw(i)
            .map_err(|e| zip_failure_or_io(failure, e, archive_error))?;
        // Depending on whether the UTF-8 flag is present: with the flag, the zip crate's decoding
        // result is adopted; without it, the name is decoded again with the configured code page
        // (see the doc of decode_entry_name for details).
        let raw_name = zip_utils::decode_entry_name(
            file.name_raw(),
            zip_utils::has_utf8_flag(file.flags().as_u16()),
            code_page,
        );
        // `.` segments are dropped (#3193); a bare `./` is the root itself.
        let name = zip_utils::normalize_path(&raw_name);
        if name.is_empty() {
            continue;
        }

        // Ignore macOS metadata
        if zip_utils::is_macosx_metadata(&name) {
            continue;
        }

        // The directory judgment is also made on the decoded name. If `file.is_dir()` (which looks
        // at the crate's CP437-decoded name) were kept, a **file** ending with `表` (0x95 0x5C) of
        // CP932 would be classified as a directory, disagreeing with the extraction side (aligned
        // to the decoded name in #1283).
        let is_dir = zip_utils::is_dir_entry_name(&name);
        let size = file.size();
        let compressed_size = file.compressed_size();

        entries.push((
            spells_dot_segments(&raw_name),
            ArchiveEntry {
                name: name.clone(), // the name here is the full path
                path: name,
                is_dir,
                size,
                compressed_size,
                last_modified: file
                    .last_modified()
                    .and_then(zip_utils::zip_datetime_to_system_time),
            },
        ));
    }

    // Plain spellings before dot spellings (stable), so a consumer that takes the first of a
    // duplicated path agrees with the reads (#3193, the rule of #3078).
    entries.sort_by_key(|(dotted, _)| *dotted);
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

/// The body of `exists` (the early `Ok(true)` for the root is left to the caller
/// [`ArchiveProvider::exists`]). It is kept separate from the opening so that tests with the
/// reader swapped out can call it (the same form as `entries_of`).
fn exists_in<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    failure: &SourceFailure,
    code_page: u32,
    path_str: &str,
) -> Result<bool, AppError> {
    let dir_path = if path_str.ends_with('/') {
        path_str.to_string()
    } else {
        format!("{}/", path_str)
    };

    // ZipArchive::by_name() searches the names that the zip crate decoded as CP437, so it cannot
    // reach non-UTF-8 entries such as Shift-JIS ones.
    // Scan all entries and check whether the decoded name matches exactly, matches as a
    // directory, or falls under an implicit directory.
    for i in 0..archive.len() {
        // Only the name is looked at, so decryption is not attempted (#1397; see the explanation
        // in `list_entries`). If `by_index` were kept, every entry of a password-protected ZIP
        // would be `Err` and it would answer "does not exist".
        match archive.by_index_raw(i) {
            Ok(file) => {
                // Compared on the normalized name, so `./a/b` answers for `a/b` (#3193).
                let name = zip_utils::normalize_path(&zip_utils::decode_entry_name(
                    file.name_raw(),
                    zip_utils::has_utf8_flag(file.flags().as_u16()),
                    code_page,
                ));
                if name == path_str || name == dir_path || name.starts_with(&dir_path) {
                    return Ok(true);
                }
            }
            // A failure of the reader means "could not be read", not "does not exist", so it is
            // returned as `Err` (#2127). A failure on the decoder side (the reader is fine) is
            // skipped and continued, as in the enumeration.
            Err(_) => skip_or_io(failure)?,
        }
    }

    Ok(false)
}

/// The names of every entry (normalized as `exists_in` compares them) and the `"dir/"` form of
/// every folder above them, for answering many paths from one scan (#3461).
fn names_and_folders_of<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    failure: &SourceFailure,
    code_page: u32,
    cancel: Option<&AtomicBool>,
) -> Result<(HashSet<String>, HashSet<String>), AppError> {
    let mut names = HashSet::new();
    let mut folders = HashSet::new();
    for i in 0..archive.len() {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }
        match archive.by_index_raw(i) {
            Ok(file) => {
                let name = zip_utils::normalize_path(&zip_utils::decode_entry_name(
                    file.name_raw(),
                    zip_utils::has_utf8_flag(file.flags().as_u16()),
                    code_page,
                ));
                // Every proper ancestor, so a path under any of them answers like `exists_in`'s
                // `starts_with(dir_path)`. The scan of a deep name stops at a known folder.
                let mut end = name.len();
                while let Some(i) = name[..end].rfind('/') {
                    if i == 0 || !folders.insert(name[..=i].to_string()) {
                        break;
                    }
                    end = i;
                }
                names.insert(name);
            }
            Err(_) => skip_or_io(failure)?,
        }
    }
    Ok((names, folders))
}

pub struct ZipArchiveProvider {
    /// The decision point of the code page used to decode entry names without the UTF-8 flag
    /// (#1502).
    ///
    /// **It holds a resolver, not a single value.** Because there are per-archive overrides, the
    /// code page is decided by "which archive is open". By receiving the same `Arc` that is handed
    /// to the extraction side (`LocalFileSystem`), the names shown in the listing and the file
    /// names that are extracted always match (#1283).
    encoding: Arc<ArchiveEncoding>,
    /// The custodian of the keys of encrypted archives (#1397). The **same `Arc`** that is handed
    /// to the extraction jobs.
    ///
    /// **It does not ask here.** If a stored key exists it is used, and if not,
    /// [`AppError::ArchivePasswordRequired`] is returned. `read_entry` is pulled through worker
    /// threads from preview, content search and entering nested archives, so showing a prompt here
    /// would make a modal pop up from **a scan the user did not start** (see the explanation of
    /// [`ArchivePassword`]).
    password: Arc<ArchivePassword>,
}

impl ZipArchiveProvider {
    pub fn new(encoding: Arc<ArchiveEncoding>) -> Self {
        Self {
            encoding,
            password: Arc::new(ArchivePassword::new()),
        }
    }

    /// Hands out the application's single [`ArchivePassword`] (#1397). The extraction jobs hold
    /// the same one, so a key entered once for extraction can be used as it is to read the listing
    /// and the preview.
    pub fn with_password(mut self, password: Arc<ArchivePassword>) -> Self {
        self.password = password;
        self
    }

    /// Constructs with a fixed code page (a shortcut for tests).
    ///
    /// Production passes the application's single [`ArchiveEncoding`] to [`new`](Self::new). The
    /// provider made here has no per-archive overrides, so it decodes every archive with the same
    /// code page.
    pub fn with_code_page(code_page: u32) -> Self {
        Self::new(Arc::new(ArchiveEncoding::new(code_page)))
    }

    /// The code page that decodes the entry names of `archive_path`.
    ///
    /// **Look it up only once per call** (not per entry). An enumeration goes through hundreds to
    /// thousands of entries per archive, so looking it up per entry would take the lock that many
    /// times.
    fn code_page_for(&self, archive_path: &Path) -> u32 {
        self.encoding.code_page_for(archive_path)
    }

    /// Reads the entry contents up to the first `limit` bytes. The body of `read_entry` /
    /// `read_entry_bounded`.
    fn read_entry_limited(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;

        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());
        let code_page = self.code_page_for(archive_path);

        // ZipArchive::by_name() searches by the CP437-decoded name, so it cannot reach entries such
        // as Shift-JIS ones. Look for the index that matches the decoded name.
        //
        // The match is on the normalized name (#3193). When both `./a.txt` and `a.txt` are
        // stored, the entry spelled like the request wins over the dot spelling
        // (`spells_dot_segments`, the rule of #3078); the first dot spelling is only a fallback.
        //
        // The price is paid only by a request that matched a dot spelling: the scan then goes on
        // to the end looking for a plain one (a plain match still stops at once). A reader that
        // fails on that extra stretch does not take the found entry away — the dot spelling is
        // read instead, as it would be if the plain one were absent. A broken entry on it is
        // skipped like anywhere else.
        let mut found_index: Option<usize> = None;
        let mut dotted_index: Option<usize> = None;
        for i in 0..archive.len() {
            match archive.by_index_raw(i) {
                Ok(file) => {
                    let raw_name = zip_utils::decode_entry_name(
                        file.name_raw(),
                        zip_utils::has_utf8_flag(file.flags().as_u16()),
                        code_page,
                    );
                    if zip_utils::normalize_path(&raw_name) == path_str {
                        if !spells_dot_segments(&raw_name) {
                            found_index = Some(i);
                            break;
                        }
                        dotted_index.get_or_insert(i);
                    }
                }
                // A broken entry is skipped as in the listing, so the plain spelling the listing
                // shows past it is still found (PR#3206 review P3); only a reader failure ends the
                // scan, falling back to a dot spelling already found.
                Err(_) => {
                    if let Err(e) = skip_or_io(&failure) {
                        if dotted_index.is_some() {
                            break;
                        }
                        return Err(e);
                    }
                }
            }
        }

        let index = found_index.or(dotted_index).ok_or_else(|| {
            AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-entry-not-found",
                vec![("path", path_str.to_string())],
            ))
        })?;
        // If a stored key exists, use it. If not, `by_index` fails with "a key is needed", so
        // move that onto a type and return it (see the doc of [`Self::password`]; it does not ask
        // here).
        let Some(password) = self.password.password_for(archive_path) else {
            let file = archive.by_index(index).map_err(|e| {
                zip_failure_or_io(&failure, e, |e| zip_utils::password_error(e, archive_path))
            })?;
            return read_prefix(file, limit);
        };
        // The key's encoding is tried starting from the same code page as the names
        // ([`zip_utils::password_candidates`]).
        let candidates =
            zip_utils::password_candidates(&password, code_page, zip_utils::ansi_code_page());
        read_entry_with_candidates(
            &mut archive,
            index,
            &candidates,
            limit,
            &failure,
            archive_path,
        )
    }
}

/// Tries the candidates for the key bytes in turn and reads the entry at `index` (#2178).
///
/// The order of the candidates and the handling of **a wrong candidate that happens to pass the
/// verification value** are in the doc of [`zip_utils::password_candidates`]. Here:
///
/// - `by_index_decrypt` gives `InvalidPassword` → the next candidate. If it is so for the last
///   candidate too, then if a candidate that passed the verification value earlier failed in
///   reading, that failure (the key was authenticated, so it is not "Incorrect"; #1397), and if
///   there is none, "Incorrect password".
/// - The reading of a candidate that passed the verification value failed → **if the reader has a
///   record, it is the environment's side**, so changing the candidate does not fix it, and it is
///   `Io` as it is ("classify by source" of #2074). If there is none, it is a failure to verify
///   the contents (a CRC or decompression interpretation failure), and since it may be a wrong
///   candidate that slipped through, the next candidate.
///
/// When reading only partway because of `limit` (preview), the reading of a wrong candidate that
/// slipped through does not reach the check at the end, so it may be returned garbled (the same
/// with Deflate if the decompressor happens to accept it; regardless of the compression method,
/// "it cannot be detected unless read to the end"). The only way to prevent it is to read to the
/// end (= the limit would be meaningless), and given the probability (1/256 for ZipCrypto, 1/65536
/// for AES) and that two candidates exist only for non-ASCII keys, the cost is not paid here. The
/// extraction side originally has a check that reads and discards to the end, so it has no such
/// hole.
fn read_entry_with_candidates<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    candidates: &[Vec<u8>],
    limit: u64,
    failure: &SourceFailure,
    archive_path: &Path,
) -> Result<Vec<u8>, AppError> {
    let mut after_verification: Option<AppError> = None;
    let last = candidates.len() - 1;
    for (i, candidate) in candidates.iter().enumerate() {
        let file = match archive.by_index_decrypt(index, candidate) {
            Ok(file) => file,
            Err(zip::result::ZipError::InvalidPassword) if i < last => continue,
            Err(e @ zip::result::ZipError::InvalidPassword) => {
                return Err(after_verification
                    .unwrap_or_else(|| zip_utils::password_error(e, archive_path)));
            }
            Err(e) => {
                return Err(zip_failure_or_io(failure, e, |e| {
                    zip_utils::password_error(e, archive_path)
                }));
            }
        };
        // Clear it right before reading — what remains must not be a failure of an earlier
        // candidate or of the name search.
        failure.clear();
        match read_prefix(file, limit) {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                if let Some(recorded) = failure.take() {
                    return Err(AppError::Io(recorded));
                }
                if i < last {
                    after_verification = Some(error);
                } else {
                    return Err(error);
                }
            }
        }
    }
    unreachable!("password_candidates is never empty")
}

impl Default for ZipArchiveProvider {
    /// A fallback constructed without settings, for tests and backward compatibility.
    /// It assumes UTF-8, so a ZIP made up only of ASCII / UTF-8 file names is handled without
    /// problems.
    fn default() -> Self {
        Self::with_code_page(code_page::CP_UTF8)
    }
}

impl ArchiveEditor for ZipArchiveProvider {
    fn check_editable(&self, archive_path: &Path) -> Result<(), AppError> {
        zip_edit::read_index(archive_path, self.code_page_for(archive_path)).map(|_| ())
    }

    fn apply(
        &self,
        archive_path: &Path,
        plan: &ArchiveEditPlan,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        zip_edit::apply(archive_path, self.code_page_for(archive_path), plan, cancel)
    }

    /// The rewrite stores the DOS date and time only (it drops the extended timestamp of the
    /// entry), which runs from 1980 to 2107 in local time. Outside, the rewrite used to store
    /// 1980-01-01 and report success (#3457).
    fn stores_modified(&self, modified: std::time::SystemTime) -> bool {
        crate::infrastructure::dos_time::system_time_to_dos_local(modified).is_some()
    }
}

impl ArchiveProvider for ZipArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }

    /// ZIP entry names depend on the code page when the UTF-8 flag is absent, so a per-archive
    /// setting takes effect (#1502). Only this format returns `true`.
    fn uses_filename_code_page(&self) -> bool {
        true
    }

    /// Looks up the key from `ArchivePassword` and decrypts (#2177).
    fn accepts_password(&self) -> bool {
        true
    }

    /// A ZIP can be rewritten with `zip_edit` (#1477).
    fn editor(&self) -> Option<&dyn ArchiveEditor> {
        Some(self)
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;
        entries_of(&mut archive, &failure, self.code_page_for(archive_path))
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;

        // 1. Normalize the path and generate the search prefix
        let target_dir = zip_utils::normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else if target_dir.ends_with('/') {
            target_dir
        } else {
            format!("{}/", target_dir)
        };

        // 2. Collect sparse metadata (to avoid the borrow constraint of ZipArchive, collect the
        // index and basic information once)
        // ZipArchive::by_index() requires &mut self, so building ArchiveEntry directly inside the
        // iterator chain would complicate lifetime management.
        let mut raw_entries = Vec::new();
        // Parallel to `raw_entries`: whether the stored name spells `.` segments (#3193).
        let mut dotted_flags: Vec<bool> = Vec::new();
        let code_page = self.code_page_for(archive_path);
        for i in 0..archive.len() {
            // Only the metadata is needed, so decryption is not attempted (#1397; see the
            // explanation in `list_entries`).
            let file = match archive.by_index_raw(i) {
                Ok(file) => file,
                Err(_) => {
                    skip_or_io(&failure)?;
                    continue;
                }
            };
            {
                let raw_name = zip_utils::decode_entry_name(
                    file.name_raw(),
                    zip_utils::has_utf8_flag(file.flags().as_u16()),
                    code_page,
                );
                // `.` segments are dropped (#3193); a bare `./` becomes empty and is skipped below
                // as the root itself.
                let name = zip_utils::normalize_path(&raw_name);
                if !zip_utils::is_macosx_metadata(&name) && name.starts_with(&target_prefix) {
                    let last_modified = file
                        .last_modified()
                        .and_then(zip_utils::zip_datetime_to_system_time);
                    let is_dir = zip_utils::is_dir_entry_name(&name);
                    dotted_flags.push(spells_dot_segments(&raw_name));
                    raw_entries.push((
                        name,
                        is_dir,
                        file.size(),
                        file.compressed_size(),
                        last_modified,
                    ));
                }
            }
        }

        // Plain spellings before dot spellings (stable), so the first-wins fold below keeps the
        // entry whose spelling equals the request (#3193, the rule of #3078).
        let mut order: Vec<usize> = (0..raw_entries.len()).collect();
        order.sort_by_key(|&i| dotted_flags[i]);
        let mut slots: Vec<_> = raw_entries.into_iter().map(Some).collect();
        let raw_entries: Vec<_> = order.into_iter().filter_map(|i| slots[i].take()).collect();

        // 3. Pipeline processing: filtering, relative path resolution, deduplication, entry
        // construction
        let mut entries = raw_entries
            .into_iter()
            .filter_map(
                |(full_name, is_dir_entry, size, compressed_size, last_modified)| {
                    let relative_path = &full_name[target_prefix.len()..];
                    if relative_path.is_empty() {
                        return None;
                    }

                    // Take out the name of the first child element (a/b.txt -> a)
                    if let Some(idx) = relative_path.find('/') {
                        let entry_name = &relative_path[0..idx];
                        if entry_name.is_empty() {
                            None
                        } else {
                            // When idx + 1 == relative_path.len(), only the trailing '/' remains,
                            // so it is an explicit directory entry.
                            // Otherwise it is a directory filled in from the middle of a path, so
                            // its date and time are unknown
                            let entry_last_modified = if idx + 1 == relative_path.len() {
                                last_modified
                            } else {
                                None
                            };
                            Some(ArchiveEntry {
                                name: entry_name.to_string(),
                                path: format!("{}{}", target_prefix, entry_name),
                                is_dir: true,
                                size: 0,
                                compressed_size: 0,
                                last_modified: entry_last_modified,
                            })
                        }
                    } else {
                        // A file directly below, or an explicit directory
                        Some(ArchiveEntry {
                            name: relative_path.to_string(),
                            path: full_name,
                            is_dir: is_dir_entry,
                            size,
                            compressed_size,
                            last_modified,
                        })
                    }
                },
            )
            // 4. Deduplication (merge entries of the same name; the last_modified of the explicit
            // entry takes priority)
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

        // 5. Sort: directories first, then by name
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
        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());
        // The root answers "present" without opening the archive (see the doc of
        // `SevenZArchiveProvider::exists`. Whether it can be read is the job of the enumeration,
        // and collapsing it here would lose the reason).
        if path_str.is_empty() {
            return Ok(true);
        }

        let (mut archive, failure) = open_archive(archive_path, cancel)?;
        let code_page = self.code_page_for(archive_path);
        exists_in(&mut archive, &failure, code_page, &path_str)
    }

    /// Answers every path from **one** scan of the archive, with the same rule as `exists` (the
    /// names the listing leaves out, such as `__MACOSX/`, count too). Asking `exists` for each
    /// would scan the archive once per path (#3461).
    fn exists_each(
        &self,
        archive_path: &Path,
        entry_paths: &[PathBuf],
        cancel: Option<&AtomicBool>,
    ) -> Vec<Result<bool, AppError>> {
        if entry_paths.len() <= 1 {
            return exists_one_by_one(self, archive_path, entry_paths, cancel);
        }
        let keys: Vec<String> = entry_paths
            .iter()
            .map(|p| zip_utils::normalize_path(&p.to_string_lossy()))
            .collect();
        // The root answers "present" without opening the archive, as in `exists`.
        if keys.iter().all(|k| k.is_empty()) {
            return keys.iter().map(|_| Ok(true)).collect();
        }
        let cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        if cancelled() {
            return keys
                .iter()
                .map(|_| Err(AppError::OperationCancelled))
                .collect();
        }
        let scanned = open_archive(archive_path, cancel).and_then(|(mut archive, failure)| {
            let code_page = self.code_page_for(archive_path);
            names_and_folders_of(&mut archive, &failure, code_page, cancel)
        });
        let (names, folders) = match scanned {
            Ok(sets) => sets,
            Err(AppError::OperationCancelled) => {
                return keys
                    .iter()
                    .map(|_| Err(AppError::OperationCancelled))
                    .collect();
            }
            // `AppError` is not `Clone`, so each path asks on its own and gets its own failure.
            Err(_) => return exists_one_by_one(self, archive_path, entry_paths, cancel),
        };
        keys.iter()
            .map(|k| {
                if k.is_empty() {
                    return Ok(true);
                }
                let dir_path = if k.ends_with('/') {
                    k.clone()
                } else {
                    format!("{k}/")
                };
                Ok(names.contains(k) || names.contains(&dir_path) || folders.contains(&dir_path))
            })
            .collect()
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, u64::MAX, cancel)
    }

    /// Does not look at the size declared in the header, and bounds the number of bytes actually
    /// extracted with `limit` (#1091).
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, limit, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    // Fixtures that assemble an archive without the UTF-8 flag. They are placed in a shared module
    // so that the material is **the same archives** as in the tests of the extraction side
    // (`local_filesystem::archive`).
    use crate::tests::zip_fixtures::{
        SJIS_HYOU, SJIS_NIHONGO_TXT, build_legacy_zip, make_zip_with_raw_entry_names,
    };

    #[test]
    fn test_zip_provider_integration() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("test.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        // Use Stored (no compression) for simplicity and speed
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file
        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"Hello World").unwrap();

        // Add directory
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/inner.txt", options).unwrap();
        zip.write_all(b"Inner").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // list_entries
        let entries = provider
            .list_entries(&zip_path, None)
            .expect("Failed to list entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/"));

        // exists
        assert!(
            provider
                .exists(&zip_path, Path::new("hello.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&zip_path, Path::new("folder"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&zip_path, Path::new("folder/inner.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&zip_path, Path::new("nonexistent"), None)
                .unwrap()
        );

        // list_directory
        let root_dir_entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("Failed to list root directory");
        assert!(root_dir_entries.iter().any(|e| e.name == "hello.txt"));
        assert!(root_dir_entries.iter().any(|e| e.name == "folder"));
        assert_eq!(root_dir_entries.len(), 2);

        let sub_dir_entries = provider
            .list_directory(&zip_path, Path::new("folder"), None)
            .expect("Failed to list sub directory");
        assert!(sub_dir_entries.iter().any(|e| e.name == "inner.txt"));
        assert_eq!(sub_dir_entries.len(), 1);

        // read_entry
        //
        // This block used to be enclosed in `feature = "file-viewer"`, but `read_entry` is also
        // used to extract nested archives, so it is always compiled (see the doc of
        // `ArchiveProvider::read_entry`). CI runs with the default features, so it would not be
        // verified if it stayed gated (#1230).
        let content = provider
            .read_entry(&zip_path, Path::new("hello.txt"), None)
            .expect("Failed to read entry");
        assert_eq!(content, b"Hello World");

        let inner_content = provider
            .read_entry(&zip_path, Path::new("folder/inner.txt"), None)
            .expect("Failed to read inner entry");
        assert_eq!(inner_content, b"Inner");
    }

    /// Verifies, at **the boundary of reading**, that `read_entry_bounded()` does not read to the
    /// end of the entry (#1091).
    ///
    /// Comparing the number of bytes alone cannot distinguish it from an implementation that
    /// "extracts everything and then truncates". So a ZIP is made in which the last byte of the
    /// entry data is broken. The `zip` crate checks the CRC when it reaches EOF, so **an
    /// implementation that reads to the end always fails**. Only an implementation that stops
    /// short at the limit succeeds, and it also returns the correct leading bytes.
    #[test]
    fn bounded_read_stops_before_the_end_of_the_entry() {
        use std::io::Write;
        use zip::write::FileOptions;

        const MARKER: &[u8] = b"NEXTFILER-BOUNDED-READ-MARKER";
        let mut content = MARKER.to_vec();
        content.extend(std::iter::repeat_n(b'z', 4096));

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("corrupt-tail.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        // With Stored (uncompressed), the entry data appears in the file as it is, so its position
        // can be located.
        zip.start_file(
            "big.bin",
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(&content).unwrap();
        zip.finish().unwrap();

        // Flip the last byte of the data area (the central directory holds only the name, so there
        // is no accidental hit).
        let mut raw = std::fs::read(&zip_path).unwrap();
        let data_start = raw
            .windows(MARKER.len())
            .position(|w| w == MARKER)
            .expect("stored entry data should appear verbatim");
        let last = data_start + content.len() - 1;
        raw[last] ^= 0xff;
        std::fs::write(&zip_path, &raw).unwrap();

        let provider = ZipArchiveProvider::default();

        assert!(
            provider
                .read_entry(&zip_path, Path::new("big.bin"), None)
                .is_err(),
            "reading to the end should fail the CRC check (confirms the test premise)"
        );

        let prefix = provider
            .read_entry_bounded(&zip_path, Path::new("big.bin"), MARKER.len() as u64, None)
            .expect("reading only up to the limit never touches the broken tail, so it succeeds");
        assert_eq!(prefix, MARKER);
    }

    /// When the limit is larger than the whole entry, it simply returns everything (no
    /// truncation).
    #[test]
    fn bounded_read_returns_whole_entry_when_under_the_limit() {
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("small.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("hello.txt", FileOptions::<()>::default())
            .unwrap();
        zip.write_all(b"Hello World").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();
        let bytes = provider
            .read_entry_bounded(&zip_path, Path::new("hello.txt"), 1024, None)
            .expect("Failed to read entry");
        assert_eq!(bytes, b"Hello World");
    }

    /// The MS-DOS date and time of ZIP are interpreted as local time (#1154).
    ///
    /// Tests run only in the time zone of the machine running them
    /// (docs/dev/development/testing_strategy.md, "Time zone and code page"), so this verifies
    /// not "what time it is in UTC" but that, when converted back to the same `DateTime<Local>`
    /// as the display side uses, it becomes **the same wall clock as the input**.
    #[test]
    fn list_reads_dos_timestamp_as_local_wall_clock() {
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("stamped.zip");
        let file = File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options = FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::from_date_and_time(2026, 7, 30, 18, 45, 0).unwrap());
        zip.start_file("folder/stamped.txt", options).unwrap();
        zip.write_all(b"stamped").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();

        let listed = provider
            .list_entries(&zip_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "folder/stamped.txt")
            .expect("entry not found");
        assert_eq!(
            local_wall_clock(listed.last_modified),
            "2026-07-30 18:45:00"
        );

        // list_directory builds last_modified through a separate route, so check that as well
        let in_dir = provider
            .list_directory(&zip_path, Path::new("folder"), None)
            .expect("list_directory")
            .into_iter()
            .find(|e| e.name == "stamped.txt")
            .expect("entry not found");
        assert_eq!(
            local_wall_clock(in_dir.last_modified),
            "2026-07-30 18:45:00"
        );
    }

    /// Converts a `SystemTime` back to a wall-clock string in the same local time as the display
    /// side.
    fn local_wall_clock(t: Option<std::time::SystemTime>) -> String {
        let dt: chrono::DateTime<chrono::Local> = t.expect("no modification date").into();
        dt.format("%Y-%m-%d %H:%M:%S").to_string()
    }

    #[test]
    fn test_zip_provider_implicit_directories() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file WITHOUT explicit directory entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("implicit.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file with path "a/b/c.txt" without adding "a/" or "a/b/"
        zip.start_file("a/b/c.txt", options).unwrap();
        zip.write_all(b"content").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // exists
        assert!(
            provider.exists(&zip_path, Path::new("a"), None).unwrap(),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider.exists(&zip_path, Path::new("a/b"), None).unwrap(),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider
                .exists(&zip_path, Path::new("a/b/c.txt"), None)
                .unwrap(),
            "File 'a/b/c.txt' should exist"
        );

        // list_directory - root
        let root_entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root_entries.len(), 1);
        assert_eq!(root_entries[0].name, "a");
        assert!(root_entries[0].is_dir);

        // list_directory - a
        let a_entries = provider
            .list_directory(&zip_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a_entries.len(), 1);
        assert_eq!(a_entries[0].name, "b");
        assert!(a_entries[0].is_dir);

        // list_directory - a/b
        let ab_entries = provider
            .list_directory(&zip_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab_entries.len(), 1);
        assert_eq!(ab_entries[0].name, "c.txt");
        assert!(!ab_entries[0].is_dir);
    }

    #[test]
    fn test_zip_provider_macosx_filtering() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file with __MACOSX entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("macosx.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Regular entries
        zip.start_file("readme.txt", options).unwrap();
        zip.write_all(b"hello").unwrap();
        zip.add_directory("data/", options).unwrap();
        zip.start_file("data/config.json", options).unwrap();
        zip.write_all(b"{}").unwrap();

        // __MACOSX entries
        zip.add_directory("__MACOSX/", options).unwrap();
        zip.start_file("__MACOSX/._readme.txt", options).unwrap();
        zip.write_all(b"metadata").unwrap();
        zip.add_directory("__MACOSX/data/", options).unwrap();
        zip.start_file("__MACOSX/data/._config.json", options)
            .unwrap();
        zip.write_all(b"metadata").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // 1. list_entries should not contain __MACOSX
        let all_entries = provider.list_entries(&zip_path, None).unwrap();
        for entry in &all_entries {
            assert!(
                !entry.path.starts_with("__MACOSX/") && entry.path != "__MACOSX",
                "list_entries should filter out __MACOSX: {}",
                entry.path
            );
        }
        assert!(all_entries.iter().any(|e| e.path == "readme.txt"));
        assert!(all_entries.iter().any(|e| e.path == "data/"));

        // 2. list_directory (root) should not contain __MACOSX
        let root_entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        for entry in &root_entries {
            assert!(
                entry.name != "__MACOSX",
                "list_directory (root) should filter out __MACOSX"
            );
        }
        assert_eq!(root_entries.len(), 2); // readme.txt, data
        assert!(root_entries.iter().any(|e| e.name == "readme.txt"));
        assert!(root_entries.iter().any(|e| e.name == "data"));
    }

    #[test]
    fn test_zip_provider_utf8_flag_japanese_filename() {
        // The zip crate sets the UTF-8 flag automatically for non-ASCII file names.
        // In this case name_raw() returns UTF-8 bytes, so it can be decoded correctly regardless of
        // the locale.
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("utf8.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        zip.start_file("日本語.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();

        let entries = provider.list_entries(&zip_path, None).unwrap();
        assert!(
            entries.iter().any(|e| e.name == "日本語.txt"),
            "a Japanese file name with the UTF-8 flag should be decoded: got {:?}",
            entries.iter().map(|e| &e.name).collect::<Vec<_>>()
        );

        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        assert!(root.iter().any(|e| e.name == "日本語.txt"));

        assert!(
            provider
                .exists(&zip_path, Path::new("日本語.txt"), None)
                .unwrap()
        );
    }

    #[test]
    fn test_zip_provider_cp932_encoded_filename() {
        // Assemble a ZIP that contains the fixed bytes of `日本語.txt` encoded in CP932
        // (Shift-JIS) without the UTF-8 flag, and confirm that a ZipArchiveProvider with the CP932
        // setting decodes it into a UTF-8 string (independent of the execution environment's
        // locale).
        use std::fs;

        // `日`(0x93 0xFA) `本`(0x96 0x7B) `語`(0x8C 0xEA) .txt
        let cp932_name: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        #[allow(invalid_from_utf8)]
        let cp932_is_invalid_utf8 = std::str::from_utf8(cp932_name).is_err();
        assert!(
            cp932_is_invalid_utf8,
            "precondition: the CP932 bytes are invalid as UTF-8"
        );

        let content: &[u8] = b"hello";
        let zip_bytes = build_legacy_zip(&[(cp932_name, content)]);

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp932.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();

        let provider = ZipArchiveProvider::with_code_page(932);

        // list_entries
        let entries = provider
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "日本語.txt");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].size, content.len() as u64);

        // list_directory (root)
        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("list_directory failed");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "日本語.txt");

        // exists / read_entry also work with the decoded name
        assert!(
            provider
                .exists(&zip_path, Path::new("日本語.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&zip_path, Path::new("nonexistent.txt"), None)
                .unwrap()
        );

        // This block used to be enclosed in `feature = "file-viewer"`, but `read_entry` is also
        // used to extract nested archives, so it is always compiled (see the doc of
        // `ArchiveProvider::read_entry`). CI runs with the default features, so it would not be
        // verified if it stayed gated (#1230).
        let read = provider
            .read_entry(&zip_path, Path::new("日本語.txt"), None)
            .expect("read_entry failed");
        assert_eq!(read, content);
    }

    /// The listing looks up the **per-archive override** (#1502).
    ///
    /// One provider handles several archives (`main.rs` creates only one instance for ZIP), so
    /// here we make sure the override takes effect **only for that archive**. Two archives with
    /// the same contents are read with the same provider, and we check that the names change for
    /// only one of them — without a control, an implementation that applies the override to every
    /// archive would also be green.
    ///
    /// Decoding looks up the code page separately in three routes (enumeration, existence check
    /// and reading), so all three are exercised.
    #[test]
    fn listing_uses_the_per_archive_override() {
        use crate::application::archive_encoding::ArchiveEncoding;
        use std::fs;
        use std::sync::Arc;

        let zip_bytes = build_legacy_zip(&[(SJIS_NIHONGO_TXT, b"hello")]);
        let temp_dir = tempfile::tempdir().unwrap();
        let overridden = temp_dir.path().join("overridden.zip");
        let untouched = temp_dir.path().join("untouched.zip");
        fs::write(&overridden, &zip_bytes).unwrap();
        fs::write(&untouched, &zip_bytes).unwrap();

        // The default is UTF-8. CP932 is applied to only one of the archives.
        let encoding = Arc::new(ArchiveEncoding::default());
        encoding.set_override(&overridden, Some(932));
        let provider = ZipArchiveProvider::new(encoding);

        let entries = provider
            .list_entries(&overridden, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].name, "日本語.txt",
            "the override does not take effect in the enumeration"
        );

        let root = provider
            .list_directory(&overridden, Path::new(""), None)
            .expect("list_directory failed");
        assert_eq!(root.len(), 1);
        assert_eq!(
            root[0].name, "日本語.txt",
            "the override does not take effect in the direct-children listing"
        );

        assert!(
            provider
                .exists(&overridden, Path::new("日本語.txt"), None)
                .unwrap(),
            "the override does not take effect in the existence check"
        );
        assert_eq!(
            provider
                .read_entry(&overridden, Path::new("日本語.txt"), None)
                .expect("read_entry failed"),
            b"hello",
            "the override does not take effect in the name resolution of reading"
        );

        // **Control**: even with the same provider, an archive without an override stays at the
        // default (UTF-8).
        let untouched_entries = provider
            .list_entries(&untouched, None)
            .expect("list_entries failed");
        assert_eq!(untouched_entries.len(), 1);
        assert_ne!(
            untouched_entries[0].name, "日本語.txt",
            "even an archive without an override is decoded as CP932"
        );
        assert!(
            !provider
                .exists(&untouched, Path::new("日本語.txt"), None)
                .unwrap(),
            "the CP932 name can be looked up in an archive without an override"
        );
    }

    #[test]
    fn test_zip_provider_cp437_box_drawing_filename() {
        // Confirm that a Provider with the CP437 setting can decode an old DOS-era ZIP whose file
        // name contains the box-drawing character 0xB3 = '│' encoded in CP437 without the UTF-8
        // flag.
        use std::fs;

        // The box-drawing character '│' (CP437 0xB3) + ".txt"
        let cp437_name: &[u8] = b"\xb3.txt";
        #[allow(invalid_from_utf8)]
        let cp437_is_invalid_utf8 = std::str::from_utf8(cp437_name).is_err();
        assert!(
            cp437_is_invalid_utf8,
            "precondition: CP437 0xB3 is invalid as UTF-8"
        );

        let zip_bytes = build_legacy_zip(&[(cp437_name, b"hi")]);

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp437.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();

        let provider = ZipArchiveProvider::with_code_page(437);

        let entries = provider
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "│.txt");

        assert!(
            provider
                .exists(&zip_path, Path::new("│.txt"), None)
                .unwrap()
        );
    }

    /// An archive with the UTF-8 flag OFF is decoded with the configured code page even if the raw
    /// bytes happen to be valid UTF-8. `name()` of zip 9 does not look at the flag and tries UTF-8
    /// first, so a port that uses `name()` would give `©.txt` and the configured code page would
    /// be ignored.
    #[test]
    fn test_zip_provider_flag_off_accidental_utf8_name_uses_code_page() {
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "precondition: happens to be valid UTF-8"
        );
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("accidental.zip");
        make_zip_with_raw_entry_names(&zip_path, &[(raw, b"hi")]);

        let entries = ZipArchiveProvider::with_code_page(437)
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "┬⌐.txt");
    }

    /// Even with the flag OFF, if the Info-ZIP Unicode Path extension (0x7075) is present, its
    /// UTF-8 name is used (#2767).
    ///
    /// Name decoding looks only at the UTF-8 bit of the crate's `flags()`. When zip 9 adopts
    /// 0x7075, it swaps `name_raw()` for the UTF-8 name **and also sets the bit** — if this
    /// premise breaks, in an Info-ZIP archive with "a CP932 name + 0x7075" the UTF-8 name would be
    /// read with the configured code page and garbled. The raw name is made non-ASCII (an ASCII
    /// one would return early and not exercise the premise), and the name of 0x7075 is made
    /// different from the CP932 decoding result so that which one was taken can be told apart.
    #[test]
    fn test_zip_provider_unicode_path_extra_wins_over_the_code_page() {
        use crate::tests::zip_fixtures::{build_legacy_zip_with_extra, unicode_path_extra};
        use std::fs;

        let raw: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt"; // `日本語.txt` in CP932
        let unicode = "ユニコード.txt";
        let extra = unicode_path_extra(raw, unicode);
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("upath.zip");
        fs::write(
            &zip_path,
            build_legacy_zip_with_extra(&[(raw, b"hi", &extra)]),
        )
        .unwrap();

        {
            let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
            let file = archive.by_index_raw(0).unwrap();
            assert_eq!(
                file.name_raw(),
                unicode.as_bytes(),
                "precondition: the crate adopts 0x7075 and swaps the raw name"
            );
            assert!(
                zip_utils::has_utf8_flag(file.flags().as_u16()),
                "precondition: once it adopts 0x7075 the crate sets the UTF-8 bit (the header bit is OFF)"
            );
        }

        let entries = ZipArchiveProvider::with_code_page(932)
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, unicode);
    }

    /// The directory judgment is made on **the decoded name** (PR#1284 review P2).
    ///
    /// `表` in CP932 is `0x95 0x5C`, whose second byte is `\`. `ZipFile::is_dir()` looks at the end
    /// of the name the crate decoded as CP437, so it classifies this file as a "directory". The
    /// extraction side judges by the decoded name (#1283), so unless the listing side is aligned,
    /// the same entry is treated as a folder by the listing and as a file by the extraction, and
    /// can no longer be opened from the browsing side.
    #[test]
    fn entry_type_is_decided_by_the_decoded_name() {
        use std::fs;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp932-dirlike.zip");
        make_zip_with_raw_entry_names(&zip_path, &[(SJIS_HYOU, b"hyou")]);

        // Premise: the crate itself answers that it is a directory (because the CP437-decoded name
        // becomes `ò\`). If this is false, this check exercises nothing.
        {
            let mut archive = zip::ZipArchive::new(fs::File::open(&zip_path).unwrap()).unwrap();
            assert!(
                archive.by_index(0).unwrap().is_dir(),
                "precondition: `ZipFile::is_dir()` looks at the trailing `\\` of the CP437-decoded name and says directory"
            );
        }

        let provider = ZipArchiveProvider::with_code_page(932);

        let entries = provider
            .list_entries(&zip_path, None)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "表");
        assert!(
            !entries[0].is_dir,
            "list_entries: the decoded name is `表`, not a directory"
        );
        assert_eq!(entries[0].size, 4);

        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("list_directory failed");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "表");
        assert!(
            !root[0].is_dir,
            "list_directory: the decoded name is `表`, not a directory"
        );

        // Since it is classified as a file, its contents can also be extracted.
        assert_eq!(
            provider
                .read_entry(&zip_path, Path::new("表"), None)
                .expect("read_entry failed"),
            b"hyou"
        );
    }

    #[test]
    fn test_zip_provider_last_modified_in_list_directory() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("dated.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        zip.add_directory("subdir/", options).unwrap();
        zip.start_file("subdir/file.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.start_file("root.txt", options).unwrap();
        zip.write_all(b"root").unwrap();

        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();
        let entries = provider
            .list_directory(&zip_path, Path::new(""), None)
            .expect("list_directory failed");

        let dir_entry = entries.iter().find(|e| e.name == "subdir").unwrap();
        assert!(
            dir_entry.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file_entry = entries.iter().find(|e| e.name == "root.txt").unwrap();
        assert!(
            file_entry.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }

    // ── Encrypted archives (#1397) ──────────────────────────────────────────

    /// Makes a ZIP in which the single entry `dir/secret.txt` is encrypted with AES-256.
    fn make_encrypted_zip(path: &Path, password: &str) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, password);
        writer.start_file("dir/secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();

        // Confirm the premise: that the encryption flag is actually set (if it is not, nothing is
        // being exercised).
        let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        assert!(
            archive.by_index_raw(0).unwrap().encrypted(),
            "the material is a ZIP that is not encrypted"
        );
    }

    /// **A password-protected ZIP still shows its listing** (a regression test for #1397).
    ///
    /// A ZIP holds both the entry names and the sizes in plain text in the central directory, so it
    /// can be listed even without a key. Reading with `by_index` (which looks at the encryption
    /// flag and returns an error before touching the contents) would make **the whole archive
    /// unopenable** even though the names can be read. `exists` is also checked because, if it
    /// returned false, the path resolution of `archive://` would fall to "there is nothing inside".
    #[test]
    fn an_encrypted_zip_still_lists_its_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let provider = ZipArchiveProvider::default();

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("the listing should be shown even without a key");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["dir/secret.txt"]
        );
        assert_eq!(entries[0].size, "Top Secret".len() as u64);

        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("the directory listing should be shown even without a key");
        assert_eq!(
            root.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["dir"]
        );

        assert!(
            provider
                .exists(&archive_path, Path::new("dir/secret.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("dir"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&archive_path, Path::new("missing.txt"), None)
                .unwrap()
        );
    }

    /// **The contents cannot be read without a key, and that is returned as a type.**
    ///
    /// If it were mixed into `ArchiveError`, the caller could not distinguish "the key is missing"
    /// from "the archive is corrupt", and could show neither guidance nor a retry.
    #[test]
    fn reading_an_encrypted_entry_without_a_key_reports_that_a_password_is_required() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let provider = ZipArchiveProvider::default();
        let err = provider
            .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
            .expect_err("it could be read without a key");
        assert!(
            matches!(err, AppError::ArchivePasswordRequired(_)),
            "returned something other than ArchivePasswordRequired: {err:?}"
        );
    }

    /// **If a stored key exists, the browsing side reads with it too.**
    ///
    /// The core of #1397: a key entered once for extraction also takes effect for the preview as
    /// it is. If the custodian is forgotten when handing it to the provider, extraction works but
    /// the contents stay invisible.
    #[test]
    fn a_stored_password_lets_the_provider_read_the_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("hunter2".to_string()),
        );
        let provider = ZipArchiveProvider::default().with_password(store.clone());

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
                .expect("it should be readable with the stored key"),
            b"Top Secret"
        );

        // The key of another archive is not used (a stored key is per archive).
        let other = temp_dir.path().join("other.zip");
        make_encrypted_zip(&other, "hunter2");
        assert!(matches!(
            provider.read_entry(&other, Path::new("dir/secret.txt"), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **A wrong key comes back as "incorrect".** If it were the same as "a key is needed", the
    /// caller could not vary the wording and could not decide to discard the stored key either.
    #[test]
    fn a_wrong_stored_password_reports_that_it_is_incorrect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.zip");
        make_encrypted_zip(&archive_path, "hunter2");

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("wrong".to_string()),
        );
        let provider = ZipArchiveProvider::default().with_password(store);

        let err = provider
            .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
            .expect_err("it could be read with a wrong key");
        assert!(
            matches!(err, AppError::ArchivePasswordIncorrect(_)),
            "returned something other than ArchivePasswordIncorrect: {err:?}"
        );
    }

    // ── Key encoding (#2178) ────────────────────────────────────────────────
    //
    // The key in the material is `秘密`. In CP932 it is `94 E9 96 A7`, in UTF-8 it is
    // `E7 A7 98 E5 AF 86`. The provider's archive code page is fixed to 932, so the candidates are
    // [CP932, (this machine's ACP), UTF-8] — folded if the ACP is 932, and since there is no
    // character that 932 lacks, on any machine 932 comes first and UTF-8 last.

    const HIMITSU: &str = "秘密";
    const SJIS_HIMITSU: &[u8] = b"\x94\xe9\x96\xa7";

    /// Makes a ZIP in which the single entry `dir/secret.txt` is AES-256 encrypted with **a key of
    /// raw bytes**.
    fn make_encrypted_zip_with_key_bytes(path: &Path, key: &[u8]) {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption_bytes(zip::AesMode::Aes256, key);
        writer.start_file("dir/secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();
    }

    /// A provider with archive code page 932 and the key `key` stored.
    fn provider_with_key_932(archive_path: &Path, key: &str) -> ZipArchiveProvider {
        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.to_path_buf()),
            Some(key.to_string()),
        );
        ZipArchiveProvider::with_code_page(932).with_password(store)
    }

    /// **An archive whose key was encoded in the archive's code page can be read.** The archives
    /// that 7-Zip, Explorer and bsdtar on Japanese Windows make (read) with `秘密` are of this form
    /// (measured). The original implementation, which passed only UTF-8, gave "Incorrect password"
    /// with the correct key.
    #[test]
    fn an_entry_whose_key_was_encoded_in_the_archive_code_page_is_readable() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis_key.zip");
        make_encrypted_zip_with_key_bytes(&archive_path, SJIS_HIMITSU);
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
                .expect("it should be readable with the CP932 key"),
            b"Top Secret"
        );
    }

    /// **An archive with a UTF-8 key (made by a Unix tool) can also be read** — after the code
    /// page candidate fails at the verification value, UTF-8 is tried. If the candidates were only
    /// the ACP, archives that could be opened until now could no longer be opened.
    #[test]
    fn a_utf8_keyed_entry_is_still_readable_after_the_code_page_candidate_fails() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("utf8_key.zip");
        make_encrypted_zip_with_key_bytes(&archive_path, HIMITSU.as_bytes());
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
                .expect("it should be readable with the UTF-8 key"),
            b"Top Secret"
        );
    }

    /// **A wrong candidate that happens to pass the verification value is not the final answer.**
    /// The ZipCrypto verification value is 1 byte, and this deterministically makes an archive
    /// with a UTF-8 key that the CP932 candidate passes with probability 1/256 (the fixture
    /// searches for it). If the reading of the candidate that passed fails at the CRC at the end,
    /// it should be read again with the next candidate (UTF-8) and the contents returned. Ending
    /// with "the key was authenticated, so it is corrupt" would turn an openable archive into "the
    /// archive is corrupt".
    #[test]
    fn a_candidate_that_slips_through_the_check_byte_is_not_the_final_answer() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_slipping_through,
        };

        let content = b"Top Secret";
        let prefix = zipcrypto_prefix_slipping_through(HIMITSU.as_bytes(), SJIS_HIMITSU, content);
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("slip.zip");
        std::fs::write(
            &archive_path,
            build_zipcrypto_zip(&[ZipCryptoEntry {
                name: b"secret.txt",
                content,
                password: HIMITSU.as_bytes(),
                header_prefix: prefix,
            }]),
        )
        .unwrap();
        // Confirm the premise: the CP932 candidate passes the verification value (if it does not,
        // this material exercises nothing).
        {
            let mut archive =
                zip::ZipArchive::new(std::fs::File::open(&archive_path).unwrap()).unwrap();
            assert!(
                archive.by_index_decrypt(0, SJIS_HIMITSU).is_ok(),
                "the wrong CP932 candidate fails at the verification value (the material does not slip through)"
            );
        }
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("secret.txt"), None)
                .expect(
                    "it should be readable with UTF-8 after the candidate that slipped through"
                ),
            content
        );
    }

    /// **A key that passes in no encoding is "incorrect".** Even with more candidates, if every one
    /// fails at the verification value it is `ArchivePasswordIncorrect` as before (it goes onto the
    /// ask-again route).
    #[test]
    fn a_wrong_key_in_every_encoding_is_reported_as_incorrect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("utf8_key.zip");
        make_encrypted_zip_with_key_bytes(&archive_path, HIMITSU.as_bytes());
        let provider = provider_with_key_932(&archive_path, "秘蜜");

        let err = provider
            .read_entry(&archive_path, Path::new("dir/secret.txt"), None)
            .expect_err("it could be read with a wrong key");
        assert!(
            matches!(err, AppError::ArchivePasswordIncorrect(_)),
            "returned something other than ArchivePasswordIncorrect: {err:?}"
        );
    }

    /// **If the candidate that passed the verification value fails at the end and the remaining
    /// candidates fail at the verification value, what is returned is the failure at the end** (the
    /// key was authenticated, so it is not "Incorrect"; the rule of #1397). Break one byte of the
    /// body of an archive made with a CP932 key: the first candidate (CP932) passes and fails at
    /// the CRC, and UTF-8 fails at the verification value. Overwriting with the "Incorrect" of the
    /// later candidate would make the ask-again never end as long as the correct key keeps being
    /// entered.
    #[test]
    fn a_corrupt_entry_read_with_an_authenticated_key_is_not_reported_as_incorrect() {
        use crate::tests::zip_fixtures::{ZipCryptoEntry, build_zipcrypto_zip};

        let content = b"Top Secret";
        let mut bytes = build_zipcrypto_zip(&[ZipCryptoEntry {
            name: b"secret.txt",
            content,
            password: SJIS_HIMITSU,
            header_prefix: [0u8; 11],
        }]);
        // The body follows the local header 30 + name 10 + encryption header 12. Break the last
        // byte.
        let last = 30 + 10 + 12 + content.len() - 1;
        bytes[last] ^= 0xFF;
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("corrupt.zip");
        std::fs::write(&archive_path, bytes).unwrap();
        let provider = provider_with_key_932(&archive_path, HIMITSU);

        let err = provider
            .read_entry(&archive_path, Path::new("secret.txt"), None)
            .expect_err("the broken body could be read");
        assert!(
            !matches!(
                err,
                AppError::ArchivePasswordIncorrect(_) | AppError::ArchivePasswordRequired(_)
            ),
            "the failure of an authenticated key was blamed on the key: {err:?}"
        );
    }

    /// **If the reader cannot finish resuming while opening, it is returned as I/O, not as
    /// corruption** (#2082 self-review). When the resumptions are used up in reading the central
    /// directory, `zip` returns `ZipError::Io`, and collapsing it into a string turns it into "the
    /// archive is corrupt". Pinned with the same rule as the 7z side.
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io_not_as_a_broken_archive() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"hello.txt", b"Hello")]));
        // More than MAX_RETRIES (3) times — even if it keeps resuming, it gives up in the end.
        for _ in 0..4 {
            script.schedule_read_failure(0, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let err = match open_archive_with(source) {
            Ok(_) => panic!("it opened even though the reader keeps failing"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "it should come back as Io, not ArchiveError: {err:?}"
        );
    }

    /// **A transient failure while opening can be opened normally if it is reopened and
    /// resumed** (#2082).
    #[test]
    fn a_transient_failure_while_opening_is_recovered_by_reopening() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"hello.txt", b"Hello")]));
        script.schedule_read_failure(0, 59);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let (mut archive, _failure) =
            open_archive_with(source).expect("a transient failure should be resumed and opened");
        assert_eq!(archive.len(), 1);
        assert_eq!(
            archive.by_index_raw(0).unwrap().name().unwrap(),
            "hello.txt"
        );
        assert_eq!(opens.get(), 2, "should be the first open + one resume");
    }

    /// **If, after opening, the reader cannot finish resuming at the point where it reads the
    /// local header of an entry, the listing is returned as I/O, not as an incomplete result or
    /// "corrupt"** (PR#2085 review P2). `by_index_raw` reads the local header from the reader in
    /// addition to the central directory.
    #[test]
    fn a_source_failure_while_reading_an_entry_header_is_reported_as_io() {
        use crate::infrastructure::code_page::CP_UTF8;
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"a.txt", b"A"), (b"b.txt", b"B")]));
        let scheduler = script.scheduler();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let (mut archive, failure) =
            open_archive_with(source).expect("the central directory can be read");

        // Schedule after opening — more than MAX_RETRIES (3) times.
        for _ in 0..4 {
            scheduler.schedule_read_failure(0, 59);
        }
        let err = match entries_of(&mut archive, &failure, CP_UTF8) {
            Ok(entries) => panic!("listing succeeded though the reader keeps failing: {entries:?}"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "it should come back as Io, not ArchiveError: {err:?}"
        );
    }

    /// **A transient failure after opening also gives a complete listing if it is reopened and
    /// resumed** (PR#2085 review P2).
    #[test]
    fn a_transient_failure_while_reading_an_entry_header_is_recovered() {
        use crate::infrastructure::code_page::CP_UTF8;
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"a.txt", b"A"), (b"b.txt", b"B")]));
        let scheduler = script.scheduler();
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let (mut archive, failure) =
            open_archive_with(source).expect("the central directory can be read");

        scheduler.schedule_read_failure(0, 59);
        let entries =
            entries_of(&mut archive, &failure, CP_UTF8).expect("it should resume and be complete");
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        assert_eq!(opens.get(), 2, "should be the first open + one resume");
    }

    /// **`exists` too returns a failure of the reader as `Io` instead of folding it into
    /// `Ok(false)`** (#2127). Fails on a regression that folds it and returns `Ok(false)`.
    #[test]
    fn exists_reports_a_source_failure_as_io() {
        use crate::infrastructure::code_page::CP_UTF8;
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(build_legacy_zip(&[(b"a.txt", b"A"), (b"b.txt", b"B")]));
        let scheduler = script.scheduler();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let (mut archive, failure) =
            open_archive_with(source).expect("the central directory can be read");

        // Schedule after opening — more than MAX_RETRIES (3) times.
        for _ in 0..4 {
            scheduler.schedule_read_failure(0, 59);
        }
        let err = exists_in(&mut archive, &failure, CP_UTF8, "a.txt")
            .expect_err("exists succeeded even though the reader keeps failing");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "it should come back as Io, not ArchiveError: {err:?}"
        );
    }

    /// `exists_each` answers like `exists` for each path of a mixed list: a file, an implicit and
    /// an explicit folder, a trailing `/`, a `./a/b` spelling, a Shift-JIS name without the UTF-8
    /// flag, names that are absent (one differing only in case) and the root. Fails when any
    /// answer differs from `exists`, or when the result is not one per path.
    #[test]
    fn exists_each_matches_exists_for_every_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("each.zip");
        let mut sjis_dir = SJIS_HYOU.to_vec();
        sjis_dir.extend_from_slice(b"/in.txt");
        make_zip_with_raw_entry_names(
            &archive_path,
            &[
                (b"top.txt", b"x"),
                (b"explicit/", b""),
                (b"implicit/deep/file.txt", b"x"),
                (b"./dot/inner.txt", b"x"),
                (SJIS_NIHONGO_TXT, b"x"),
                (&sjis_dir, b"x"),
                (b"__MACOSX/x", b"x"),
            ],
        );
        let provider = ZipArchiveProvider::with_code_page(932);
        let paths: Vec<PathBuf> = [
            "top.txt",
            "explicit",
            "explicit/",
            "implicit",
            "implicit/",
            "implicit/deep",
            "implicit/deep/file.txt",
            "dot/inner.txt",
            "./dot/inner.txt",
            "dot",
            "./dot",
            "日本語.txt",
            "表",
            "表/in.txt",
            "__MACOSX/x",
            "__MACOSX",
            "missing.txt",
            "implicit/dee",
            "TOP.txt",
            "Implicit/deep",
            "",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();

        let got = provider.exists_each(&archive_path, &paths, None);
        assert_eq!(got.len(), paths.len());
        for (p, g) in paths.iter().zip(got) {
            let want = provider.exists(&archive_path, p, None).unwrap();
            assert_eq!(g.unwrap(), want, "{p:?}");
        }
        // Guard against a vacuous pass: the list holds both answers.
        let answers: Vec<bool> = paths
            .iter()
            .map(|p| provider.exists(&archive_path, p, None).unwrap())
            .collect();
        assert!(answers.contains(&true) && answers.contains(&false));
        assert!(answers[11], "the Shift-JIS name is present");
    }

    /// A set cancel token gives every path `OperationCancelled` without an answer.
    /// Fails when a path is answered although the scan was canceled.
    #[test]
    fn exists_each_reports_cancellation_for_every_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("c.zip");
        make_zip_with_raw_entry_names(&archive_path, &[(b"a.txt", b"x"), (b"b.txt", b"x")]);
        let cancel = AtomicBool::new(true);
        let paths = [PathBuf::from("a.txt"), PathBuf::from("b.txt")];
        let got = ZipArchiveProvider::default().exists_each(&archive_path, &paths, Some(&cancel));
        assert_eq!(got.len(), 2);
        assert!(
            got.iter()
                .all(|r| matches!(r, Err(AppError::OperationCancelled)))
        );
    }

    // ── `.` segments (#3193) ────────────────────────────────────────────────

    /// The names Windows' `tar.exe -a -cf x.zip .` (bsdtar 3.8.9) writes, in its order.
    const TAR_DOT_ENTRIES: &[(&[u8], &[u8])] = &[
        (b"./", b""),
        (b"./folder/", b""),
        (b"./hello.txt", b"hello"),
        (b"./folder/inner.txt", b"inner"),
    ];

    fn names(entries: &[ArchiveEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// A `./`-prefixed zip lists the same tree as a plain one. Fails if the `.` segments are kept:
    /// the root then shows a single `.` folder.
    #[test]
    fn dot_prefixed_zip_lists_like_a_plain_one() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("dot.zip");
        make_zip_with_raw_entry_names(&zip_path, TAR_DOT_ENTRIES);
        let provider = ZipArchiveProvider::default();

        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        assert_eq!(names(&root), ["folder", "hello.txt"]);
        assert!(root[0].is_dir && !root[1].is_dir);
        assert_eq!(root[1].path, "hello.txt");

        let folder = provider
            .list_directory(&zip_path, Path::new("folder"), None)
            .unwrap();
        assert_eq!(names(&folder), ["inner.txt"]);
        assert_eq!(folder[0].path, "folder/inner.txt");

        // The flat listing drops the bare `./` (the root itself) and keeps the dir slash.
        let flat = provider.list_entries(&zip_path, None).unwrap();
        assert_eq!(
            names(&flat),
            ["folder/", "hello.txt", "folder/inner.txt"],
            "flat listing"
        );
    }

    /// `exists` and `read_entry` find a `./`-prefixed entry by its plain path. Fails if the
    /// comparison is on the stored spelling.
    #[test]
    fn dot_prefixed_zip_reads_and_exists_by_plain_path() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("dot.zip");
        make_zip_with_raw_entry_names(&zip_path, TAR_DOT_ENTRIES);
        let provider = ZipArchiveProvider::default();

        for path in ["folder", "hello.txt", "folder/inner.txt"] {
            assert!(
                provider.exists(&zip_path, Path::new(path), None).unwrap(),
                "exists({path:?})"
            );
        }
        assert!(
            !provider
                .exists(&zip_path, Path::new("missing.txt"), None)
                .unwrap()
        );
        assert_eq!(
            provider
                .read_entry(&zip_path, Path::new("hello.txt"), None)
                .unwrap(),
            b"hello"
        );
        assert_eq!(
            provider
                .read_entry(&zip_path, Path::new("folder\\inner.txt"), None)
                .unwrap(),
            b"inner"
        );
    }

    /// When both `./a.txt` and `a.txt` are stored, the plain spelling wins in the listing and the
    /// read, whichever comes first (the rule of #3078). Fails if the first match wins regardless of
    /// spelling (the dot spelling is stored first here).
    #[test]
    fn plain_spelling_wins_over_dot_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("both.zip");
        make_zip_with_raw_entry_names(&zip_path, &[(b"./a.txt", b"dotted"), (b"a.txt", b"plain")]);
        let provider = ZipArchiveProvider::default();

        assert_eq!(
            provider
                .read_entry(&zip_path, Path::new("a.txt"), None)
                .unwrap(),
            b"plain"
        );
        let root = provider
            .list_directory(&zip_path, Path::new(""), None)
            .unwrap();
        assert_eq!(names(&root), ["a.txt"]);
        assert_eq!(root[0].size, b"plain".len() as u64);
        let flat = provider.list_entries(&zip_path, None).unwrap();
        assert_eq!(flat[0].size, b"plain".len() as u64, "plain first");

        // A broken entry between the dot and the plain spelling is skipped, as the listing skips
        // it, so the read still returns the plain one the listing shows (PR#3206 review P3).
        // Fails if any `by_index_raw` error ends the scan at the dot spelling.
        let broken = dir.path().join("broken.zip");
        let mut bytes = build_legacy_zip(&[
            (b"./a.txt", b"dotted"),
            (b"b.txt", b"broken"),
            (b"a.txt", b"plain"),
        ]);
        // The local header of `b.txt` follows the first block (30-byte header + name + data).
        let second = 30 + b"./a.txt".len() + b"dotted".len();
        assert_eq!(&bytes[second..second + 4], b"PK\x03\x04");
        bytes[second..second + 4].copy_from_slice(b"XXXX");
        std::fs::write(&broken, bytes).unwrap();
        let root = provider
            .list_directory(&broken, Path::new(""), None)
            .unwrap();
        assert_eq!(names(&root), ["a.txt"], "the broken entry is skipped");
        assert_eq!(root[0].size, b"plain".len() as u64);
        assert_eq!(
            provider
                .read_entry(&broken, Path::new("a.txt"), None)
                .unwrap(),
            b"plain"
        );

        // With only the dot spelling, it is still found.
        let only = dir.path().join("only.zip");
        make_zip_with_raw_entry_names(&only, &[(b"./a.txt", b"dotted")]);
        assert_eq!(
            provider
                .read_entry(&only, Path::new("a.txt"), None)
                .unwrap(),
            b"dotted"
        );
    }
}
