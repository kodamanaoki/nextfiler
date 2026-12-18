use crate::application::archive_password::ArchivePassword;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, fail_undelivered};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::archive_entry_name::normalize_entry_path as normalize_path;
use crate::infrastructure::archive_entry_name::spells_dot_segments;
use crate::infrastructure::filetime_utils::ticks_since_1601_to_system_time;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io,
};
use sevenz_rust2::{ArchiveReader, Password};
use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[derive(Default)]
pub struct SevenZArchiveProvider {
    /// The custodian of the keys of encrypted archives (#1397). The **same `Arc`** that is handed
    /// to the extraction jobs.
    ///
    /// **It does not ask here** (the same division of labor as `ZipArchiveProvider::password`).
    /// Unlike ZIP, 7z **can encrypt the header itself**, so there are archives that cannot even be
    /// listed without a key. In that case the prompt is shown by the merge point (the UI thread)
    /// where the user's attempt to open `archive://` failed.
    password: Arc<ArchivePassword>,
}

impl SevenZArchiveProvider {
    /// Hands out the application's single [`ArchivePassword`] (#1397).
    pub fn new(password: Arc<ArchivePassword>) -> Self {
        Self { password }
    }

    /// The key for opening `archive_path`. Empty if none is held (= for an archive that is not
    /// encrypted).
    fn key(&self, archive_path: &Path) -> Password {
        self.password
            .password_for(archive_path)
            .map_or_else(Password::empty, |p| Password::new(&p))
    }
}

/// Of the errors of `sevenz-rust2`, **moves only the key-related ones onto types** (#1397).
///
/// If they were mixed into the generic [`AppError::ArchiveError`], the merge point that could not
/// open `archive://` could not tell "a key is needed", and the route that shows a prompt and
/// reopens would not hold.
///
/// 7z **can encrypt the header itself** (`-mhe=on` of 7-Zip; `set_encrypt_header` of
/// `sevenz-rust2` is enabled by default), so whether a key is needed may become clear at the time
/// of opening, or only after the contents start to be read. Both routes drop into the same two.
///
/// **Shared by the browsing side (here) and the extraction side (`local_filesystem::archive`).**
/// Placing it on only one side makes them drift apart on the same archive: the listing asks for a
/// key while the extraction says it is corrupt.
pub(crate) fn password_error(error: sevenz_rust2::Error, archive_path: &Path) -> AppError {
    use sevenz_rust2::Error;

    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match error {
        Error::PasswordRequired => AppError::ArchivePasswordRequired(name),
        Error::MaybeBadPassword(_) => AppError::ArchivePasswordIncorrect(name),
        other => AppError::ArchiveError(other.to_string().into()),
    }
}

/// Routes a failure of `sevenz-rust2` into the key / corruption classification **after looking at
/// the reader's record first** (#2074 / PR#2080 review P2).
///
/// Both `ArchiveReader::new` (reading the header) and `for_each_entries` (building the decoder
/// before the callback) actually read the reader. If the reader uses up its resumptions there,
/// `sevenz-rust2` wraps that I/O failure in `MaybeBadPassword` when the key is non-empty, so
/// passing only through [`password_error`] **turns a failure on the environment's side into
/// "Incorrect password"**. The same rule as `drain_for_verification` on the extraction side — if
/// the reader has recorded its own failure, the source is the environment's side and the cause is
/// returned as it is.
///
/// **Shared by the browsing side (here) and the extraction side (`local_filesystem::archive`)**
/// (#2082). For the same reason as [`password_error`], placing it on only one side makes the
/// classification drift apart on the same archive.
pub(crate) fn sevenz_failure_or_io(
    source: &SourceFailure,
    error: sevenz_rust2::Error,
    classify: impl FnOnce(sevenz_rust2::Error) -> AppError,
) -> AppError {
    // The body is the format-independent [`failure_or_io`] (#2088).
    failure_or_io(source, error, classify)
}

/// Classifies a failure of decoding the **contents** of an archive whose header was already read
/// (#3051).
///
/// Key problems keep their type: a content-only encrypted 7z lists without a key and reports the
/// missing key only when the decoder is built, so folding it into `ArchiveError` would let the
/// open / copy-out route end without asking and show the library's enum name, and the preview
/// fall to "could not be read" instead of the guidance to the key entry point.
///
/// **The cut-off rule of the extraction side applies here too** (`sevenz_failure` in
/// `local_filesystem::archive`). `sevenz-rust2` turns any failure into `MaybeBadPassword` while
/// the key is non-empty, but when the header is encrypted, opening it with the key has already
/// authenticated that key — a failure after that is corruption, and calling it "Incorrect
/// password" would never end however often the correct key were entered. With a plain header
/// nothing has checked the key, so it stays a wrong key (the asking route caps the asks).
///
/// `key_held` applies the wrapping `BlockDecoder` does on its own (`Io(e, "")` with a non-empty
/// key is `MaybeBadPassword`) to `ArchiveReader::read_file`, which does not wrap — measured with
/// 0.25: a wrong key there came back as `Io(.. "invalid LZMA2 control byte" ..)` and damaged
/// contents as `Io(.. ChecksumVerificationFailed ..)`, so without it the same archive read as
/// "Incorrect password" in the preview and as a raw library message when opened. The reader's own
/// failures are taken out before this (`sevenz_failure_or_io`), so what remains is the decoded
/// data's.
///
/// **Only a block that is actually encrypted can blame the key** (PR#3132 review P2). The wrapping
/// looks only at whether a key was passed, not at the block's coders, so in an archive that mixes
/// encrypted and plain blocks a damaged plain block would otherwise read as "Incorrect password"
/// — a prompt that re-entering cannot satisfy. `content_encrypted` is whether the failing block
/// has the AES coder (`Archive::is_file_encrypted`).
///
/// `header_authenticated` is asked only when the failure would otherwise be a wrong key, and it
/// reopens the archive ([`header_authenticates_key`]), so a caller that classifies several
/// failures of one archive caches the answer (PR#3132 review P2).
fn content_failure(
    error: sevenz_rust2::Error,
    archive_path: &Path,
    key_held: bool,
    content_encrypted: bool,
    header_authenticated: impl FnOnce() -> bool,
) -> AppError {
    let error = match error {
        sevenz_rust2::Error::Io(e, context) if key_held && context.is_empty() => {
            sevenz_rust2::Error::MaybeBadPassword(e)
        }
        other => other,
    };
    match password_error(error, archive_path) {
        AppError::ArchivePasswordIncorrect(name)
            if !content_encrypted || header_authenticated() =>
        {
            AppError::ArchiveIntegrityFailed(name)
        }
        other => other,
    }
}

/// Whether the header of `archive_path` is encrypted, i.e. opening it with a key has already
/// checked that key — the same boundary as `verify_7z_password` on the extraction side (it does
/// not open with an empty key).
///
/// A failure on the environment's side while finding out cannot answer the question, so it
/// answers `false` and the failure keeps the classification that does not end the asking.
fn header_authenticates_key(archive_path: &Path, cancel: Option<&AtomicBool>) -> bool {
    #[cfg(test)]
    tests::HEADER_CHECKS.with(|n| n.set(n.get() + 1));
    let Ok(source) = ArchiveSource::open(archive_path, cancel) else {
        return false;
    };
    let failure = source.failure();
    let opened = ArchiveReader::new(source, Password::empty()).is_ok();
    failure.take().is_none() && !opened
}

/// Opens an `ArchiveReader` with an [`ArchiveSource`] as the reader. The record of the reader's
/// failures ([`SourceFailure`]) is also returned to the caller — it is needed to pass failures of
/// `read_file` / `for_each_entries` through [`sevenz_failure_or_io`].
fn open_reader_with<'a, O: SourceOpener>(
    source: ArchiveSource<'a, O>,
    key: Password,
    archive_path: &Path,
) -> Result<(ArchiveReader<ArchiveSource<'a, O>>, SourceFailure), AppError> {
    let failure = source.failure();
    let reader = ArchiveReader::new(source, key)
        .map_err(|e| sevenz_failure_or_io(&failure, e, |e| password_error(e, archive_path)))?;
    Ok((reader, failure))
}

impl SevenZArchiveProvider {
    /// Opens `archive_path` through an [`ArchiveSource`].
    ///
    /// **The browsing side does not ask for a key** (see the doc of [`Self::key`]). **Look at the
    /// reader's record first** (#2082) — if a transient network error occurs while the header is
    /// being read, `sevenz-rust2` wraps it in `MaybeBadPassword` as long as the key is non-empty.
    fn open_reader<'a>(
        &self,
        archive_path: &Path,
        cancel: Option<&'a AtomicBool>,
    ) -> Result<(ArchiveReader<ArchiveSource<'a>>, SourceFailure), AppError> {
        let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
        open_reader_with(source, self.key(archive_path), archive_path)
    }
}

impl ArchiveProvider for SevenZArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["7z"]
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
        let (reader, _failure) = self.open_reader(archive_path, cancel)?;

        // Plain spellings before dot spellings (stable), so a consumer that takes the first of a
        // duplicated path agrees with the reads (#3078).
        let mut files: Vec<_> = reader.archive().files.iter().collect();
        files.sort_by_key(|e| spells_dot_segments(e.name()));
        let entries = files
            .into_iter()
            .filter_map(|e| {
                let path = normalize_path(e.name());
                // A bare `.` entry is the root itself (#3078).
                if path.is_empty() {
                    return None;
                }
                let last_modified = if e.has_last_modified_date {
                    ticks_since_1601_to_system_time(u64::from(e.last_modified_date()))
                } else {
                    None
                };
                Some(ArchiveEntry {
                    name: path.clone(),
                    path,
                    is_dir: e.is_directory(),
                    size: e.size(),
                    compressed_size: e.compressed_size,
                    last_modified,
                })
            })
            .collect();

        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (reader, _failure) = self.open_reader(archive_path, cancel)?;

        let target_dir = normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        // Plain spellings before dot spellings (stable), so the first-wins fold below keeps the
        // entry whose spelling equals the request (#3078).
        let mut files: Vec<_> = reader.archive().files.iter().collect();
        files.sort_by_key(|e| spells_dot_segments(e.name()));
        let raw_entries: Vec<(String, bool, u64, u64, Option<SystemTime>)> = files
            .into_iter()
            .filter_map(|e| {
                let path = normalize_path(e.name());
                if path.is_empty() {
                    return None;
                }
                if !target_prefix.is_empty() && !path.starts_with(&target_prefix) {
                    return None;
                }
                let last_modified = if e.has_last_modified_date {
                    ticks_since_1601_to_system_time(u64::from(e.last_modified_date()))
                } else {
                    None
                };
                Some((
                    path,
                    e.is_directory(),
                    e.size(),
                    e.compressed_size,
                    last_modified,
                ))
            })
            .collect();

        let mut entries = raw_entries
            .into_iter()
            .filter_map(
                |(full_path, is_dir_entry, size, compressed_size, last_modified)| {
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
                            compressed_size,
                            last_modified,
                        })
                    }
                },
            )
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
        let path_str = normalize_path(&entry_path.to_string_lossy());

        // **The root answers "present" without opening the archive** (the same order as gz / xz /
        // zst / lz4 / cab / iso).
        //
        // Whether the root exists is a matter of the archive file itself, and **whether it can be
        // read is the job of the enumeration**. A child path surfaces as
        // `Err(ArchivePasswordRequired)` if a key is needed (#2127) — the route that shows a
        // prompt when trying to open a header-encrypted 7z (#1397) holds here.
        if path_str.is_empty() {
            return Ok(true);
        }

        let (reader, _failure) = self.open_reader(archive_path, cancel)?;

        let dir_prefix = format!("{}/", path_str);

        Ok(reader.archive().files.iter().any(|e| {
            let name = normalize_path(e.name());
            name == path_str || name.starts_with(&dir_prefix)
        }))
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut reader, failure) = self.open_reader(archive_path, cancel)?;

        let path_str = normalize_path(&entry_path.to_string_lossy());
        let original_name = find_original_name(&reader, &path_str)?;

        let key_held = self.password.password_for(archive_path).is_some();
        let archive = reader.archive();
        // The entry `read_file` decodes: its name index is built with `HashMap::insert`, so of
        // several entries with the same name the **last** one wins (PR#3132 review P2).
        let content_encrypted = archive
            .files
            .iter()
            .rposition(|e| e.name() == original_name)
            .is_some_and(|index| archive.is_file_encrypted(index));
        reader.read_file(&original_name).map_err(|e| {
            sevenz_failure_or_io(&failure, e, |e| {
                content_failure(e, archive_path, key_held, content_encrypted, || {
                    header_authenticates_key(archive_path, cancel)
                })
            })
        })
    }

    /// Decodes only the block that contains the needed entry and takes the first `limit` bytes of
    /// the target (#1091 / #2636).
    ///
    /// `read_file()` cannot be used. It reads after `Vec::with_capacity` with the `size` declared
    /// in the header, so a false size can cause a huge allocation, and for solid archives it is
    /// implemented to extract **each preceding entry whole into memory** one by one and then
    /// discard it.
    ///
    /// The real work is [`read_wanted_entries`] (a request for one entry). `for_each_entries`
    /// decodes all blocks from the start, but here **only the block of the needed entry** is
    /// decoded, so the unneeded preceding blocks are not read (#2636).
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let mut result: Option<Result<Vec<u8>, AppError>> = None;
        read_wanted_entries(
            archive_path,
            self.key(archive_path),
            &[entry_path],
            limit,
            cancel,
            &mut |_, r| result = Some(r),
        );
        result.unwrap_or_else(|| {
            Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                "internal error: entry was not delivered",
            )))
        })
    }

    /// Decodes only the blocks that contain the needed entries, in ascending block-number order,
    /// in **one pass** (#2636).
    ///
    /// If a solid 7z is called one entry at a time with `read_entry_bounded`, the archive is
    /// reopened and decoded from the start of the block each time, so N entries cost O(N²). Here
    /// the archive is opened only once and each block is decoded at most once.
    fn read_entries_bounded(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        read_wanted_entries(
            archive_path,
            self.key(archive_path),
            entry_paths,
            limit,
            cancel,
            on_entry,
        );
    }
}

/// Delivers the first `limit` bytes of each entry of `entry_paths`, opening the archive only once
/// (#2636).
///
/// Calls `on_entry` exactly once for each index. Decodes only the blocks that contain the needed
/// entries, in ascending block-number order (unneeded blocks are not decoded), and within a block
/// cuts off at the point where the last needed entry has been processed. Up to sevenz-rust2 0.24 the
/// crate's `BlockDecoder::for_each_entries` did not discard what was left unread, so when needed
/// entries remain after it, the part beyond the limit and the unneeded entries are read and
/// discarded into a `sink` to align the position. Since 0.25 the crate drains (and checks) the
/// remainder itself after a `true`; the explicit drain stays so the position does not depend on
/// the crate's version, at the cost of nothing (the crate then finds nothing left). An empty file
/// (no stream) is delivered empty without decoding.
///
/// A failure of the whole archive (cannot open, header cannot be read, a failure of the reader,
/// cancellation) is delivered with the same classification to all indices not yet delivered, and
/// ends. **A decoding failure of one block is delivered only to the requests of that block**, and
/// it moves on to the next block — a non-solid archive has one block per entry, so one broken
/// piece does not drop the other entries of the same batch read to icons (decoding a block seeks
/// to the start of that block every time). A missing or wrong key fails each block the same way,
/// so every request ends with the same key error ([`content_failure`]). Entries that were not passed in the enumeration of any
/// block are filled with "not found".
fn read_wanted_entries(
    archive_path: &Path,
    key: Password,
    entry_paths: &[&Path],
    limit: u64,
    cancel: Option<&AtomicBool>,
    on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
) {
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    let mut delivered = vec![false; entry_paths.len()];
    if entry_paths.is_empty() {
        return;
    }
    let all: Vec<usize> = (0..entry_paths.len()).collect();

    let mut source = match ArchiveSource::open(archive_path, cancel) {
        Ok(source) => source,
        Err(e) => {
            fail_undelivered(on_entry, &mut delivered, &all, AppError::Io(e));
            return;
        }
    };
    let failure = source.failure();
    let archive = match sevenz_rust2::Archive::read(&mut source, &key) {
        Ok(archive) => archive,
        Err(e) => {
            let error = sevenz_failure_or_io(&failure, e, |e| password_error(e, archive_path));
            fail_undelivered(on_entry, &mut delivered, &all, error);
            return;
        }
    };

    // Normalized name -> file_index (plain spellings first, then the first of each kind wins; the
    // same rule as `find_original_name`).
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for dotted in [false, true] {
        for (file_index, file) in archive.files.iter().enumerate() {
            if spells_dot_segments(file.name()) != dotted {
                continue;
            }
            let name = normalize_path(file.name());
            // A bare `.` entry is the root, not an entry a request can name (#3078).
            if !name.is_empty() {
                by_name.entry(name).or_insert(file_index);
            }
        }
    }

    // block -> (file_index -> requested indices).
    let mut blocks: BTreeMap<usize, HashMap<usize, Vec<usize>>> = BTreeMap::new();
    for (i, entry_path) in entry_paths.iter().enumerate() {
        let path_str = normalize_path(&entry_path.to_string_lossy());
        let Some(&file_index) = by_name.get(&path_str) else {
            on_entry(
                i,
                Err(AppError::ArchiveError(ErrorDetail::key_with(
                    "error-detail-archive-entry-not-found",
                    vec![("path", path_str.to_string())],
                ))),
            );
            delivered[i] = true;
            continue;
        };
        match archive.stream_map.file_block_index[file_index] {
            None => {
                on_entry(i, Ok(Vec::new()));
                delivered[i] = true;
            }
            Some(block) => blocks
                .entry(block)
                .or_default()
                .entry(file_index)
                .or_default()
                .push(i),
        }
    }

    let thread_count = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    // Whether the header authenticated the key, asked at most once per call (PR#3132 review P2):
    // with a wrong key every encrypted block fails, and reopening the header per block would cost
    // a header read per failed block on a large archive or a NAS.
    let mut header_authenticated: Option<bool> = None;

    for (block_index, wanted) in blocks {
        if is_cancelled() {
            fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
            return;
        }
        let block_indices: Vec<usize> = wanted.values().flatten().copied().collect();
        let mut remaining = wanted.len();

        let result =
            sevenz_rust2::BlockDecoder::new(thread_count, block_index, &archive, &key, &mut source)
                .for_each_entries(
                    &mut |entry: &sevenz_rust2::ArchiveEntry, entry_reader: &mut dyn Read| {
                        if is_cancelled() {
                            return Err(ErrorDetail::with_diagnostic(
                                "error-detail-unexpected-state",
                                "cancelled",
                            )
                            .into_io(std::io::ErrorKind::Other)
                            .into());
                        }
                        // Look up the passed entry by its identity within `archive.files` (the
                        // same rule as the crate's `read_file`). Counting by its position in the
                        // enumeration would depend on how the crate decides the enumeration
                        // range.
                        let Some(indices) = wanted
                            .iter()
                            .find(|(f, _)| std::ptr::eq(&archive.files[**f], entry))
                            .map(|(_, indices)| indices)
                        else {
                            // An unneeded entry. Read and discard it to align the position of
                            // what follows.
                            std::io::copy(entry_reader, &mut std::io::sink())?;
                            return Ok(true);
                        };
                        let mut buffer = Vec::new();
                        (&mut *entry_reader).take(limit).read_to_end(&mut buffer)?;
                        let (last, rest) = indices.split_last().expect("indices is never empty");
                        for &i in rest {
                            on_entry(i, Ok(buffer.clone()));
                            delivered[i] = true;
                        }
                        on_entry(*last, Ok(buffer));
                        delivered[*last] = true;
                        remaining -= 1;
                        if remaining == 0 {
                            return Ok(false);
                        }
                        // Read and discard the part beyond the limit, aligning the position to the
                        // start of the next entry.
                        std::io::copy(entry_reader, &mut std::io::sink())?;
                        Ok(true)
                    },
                );

        if let Err(e) = result {
            if is_cancelled() {
                fail_undelivered(on_entry, &mut delivered, &all, AppError::OperationCancelled);
                return;
            }
            // If the reader has recorded a failure, the source is the environment's side (a NAS
            // disconnection, etc.), and the following blocks are read from the same reader too, so
            // stop all of them. If there is no record, this block is corrupt or its key is missing
            // or wrong ([`content_failure`]).
            if let Some(recorded) = failure.take() {
                fail_undelivered(on_entry, &mut delivered, &all, AppError::Io(recorded));
                return;
            }
            // `BlockDecoder` already wraps a decoding failure under a key (`key_held = false`).
            // All files of one block share its coders, so any wanted file tells the block's
            // encryption. The header check is made once per call and reused for later blocks.
            let content_encrypted = wanted.keys().any(|&f| archive.is_file_encrypted(f));
            let error = content_failure(e, archive_path, false, content_encrypted, || {
                *header_authenticated
                    .get_or_insert_with(|| header_authenticates_key(archive_path, cancel))
            });
            fail_undelivered(on_entry, &mut delivered, &block_indices, error);
        }
    }

    // To keep the contract (once per index), fill the requests that were not passed in the
    // enumeration of any block.
    let missing: Vec<usize> = (0..entry_paths.len()).filter(|&i| !delivered[i]).collect();
    for i in missing {
        let path_str = normalize_path(&entry_paths[i].to_string_lossy());
        on_entry(
            i,
            Err(AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-entry-not-found",
                vec![("path", path_str.to_string())],
            ))),
        );
        delivered[i] = true;
    }
}

/// Returns the **original name** of the entry that matches the normalized `path_str`.
///
/// The index of `ArchiveReader` is looked up by `entry.name` as it is, so the original name is
/// needed apart from the normalized form.
fn find_original_name<R: Read + Seek>(
    reader: &ArchiveReader<R>,
    path_str: &str,
) -> Result<String, AppError> {
    let files = &reader.archive().files;
    // A bare `.` entry normalizes to the root, which is never an entry to read (#3078). An entry
    // spelled exactly like the request wins over one that matches only after dropping `.`
    // segments (PR #3195); otherwise the first match wins.
    let matches = |e: &&sevenz_rust2::ArchiveEntry| {
        !path_str.is_empty() && normalize_path(e.name()) == path_str
    };
    files
        .iter()
        .find(|e| matches(e) && !spells_dot_segments(e.name()))
        .or_else(|| files.iter().find(matches))
        .map(|e| e.name().to_string())
        .ok_or_else(|| {
            AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-entry-not-found",
                vec![("path", path_str.to_string())],
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::{ArchiveEntry as SzEntry, ArchiveWriter};
    use std::fs::File;
    use std::io::Cursor;

    fn make_test_7z(archive_path: &Path) {
        let mut writer = ArchiveWriter::create(archive_path).expect("create writer");

        writer
            .push_archive_entry(
                SzEntry::new_file("hello.txt"),
                Some(Cursor::new(b"Hello World".to_vec())),
            )
            .expect("push hello.txt");

        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(SzEntry::new_directory("folder"), None)
            .expect("push folder/");

        writer
            .push_archive_entry(
                SzEntry::new_file("folder/inner.txt"),
                Some(Cursor::new(b"Inner".to_vec())),
            )
            .expect("push folder/inner.txt");

        writer.finish().expect("finish");
    }

    /// Even in a **solid** archive (several entries in one block), the second entry can be
    /// extracted correctly (#1091).
    ///
    /// In a solid archive the decoding stream of a block is shared by all entries, so unless the
    /// preceding entries are skipped, the read position of the second one is off, and **different
    /// bytes are returned without an error**. A test with a non-solid archive
    /// (`push_archive_entry` = one block per entry) does not go through this route, so a solid
    /// archive is made explicitly with `push_archive_entries`.
    #[test]
    fn bounded_read_returns_only_the_prefix_in_solid_archive() {
        use sevenz_rust2::SourceReader;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("solid.7z");

        let first: Vec<u8> = std::iter::repeat_n(b'a', 4096).collect();
        let second: Vec<u8> = std::iter::repeat_n(b'b', 4096).collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entries(
                vec![
                    SzEntry::new_file("first.bin"),
                    SzEntry::new_file("second.bin"),
                ],
                vec![
                    SourceReader::new(Cursor::new(first.clone())),
                    SourceReader::new(Cursor::new(second.clone())),
                ],
            )
            .expect("push solid entries");
        writer.finish().expect("finish");

        // Confirm the premise: that it was actually written as solid (otherwise the skipping
        // route is not taken).
        assert!(
            ArchiveReader::open(&archive_path, Password::empty())
                .expect("open")
                .archive()
                .is_solid,
            "premise of the test: it is a solid archive"
        );

        let provider = SevenZArchiveProvider::default();
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("second.bin"), 64, None)
                .expect("read second.bin"),
            &second[..64]
        );
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("first.bin"), 1 << 20, None)
                .expect("read first.bin"),
            first
        );
    }

    /// An entry beyond the limit returns only the first `limit` bytes. Confirms that **the second
    /// and later entries** can also be extracted correctly (the route that skips preceding entries
    /// with `for_each_entries`) (#1091).
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("prefix.7z");

        let first: Vec<u8> = std::iter::repeat_n(b'a', 4096).collect();
        let second: Vec<u8> = std::iter::repeat_n(b'b', 4096).collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entry(
                SzEntry::new_file("first.bin"),
                Some(Cursor::new(first.clone())),
            )
            .expect("push first.bin");
        writer
            .push_archive_entry(
                SzEntry::new_file("second.bin"),
                Some(Cursor::new(second.clone())),
            )
            .expect("push second.bin");
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();

        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new("second.bin"), 64, None)
            .expect("read second.bin");
        assert_eq!(prefix, &second[..64]);

        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("first.bin"), 1 << 20, None)
            .expect("read first.bin");
        assert_eq!(whole, first);
    }

    #[test]
    fn test_sevenz_provider_integration() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.7z");
        make_test_7z(&archive_path);

        let provider = SevenZArchiveProvider::default();

        // list_entries
        let entries = provider
            .list_entries(&archive_path, None)
            .expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));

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
        // This block used to be enclosed in `feature = "file-viewer"`, but `read_entry` is also
        // used to extract nested archives, so it is always compiled (see the doc of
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
    fn test_sevenz_provider_implicit_directories() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.7z");

        // Archive without explicit directory entries
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entry(
                SzEntry::new_file("a/b/c.txt"),
                Some(Cursor::new(b"content".to_vec())),
            )
            .expect("push a/b/c.txt");
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();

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
                .unwrap(),
            "File 'a/b/c.txt' should exist"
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

    #[test]
    fn test_sevenz_provider_last_modified_in_list_directory() {
        use sevenz_rust2::NtTime;
        use std::time::{Duration, SystemTime};

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dated.7z");
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");

        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let nt = NtTime::try_from(mtime).unwrap();

        // Add the file first → list_directory generates an implicit directory (last_modified: None)
        let mut file_entry = SzEntry::new_file("subdir/file.txt");
        file_entry.has_last_modified_date = true;
        file_entry.last_modified_date = nt;
        writer
            .push_archive_entry(file_entry, Some(Cursor::new(b"content".to_vec())))
            .expect("push subdir/file.txt");

        // Add the explicit directory after the file (reproduction of an order-dependent bug)
        let mut dir_entry = SzEntry::new_directory("subdir");
        dir_entry.has_last_modified_date = true;
        dir_entry.last_modified_date = nt;
        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(dir_entry, None)
            .expect("push subdir/");

        let mut root_entry = SzEntry::new_file("root.txt");
        root_entry.has_last_modified_date = true;
        root_entry.last_modified_date = nt;
        writer
            .push_archive_entry(root_entry, Some(Cursor::new(b"root".to_vec())))
            .expect("push root.txt");

        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();
        let entries = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list_directory failed");

        let dir = entries.iter().find(|e| e.name == "subdir").unwrap();
        assert!(
            dir.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file = entries.iter().find(|e| e.name == "root.txt").unwrap();
        assert!(
            file.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }

    /// Writes a 7z whose entries carry the given dates: `dated/a.txt` with `date`, and
    /// `dated/b.txt` with no date at all.
    fn make_7z_with_date(archive_path: &Path, date: sevenz_rust2::NtTime) {
        let mut writer = ArchiveWriter::create(archive_path).expect("create writer");
        let mut dated = SzEntry::new_file("dated/a.txt");
        dated.has_last_modified_date = true;
        dated.last_modified_date = date;
        writer
            .push_archive_entry(dated, Some(Cursor::new(b"a".to_vec())))
            .expect("push dated/a.txt");
        writer
            .push_archive_entry(
                SzEntry::new_file("dated/b.txt"),
                Some(Cursor::new(b"b".to_vec())),
            )
            .expect("push dated/b.txt");
        writer.finish().expect("finish");
    }

    /// The `last_modified` of `a.txt` through both listings, and the number of items in each.
    fn dates_of_a(archive_path: &Path) -> [(usize, Option<SystemTime>); 2] {
        let provider = SevenZArchiveProvider::default();
        let all = provider.list_entries(archive_path, None).unwrap();
        let in_dir = provider
            .list_directory(archive_path, Path::new("dated"), None)
            .unwrap();
        [
            (
                all.len(),
                all.iter()
                    .find(|e| e.path.ends_with("a.txt"))
                    .unwrap()
                    .last_modified,
            ),
            (
                in_dir.len(),
                in_dir
                    .iter()
                    .find(|e| e.name == "a.txt")
                    .unwrap()
                    .last_modified,
            ),
        ]
    }

    /// A date a `SystemTime` cannot hold (`NtTime` reaches 60056) is no date, and the entry stays in
    /// both listings. It used to panic the whole job (#3415).
    #[test]
    fn mtime_past_system_time_is_no_date() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("late.7z");
        make_7z_with_date(&archive_path, sevenz_rust2::NtTime::new(1 << 63));

        for (count, date) in dates_of_a(&archive_path) {
            assert!(count >= 2, "the other entry went missing: {count}");
            assert_eq!(date, None);
        }
    }

    /// A date before 1970 is still shown.
    #[test]
    fn mtime_before_1970_is_kept() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("early.7z");
        // 1960-01-01 = UNIX seconds -315619200.
        let ticks = (11_644_473_600u64 - 315_619_200) * 10_000_000;
        make_7z_with_date(&archive_path, sevenz_rust2::NtTime::new(ticks));

        let expected = SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(315_619_200);
        for (_, date) in dates_of_a(&archive_path) {
            assert_eq!(date, Some(expected));
        }
    }

    // ── Encrypted archives (#1397) ──────────────────────────────────────────

    /// Makes a 7z in which the single entry `secret.txt` is encrypted with AES-256.
    ///
    /// If `encrypt_header` is true, **the header too** is encrypted (the equivalent of `-mhe=on`
    /// of 7-Zip; the default of `sevenz-rust2`). Unlike ZIP, this form cannot even be listed
    /// without a key.
    fn make_encrypted_7z(path: &Path, password: &str, encrypt_header: bool) {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod};

        let source = path.parent().unwrap().join("secret.txt");
        std::fs::write(&source, b"Top Secret").unwrap();

        let mut writer = ArchiveWriter::create(path).unwrap();
        writer.set_encrypt_header(encrypt_header);
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::new(password)).into(),
            EncoderMethod::LZMA2.into(),
        ]);
        writer
            .push_archive_entry(
                sevenz_rust2::ArchiveEntry::from_path(&source, "secret.txt".to_string()),
                Some(File::open(&source).unwrap()),
            )
            .unwrap();
        writer.finish().unwrap();
        std::fs::remove_file(&source).unwrap();
    }

    /// **A header-encrypted 7z comes back as "a key is needed".**
    ///
    /// Not even being able to list it, unlike ZIP, is the nature of this format, and if it were
    /// mixed into the generic `ArchiveError`, the merge point that could not open `archive://`
    /// could not put it on the route that asks again.
    #[test]
    fn a_header_encrypted_7z_reports_that_a_password_is_required() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let provider = SevenZArchiveProvider::default();
        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("it could be listed without a key");
        assert!(
            matches!(err, AppError::ArchivePasswordRequired(_)),
            "returned something other than ArchivePasswordRequired: {err:?}"
        );
    }

    /// **With a stored key, both the listing and the contents can be read.**
    #[test]
    fn a_stored_password_opens_a_header_encrypted_7z() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("hunter2".to_string()),
        );
        let provider = SevenZArchiveProvider::new(store);

        let entries = provider
            .list_entries(&archive_path, None)
            .expect("it should be listable with the stored key");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["secret.txt"]
        );
        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("secret.txt"), None)
                .expect("it should be readable with the stored key"),
            b"Top Secret"
        );
    }

    /// **A wrong key comes back as "incorrect".** A distinction so that the caller can vary the
    /// wording and decide to discard the stored key.
    #[test]
    fn a_wrong_stored_password_reports_that_it_is_incorrect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("wrong".to_string()),
        );
        let provider = SevenZArchiveProvider::new(store);

        let err = provider
            .list_entries(&archive_path, None)
            .expect_err("it could be listed with a wrong key");
        assert!(
            matches!(err, AppError::ArchivePasswordIncorrect(_)),
            "returned something other than ArchivePasswordIncorrect: {err:?}"
        );
    }

    /// **The root answers "present" even without a key** (#1397; a regression test for a defect
    /// found during verification on a real machine).
    ///
    /// `ArchiveSchemeProvider::resolve` collapses a false `exists(internal_path)` into
    /// [`AppError::PathNotFound`], which carries no reason ("Path not found"). **If it returned
    /// false here, the enumeration would never be reached** — that is, the route that shows a
    /// prompt when trying to open `archive://` would no longer hold. In fact, back when it
    /// answered after opening, opening a header-encrypted 7z ended with "Path not found". A child
    /// path surfaces as `Err(ArchivePasswordRequired)` if there is no key (#2127).
    ///
    /// A check that pokes `list_entries` on its own **cannot see this hole** (that one correctly
    /// returned `ArchivePasswordRequired`). The boundary is in the `exists` of the root.
    #[test]
    fn the_root_of_a_header_encrypted_7z_still_exists() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", true);

        let provider = SevenZArchiveProvider::default();
        // Premise: there is no key, so the listing fails with "a key is needed" (= the material
        // has the intended shape).
        assert!(matches!(
            provider.list_entries(&archive_path, None),
            Err(AppError::ArchivePasswordRequired(_))
        ));

        assert!(
            provider.exists(&archive_path, Path::new(""), None).unwrap(),
            "if the root answers \"absent\", it collapses into PathNotFound before asking for a key"
        );
        // An entry inside cannot be judged without a key, so it is "unknown" =
        // `Err(ArchivePasswordRequired)`.
        assert!(matches!(
            provider.exists(&archive_path, Path::new("secret.txt"), None),
            Err(AppError::ArchivePasswordRequired(_))
        ));
    }

    /// **If the header is plain text, the listing is shown even without a key.**
    ///
    /// A boundary so as not to generalize to "a 7z shows nothing without a key". It fails only
    /// when the contents are about to be read (whether the key for this form is right is checked
    /// by `verify_7z_password` on the extraction side before writing out).
    #[test]
    fn a_content_only_encrypted_7z_still_lists_its_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", false);

        let provider = SevenZArchiveProvider::default();
        let entries = provider
            .list_entries(&archive_path, None)
            .expect("the listing should be shown if the header is plain text");
        assert_eq!(
            entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["secret.txt"]
        );
        assert!(
            provider
                .read_entry(&archive_path, Path::new("secret.txt"), None)
                .is_err(),
            "the contents could be read without a key"
        );
    }

    /// **Reading the contents of a content-only encrypted 7z without a key comes back as "a key is
    /// needed"** (#3051), not as a generic `ArchiveError` carrying the library's enum name — the
    /// route that opens or copies the entry asks for the key only on the typed error.
    #[test]
    fn reading_a_content_only_encrypted_7z_without_a_key_reports_password_required() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", false);

        let err = SevenZArchiveProvider::default()
            .read_entry(&archive_path, Path::new("secret.txt"), None)
            .expect_err("the contents could be read without a key");
        assert!(
            matches!(&err, AppError::ArchivePasswordRequired(name) if name == "secret.7z"),
            "returned something other than ArchivePasswordRequired: {err:?}"
        );
    }

    /// **The bounded read (preview) keeps the same classification** (#3051). It decodes through
    /// `BlockDecoder`, a separate failure point from `read_file`; folded into `ArchiveError`, the
    /// preview shows "could not be read" instead of the guidance to the key entry point.
    #[test]
    fn a_bounded_read_of_a_content_only_encrypted_7z_without_a_key_reports_password_required() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", false);

        let err = SevenZArchiveProvider::default()
            .read_entry_bounded(&archive_path, Path::new("secret.txt"), 1024, None)
            .expect_err("the contents could be read without a key");
        assert!(
            matches!(&err, AppError::ArchivePasswordRequired(name) if name == "secret.7z"),
            "returned something other than ArchivePasswordRequired: {err:?}"
        );
    }

    /// A source of keys that returns the prepared answers in order and records the `retry` it was
    /// asked with.
    struct AnswerSource {
        answers: std::sync::Mutex<std::collections::VecDeque<&'static str>>,
        asked: std::sync::Mutex<Vec<bool>>,
    }

    impl AnswerSource {
        fn new(answers: &[&'static str]) -> Self {
            Self {
                answers: std::sync::Mutex::new(answers.iter().copied().collect()),
                asked: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl crate::domain::file_system::ArchivePasswordSource for AnswerSource {
        fn password(&self, _: &Path, retry: bool) -> Option<String> {
            self.asked.lock().unwrap().push(retry);
            self.answers.lock().unwrap().pop_front().map(str::to_string)
        }

        fn accept(&self, _: &Path, _: &str) {}
    }

    /// Opens `secret.txt` of a content-only encrypted 7z through the route that asks for the key
    /// (opening / copying out, `open_read_with_password`), with the real provider and custodian.
    fn open_with_answers(answers: &[&'static str]) -> (Result<Vec<u8>, AppError>, Vec<bool>) {
        use crate::domain::file_system::FileSystem;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", false);
        let store = Arc::new(ArchivePassword::new());
        let fs = crate::infrastructure::archive_filesystem::ArchiveFileSystem::new(
            archive_path,
            Arc::new(SevenZArchiveProvider::new(store.clone())),
        )
        .with_password_store(store);
        let source = AnswerSource::new(answers);

        let result = fs
            .open_read_with_password(Path::new("secret.txt"), Some(&source))
            .map(|mut reader| {
                let mut buf = Vec::new();
                reader.read_to_end(&mut buf).unwrap();
                buf
            });
        let asked = source.asked.lock().unwrap().clone();
        (result, asked)
    }

    /// **Opening an entry of a content-only encrypted 7z asks for the key once and reads it**
    /// (#3051). With the error stringified, the route ended without ever asking and showed
    /// "PasswordRequired".
    #[test]
    fn opening_a_content_only_encrypted_7z_asks_for_the_key_and_reads_it() {
        let (result, asked) = open_with_answers(&["hunter2"]);
        assert_eq!(result.expect("it should be readable"), b"Top Secret");
        assert_eq!(asked, vec![false]);
    }

    /// **A wrong key is asked again (`retry = true`), and the right one then reads** (#3051).
    #[test]
    fn a_wrong_key_on_a_content_only_7z_is_asked_again() {
        let (result, asked) = open_with_answers(&["wrong", "hunter2"]);
        assert_eq!(
            result.expect("it should be readable the second time"),
            b"Top Secret"
        );
        assert_eq!(asked, vec![false, true]);
    }

    /// **Damaged contents of a header-encrypted 7z read with the correct key are not blamed on the
    /// key** (#3051 self-review; the browsing-side twin of the extraction side's
    /// `a_damaged_header_encrypted_7z_is_not_blamed_on_the_password`). Opening the header with the
    /// key already authenticated it, and "Incorrect password" would never end however often the
    /// correct key were entered — both the whole read (open / copy out) and the bounded read
    /// (preview) end as corruption.
    #[test]
    fn damaged_contents_of_a_header_encrypted_7z_are_not_blamed_on_the_key() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod};

        let temp_dir = tempfile::tempdir().unwrap();
        let source_file = temp_dir.path().join("secret.txt");
        std::fs::write(&source_file, "x".repeat(64 * 1024)).unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            writer.set_encrypt_header(true);
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new("hunter2")).into(),
                EncoderMethod::COPY.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source_file, "secret.txt".to_string()),
                    Some(File::open(&source_file).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        // The header sits at the end; break the pack area right after the 32-byte signature
        // header so that it still opens with the key and only the contents fail.
        let mut bytes = std::fs::read(&archive_path).unwrap();
        bytes[1024] ^= 0xFF;
        std::fs::write(&archive_path, &bytes).unwrap();

        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("hunter2".to_string()),
        );
        let provider = SevenZArchiveProvider::new(store);
        // Premise: the header is intact (it lists with the key).
        provider
            .list_entries(&archive_path, None)
            .expect("the header was broken (the content-side route is not being tested)");

        let whole = provider
            .read_entry(&archive_path, Path::new("secret.txt"), None)
            .expect_err("damaged contents were read");
        assert!(
            matches!(whole, AppError::ArchiveIntegrityFailed(_)),
            "read_entry: {whole:?}"
        );
        let bounded = provider
            .read_entry_bounded(&archive_path, Path::new("secret.txt"), 128 * 1024, None)
            .expect_err("damaged contents were read");
        assert!(
            matches!(bounded, AppError::ArchiveIntegrityFailed(_)),
            "read_entry_bounded: {bounded:?}"
        );
    }

    thread_local! {
        /// How many times [`header_authenticates_key`] reopened an archive on this thread.
        pub(super) static HEADER_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Writes a non-solid 7z with a plain header: each `(name, data, encrypted)` becomes its own
    /// block, AES + COPY when `encrypted` (key `hunter2`), plain COPY otherwise.
    fn make_mixed_7z(path: &Path, entries: &[(&str, Vec<u8>, bool)]) {
        use sevenz_rust2::EncoderMethod;
        use sevenz_rust2::encoder_options::AesEncoderOptions;

        let mut writer = ArchiveWriter::create(path).unwrap();
        writer.set_encrypt_header(false);
        for (name, data, encrypted) in entries {
            if *encrypted {
                writer.set_content_methods(vec![
                    AesEncoderOptions::new(Password::new("hunter2")).into(),
                    EncoderMethod::COPY.into(),
                ]);
            } else {
                writer.set_content_methods(vec![EncoderMethod::COPY.into()]);
            }
            writer
                .push_archive_entry(SzEntry::new_file(name), Some(Cursor::new(data.clone())))
                .unwrap();
        }
        writer.finish().unwrap();
    }

    fn provider_with_key(archive_path: &Path, key: &str) -> SevenZArchiveProvider {
        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.to_path_buf()),
            Some(key.to_string()),
        );
        SevenZArchiveProvider::new(store)
    }

    /// **Damage in a plain block is not blamed on the key, even with a key held for the encrypted
    /// ones** (PR#3132 review P2). The decoder wraps any failure under a non-empty key into
    /// `MaybeBadPassword` regardless of the block's coders; with a plain header that read as
    /// "Incorrect password" — a prompt re-entering the right key never satisfies.
    #[test]
    fn damage_in_a_plain_block_is_not_blamed_on_a_held_key() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("mixed.7z");
        make_mixed_7z(
            &archive_path,
            &[
                ("secret.txt", b"Top Secret".to_vec(), true),
                ("plain.txt", vec![b'x'; 64 * 1024], false),
            ],
        );
        // The pack area follows the 32-byte signature header: the encrypted block (one AES unit
        // of 16 bytes) comes first, so 1024 bytes in lands inside the plain block.
        let mut bytes = std::fs::read(&archive_path).unwrap();
        bytes[32 + 1024] ^= 0xFF;
        std::fs::write(&archive_path, &bytes).unwrap();
        let provider = provider_with_key(&archive_path, "hunter2");

        // Premise: the key is right (the encrypted block reads) and the archive mixes the two.
        assert_eq!(
            provider
                .read_entry(&archive_path, Path::new("secret.txt"), None)
                .expect("the encrypted entry should read with the right key"),
            b"Top Secret"
        );

        for (label, result) in [
            (
                "read_entry",
                provider.read_entry(&archive_path, Path::new("plain.txt"), None),
            ),
            (
                "read_entry_bounded",
                provider.read_entry_bounded(
                    &archive_path,
                    Path::new("plain.txt"),
                    128 * 1024,
                    None,
                ),
            ),
        ] {
            let err = result.expect_err("damaged contents were read");
            assert!(
                matches!(err, AppError::ArchiveIntegrityFailed(_)),
                "{label}: {err:?}"
            );
        }
    }

    /// **The whole read judges the encryption of the entry it actually decodes** (PR#3132 review
    /// P2). With two entries of the same name, `read_file` decodes the last one; judging the first
    /// (plain) one turned a wrong key on the AES one into "corrupt", and the open / copy-out route
    /// stopped asking for the key.
    #[test]
    fn a_wrong_key_on_the_last_of_same_named_entries_is_still_a_wrong_key() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dup.7z");
        make_mixed_7z(
            &archive_path,
            &[
                ("dup.txt", b"plain".to_vec(), false),
                ("dup.txt", b"Top Secret".to_vec(), true),
            ],
        );
        let provider = provider_with_key(&archive_path, "wrong");

        let err = provider
            .read_entry(&archive_path, Path::new("dup.txt"), None)
            .expect_err("the encrypted entry was read with a wrong key");
        assert!(
            matches!(err, AppError::ArchivePasswordIncorrect(_)),
            "{err:?}"
        );
    }

    /// **One batch read checks the header at most once** (PR#3132 review P2). With a wrong key
    /// every encrypted block fails; reopening the header per failed block would cost a header read
    /// per block on a large archive or a NAS.
    #[test]
    fn a_batch_read_checks_the_header_once_for_all_failed_blocks() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("many.7z");
        make_mixed_7z(
            &archive_path,
            &[
                ("a.txt", b"aaaa".to_vec(), true),
                ("b.txt", b"bbbb".to_vec(), true),
                ("c.txt", b"cccc".to_vec(), true),
            ],
        );
        let provider = provider_with_key(&archive_path, "wrong");

        HEADER_CHECKS.with(|n| n.set(0));
        let got = collect_entries(&provider, &archive_path, &["a.txt", "b.txt", "c.txt"], 1024);
        for (i, result) in got.iter().enumerate() {
            assert!(
                matches!(result, Err(AppError::ArchivePasswordIncorrect(_))),
                "#{i}: {result:?}"
            );
        }
        assert_eq!(HEADER_CHECKS.with(|n| n.get()), 1);
    }

    /// **With a plain header a wrong key is still a wrong key** (#3051 self-review) — the boundary
    /// of the cut-off rule: nothing has checked the key, so the failure must keep the type that
    /// lets the asking route ask again.
    #[test]
    fn a_wrong_stored_key_on_a_content_only_7z_is_reported_as_incorrect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "hunter2", false);
        let store = Arc::new(ArchivePassword::new());
        store.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(archive_path.clone()),
            Some("wrong".to_string()),
        );
        let provider = SevenZArchiveProvider::new(store);

        for (label, result) in [
            (
                "read_entry",
                provider.read_entry(&archive_path, Path::new("secret.txt"), None),
            ),
            (
                "read_entry_bounded",
                provider.read_entry_bounded(&archive_path, Path::new("secret.txt"), 1024, None),
            ),
        ] {
            let err = result.expect_err("read with a wrong key");
            assert!(
                matches!(err, AppError::ArchivePasswordIncorrect(_)),
                "{label}: {err:?}"
            );
        }
    }

    /// **For 7z too, failures of reading the header and building the decoder look at the reader's
    /// record first** (#2074 / PR#2080 review P2). `sevenz-rust2` wraps an I/O failure in
    /// `MaybeBadPassword` when the key is non-empty, so passing only through the key / corruption
    /// classification turns a failure on the environment's side into "Incorrect password".
    #[test]
    fn a_sevenz_failure_with_a_source_record_is_reported_as_io() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let code = ERROR_UNEXP_NET_ERR.0 as i32;
        let bad_password =
            || sevenz_rust2::Error::MaybeBadPassword(std::io::Error::other("wrapped"));

        // With a record: not routed to the classification; the causing I/O error is returned as is.
        let failure = SourceFailure::new();
        failure.record(&std::io::Error::from_raw_os_error(code));
        let err = sevenz_failure_or_io(&failure, bad_password(), |_| {
            panic!("routed to the key / corruption classification despite the reader's record")
        });
        assert!(matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(code)));
        assert!(failure.take().is_none(), "the record was not consumed");

        // Without a record: routed to the classification as before.
        let failure = SourceFailure::new();
        let err = sevenz_failure_or_io(&failure, bad_password(), |e| {
            password_error(e, Path::new("a.7z"))
        });
        assert!(matches!(err, AppError::ArchivePasswordIncorrect(_)));
    }

    /// **If the reader cannot finish resuming while opening, it is returned as I/O without being
    /// routed to the key classification** (#2082).
    ///
    /// For a header-encrypted 7z, `sevenz-rust2` wraps an I/O failure in `MaybeBadPassword` when
    /// the key is non-empty, so an implementation that passes only through [`password_error`]
    /// without [`sevenz_failure_or_io`] turns a failure on the environment's side into "Incorrect
    /// password". Fails the reader more than `MAX_RETRIES` times to pin that it ends without
    /// finishing resuming.
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io_not_as_a_bad_password() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "secret", true);

        let bytes = std::fs::read(&archive_path).unwrap();
        let script = Script::new(bytes);
        // More than MAX_RETRIES (3) times — even if it keeps resuming, it gives up in the end.
        for _ in 0..4 {
            script.schedule_read_failure(0, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let err = match open_reader_with(source, Password::new("secret"), &archive_path) {
            Ok(_) => panic!("it opened even though the reader keeps failing"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "it should come back as Io, not ArchivePasswordIncorrect etc.: {err:?}"
        );
    }

    /// **A transient failure while opening can be opened normally if it is reopened and
    /// resumed** (#2082).
    #[test]
    fn a_transient_failure_while_opening_is_recovered_by_reopening() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("secret.7z");
        make_encrypted_7z(&archive_path, "secret", true);

        let bytes = std::fs::read(&archive_path).unwrap();
        let script = Script::new(bytes);
        script.schedule_read_failure(0, 59);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let (reader, _failure) = open_reader_with(source, Password::new("secret"), &archive_path)
            .expect("a transient failure should be resumed and opened");
        assert!(
            reader
                .archive()
                .files
                .iter()
                .any(|f| f.name() == "secret.txt"),
            "the header should be read correctly even after resuming"
        );
        assert_eq!(opens.get(), 2, "should be the first open + one resume");
    }

    /// Writes a solid archive with several entries packed into one block via
    /// `push_archive_entries`.
    fn push_solid_block(writer: &mut ArchiveWriter<File>, entries: &[(&str, Vec<u8>)]) {
        use sevenz_rust2::SourceReader;

        writer
            .push_archive_entries(
                entries.iter().map(|(n, _)| SzEntry::new_file(n)).collect(),
                entries
                    .iter()
                    .map(|(_, d)| SourceReader::new(Cursor::new(d.clone())))
                    .collect(),
            )
            .expect("push solid entries");
    }

    /// Collects the results of `read_entries_bounded` into a `Vec` in index order. It also asserts
    /// here that each index is reached exactly once.
    fn collect_entries(
        provider: &SevenZArchiveProvider,
        archive_path: &Path,
        names: &[&str],
        limit: u64,
    ) -> Vec<Result<Vec<u8>, AppError>> {
        let paths: Vec<&Path> = names.iter().map(|n| Path::new(*n)).collect();
        let mut slots: Vec<Option<Result<Vec<u8>, AppError>>> =
            (0..names.len()).map(|_| None).collect();
        provider.read_entries_bounded(archive_path, &paths, limit, None, &mut |i, r| {
            assert!(slots[i].is_none(), "index {i} was reached twice");
            slots[i] = Some(r);
        });
        slots
            .into_iter()
            .enumerate()
            .map(|(i, s)| s.unwrap_or_else(|| panic!("index {i} was not reached")))
            .collect()
    }

    /// Each entry requested in arbitrary order from a solid archive is delivered once, with the
    /// correct bytes (#2636).
    #[test]
    fn read_entries_bounded_solid_returns_each_wanted_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("solid.7z");
        let entries: Vec<(&str, Vec<u8>)> = ["e0", "e1", "e2", "e3", "e4"]
            .iter()
            .enumerate()
            .map(|(i, n)| (*n, vec![b'a' + i as u8; 1000 + i]))
            .collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(&mut writer, &entries);
        writer.finish().expect("finish");
        assert!(
            ArchiveReader::open(&archive_path, Password::empty())
                .unwrap()
                .archive()
                .is_solid
        );

        let provider = SevenZArchiveProvider::default();
        let got = collect_entries(&provider, &archive_path, &["e3", "e0", "e4", "e1"], 1 << 20);
        assert_eq!(got[0].as_ref().unwrap(), &entries[3].1);
        assert_eq!(got[1].as_ref().unwrap(), &entries[0].1);
        assert_eq!(got[2].as_ref().unwrap(), &entries[4].1);
        assert_eq!(got[3].as_ref().unwrap(), &entries[1].1);
    }

    /// A requested entry right after a requested entry that exceeds `limit` is returned without a
    /// position shift (#2636).
    ///
    /// Up to sevenz-rust2 0.24, `BlockDecoder::for_each_entries` did not discard what was left
    /// unread, so unless the part beyond the limit was read and discarded, the start of the next
    /// entry was off and different bytes were returned without an error (or it failed at the CRC).
    /// Since 0.25 the crate drains the remainder itself, so this no longer fails when the explicit
    /// drain in `read_wanted_entries` is removed; it keeps pinning the delivered bytes.
    #[test]
    fn read_entries_bounded_drains_over_limit_entry_before_next_wanted() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("drain.7z");
        let big: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
        let next: Vec<u8> = vec![b'z'; 3000];
        let entries = vec![("big.bin", big.clone()), ("next.bin", next.clone())];
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(&mut writer, &entries);
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();
        let got = collect_entries(&provider, &archive_path, &["big.bin", "next.bin"], 100);
        assert_eq!(got[0].as_ref().unwrap(), &big[..100]);
        assert_eq!(got[1].as_ref().unwrap(), &next[..100]);

        let got = collect_entries(&provider, &archive_path, &["next.bin", "big.bin"], 5000);
        assert_eq!(got[0].as_ref().unwrap(), &next);
        assert_eq!(got[1].as_ref().unwrap(), &big[..5000]);
    }

    /// A block that contains no needed entry is not decoded (#2636).
    ///
    /// Even if the compressed data of the first block is broken, the entries of the second block
    /// can be read. If the first had been decoded, it would fail with a decoding / CRC error. That
    /// it is broken is itself confirmed by the request for an entry of the first block becoming
    /// Err.
    #[test]
    fn read_entries_bounded_skips_blocks_without_wanted_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("two_blocks.7z");
        let first_block: Vec<(&str, Vec<u8>)> = vec![
            ("a0", vec![b'a'; 4000]),
            ("a1", (0..4000u32).map(|i| (i % 7) as u8).collect()),
        ];
        let second_block: Vec<(&str, Vec<u8>)> = vec![
            ("b0", vec![b'b'; 4000]),
            ("b1", (0..4000u32).map(|i| (i % 11) as u8).collect()),
        ];
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(&mut writer, &first_block);
        push_solid_block(&mut writer, &second_block);
        writer.finish().expect("finish");

        let archive = sevenz_rust2::Archive::read(
            &mut File::open(&archive_path).unwrap(),
            &Password::empty(),
        )
        .expect("read archive");
        assert_eq!(archive.blocks.len(), 2, "premise of the test: two blocks");
        let start = 32 + archive.pack_pos() as usize;
        let len = archive.pack_sizes()[0] as usize;

        let mut bytes = std::fs::read(&archive_path).unwrap();
        for b in &mut bytes[start..start + len] {
            *b ^= 0xFF;
        }
        std::fs::write(&archive_path, bytes).unwrap();

        let provider = SevenZArchiveProvider::default();

        // Confirm that it is broken: the entry of the first block cannot be read.
        let broken = collect_entries(&provider, &archive_path, &["a1"], 1 << 20);
        assert!(broken[0].is_err(), "the first block should be broken");
        assert!(
            provider
                .read_entry_bounded(&archive_path, Path::new("a1"), 1 << 20, None)
                .is_err()
        );

        // If only the second block is requested, it can be read without decoding the first.
        let got = collect_entries(&provider, &archive_path, &["b1", "b0"], 1 << 20);
        assert_eq!(got[0].as_ref().unwrap(), &second_block[1].1);
        assert_eq!(got[1].as_ref().unwrap(), &second_block[0].1);
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("b1"), 1 << 20, None)
                .expect("read b1"),
            second_block[1].1
        );

        // Even when mixed into the same batch read as a request for the broken block, a request
        // for another block is not dragged along. If a block failure dropped every request not yet
        // delivered, even b0 would fail and the test would fail (for a non-solid archive, one
        // broken piece would turn the rest of the visible range into icons).
        let mixed = collect_entries(&provider, &archive_path, &["a1", "b0", "a0"], 1 << 20);
        assert!(mixed[0].is_err(), "{:?}", mixed[0].as_ref().map(Vec::len));
        assert_eq!(mixed[1].as_ref().unwrap(), &second_block[0].1);
        assert!(mixed[2].is_err(), "{:?}", mixed[2].as_ref().map(Vec::len));
    }

    /// If already canceled, `OperationCancelled` reaches every index exactly once (#2636).
    #[test]
    fn read_entries_bounded_cancelled_delivers_cancelled_to_every_index() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("solid.7z");
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(
            &mut writer,
            &[("a", b"aaaa".to_vec()), ("b", b"bbbb".to_vec())],
        );
        writer.finish().expect("finish");

        let cancel = AtomicBool::new(true);
        let mut got: Vec<(usize, bool)> = Vec::new();
        SevenZArchiveProvider::default().read_entries_bounded(
            &archive_path,
            &[Path::new("b"), Path::new("a"), Path::new("missing")],
            64,
            Some(&cancel),
            &mut |i, r| got.push((i, matches!(r, Err(AppError::OperationCancelled)))),
        );
        got.sort();
        // A path that is not found is delivered at the enumeration stage, so it is not a
        // cancellation. The others are canceled.
        assert_eq!(got, vec![(0, true), (1, true), (2, false)]);
    }

    /// When the archive cannot be opened, a failure reaches every index exactly once, and the
    /// original `io::Error` remains in one of them.
    #[test]
    fn read_entries_bounded_open_failure_reaches_every_index_once() {
        let temp_dir = tempfile::tempdir().unwrap();
        let missing = temp_dir.path().join("no_such.7z");
        let mut got: Vec<Option<std::io::ErrorKind>> = vec![None; 3];
        let mut calls = 0;
        SevenZArchiveProvider::default().read_entries_bounded(
            &missing,
            &[Path::new("a"), Path::new("b"), Path::new("c")],
            64,
            None,
            &mut |i, r| {
                calls += 1;
                match r {
                    Err(AppError::Io(e)) => got[i] = Some(e.kind()),
                    other => panic!("index {i}: {:?}", other.map(|b| b.len())),
                }
            },
        );
        assert_eq!(calls, 3);
        assert!(
            got.iter().all(|k| *k == Some(std::io::ErrorKind::NotFound)),
            "{got:?}"
        );
    }

    /// Even when a zero-length entry and a path that is not found are mixed in, the other items are
    /// delivered correctly (#2636).
    #[test]
    fn read_entries_bounded_empty_entry_returns_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("empty.7z");
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        push_solid_block(
            &mut writer,
            &[("full.txt", b"payload".to_vec()), ("empty.txt", Vec::new())],
        );
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider::default();
        let got = collect_entries(
            &provider,
            &archive_path,
            &["empty.txt", "missing.txt", "full.txt", "full.txt"],
            64,
        );
        assert_eq!(got[0].as_ref().unwrap(), &Vec::<u8>::new());
        assert!(matches!(got[1], Err(AppError::ArchiveError(_))));
        assert_eq!(got[2].as_ref().unwrap(), b"payload");
        assert_eq!(got[3].as_ref().unwrap(), b"payload");
    }

    /// Entries written with a `./` prefix (Windows' `tar.exe -a -cf x.7z .`) show the same tree
    /// as the plain spelling (#3078). Fails if the `.` segments are not dropped (everything
    /// lands below a `.` directory) or the bare `.` entry is not skipped in `list_entries`.
    #[test]
    fn dot_prefixed_entries_expose_the_same_tree() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dot.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
            writer
                .push_archive_entry::<Cursor<Vec<u8>>>(SzEntry::new_directory("."), None)
                .expect("push .");
            writer
                .push_archive_entry::<Cursor<Vec<u8>>>(SzEntry::new_directory("./folder"), None)
                .expect("push ./folder");
            writer
                .push_archive_entry(
                    SzEntry::new_file("./hello.txt"),
                    Some(Cursor::new(b"Hello World".to_vec())),
                )
                .expect("push ./hello.txt");
            writer
                .push_archive_entry(
                    SzEntry::new_file("./folder/inner.txt"),
                    Some(Cursor::new(b"Inner".to_vec())),
                )
                .expect("push ./folder/inner.txt");
            writer.finish().expect("finish");
        }

        // Premise: the archive really keeps the `./` spelling.
        let raw = ArchiveReader::open(&archive_path, Password::empty()).expect("open");
        let raw_names: Vec<&str> = raw.archive().files.iter().map(|f| f.name()).collect();
        assert!(
            raw_names.contains(&"./hello.txt") && raw_names.contains(&"."),
            "premise: raw names lost the ./ spelling: {raw_names:?}"
        );

        let provider = SevenZArchiveProvider::default();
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
    }

    /// When an archive stores `./report.txt` and then `report.txt`, the entry whose spelling
    /// equals the request wins over the dot spelling in listings and reads (#3078, PR #3195).
    /// Fails if the first-stored dot spelling wins.
    #[test]
    fn plain_spelling_wins_over_dot_spelling() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("both.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
            writer
                .push_archive_entry(
                    SzEntry::new_file("./report.txt"),
                    Some(Cursor::new(b"dotted!".to_vec())),
                )
                .expect("push ./report.txt");
            writer
                .push_archive_entry(
                    SzEntry::new_file("report.txt"),
                    Some(Cursor::new(b"plain".to_vec())),
                )
                .expect("push report.txt");
            writer.finish().expect("finish");
        }

        let provider = SevenZArchiveProvider::default();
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
        let got = collect_entries(&provider, &archive_path, &["report.txt"], 1024);
        assert_eq!(got[0].as_ref().unwrap(), b"plain");
    }
}
