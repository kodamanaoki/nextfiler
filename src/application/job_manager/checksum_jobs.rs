//! The job that creates a checksum file and the job that verifies in bulk (#1391).
//!
//! The formatting, parsing and hash computation themselves are done by
//! [`crate::application::checksum_file`] and [`crate::application::file_hash`]. This file sticks to
//! the job's container — reading and writing the FS, resolving names, progress and cancellation,
//! and cleanup on failure.
//!
//! # Do not build a path from a name
//!
//! On an FS where "path ≠ name", such as Google Drive, `{dir}/{name}` does not become a valid path.
//! Verification resolves the name written in the checksum to the path of the entity by descending
//! from the base folder **one segment at a time, matching against the name keys of the listing**
//! (it does not compose with `join_child`).
//!
//! # Do not follow links
//!
//! A line with an absolute path or `..` is refused by its spelling (`split_relative_entry`), but
//! even when the spelling is plain, if a middle or the last segment is a link (junction, symbolic
//! link, etc.) it can point outside the base folder. Both in the middle and at the end of the
//! resolution, when a link is hit it is not followed and the result is "Cannot resolve location"
//! (#2634). The decision uses `DirEntry::is_link` (a reparse whose content can be read
//! transparently, such as deduplication, is read as an entity).
//!
//! # Creation only on an FS that can guarantee an exclusive create
//!
//! Creation is limited to FSs for which `WritableFileSystem::supports_exclusive_create` is true
//! (FSs that can create without changing an existing item — local, SFTP, WebDAV, S3, OneDrive /
//! SharePoint, Box, Dropbox, Google Drive, Seafile. FTP is not possible).
//! The output is reserved with `create_file` just before writing, and only what could be reserved
//! is treated as one's own for cleanup — this holds only with a `create_file` that rejects an
//! existing item.

use super::file_op;
use super::jobs::{FileJob, JobContext, JobLane};
use crate::application::checksum_file::{
    ChecksumCreateMode, ChecksumCreateOutcome, ChecksumFormat, ChecksumSourceProblem,
    ChecksumSourceReport, ChecksumVerdict, ChecksumVerifyOutcome, ChecksumVerifyRow, EntryPath,
    MAX_CHECKSUM_FILE_BYTES, decode_checksum_bytes, format_document, parse_checksum_text,
    per_file_output_name, split_relative_entry,
};
use crate::application::file_hash::{HashAlgorithm, HashOutcome, HashTarget, hash_stream};
use crate::application::file_split::{DirEntry, DirIndex, cleanup, index_directory, writable};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use crate::domain::fs_boundary_path::is_plain_child_name;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The job that creates a checksum file.
///
/// The procedure is "check that all the output names are free → read all the files and compute →
/// write". **If any step fails, nothing is left behind**: if even one output name is taken, it
/// returns `AlreadyExists` without writing a single byte or computing anything; if even one input
/// cannot be read, it returns that error without writing anything; if it fails or is canceled in
/// the middle of writing, it deletes what it created. This is because a partial checksum file
/// becomes an artifact that "looks at only part while believing everything was verified".
pub struct CreateChecksumJob {
    pub items: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// The output folder (an FS boundary path).
    pub dest_dir: PathBuf,
    pub format: ChecksumFormat,
    pub mode: ChecksumCreateMode,
    /// Written only on success.
    pub outcome: Arc<Mutex<Option<ChecksumCreateOutcome>>>,
}

impl CreateChecksumJob {
    /// Decides the output file names. `Combined` has one; `PerFile` has one per input (in the same
    /// order as the inputs).
    fn output_names(&self) -> Result<Vec<String>, AppError> {
        let names: Vec<String> = match &self.mode {
            ChecksumCreateMode::Combined { name } => vec![name.clone()],
            ChecksumCreateMode::PerFile => self
                .items
                .iter()
                .map(|i| per_file_output_name(self.format, &i.name))
                .collect(),
        };
        // An output name must be **a single segment directly under the output folder** (`..\x` or
        // an absolute path points outside the output folder).
        if let Some(bad) = names.iter().find(|n| !is_plain_child_name(n)) {
            return Err(AppError::InvalidFileName(bad.clone().into()));
        }
        Ok(names)
    }

    /// Checks collisions among the output names and with the existing items in the output folder
    /// all together, **before starting to write**.
    fn ensure_names_free(&self, names: &[String]) -> Result<(), AppError> {
        // The rule is the one of the output folder (#3395): in a case-sensitive folder `A.sha256`
        // and `a.sha256` are two files, so neither the outputs among themselves nor an existing
        // item may be folded by the rule of the whole FS.
        let existing = index_directory(self.fs.as_ref(), &self.dest_dir)?;
        let mut seen: HashSet<String> = HashSet::new();
        for name in names {
            if !seen.insert(existing.key(name)) {
                return Err(AppError::AlreadyExists(name.clone()));
            }
        }
        for name in names {
            if existing.contains(name) {
                return Err(AppError::AlreadyExists(name.clone()));
            }
        }
        Ok(())
    }

    /// If any input has a name that cannot be represented in the chosen format
    /// ([`Unrepresentable`](crate::application::checksum_file::Unrepresentable)), refuses it before
    /// writing.
    ///
    /// `/` has no escape in any format, and verification splits on it as a separator, which makes a
    /// file created by oneself "Missing" (all formats). The following applies to SFV only.
    /// A line starting with `;` is skipped as a comment and **silently drops out** — creation and
    /// verification both succeed, and the user believes everything was checked (the "artifact that
    /// looks at only part" that the job's doc says it avoids). `\`, a line break and trailing
    /// whitespace make a file created by oneself impossible to verify by oneself ("Missing").
    /// A leading `;`, `\`, a line break and trailing whitespace do not occur in the GNU / BSD
    /// formats, because the line starts with hex and `\` and a line break can also be escaped (`/`
    /// does occur in GNU / BSD too).
    ///
    /// Call this before the check of the output names (`output_names`). When creating per file, if
    /// it failed first on the output name `a/b.txt.sha256`, it would report the output name rather
    /// than the input name, unlike when creating a combined file.
    fn ensure_names_representable(&self) -> Result<(), AppError> {
        // The entry point (`ChecksumController::open_create`) refuses first with a reason attached,
        // so this is the last line of defense.
        match crate::application::checksum_file::unrepresentable_name(
            self.format,
            self.items.iter().map(|i| i.name.as_str()),
        ) {
            Some((name, _)) => Err(AppError::InvalidFileName(name.to_string().into())),
            None => Ok(()),
        }
    }

    /// Reads all the inputs and returns `(display name, hex)` in input order. If even one fails, it
    /// returns that error.
    ///
    /// `processed` is the number of items whose computation has finished (the numerator of the
    /// progress; the same shape as `FileHashJob`).
    fn hash_all(
        &self,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        processed: &AtomicUsize,
    ) -> Result<Vec<(String, String)>, AppError> {
        let algorithm = self.format.algorithm();
        let mut done_bytes = 0u64;
        let mut entries = Vec::with_capacity(self.items.len());
        for item in &self.items {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            report(done_bytes, &item.name);
            let outcome = self
                .fs
                .open_read(&item.path)
                .and_then(|mut reader| {
                    hash_stream(
                        reader.as_mut(),
                        &[algorithm],
                        None,
                        Some(ctx.cancellation_token),
                        &|n| report(done_bytes + n, &item.name),
                    )
                })
                .inspect_err(|e| {
                    if !matches!(e, AppError::OperationCancelled) {
                        log::warn!("Failed to compute checksum: {}: {e}", item.path.display());
                    }
                })?;
            let hex = outcome
                .get(algorithm)
                .ok_or(AppError::Unsupported)?
                .to_string();
            done_bytes += outcome.bytes_hashed;
            entries.push((item.name.clone(), hex));
            processed.fetch_add(1, Ordering::Relaxed);
        }
        Ok(entries)
    }
}

impl FileJob for CreateChecksumJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_CHECKSUM
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let w_fs = writable(self.fs.as_ref())?;
        // Do not start on an FS that cannot create exclusively (the UI also refuses at the entry
        // point, but the job guards it on its own too). The "treat only what was reserved with
        // `create_file` as one's own" below presupposes this, and the `create_file` of an FS that
        // does not declare it can empty a file of someone else that appeared after the confirmation
        // and return success.
        if !w_fs.supports_exclusive_create() {
            return Err(AppError::Unsupported);
        }
        self.ensure_names_representable()?;
        let names = self.output_names()?;
        self.ensure_names_free(&names)?;

        let total_bytes: u64 = self.items.iter().map(|i| i.size).sum();
        let total_items = self.items.len();
        let outer = ctx.progress;
        let processed = AtomicUsize::new(0);
        let report = |bytes: u64, name: &str| {
            outer(ProgressInfo {
                total_items,
                processed_items: processed.load(Ordering::Relaxed),
                total_bytes,
                // The size from the list can be stale. If the numerator exceeds the total the bar
                // breaks.
                processed_bytes: bytes.min(total_bytes),
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            })
        };

        let entries = self.hash_all(ctx, &report, &processed)?;

        // Build the body for each output name. Combined has all the lines in selection order;
        // PerFile has one line each.
        let documents: Vec<(String, String)> = match &self.mode {
            ChecksumCreateMode::Combined { name } => {
                vec![(name.clone(), format_document(self.format, &entries))]
            }
            ChecksumCreateMode::PerFile => names
                .into_iter()
                .zip(entries)
                .map(|(name, entry)| (name, format_document(self.format, &[entry])))
                .collect(),
        };

        let mut written: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), AppError> {
            for (name, body) in &documents {
                if ctx.cancellation_token.load(Ordering::Relaxed) {
                    return Err(AppError::OperationCancelled);
                }
                // **Reserve the entity with `create_file` before writing** (regardless of the FS).
                // The check that the name is free (`ensure_names_free`) comes before the hash
                // computation of all the items, so while a large file is being read another
                // process or a sync client can create the same name. If only a path is built and
                // `open_write` is called, the local `File::create` silently truncates it, and on
                // failure `cleanup` permanently deletes someone else's file. An FS that reaches here
                // declares an exclusive create (`supports_exclusive_create` at the top), so if the
                // same name exists it becomes `AlreadyExists` and stops without touching anything
                // (Google Drive creates a different id with the same name, so it does not touch the
                // existing one, and the cleanup also deletes only the id that was returned).
                let target = w_fs.create_file(&self.dest_dir, name, None)?;
                // Push **only entities this job created**. Even if `open_write` fails, this one is
                // our own.
                written.push(target.clone());
                let mut writer = w_fs.open_write(&target, Some(body.len() as u64), None, None)?;
                writer.write_all(body.as_bytes()).map_err(AppError::Io)?;
                // On a cloud FS the completion of `flush` is the completion of the upload.
                writer.flush().map_err(AppError::from_io)?;
                drop(writer);
                report(total_bytes, name);
            }
            Ok(())
        })();

        match result {
            Ok(()) => {
                *self.outcome.lock().unwrap() = Some(ChecksumCreateOutcome { written });
                Ok(())
            }
            Err(e) => {
                cleanup(w_fs, &written);
                Err(e)
            }
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The artifact to create = the checksum file. When the name is not decided (an invalid
        // output name), declare it empty.
        let names = self.output_names().unwrap_or_default();
        let items = names.iter().map(|name| {
            let path = crate::domain::fs_boundary_path::join_child(&self.dest_dir, name);
            SubjectItem::of(name.clone(), &path)
        });
        Some(OperationSubjects::new(items, Some(&self.dest_dir)))
    }
}

/// The job that reads checksum files and verifies, in bulk, the files under the same folder.
///
/// It only reads, so it is in the `Concurrent` lane. **It never returns `Err` except for
/// cancellation** — a checksum file that cannot be opened and a file that cannot be read are
/// folded into the rows of the results / the report, and the other results are not thrown away.
pub struct VerifyChecksumJob {
    /// The chosen checksum files (in selection order). All of them are directly under `base_dir`.
    pub sources: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// The pane's current location (an FS boundary path). The base for the relative paths in the
    /// checksums.
    pub base_dir: PathBuf,
    /// The character encoding used to read a body that has neither a BOM nor valid UTF-8. The
    /// submitting side (the UI) decides it from the system's ANSI code page and passes it in (the
    /// application layer does not call `GetACP`).
    pub ansi: crate::application::preview::TextEncoding,
    pub outcome: Arc<Mutex<ChecksumVerifyOutcome>>,
}

/// The result of resolving a name.
enum Resolution {
    /// `name` is the display name from the listing (shown in the progress; because on an ID-based
    /// FS the end of the path is an id).
    Found {
        path: PathBuf,
        size: u64,
        name: String,
    },
    Missing,
    Ambiguous,
    /// A middle or the last segment is a link. Following it can lead outside the base folder.
    Link,
    Unreadable(crate::domain::error::ErrorDetail),
}

/// The intermediate state of a row. A row waiting for its hash is filled in after the resolution
/// of all the sources is done.
enum Slot {
    Done(ChecksumVerdict),
    Hash { path: PathBuf, expected: String },
}

struct PendingRow {
    source_name: String,
    line_no: usize,
    raw_path: String,
    algorithm: HashAlgorithm,
    slot: Slot,
}

/// From the candidates whose name keys match, picks the one item to compare against. Returns `None`
/// if it cannot be decided.
///
/// - Exactly one candidate that is **exactly the same** as the written name → that one (even if a
///   sibling that differs only in case exists).
/// - No exact match, and exactly one candidate → that one (a spelling that differs only in case).
/// - Anything else (two or more exact matches — the same name on Google Drive — or no exact match
///   and several candidates) → it cannot be decided. Taking the first would report a match or
///   mismatch against an unrelated entity (the same judgment as `file_split::join_files` stopping
///   on a serial number of the same name as ambiguous).
fn pick_candidate<'a>(candidates: &'a [DirEntry], segment: &str) -> Option<&'a DirEntry> {
    let mut exact = candidates.iter().filter(|c| c.name == segment);
    match (exact.next(), exact.next()) {
        (Some(only), None) => Some(only),
        (Some(_), Some(_)) => None,
        (None, _) => match candidates {
            [only] => Some(only),
            _ => None,
        },
    }
}

/// The listing per directory path (taken only once). A failure is held as wording.
type ListingCache = HashMap<PathBuf, Result<DirIndex, crate::domain::error::ErrorDetail>>;

/// Reads the content of a checksum file up to `limit` bytes. `Ok(Err(..))` is a problem with that
/// file; the outer `Err` is cancellation (an abort of the whole job).
fn read_checksum_source(
    fs: &dyn FileSystem,
    path: &Path,
    limit: u64,
) -> Result<Result<Vec<u8>, ChecksumSourceProblem>, AppError> {
    let mut reader = match fs.open_read(path) {
        Ok(r) => r,
        Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
        Err(e) => return Ok(Err(ChecksumSourceProblem::ReadFailed(e.as_detail()))),
    };
    let mut bytes = Vec::new();
    // Read up to the limit + 1 byte, to tell whether it was exceeded.
    if let Err(e) = reader.by_ref().take(limit + 1).read_to_end(&mut bytes) {
        return Ok(Err(ChecksumSourceProblem::ReadFailed(
            AppError::from_io(e).as_detail(),
        )));
    }
    if bytes.len() as u64 > limit {
        return Ok(Err(ChecksumSourceProblem::TooLarge));
    }
    Ok(Ok(bytes))
}

impl VerifyChecksumJob {
    /// Returns the listing of `dir` (taking it if it is not cached).
    fn listing<'a>(
        &self,
        cache: &'a mut ListingCache,
        dir: &Path,
    ) -> &'a Result<DirIndex, crate::domain::error::ErrorDetail> {
        cache
            .entry(dir.to_path_buf())
            .or_insert_with(|| index_directory(self.fs.as_ref(), dir).map_err(|e| e.as_detail()))
    }

    /// Resolves the segments of a relative path by descending from the base folder one at a time,
    /// matching against the name keys of the listing.
    fn resolve(&self, cache: &mut ListingCache, segments: &[String]) -> Resolution {
        let mut dir = self.base_dir.clone();
        for (i, segment) in segments.iter().enumerate() {
            let index = match self.listing(cache, &dir) {
                Ok(index) => index,
                Err(message) => return Resolution::Unreadable(message.clone()),
            };
            let Some(candidates) = index.get(segment) else {
                return Resolution::Missing;
            };
            let Some(entry) = pick_candidate(candidates, segment) else {
                return Resolution::Ambiguous;
            };
            if entry.is_link {
                return Resolution::Link;
            }
            let last = i + 1 == segments.len();
            match (last, entry.is_file) {
                (true, true) => {
                    return Resolution::Found {
                        path: entry.path.clone(),
                        size: entry.size,
                        name: entry.name.clone(),
                    };
                }
                // The last is a folder, or a middle one is a file.
                (true, false) | (false, true) => return Resolution::Missing,
                (false, false) => dir = entry.path.clone(),
            }
        }
        Resolution::Missing
    }

    /// Reads one checksum file and resolves it line by line.
    fn resolve_source(
        &self,
        source: &HashTarget,
        cache: &mut ListingCache,
        ctx: &JobContext,
        rows: &mut Vec<PendingRow>,
        sizes: &mut HashMap<PathBuf, (u64, String)>,
    ) -> Result<ChecksumSourceReport, AppError> {
        let mut report = ChecksumSourceReport {
            source_name: source.name.clone(),
            entries: 0,
            unreadable_lines: 0,
            problem: None,
        };
        let bytes =
            match read_checksum_source(self.fs.as_ref(), &source.path, MAX_CHECKSUM_FILE_BYTES)? {
                Ok(bytes) => bytes,
                Err(problem) => {
                    if let ChecksumSourceProblem::ReadFailed(message) = &problem {
                        log::warn!(
                            "Cannot read checksum file: {}: {message}",
                            source.path.display()
                        );
                    }
                    report.problem = Some(problem);
                    return Ok(report);
                }
            };

        let text = decode_checksum_bytes(&bytes, self.ansi);
        let sfv = Path::new(&source.name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sfv"));
        let mut parsed = parse_checksum_text(&text, sfv);
        // Even if the extension is not `.sfv`, if not a single line can be read as GNU / BSD but it
        // can be read as SFV, treat it as SFV. The name field of the create dialog is free input,
        // and an SFV can be written out under the name `checksums.txt` — which would make a file
        // created by oneself unreadable (the opposite direction is not tried: if the content of a
        // `.sfv` is in the GNU format, it is not a wrong extension but something else).
        if !sfv && parsed.entries.is_empty() {
            let as_sfv = parse_checksum_text(&text, true);
            if !as_sfv.entries.is_empty() {
                parsed = as_sfv;
            }
        }
        report.entries = parsed.entries.len();
        report.unreadable_lines = parsed.unreadable_lines;
        if parsed.entries.is_empty() {
            report.problem = Some(ChecksumSourceProblem::NoEntries);
            return Ok(report);
        }

        for entry in parsed.entries {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let slot = match split_relative_entry(&entry.raw_path, entry.backslash_in_name) {
                EntryPath::Unresolvable => Slot::Done(ChecksumVerdict::Unresolvable),
                EntryPath::Relative(segments) => match self.resolve(cache, &segments) {
                    Resolution::Found { path, size, name } => {
                        sizes.entry(path.clone()).or_insert((size, name));
                        Slot::Hash {
                            path,
                            expected: entry.expected_hex,
                        }
                    }
                    Resolution::Missing => Slot::Done(ChecksumVerdict::Missing),
                    Resolution::Ambiguous => Slot::Done(ChecksumVerdict::Ambiguous),
                    Resolution::Link => Slot::Done(ChecksumVerdict::Unresolvable),
                    Resolution::Unreadable(message) => {
                        Slot::Done(ChecksumVerdict::Unreadable(Some(message)))
                    }
                },
            };
            rows.push(PendingRow {
                source_name: source.name.clone(),
                line_no: entry.line_no,
                raw_path: entry.raw_path,
                algorithm: entry.algorithm,
                slot,
            });
        }
        Ok(report)
    }
}

impl FileJob for VerifyChecksumJob {
    fn op_type(&self) -> usize {
        file_op::VERIFY_CHECKSUMS
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // 1. Read and resolve all the sources.
        let mut cache = ListingCache::new();
        let mut pending: Vec<PendingRow> = Vec::new();
        let mut sizes: HashMap<PathBuf, (u64, String)> = HashMap::new();
        let mut reports = Vec::with_capacity(self.sources.len());
        for source in &self.sources {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            reports.push(self.resolve_source(source, &mut cache, ctx, &mut pending, &mut sizes)?);
        }

        // 2. Read each resolved file **only once per path**. The needed algorithms are bundled into
        // one pass.
        let mut order: Vec<PathBuf> = Vec::new();
        let mut needed: HashMap<PathBuf, Vec<HashAlgorithm>> = HashMap::new();
        for row in &pending {
            if let Slot::Hash { path, .. } = &row.slot {
                let algorithms = needed.entry(path.clone()).or_insert_with(|| {
                    order.push(path.clone());
                    Vec::new()
                });
                if !algorithms.contains(&row.algorithm) {
                    algorithms.push(row.algorithm);
                }
            }
        }

        let total_bytes: u64 = order.iter().map(|p| sizes[p].0).sum();
        let total_items = order.len();
        let outer = ctx.progress;
        let report = |bytes: u64, name: &str, done_items: usize| {
            outer(ProgressInfo {
                total_items,
                processed_items: done_items,
                total_bytes,
                processed_bytes: bytes.min(total_bytes),
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            })
        };

        let mut hashed: HashMap<PathBuf, Result<HashOutcome, crate::domain::error::ErrorDetail>> =
            HashMap::new();
        let mut done_bytes = 0u64;
        for (index, path) in order.iter().enumerate() {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let name = sizes[path].1.as_str();
            report(done_bytes, name, index);
            let result = self.fs.open_read(path).and_then(|mut reader| {
                hash_stream(
                    reader.as_mut(),
                    &needed[path],
                    None,
                    Some(ctx.cancellation_token),
                    &|n| report(done_bytes + n, name, index),
                )
            });
            match result {
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    log::warn!(
                        "Cannot read for checksum verification: {}: {e}",
                        path.display()
                    );
                    hashed.insert(path.clone(), Err(e.as_detail()));
                }
                Ok(outcome) => {
                    done_bytes += sizes[path].0;
                    hashed.insert(path.clone(), Ok(outcome));
                }
            }
        }
        report(total_bytes, "", total_items);

        // 3. Settle the rows, keeping source order and line-number order.
        let rows = pending
            .into_iter()
            .map(|row| {
                let verdict = match row.slot {
                    Slot::Done(verdict) => verdict,
                    Slot::Hash { path, expected } => match &hashed[&path] {
                        Err(message) => ChecksumVerdict::Unreadable(Some(message.clone())),
                        Ok(outcome) => match outcome.get(row.algorithm) {
                            Some(actual) if actual == expected => ChecksumVerdict::Match,
                            Some(_) => ChecksumVerdict::Mismatch,
                            None => ChecksumVerdict::Unreadable(None),
                        },
                    },
                };
                ChecksumVerifyRow {
                    source_name: row.source_name,
                    line_no: row.line_no,
                    raw_path: row.raw_path,
                    algorithm: row.algorithm,
                    verdict,
                }
            })
            .collect();
        *self.outcome.lock().unwrap() = ChecksumVerifyOutcome {
            rows,
            sources: reports,
        };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}
