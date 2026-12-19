//! Splitting and joining of files (#868).
//!
//! It deals only with [`FileSystem::open_read`] and [`WritableFileSystem::open_write`], and does
//! not care which FS the stream came from. The reason it is not added as a capability of the FS
//! like compression (`CompressibleFileSystem`) is that splitting and joining are **pure byte
//! operations that have no format**, and any FS that has these two (local, cloud, connection type)
//! can share one implementation. The shape seen from the job side is the same as the streaming copy
//! of `job_manager` (`cross_fs_copy_items`).
//!
//! ## Convention ([`split_size`] is the single source)
//!
//! A part name is **the original real name + `.001`** (`report.pdf` → `report.pdf.001`). The
//! extension is not dropped, so joining restores the original name losslessly just by stripping
//! `.NNN`.
//!
//! ## If it fails midway, nothing is left
//!
//! Both splitting and joining **delete what they made when they leave by an error or
//! cancellation**. A half-finished `.001` can become the input of the joining side as "a sequence
//! that is not complete", and a joined result that stopped midway is itself a file with missing
//! content. The original file is not touched, so nothing is lost by deleting.
//!
//! [`FileSystem::open_read`]: crate::domain::file_system::FileSystem::open_read
//! [`WritableFileSystem::open_write`]: crate::domain::file_system::WritableFileSystem::open_write
//! [`split_size`]: crate::domain::split_size

use crate::application::source_spool::{spool_into, spool_source};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    ByteProgressScope, FileSystem, FileType, NameEquivalence, ProgressInfo, WritableFileSystem,
    collect_directory,
};
use crate::domain::fs_boundary_path::{is_plain_child_name, join_child};
use crate::domain::split_size::{MAX_PARTS, parse_part_name, part_name};
use crate::infrastructure::path_identity;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The number of bytes carried by one `read` / `write`.
///
/// It is taken larger than the streaming copy (8 KiB) because splitting and joining just stream one
/// file from end to end, and there are no per-chunk decisions that would increase (conflict
/// confirmation, switching of items). 64 KiB is aligned with the hash computation (`file_hash`), a
/// compromise between the responsiveness of cancellation and the read/write efficiency.
const CHUNK_SIZE: usize = 64 * 1024;

/// The type of the progress callback (the same form as each operation of `FileSystem`).
type ProgressFn<'a> = Option<&'a (dyn Fn(ProgressInfo) + Send + Sync)>;

/// Only the part that splitting and joining use of one enumerated item.
pub(crate) struct DirEntry {
    /// The display name of the enumeration. Used to choose the exact match when there are multiple
    /// same-name keys.
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) size: u64,
    pub(crate) is_file: bool,
    /// Whether it is a link (a symbolic link, a junction, or another opaque reparse point).
    /// Splitting and joining do not look at it. The checksum verification uses it so as not to
    /// trace outside the reference folder (#2634).
    ///
    /// It looks at both the attribute bits and the domain kind. SFTP / FTP return a link as
    /// `FileType::Symlink` + `attributes = 0`, so the attributes alone would let it pass (the same
    /// rule as the scan of duplicate search). Not limited to name surrogates (junctions, symbolic
    /// links), it also includes reparse points whose content cannot be read transparently (HSM,
    /// DFS, AppExecLink, etc.) — the same range that other scans treat as "do not trace". A tag
    /// whose content can be read transparently (deduplication etc.) is a real entity, so it is not
    /// treated as a link (#2402).
    pub(crate) is_link: bool,
}

/// `true` if canceled. Always `false` when there is no token.
fn is_cancelled(token: Option<&AtomicBool>) -> bool {
    token.is_some_and(|t| t.load(Ordering::Relaxed))
}

/// Deletes files that were already made (best-effort, for cleanup only).
///
/// For an FS that declares permanent deletion (local, etc.), it does not go through the recycle
/// bin. It only clears **a half-finished intermediate that was just made**, so putting it in the
/// user's recycle bin has no point of restoring it, and rather things "the user does not remember
/// deleting" would pile up. For an FS that does not declare it, it falls to normal deletion.
///
/// A failure here is swallowed. The caller is already on its way to returning another error (or a
/// cancellation), and replacing it with a cleanup failure would erase the cause.
pub(crate) fn cleanup(w_fs: &dyn WritableFileSystem, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let result = if w_fs.supports_permanent_delete() {
        w_fs.delete_items_permanently(paths, None, None, None, None)
    } else {
        w_fs.delete_items(paths, None, None, None, None).map(|_| ())
    };
    if let Err(e) = result {
        log::warn!(
            "Failed to clean up the half-made output ({} items): {e}",
            paths.len()
        );
    }
}

/// The items directly under one folder, as a table "name key → [`DirEntry`]" together with the name
/// rule of that folder.
///
/// The rule is decided **per folder** ([`FileSystem::name_equivalence_in`], #3395): on NTFS a folder
/// can be case-sensitive, and there `A.bin.001` and `a.bin.001` are two different files. A rule of
/// the whole FS would see them as one and refuse a split that is safe, or mix the parts of two
/// different sequences in a join. Every comparison of a name against the folder goes through
/// [`DirIndex::key`], so the table and the lookups can never disagree on the rule.
pub(crate) struct DirIndex {
    rule: NameEquivalence,
    entries: HashMap<String, Vec<DirEntry>>,
}

impl DirIndex {
    /// The key under which `name` is looked up in this folder. Two names with the same key are one
    /// name here.
    ///
    /// Here a pair that is missed is overwritten, so on an ordinary Windows folder Windows decides
    /// ([`path_identity::ordinal_key`]) instead of `to_lowercase` (which folds `K` U+212A into `k`,
    /// although Windows keeps them apart). The same shape as `collision_key` of the transfer.
    pub(crate) fn key(&self, name: &str) -> String {
        match self.rule {
            NameEquivalence::IgnoreCaseAsWindows => path_identity::ordinal_key(name),
            rule => rule.name_key(name),
        }
    }

    /// The items that are the same name as `name` in this folder.
    pub(crate) fn get(&self, name: &str) -> Option<&Vec<DirEntry>> {
        self.entries.get(&self.key(name))
    }

    /// Whether an item with the same name as `name` exists in this folder.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(&self.key(name))
    }

    /// The keys of the enumerated items, one per name of this folder.
    fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

/// Turns the items directly under `dir` into a [`DirIndex`].
///
/// The reason it does not settle with [`exists`](FileSystem::exists) on a composed path is that on
/// a flat-id FS (`gdrive://{id}` / `box://{id}`), `{dir}/{name}` does not become a valid id and
/// **always answers that it does not exist** (the same kind as #774). With one enumeration, round
/// trips do not increase even on an FS with hierarchical paths.
///
/// The key is folded by the name rule of **this folder** ([`NameEquivalence`], decided after the
/// listing is collected so that the names can serve as evidence for a share whose attribute cannot
/// be read). If `A.TXT.001` and `a.txt.001` were seen as different in an ordinary Windows folder, it
/// would slip past the detection of existing parts and overwrite; in a case-sensitive folder they
/// are different files and must not be merged (#3395).
///
/// Folders are also included. The conflict decision of names is not limited to files, and
/// conversely **the input of joining must be narrowed to files only** (if a folder named
/// `report.pdf.002` were regarded as a part, it would be silently skipped as an item of size 0, and
/// a file with missing content would be made).
///
/// **Items with the same name are all kept without folding.** Google Drive can put multiple items
/// with **exactly the same name** in the same folder (#466 / #774). If squashed into one, when
/// there are two `report.pdf.001`, only one of them would be read depending on the enumeration
/// order, and a "broken output that looks like it succeeded" with parts of different splits mixed
/// would be made (#868 review P1). The count is checked by the caller so as not to proceed while
/// ambiguous.
pub(crate) fn index_directory(fs: &dyn FileSystem, dir: &Path) -> Result<DirIndex, AppError> {
    let listing: Vec<_> = collect_directory(fs, dir)?
        .into_iter()
        .filter(|item| item.file_type != FileType::ParentDir)
        .collect();
    let names: Vec<&str> = listing.iter().map(|item| item.name.as_str()).collect();
    let rule = fs.name_equivalence_in(dir, &names);
    let mut index = DirIndex {
        rule,
        entries: HashMap::new(),
    };
    for item in listing {
        let is_link = item.file_type == FileType::Symlink || item.is_opaque_reparse_point();
        let key = index.key(&item.name);
        index.entries.entry(key).or_default().push(DirEntry {
            is_link,
            name: item.name,
            path: item.path,
            size: item.size,
            // Decide by "not a directory", not by "is a file". An archive
            // ([`FileType::Archive`]) or a symlink is also an entity whose content can be read,
            // and narrowing to `File` only would miss a part like `report.zip.001`.
            is_file: !item.file_type.is_dir(),
        });
    }
    Ok(index)
}

/// Prepares the handle of the write destination.
///
/// An id-based FS (Google Drive) cannot get an id unless the entity is created before writing, so
/// it uses the return value of [`create_file`](WritableFileSystem::create_file). An FS with
/// hierarchical paths passes the path built by [`join_child`] as it is (`dest_dir.join(name)`
/// inserts `\` on Windows and breaks the convention for a URL / a server absolute path / an id
/// chain. The same kind as #1086).
fn prepare_target(
    w_fs: &dyn WritableFileSystem,
    dest_dir: &Path,
    name: &str,
) -> Result<PathBuf, AppError> {
    if w_fs.requires_create_before_write() {
        w_fs.create_file(dest_dir, name, None)
    } else {
        Ok(join_child(dest_dir, name))
    }
}

/// The write capability of this FS. An FS that does not have it (inside an archive, etc.) is
/// rejected here.
pub(crate) fn writable(fs: &dyn FileSystem) -> Result<&dyn WritableFileSystem, AppError> {
    fs.as_writable().ok_or(AppError::Unsupported)
}

/// Splits `src` into pieces of `part_size` bytes and writes them out to `dest_dir`.
///
/// `base_name` is the base name of the output parts, and `base_name.001`, `base_name.002`, … are
/// made. `total_bytes` is the denominator of the progress (the size of the original file), and the
/// actual writing is done **to the end of the stream**. Even if the denominator differs from the
/// real size, no content is lost. `size_display` is the spelling of the size that the user
/// specified, and is inserted as is into the error text when there are too many parts.
///
/// For an FS that cannot write unless the read of the source is closed (WPD. #2800), the source is
/// first read through into a temporary file, and the confirmation of the number of parts and names
/// is redone with **the real length after reading through** (the size of the list may be old or 0).
/// The progress denominator then is "length × 2" (`total_bytes` × 2 while reading through, real
/// length × 2 while writing).
///
/// The return value is the paths of the parts made (in sequence order).
///
/// If there are existing parts, it returns [`AppError::AlreadyExists`] **without writing a single
/// byte**. Overwriting would make "a sequence in which the leftovers of the previous split and this
/// time's parts are mixed", and joining it would give a broken file.
#[allow(clippy::too_many_arguments)]
pub fn split_file(
    fs: &dyn FileSystem,
    src: &Path,
    base_name: &str,
    dest_dir: &Path,
    total_bytes: u64,
    part_size: u64,
    size_display: &str,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<PathBuf>, AppError> {
    let w_fs = writable(fs)?;
    // The output name must be **one segment directly under the current**. `join_child` only
    // concatenates the spelling it is given as is, so if `..\important` or `C:\Windows\x` were let
    // through it would point outside the current, and an existing file would be truncated without
    // being detected by the check below, "is there no same name in the same folder" (#868 review
    // P1).
    if !is_plain_child_name(base_name) {
        return Err(AppError::InvalidFileName(base_name.to_string().into()));
    }
    if part_size == 0 {
        return Err(AppError::SplitTooManyParts(size_display.to_string()));
    }

    // Even an empty file makes one (`.001` is 0 bytes). Joining it returns an empty file as the
    // original.
    let expected_parts = total_bytes.div_ceil(part_size).max(1);
    if expected_parts > MAX_PARTS {
        return Err(AppError::SplitTooManyParts(size_display.to_string()));
    }

    let existing = index_directory(fs, dest_dir)?;
    let taken = |name: &str| existing.contains(name);

    // Before starting to write, confirm **all at once** that the names to be made are free. If
    // confirmed one by one while proceeding, by the time a collision is noticed midway the parts
    // have already been made.
    for index in 1..=expected_parts {
        let name = part_name(base_name, index);
        if taken(&name) {
            return Err(AppError::AlreadyExists(name));
        }
    }

    // An **FS that cannot write unless the read of the source is closed** (WPD. #2800) reads the
    // source through into a temporary file and closes the read before making any part. Splitting
    // always reads and writes within the same FS, so there is no need to ask where the destination
    // is (the transfer of #2796 also checks whether it is the same instance).
    let mut created: Vec<PathBuf> = Vec::new();
    let result = if w_fs.needs_source_closed_before_write() {
        let (mut file, len) = spool_split_source(
            fs,
            src,
            base_name,
            total_bytes,
            expected_parts,
            progress,
            cancel,
        )?;
        // The size of the list may be old or 0 (a device that does not return `WPD_OBJECT_SIZE`).
        // Count the number of parts again with the real length, and confirm the names of the
        // increased parts at once as well (before starting to write, for the same reason as above).
        let expected_parts = len.div_ceil(part_size).max(1);
        if expected_parts > MAX_PARTS {
            return Err(AppError::SplitTooManyParts(size_display.to_string()));
        }
        for index in 1..=expected_parts {
            let name = part_name(base_name, index);
            if taken(&name) {
                return Err(AppError::AlreadyExists(name));
            }
        }
        split_stream(
            &mut file,
            w_fs,
            base_name,
            dest_dir,
            SplitBytes {
                progress_total: len.saturating_mul(2),
                progress_offset: len,
                exact_len: Some(len),
            },
            part_size,
            expected_parts,
            size_display,
            &taken,
            progress,
            cancel,
            &mut created,
        )
    } else {
        // The reader is dropped in this block. The cleanup (`cleanup`) is run after the read is
        // closed.
        let mut reader = fs.open_read(src)?;
        split_stream(
            &mut *reader,
            w_fs,
            base_name,
            dest_dir,
            SplitBytes {
                progress_total: total_bytes,
                progress_offset: 0,
                exact_len: None,
            },
            part_size,
            expected_parts,
            size_display,
            &taken,
            progress,
            cancel,
            &mut created,
        )
    };

    match result {
        Ok(()) => Ok(created),
        Err(e) => {
            cleanup(w_fs, &created);
            Err(e)
        }
    }
}

/// Reads the source of a split through into a temporary file and returns `(file, real length)`
/// rewound to the start (#2800).
///
/// The progress is made monotonic in one bar (the same form as the transfer of #2796): the
/// denominator is "length × 2", the reading through is the first half, and the writing of the parts
/// is the second half ([`SplitBytes::progress_offset`]). Before reading through, the real length is
/// unknown, so it is shown with twice the size of the list (`total_bytes`). On a device where the
/// list answers 0, the bar does not move during the reading through and advances to the half when
/// the writing begins. The total count (the number of parts) also changes from the estimate from
/// the list to the value recounted with the real length — accepted because there is no means of
/// knowing the real length before reading (the same as the transfer #2796 within the same device).
fn spool_split_source(
    fs: &dyn FileSystem,
    src: &Path,
    base_name: &str,
    total_bytes: u64,
    expected_parts: u64,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<(std::fs::File, u64), AppError> {
    let mut reader = fs.open_read(src)?;
    spool_source(&mut *reader, &|| is_cancelled(cancel), &mut |read| {
        if let Some(progress) = progress {
            progress(ProgressInfo {
                total_items: expected_parts as usize,
                processed_items: 0,
                total_bytes: total_bytes.saturating_mul(2),
                processed_bytes: read,
                current_item_name: base_name.to_string(),
                byte_scope: ByteProgressScope::Job,
            });
        }
    })
}

/// The byte accounting of [`split_stream`].
struct SplitBytes {
    /// The progress denominator.
    progress_total: u64,
    /// The amount added to the number of written bytes and shown in the progress (the part read
    /// through).
    progress_offset: u64,
    /// If the real length of the source is known (read through), that value. Used to declare to
    /// `open_write` of each part **the length actually written**. WPD does not finalize if it
    /// writes less than declared (the part of the last fraction). If unknown, `part_size` is
    /// declared.
    exact_len: Option<u64>,
}

/// The body of [`split_file`] (the read/write loop). The parts made are piled into `created` so
/// that the caller can clean up even on failure.
#[allow(clippy::too_many_arguments)]
fn split_stream(
    reader: &mut dyn Read,
    w_fs: &dyn WritableFileSystem,
    base_name: &str,
    dest_dir: &Path,
    bytes: SplitBytes,
    part_size: u64,
    expected_parts: u64,
    size_display: &str,
    taken: &dyn Fn(&str) -> bool,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
    created: &mut Vec<PathBuf>,
) -> Result<(), AppError> {
    let report = |done: usize, written: u64, name: &str| {
        if let Some(progress) = progress {
            progress(ProgressInfo {
                total_items: expected_parts as usize,
                processed_items: done,
                total_bytes: bytes.progress_total,
                processed_bytes: bytes.progress_offset + written,
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            });
        }
    };

    let mut buffer = vec![0u8; CHUNK_SIZE];
    // `buffer[carry..filled]` is the part "already read but not yet written". The part boundary
    // does not align with the read unit, so the overflow is carried over to the head of the next
    // part.
    let mut carry = 0usize;
    let mut filled = 0usize;
    let mut eof = false;
    let mut written_total: u64 = 0;
    let mut index: u64 = 0;

    loop {
        // At least 1 byte is needed to open the next part. The exception is only an empty file,
        // which makes one 0-byte `.001` (if it were not made, there would be nothing to restore by
        // joining).
        if carry == filled && !eof {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            filled = reader.read(&mut buffer).map_err(AppError::Io)?;
            carry = 0;
            eof = filled == 0;
        }
        if carry == filled && eof && index > 0 {
            break;
        }

        index += 1;
        // The limit is checked not only by the estimate (`expected_parts`) but also by **the number
        // actually made**. The denominator is the size the list has, so if the file grew between
        // the enumeration and the split, it would keep making beyond the estimate. Without this,
        // the limit would pass through in that situation.
        if index > MAX_PARTS {
            return Err(AppError::SplitTooManyParts(size_display.to_string()));
        }
        let name = part_name(base_name, index);
        // If the real size exceeds `total_bytes`, names outside the range of the pre-check appear.
        // Confirm them just before writing.
        if taken(&name) {
            return Err(AppError::AlreadyExists(name));
        }
        let target = prepare_target(w_fs, dest_dir, &name)?;
        // What is piled into the cleanup targets is **only the names for which it made the entity
        // itself**: at the time of creation for an FS that creates first, otherwise at the time
        // `open_write` passed. If even names for which `open_write` was refused were piled,
        // `cleanup` would delete a same name that someone else placed after the enumeration (#2800
        // self-review). A race where a same name already existed after `open_write` passed (a race
        // with the enumeration) is not guarded — the writing itself overwrites.
        if w_fs.requires_create_before_write() {
            created.push(target.clone());
        }
        let hint = match bytes.exact_len {
            Some(len) => part_size.min(len.saturating_sub(written_total)),
            None => part_size,
        };
        let mut writer = w_fs.open_write(&target, Some(hint), None, None)?;
        if !w_fs.requires_create_before_write() {
            created.push(target.clone());
        }
        report(created.len() - 1, written_total, &name);
        let mut part_written: u64 = 0;
        while part_written < part_size {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            if carry == filled {
                if eof {
                    break;
                }
                filled = reader.read(&mut buffer).map_err(AppError::Io)?;
                carry = 0;
                if filled == 0 {
                    eof = true;
                    break;
                }
            }
            let room = (part_size - part_written) as usize;
            let take = room.min(filled - carry);
            writer
                .write_all(&buffer[carry..carry + take])
                .map_err(AppError::Io)?;
            carry += take;
            part_written += take as u64;
            written_total += take as u64;
            report(created.len() - 1, written_total, &name);
        }
        // On a cloud FS, the completion of `flush` is the completion of the upload. If it proceeds
        // to the next part without waiting here, the progress "completed up to the n-th" runs ahead
        // of reality.
        writer.flush().map_err(AppError::from_io)?;
        report(created.len(), written_total, &name);

        if eof && carry == filled {
            break;
        }
    }

    Ok(())
}

/// Joins the sequence that has the same base name as `selected_part` into one file and writes it
/// out to `dest_dir`.
///
/// `selected_part` is the real name of the selected part (a middle part like `report.pdf.002` is
/// fine. Joining always goes from `.001`). `out_name` is the output file name, normally the
/// original name with `.NNN` stripped.
///
/// Paths are **all taken from the enumeration of `dest_dir`**. The path of the selected item is not
/// carried around because the path the enumeration returns points at the entity on any FS (the real
/// id on a flat-id cloud), so that one is always correct.
///
/// **If they are not complete from `.001` to the maximum number, not a single byte is written**
/// ([`AppError::SplitPartsMissing`]). If it were cut off at the missing place, a file whose content
/// stops midway would be made without even an error.
pub fn join_files(
    fs: &dyn FileSystem,
    selected_part: &str,
    dest_dir: &Path,
    out_name: &str,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<PathBuf, AppError> {
    let w_fs = writable(fs)?;
    let (base, _) = parse_part_name(selected_part)
        .ok_or_else(|| AppError::InvalidFileName(selected_part.to_string().into()))?;
    // The output name is limited to one segment directly under the current (the same reason as the
    // split side. #868 review P1).
    if !is_plain_child_name(out_name) {
        return Err(AppError::InvalidFileName(out_name.to_string().into()));
    }

    let entries = index_directory(fs, dest_dir)?;
    let base_key = entries.key(base);

    // Find the **maximum number** of the parts that have the same base name. If it stops at "until
    // it is no longer found", a sequence with a missing middle is mistaken for "that is all there
    // is", and a file quietly truncated is made.
    //
    // Here it is not checked whether it is a file. If it were rejected on the side that counts
    // numbers, when there is a folder with the same name as a part that number would not exist at
    // all, and in the end it would be mistaken for "that is all there is" and truncated. An entity
    // that cannot be read is treated as a missing number in the matching below.
    //
    // The keys are parsed, not the real names, so that the count sees the same parts as the
    // lookup below: on Box `archive.bin.002` followed by a combining mark is found as part 2 by
    // its key, while its real name does not parse, and the output would end at part 1 (#3395
    // review). No rule folds the digits or the dot, and each rule folds a name one character at a
    // time, so the base of a parsed key is the key of the base.
    let max_index = entries
        .keys()
        .filter_map(parse_part_name)
        .filter(|(b, _)| *b == base_key)
        .map(|(_, i)| i)
        .max()
        .unwrap_or(1);

    // The scan range is decided from the enumerated names. The upper limit of the numbers is held
    // by `parse_part_name` ([`MAX_PARTS`]), so a huge range is never iterated here. No
    // pre-allocation — there is no need to decide the amount from a value that came from outside
    // (#868 review P2).
    let mut parts: Vec<(PathBuf, u64)> = Vec::new();
    for index in 1..=max_index {
        let name = part_name(base, index);
        match entries.get(&name) {
            // When there are multiple with the same name, **it cannot be decided which to read**
            // (Google Drive allows the same name to coexist). If one is chosen by the enumeration
            // order, a broken output with parts of different splits mixed is completed as a
            // "success" (#868 review P1).
            Some(found) if found.len() > 1 => {
                return Err(AppError::SplitPartsAmbiguous(name));
            }
            Some(found) if found.first().is_some_and(|e| e.is_file) => {
                let entry = &found[0];
                parts.push((entry.path.clone(), entry.size));
            }
            _ => return Err(AppError::SplitPartsMissing(name)),
        }
    }

    if entries.contains(out_name) {
        return Err(AppError::AlreadyExists(out_name.to_string()));
    }

    let total_bytes: u64 = parts.iter().map(|(_, size)| *size).sum();
    let target = prepare_target(w_fs, dest_dir, out_name)?;

    // Deleting the output on failure is done **only when it made the entity itself** (an FS that
    // creates first, or after `open_write` passed). The reading-through route does not open the
    // output until it has read all the parts, so in the meantime (a few minutes depending on the
    // speed and size of the device) someone else may place the same name and `open_write` may be
    // refused, and an unconditional cleanup would permanently delete it (#2800 self-review). A race
    // after `open_write` passed (overwriting an existing one) is not guarded.
    let mut touched = w_fs.requires_create_before_write();
    let result = join_stream(
        fs,
        w_fs,
        &parts,
        &target,
        out_name,
        total_bytes,
        progress,
        cancel,
        &mut touched,
    );

    match result {
        Ok(()) => Ok(target),
        Err(e) => {
            if touched {
                cleanup(w_fs, std::slice::from_ref(&target));
            }
            Err(e)
        }
    }
}

/// The body of [`join_files`] (the read/write loop).
///
/// For an **FS that cannot write unless the read of the source is closed** (WPD. #2800), before
/// opening the write of the output, all the parts are read through in order into one temporary file
/// ([`join_spooled`]). Otherwise the parts are streamed to the output while being read.
#[allow(clippy::too_many_arguments)]
fn join_stream(
    fs: &dyn FileSystem,
    w_fs: &dyn WritableFileSystem,
    parts: &[(PathBuf, u64)],
    target: &Path,
    out_name: &str,
    total_bytes: u64,
    progress: ProgressFn<'_>,
    cancel: Option<&AtomicBool>,
    touched: &mut bool,
) -> Result<(), AppError> {
    let report = |done: usize, processed: u64, total: u64| {
        if let Some(progress) = progress {
            progress(ProgressInfo {
                total_items: parts.len(),
                processed_items: done,
                total_bytes: total,
                processed_bytes: processed,
                current_item_name: out_name.to_string(),
                byte_scope: ByteProgressScope::Job,
            });
        }
    };

    if w_fs.needs_source_closed_before_write() {
        return join_spooled(
            fs,
            w_fs,
            parts,
            target,
            total_bytes,
            &report,
            cancel,
            touched,
        );
    }

    let mut writer = w_fs.open_write(target, Some(total_bytes), None, None)?;
    *touched = true;
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut written: u64 = 0;

    for (done, (path, _)) in parts.iter().enumerate() {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        report(done, written, total_bytes);

        let mut reader = fs.open_read(path)?;
        loop {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let filled = reader.read(&mut buffer).map_err(AppError::Io)?;
            if filled == 0 {
                break;
            }
            writer.write_all(&buffer[..filled]).map_err(AppError::Io)?;
            written += filled as u64;
            report(done, written, total_bytes);
        }
    }

    // On a cloud FS the upload completes here. The progress of completion is sent after that.
    writer.flush().map_err(AppError::from_io)?;
    report(parts.len(), written, total_bytes);
    Ok(())
}

/// A join that reads all the parts through into a temporary file and then writes the output
/// (#2800).
///
/// The parts are opened and read through one at a time, and the next is opened after closing
/// (requests to the device go one at a time). The temporary file is not separated per part but
/// appended into one — there can be up to [`MAX_PARTS`] parts. The size declared to the output is
/// the real length read through (the size of the list may be old or 0. WPD does not finalize if the
/// declared and the written lengths differ).
///
/// The progress is made monotonic in one bar (the same form as the transfer of #2796): the
/// denominator is "length × 2", the reading through is the first half, and the writing is the
/// second half. The number of finished parts is counted on the writing side only (0 while reading
/// through. The same as the reading through of a split), and is shown by to which part's end the
/// written bytes have reached. If the reading through also counted, the count would go back to 0
/// when the writing begins.
#[allow(clippy::too_many_arguments)]
fn join_spooled(
    fs: &dyn FileSystem,
    w_fs: &dyn WritableFileSystem,
    parts: &[(PathBuf, u64)],
    target: &Path,
    total_bytes: u64,
    report: &dyn Fn(usize, u64, u64),
    cancel: Option<&AtomicBool>,
    touched: &mut bool,
) -> Result<(), AppError> {
    let mut spool = tempfile::tempfile().map_err(AppError::Io)?;
    let spool_total = total_bytes.saturating_mul(2);
    // Where in the temporary file the end of each part is (cumulative).
    let mut part_ends: Vec<u64> = Vec::new();
    let mut read: u64 = 0;
    for (path, _) in parts {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        report(0, read, spool_total);
        let mut reader = fs.open_read(path)?;
        read += spool_into(
            &mut *reader,
            &mut spool,
            &|| is_cancelled(cancel),
            &mut |n| report(0, read + n, spool_total),
        )?;
        part_ends.push(read);
    }
    spool.seek(SeekFrom::Start(0)).map_err(AppError::Io)?;

    let len = read;
    let total = len.saturating_mul(2);
    let finished_parts = |written: u64| part_ends.iter().take_while(|&&end| end <= written).count();
    let mut writer = w_fs.open_write(target, Some(len), None, None)?;
    *touched = true;
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut written: u64 = 0;
    report(0, len, total);
    loop {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        let filled = spool.read(&mut buffer).map_err(AppError::Io)?;
        if filled == 0 {
            break;
        }
        writer.write_all(&buffer[..filled]).map_err(AppError::Io)?;
        written += filled as u64;
        report(
            finished_parts(written).min(parts.len().saturating_sub(1)),
            len + written,
            total,
        );
    }
    writer.flush().map_err(AppError::from_io)?;
    report(parts.len(), total, total);
    Ok(())
}

#[cfg(test)]
mod spool_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileItem;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem, MockReadOnlyFs};
    use std::sync::{Arc, Mutex};

    fn file_item(dir: &str, name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("{dir}/{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    /// A mock FS of a folder with only one file whose content is prepared.
    fn mock_with_source(dir: &str, name: &str, data: &[u8]) -> MockFileSystem {
        let fs = MockFileSystem::new(vec![dir]);
        fs.set_read_data(PathBuf::from(format!("{dir}/{name}")), data.to_vec());
        fs.set_directory_listing(
            PathBuf::from(dir),
            vec![file_item(dir, name, data.len() as u64)],
        );
        fs
    }

    #[test]
    fn split_writes_one_part_per_chunk_and_keeps_the_original_name_as_the_base() {
        let data: Vec<u8> = (0u8..=255).cycle().take(2500).collect();
        let fs = mock_with_source("C:/work", "report.pdf", &data);

        let parts = split_file(
            &fs,
            Path::new("C:/work/report.pdf"),
            "report.pdf",
            Path::new("C:/work"),
            data.len() as u64,
            1000,
            "1000",
            None,
            None,
        )
        .expect("Splitting works");

        assert_eq!(
            parts,
            vec![
                PathBuf::from("C:/work/report.pdf.001"),
                PathBuf::from("C:/work/report.pdf.002"),
                PathBuf::from("C:/work/report.pdf.003"),
            ],
            "A sequence made by adding `.NNN` without dropping the extension"
        );
        // Concatenating gives back the original bytes, and only the last part is the fraction.
        let written: Vec<u8> = parts
            .iter()
            .flat_map(|p| fs.get_write_data(p).expect("The parts have been written"))
            .collect();
        assert_eq!(written, data);
        assert_eq!(fs.get_write_data(&parts[2]).unwrap().len(), 500);
    }

    /// When it divides exactly, no extra 0-byte part is made.
    #[test]
    fn split_does_not_append_an_empty_part_when_the_size_divides_evenly() {
        let data = vec![7u8; 2048];
        let fs = mock_with_source("C:/work", "blob.bin", &data);

        let parts = split_file(
            &fs,
            Path::new("C:/work/blob.bin"),
            "blob.bin",
            Path::new("C:/work"),
            data.len() as u64,
            1024,
            "1 KB",
            None,
            None,
        )
        .expect("Splitting works");

        assert_eq!(parts.len(), 2);
    }

    /// An empty file makes one 0-byte part. If it were not made, there would be nothing to restore
    /// by joining.
    #[test]
    fn split_of_an_empty_file_still_produces_one_part() {
        let fs = mock_with_source("C:/work", "empty.bin", &[]);

        let parts = split_file(
            &fs,
            Path::new("C:/work/empty.bin"),
            "empty.bin",
            Path::new("C:/work"),
            0,
            1024,
            "1 KB",
            None,
            None,
        )
        .expect("Splitting works");

        assert_eq!(parts, vec![PathBuf::from("C:/work/empty.bin.001")]);
        assert_eq!(fs.get_write_data(&parts[0]).unwrap().len(), 0);
    }

    /// When there are existing parts, **not a single byte is written**. Overwriting would make a
    /// sequence mixed with the leftovers of last time and the joined result would be quietly
    /// broken.
    #[test]
    fn split_refuses_to_start_when_a_part_name_is_already_taken() {
        let data = vec![1u8; 3000];
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf"), data.clone());
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf", data.len() as u64),
                // An FS that regards names differing only in case as the same name (equivalent to
                // Windows local).
                file_item("C:/work", "REPORT.PDF.002", 10),
            ],
        );

        let err = split_file(
            &fs,
            Path::new("C:/work/report.pdf"),
            "report.pdf",
            Path::new("C:/work"),
            data.len() as u64,
            1000,
            "1000",
            None,
            None,
        )
        .expect_err("Rejected because there are existing parts");

        assert!(matches!(err, AppError::AlreadyExists(ref name) if name == "report.pdf.002"));
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "Writing has not started at all"
        );
    }

    /// A unit typo (`10` where `10 MB` was meant) is rejected by the upper limit of the number of
    /// parts.
    #[test]
    fn split_rejects_a_size_that_would_produce_too_many_parts() {
        let fs = mock_with_source("C:/work", "big.bin", &[]);

        let err = split_file(
            &fs,
            Path::new("C:/work/big.bin"),
            "big.bin",
            Path::new("C:/work"),
            MAX_PARTS * 10 + 1,
            10,
            "10",
            None,
            None,
        )
        .expect_err("Rejected because there are too many parts");

        assert!(matches!(err, AppError::SplitTooManyParts(ref size) if size == "10"));
    }

    /// The limit also works on **the number actually made**. The denominator is the size the list
    /// has, so if the file grew between the enumeration and the split the estimate stays small and
    /// it keeps making (if only the estimate were looked at, the limit would pass through in this
    /// situation).
    #[test]
    fn split_stops_at_the_part_limit_even_when_the_listed_size_was_stale() {
        // It was 1 byte in the list, but in reality it has enough content to split into a number
        // exceeding the limit.
        let data = vec![1u8; (MAX_PARTS + 10) as usize];
        let fs = mock_with_source("C:/work", "growing.log", &data);

        let err = split_file(
            &fs,
            Path::new("C:/work/growing.log"),
            "growing.log",
            Path::new("C:/work"),
            1,
            1,
            "1",
            None,
            None,
        )
        .expect_err("Stops when the number actually made exceeds the limit");

        assert!(matches!(err, AppError::SplitTooManyParts(ref size) if size == "1"));
    }

    /// When canceled, the half-made parts are not left (they are cleared by permanent deletion).
    #[test]
    fn cancelling_a_split_removes_the_parts_it_had_already_created() {
        let data = vec![3u8; 10_000];
        let fs = mock_with_source("C:/work", "movie.mkv", &data);
        // Cancel at the point when the first part has been written.
        let cancel = AtomicBool::new(false);
        let flag = &cancel;
        let progress = move |info: ProgressInfo| {
            if info.processed_items >= 1 {
                flag.store(true, Ordering::Relaxed);
            }
        };

        let err = split_file(
            &fs,
            Path::new("C:/work/movie.mkv"),
            "movie.mkv",
            Path::new("C:/work"),
            data.len() as u64,
            1000,
            "1000",
            Some(&progress),
            Some(&cancel),
        )
        .expect_err("It is canceled");

        assert!(matches!(err, AppError::OperationCancelled));
        let deleted: Vec<Vec<PathBuf>> = fs
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::DeleteItemsPermanently(paths) => Some(paths),
                _ => None,
            })
            .collect();
        assert_eq!(deleted.len(), 1, "The cleanup is done only once");
        assert!(
            deleted[0].contains(&PathBuf::from("C:/work/movie.mkv.001")),
            "The parts that were made have been cleared: {:?}",
            deleted[0]
        );
    }

    /// The progress increases monotonically, and at the end both the number of parts and the total
    /// bytes reach the denominator (the completion decision holds).
    #[test]
    fn split_progress_is_monotonic_and_reaches_the_totals() {
        let data = vec![9u8; 5000];
        let fs = mock_with_source("C:/work", "data.bin", &data);
        /// The 4 values wanted from one progress notification = (processed count, processed bytes,
        /// total count, total bytes).
        type ProgressSample = (usize, u64, usize, u64);
        let log: Arc<Mutex<Vec<ProgressSample>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        let progress = move |info: ProgressInfo| {
            sink.lock().unwrap().push((
                info.processed_items,
                info.processed_bytes,
                info.total_items,
                info.total_bytes,
            ));
        };

        let parts = split_file(
            &fs,
            Path::new("C:/work/data.bin"),
            "data.bin",
            Path::new("C:/work"),
            data.len() as u64,
            2000,
            "2000",
            Some(&progress),
            None,
        )
        .expect("Splitting works");

        let log = log.lock().unwrap();
        assert!(!log.is_empty());
        let mut previous = (0usize, 0u64);
        for (done, bytes, total_items, total_bytes) in log.iter().copied() {
            assert_eq!(total_items, parts.len());
            assert_eq!(total_bytes, data.len() as u64);
            assert!(
                (done, bytes) >= previous,
                "The progress went back: {previous:?} → {:?}",
                (done, bytes)
            );
            previous = (done, bytes);
        }
        assert_eq!(previous, (parts.len(), data.len() as u64));
    }

    /// If the middle of the sequence is missing, **not a single byte is written**. If it were cut
    /// off at the missing place, a file whose content stops midway would be made without even an
    /// error.
    #[test]
    fn join_refuses_a_sequence_with_a_hole_in_it() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        for name in ["report.pdf.001", "report.pdf.003"] {
            fs.set_read_data(PathBuf::from(format!("C:/work/{name}")), vec![0u8; 10]);
        }
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf.001", 10),
                file_item("C:/work", "report.pdf.003", 10),
            ],
        );

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("Rejected because 002 is missing");

        assert!(matches!(err, AppError::SplitPartsMissing(ref name) if name == "report.pdf.002"));
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "Writing has not started at all"
        );
    }

    /// A folder with the same name as a part is **treated as a missing number** (an unreadable
    /// entity is not let through as a 0-byte part). If it were removed at the stage of counting
    /// numbers, that number would not exist at all, and a file mistaken for "that is all there is"
    /// and truncated would be made.
    #[test]
    fn join_does_not_treat_a_directory_as_a_part() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.001"), vec![1u8; 8]);
        let mut dir_entry = file_item("C:/work", "report.pdf.002", 0);
        dir_entry.file_type = FileType::Directory;
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![file_item("C:/work", "report.pdf.001", 8), dir_entry],
        );

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("002 is a folder so it is not a part");

        assert!(matches!(err, AppError::SplitPartsMissing(ref name) if name == "report.pdf.002"));
    }

    /// Even if a middle part (`.002`) is selected, joining always starts from `.001`. A
    /// half-finished file that joined only from there on is not made.
    #[test]
    fn join_from_a_middle_part_still_starts_at_the_first_one() {
        let fs = mock_with_source("C:/work", "report.pdf.002", &[0u8; 4]);

        let err = join_files(
            &fs,
            "report.pdf.002",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("It does not join because the first is missing");

        assert!(matches!(err, AppError::SplitPartsMissing(ref name) if name == "report.pdf.001"));
    }

    /// If the output name is already used, it does not write (the joined result does not crush an
    /// existing file).
    #[test]
    fn join_refuses_to_overwrite_an_existing_output() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.001"), vec![1u8; 8]);
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf.001", 8),
                file_item("C:/work", "report.pdf", 999),
            ],
        );

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("It does not crush the existing output");

        assert!(matches!(err, AppError::AlreadyExists(ref name) if name == "report.pdf"));
    }

    /// The output name must not be able to point outside the current (#868 review P1). `join_child`
    /// only concatenates the spelling as it is, so if let through, it would truncate an existing
    /// file in another place while bypassing the collision check of the same folder.
    #[test]
    fn split_and_join_refuse_output_names_that_escape_the_directory() {
        for name in [
            "..\\important",
            "../important",
            "sub/child",
            "C:\\Windows\\x",
        ] {
            let fs = mock_with_source("C:/work", "report.pdf", &[0u8; 8]);
            let err = split_file(
                &fs,
                Path::new("C:/work/report.pdf"),
                name,
                Path::new("C:/work"),
                8,
                4,
                "4",
                None,
                None,
            )
            .expect_err("A base name pointing outside the current is rejected");
            assert!(
                matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == name),
                "{name}"
            );
            assert!(
                !fs.get_calls()
                    .iter()
                    .any(|c| matches!(c, CallLog::OpenWrite(..))),
                "{name}: Writing has not started"
            );

            let fs = mock_with_source("C:/work", "report.pdf.001", &[0u8; 8]);
            let err = join_files(
                &fs,
                "report.pdf.001",
                Path::new("C:/work"),
                name,
                None,
                None,
            )
            .expect_err("An output name pointing outside the current is rejected");
            assert!(
                matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == name),
                "{name}"
            );
        }
    }

    /// When there are multiple parts with the same name, it cannot be decided which to read, so
    /// writing is not started (#868 review P1). Google Drive allows the same name to coexist in the
    /// same folder.
    #[test]
    fn join_refuses_a_sequence_with_duplicate_part_names() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/a"), vec![1u8; 8]);
        fs.set_read_data(PathBuf::from("C:/work/b"), vec![2u8; 8]);
        // Two separate entities with the same name `report.pdf.001` (equivalent to a flat-id FS).
        let mut dup_a = file_item("C:/work", "report.pdf.001", 8);
        dup_a.path = PathBuf::from("C:/work/a");
        let mut dup_b = file_item("C:/work", "report.pdf.001", 8);
        dup_b.path = PathBuf::from("C:/work/b");
        fs.set_directory_listing(PathBuf::from("C:/work"), vec![dup_a, dup_b]);

        let err = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("It cannot be decided which part to read");

        assert!(matches!(err, AppError::SplitPartsAmbiguous(ref name) if name == "report.pdf.001"));
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "Writing has not started at all"
        );
    }

    /// Even if `.000` is selected, an empty file is not made as a "success" (#868 re-review P2).
    ///
    /// If number 0 were accepted as a sequence, the maximum number of the join would be 0, the
    /// `1..=0` of the matching would spin idle, and **the output would be made and flushed without
    /// reading a single input**. Without a lower bound on the number, this passes.
    #[test]
    fn join_from_a_zero_numbered_name_does_not_produce_an_empty_output() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.000"), vec![1u8; 8]);
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![file_item("C:/work", "report.pdf.000", 8)],
        );

        let err = join_files(
            &fs,
            "report.pdf.000",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect_err("Number 0 is not a sequence of this convention");

        assert!(
            matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == "report.pdf.000")
        );
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "An empty output file has not been made"
        );
    }

    /// Even if a file with a number exceeding the limit lies around with the same base name, it is
    /// not made the scan range (#868 review P2). If this passed, it would fail in the allocation
    /// before reaching the missing-number error.
    #[test]
    fn join_ignores_part_numbers_beyond_the_limit() {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        fs.set_read_data(PathBuf::from("C:/work/report.pdf.001"), vec![1u8; 8]);
        fs.set_directory_listing(
            PathBuf::from("C:/work"),
            vec![
                file_item("C:/work", "report.pdf.001", 8),
                file_item("C:/work", "report.pdf.999999999999", 8),
            ],
        );

        let joined = join_files(
            &fs,
            "report.pdf.001",
            Path::new("C:/work"),
            "report.pdf",
            None,
            None,
        )
        .expect("A number over the limit is not part of the sequence, so it can be joined with 001 alone");

        assert_eq!(joined, PathBuf::from("C:/work/report.pdf"));
        assert_eq!(fs.get_write_data(&joined).unwrap().len(), 8);
    }

    /// A FS that does not have write capability (inside an archive, etc.) can be read but cannot be
    /// split or joined.
    #[test]
    fn split_and_join_need_a_writable_file_system() {
        let fs = MockReadOnlyFs(MockFileSystem::new(vec!["C:/work"]));

        assert!(matches!(
            split_file(
                &fs,
                Path::new("C:/work/a.bin"),
                "a.bin",
                Path::new("C:/work"),
                10,
                5,
                "5",
                None,
                None,
            ),
            Err(AppError::Unsupported)
        ));
        assert!(matches!(
            join_files(&fs, "a.bin.001", Path::new("C:/work"), "a.bin", None, None),
            Err(AppError::Unsupported)
        ));
    }

    // ---- Names that differ only in case, per folder (#3395) ----

    /// A mock folder `C:/work` with the given files (name, content), whose rule is `rule`.
    fn mock_folder(files: &[(&str, &[u8])], rule: NameEquivalence) -> MockFileSystem {
        let fs = MockFileSystem::new(vec!["C:/work"]);
        let mut items = Vec::new();
        for (name, data) in files {
            fs.set_read_data(PathBuf::from(format!("C:/work/{name}")), data.to_vec());
            items.push(file_item("C:/work", name, data.len() as u64));
        }
        fs.set_directory_listing(PathBuf::from("C:/work"), items);
        fs.set_name_equivalence_in(PathBuf::from("C:/work"), rule);
        fs
    }

    /// In a case-sensitive folder a part that differs only in case is another file.
    ///
    /// Fails when: the existing `A.bin.001` is taken as `a.bin.001`, and the split of `a.bin` is
    /// refused with `AlreadyExists` although no part of it exists.
    #[test]
    fn split_in_a_case_sensitive_folder_ignores_a_case_variant_part() {
        let fs = mock_folder(
            &[("a.bin", &[7u8; 10]), ("A.bin.001", &[1u8; 4])],
            NameEquivalence::Exact,
        );

        let parts = split_file(
            &fs,
            Path::new("C:/work/a.bin"),
            "a.bin",
            Path::new("C:/work"),
            10,
            100,
            "100",
            None,
            None,
        )
        .expect("The case variant is a different file");

        assert_eq!(parts, vec![PathBuf::from("C:/work/a.bin.001")]);
    }

    /// In a case-sensitive folder `a.bin.002` is not a part of the sequence of `A.bin`.
    ///
    /// Fails when: the foreign `a.bin.002` raises the maximum number or is read as `A.bin.002`
    /// (the output would contain its bytes, or the join would fail on a hole), or `A.bin.001` is
    /// not joined.
    #[test]
    fn join_in_a_case_sensitive_folder_does_not_mix_a_case_variant_part() {
        let fs = mock_folder(
            &[("A.bin.001", &[1u8; 4]), ("a.bin.002", &[2u8; 4])],
            NameEquivalence::Exact,
        );

        let target = join_files(
            &fs,
            "A.bin.001",
            Path::new("C:/work"),
            "out.bin",
            None,
            None,
        )
        .expect("A.bin is a sequence of one part here");

        assert_eq!(fs.get_write_data(&target).unwrap(), [1, 1, 1, 1]);
    }

    /// In a case-sensitive folder a sequence with a hole is still refused, whatever else is there.
    ///
    /// Fails when: the hole at `A.bin.002` is filled by `a.bin.002`, or not noticed.
    #[test]
    fn join_in_a_case_sensitive_folder_still_refuses_a_hole() {
        let fs = mock_folder(
            &[
                ("A.bin.001", &[1u8; 4]),
                ("a.bin.002", &[2u8; 4]),
                ("A.bin.003", &[3u8; 4]),
            ],
            NameEquivalence::Exact,
        );

        let err = join_files(
            &fs,
            "A.bin.001",
            Path::new("C:/work"),
            "out.bin",
            None,
            None,
        )
        .expect_err("A.bin.002 does not exist here");

        assert!(
            matches!(err, AppError::SplitPartsMissing(ref n) if n == "A.bin.002"),
            "{err:?}"
        );
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::OpenWrite(..))),
            "Nothing is written"
        );
    }

    /// In an ordinary folder the parts are still found whatever their case.
    ///
    /// Fails when: the part numbers are not compared by the folder's rule (the base name of
    /// `a.bin.002` is not folded onto `A.bin`), or the lookup of a part becomes exact.
    #[test]
    fn join_in_an_ordinary_folder_still_matches_case_variants() {
        let fs = mock_folder(
            &[("A.bin.001", &[1u8; 4]), ("a.bin.002", &[2u8; 4])],
            NameEquivalence::IgnoreCase,
        );

        let target = join_files(
            &fs,
            "A.bin.001",
            Path::new("C:/work"),
            "out.bin",
            None,
            None,
        )
        .expect("Joins across the case");

        assert_eq!(
            fs.get_write_data(&target).unwrap(),
            [1, 1, 1, 1, 2, 2, 2, 2]
        );
    }

    /// On a FS that ignores accents (Box), a part whose number is followed by a combining mark is
    /// still counted.
    ///
    /// Fails when: the highest part number is taken from the real names, where
    /// `archive.bin.002\u{301}` does not parse, so the join ends at part 1 and reports success
    /// with a truncated output.
    #[test]
    fn join_counts_a_part_whose_key_drops_a_combining_mark() {
        let fs = mock_folder(
            &[
                ("archive.bin.001", &[1u8; 4]),
                ("archive.bin.002\u{301}", &[2u8; 4]),
            ],
            NameEquivalence::IgnoreCaseAndAccents,
        );

        let target = join_files(
            &fs,
            "archive.bin.001",
            Path::new("C:/work"),
            "archive.bin",
            None,
            None,
        )
        .expect("Both parts are found");

        assert_eq!(
            fs.get_write_data(&target).unwrap(),
            [1, 1, 1, 1, 2, 2, 2, 2]
        );
    }
}

#[cfg(test)]
mod case_tests;
