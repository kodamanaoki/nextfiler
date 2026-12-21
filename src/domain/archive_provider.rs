use crate::domain::FileSystem;
use crate::domain::error::{AppError, ErrorDetail};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Asks `provider.exists` for each path in order; once `cancel` is set the rest are
/// `Err(AppError::OperationCancelled)`. The default of [`ArchiveProvider::exists_each`], shared
/// with overrides that fall back to it (#3461).
pub fn exists_one_by_one<P: ArchiveProvider + ?Sized>(
    provider: &P,
    archive_path: &Path,
    entry_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
) -> Vec<Result<bool, AppError>> {
    entry_paths
        .iter()
        .map(|p| {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                Err(AppError::OperationCancelled)
            } else {
                provider.exists(archive_path, p, cancel)
            }
        })
        .collect()
}

/// The key of an entry path as the default [`ArchiveProvider::exists_each`] compares it: `/` as
/// the separator, without the slashes at either end.
fn entry_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string()
}

/// The keys of every entry of a listing and of every folder above one (the implicit ones too).
///
/// An entry spelled with a leading separator (`/F/a.txt` in a TAR) is left out: the format looks
/// it up as spelled, apart from `F/a.txt`, and trimming it here would answer for the other one
/// (PR #3464 review). A path it would have answered is asked with `exists` instead.
fn listed_keys(entries: &[ArchiveEntry]) -> std::collections::HashSet<String> {
    let mut present = std::collections::HashSet::new();
    for entry in entries {
        if entry.path.starts_with(['/', '\\']) {
            continue;
        }
        let mut key = entry_key(Path::new(&entry.path));
        while !key.is_empty() && present.insert(key.clone()) {
            match key.rfind('/') {
                Some(i) => key.truncate(i),
                None => break,
            }
        }
    }
    present
}

/// Information about an entry in a compressed archive.
///
/// Used as the return value of `ArchiveProvider::list_entries` / `list_directory`.
/// The path separator is always unified to `/`.
///
/// # About the meaning of the `name` field
/// The content of `name` differs depending on the method that was called:
/// - When `list_entries` returns it: the full path from the archive root (the same value as `path`,
///   e.g. `"folder/file.txt"`)
/// - When `list_directory` returns it: only the name of the direct child entry (e.g. `"file.txt"`)
///
/// This asymmetry is common to all existing provider implementations.
/// Follow the same convention when implementing a new provider.
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    /// The entry name. The full path in `list_entries`, only the entry name in `list_directory`
    /// (see above).
    pub name: String,
    /// The full path inside the archive (a path relative to the root, with `/` as the separator)
    pub path: String,
    /// A directory when `true`, a file when `false`
    pub is_dir: bool,
    /// The size after extraction (in bytes)
    pub size: u64,
    /// The compressed size inside the archive (in bytes). 0 when unknown.
    pub compressed_size: u64,
    /// The last modified time of the entry. `None` depending on the archive format.
    pub last_modified: Option<std::time::SystemTime>,
}

/// Determines whether a file name (or a trailing component) is an archive extension.
///
/// Shared by the physical file system (`local_filesystem`) and the entries inside an archive to
/// decide whether an item should be treated as `FileType::Archive`.
pub fn is_archive_extension(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tar.lz4")
        || lower.ends_with(".tlz4")
        || lower.ends_with(".gz")
        || lower.ends_with(".bz2")
        || lower.ends_with(".xz")
        || lower.ends_with(".zst")
        || lower.ends_with(".lz4")
        || lower.ends_with(".cab")
        || lower.ends_with(".iso")
        || lower.ends_with(".lzh")
        || lower.ends_with(".lha")
}

/// The content of an entry to be added (#1477).
#[derive(Debug, Clone)]
pub enum ArchiveAddSource {
    /// A temporary file from which the content is read.
    File(PathBuf),
    Empty,
    Directory,
}

/// One entry to add to an archive.
#[derive(Debug, Clone)]
pub struct ArchiveAddition {
    /// The path inside the archive (decoded, `/`-separated, no leading or trailing `/`).
    pub path: String,
    pub source: ArchiveAddSource,
    pub modified: Option<std::time::SystemTime>,
}

/// The edits performed in one rewrite. They are applied in the order deletions → renames → copies
/// → retimes → additions. Names are matched in the decoded, `/`-separated form with no leading or
/// trailing `/`.
#[derive(Debug, Clone, Default)]
pub struct ArchiveEditPlan {
    /// Entry paths. For a folder, everything under it is deleted too.
    pub deletions: Vec<String>,
    /// (from, to). A single file, or a replacement of a folder prefix.
    pub renames: Vec<(String, String)>,
    /// (from, to). Duplicates while leaving the original (a file or a folder).
    pub copies: Vec<(String, String)>,
    /// Changes of the modified time of existing entries.
    pub retimes: Vec<(String, std::time::SystemTime)>,
    /// New ones. If an existing entry of the same name (one that remains after applying) exists, it
    /// is replaced.
    pub additions: Vec<ArchiveAddition>,
}

/// The port of a format whose archive can be rewritten (#1477). Currently only ZIP has it.
pub trait ArchiveEditor: Send + Sync {
    /// Whether the archive may be rewritten (refuses encryption, ZIP64, etc.). Called once at the
    /// start of a batch.
    fn check_editable(&self, archive_path: &Path) -> Result<(), AppError>;

    /// Applies `plan` in one atomic rewrite. On failure the archive is left unchanged.
    fn apply(
        &self,
        archive_path: &Path,
        plan: &ArchiveEditPlan,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;

    /// Whether an entry can carry `modified` as its modification time. A time the format cannot
    /// hold is refused when it is set, not stored as a different date with success (#3457).
    fn stores_modified(&self, _modified: std::time::SystemTime) -> bool {
        true
    }
}

/// The trait of a compression format provider.
///
/// Each compression format, such as ZIP / RAR / 7z / tar family / gz family, implements this trait.
/// `ArchiveFileSystem` operates on archives through this trait regardless of the format.
///
/// To add a new compression format, see `docs/dev/development/archive_providers.md`.
///
/// `cancel` is a token for stopping the resume wait of the read port (`ArchiveSource`) (#2090). The
/// provider passes it as is to `ArchiveSource::open(archive_path, cancel)`. It arrives as `Some`
/// from `ArchiveFileSystem::list_directory` (the `cancel` of `FileSystem::list_directory`), from
/// `read_entry_bounded` via `FileSystem::open_read_bounded` when the caller holds a token — the
/// leading hash of a content search or a duplicate search — (#2108), and from
/// `read_entries_bounded` via `FileSystem::read_many_bounded` — the bulk read of thumbnails
/// (#2636). Calls via `FileSystem::exists` / `get_item` / `open_read` (the provider's `exists` /
/// `list_directory` / `read_entry`) arrive as `None` because `FileSystem` has no port for a token
/// there, and `open_read_bounded` for preview, nested entry and link resolution arrives as `None`
/// because, although it has a port, the source has no token.
pub trait ArchiveProvider: Send + Sync {
    /// Returns the list of extensions this provider supports.
    ///
    /// Because matching is done by a simple trailing extension, a compound extension such as
    /// `.tar.gz` is handled by overriding [`supports`] (see `TarArchiveProvider`).
    fn supported_extensions(&self) -> &[&str];

    /// Returns whether this provider can handle the extension of the given path.
    ///
    /// The default implementation does case-insensitive matching against `supported_extensions`.
    /// A provider with a compound extension such as `.tar.gz` overrides this method.
    fn supports(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                self.supported_extensions()
                    .iter()
                    .any(|ext| ext.eq_ignore_ascii_case(e))
            })
            .unwrap_or(false)
    }

    /// Whether this is a format that uses a code page to decode entry names (#1502 / #1633).
    ///
    /// Only a format in which "which character encoding the file names are written in" is not
    /// stored in the archive itself returns `true` (currently ZIP entry names without the UTF-8
    /// flag, and LZH, which has no such flag at all). The per-archive encoding setting is meaningful
    /// only for formats where this declaration is true.
    ///
    /// A query port so that **the UI side does not judge by looking at the extension**. If the
    /// judgment is copied over, when supported formats increase only the branching of the entry
    /// points is left behind.
    fn uses_filename_code_page(&self) -> bool {
        false
    }

    /// Whether this is a format whose encrypted archives can be read with the key of
    /// `ArchivePassword` (#2177).
    ///
    /// A query port that branches the viewer-side key entry point (`ArchivePasswordController`), so
    /// that **the UI side does not judge by looking at the extension**. If copied over, when
    /// supported formats increase only the entry point is left behind.
    fn accepts_password(&self) -> bool {
        false
    }

    /// The code page this format uses when there is no per-archive override (#1633).
    ///
    /// With `None`, the setting `zip_filename_encoding` (`GetACP()` at first launch) is used — this
    /// is for formats where the locale of the viewer's environment is closest to the right answer
    /// (ZIP). **A format whose tools are made only for a specific locale** declares its own default
    /// with `Some(...)` (LZH is a format of the Japanese-speaking world, and most existing archives
    /// are CP932. Even if the viewer's ACP is 1252, the right default is CP932).
    ///
    /// The declaration is passed to [`ArchiveEncoding`] so that the decoding side and the display of
    /// the "default" (the top of the specification popup) look at **the same value**. If only one of
    /// them looked at the setting value, it would show "Default (1252)" while reading as CP932.
    ///
    /// [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding
    fn filename_code_page_default(&self) -> Option<u32> {
        None
    }

    /// The port for rewriting an archive of this format (#1477). `None` for a format that cannot be
    /// rewritten.
    ///
    /// A query port so that **the UI side does not judge by looking at the extension** (the same
    /// reason as `uses_filename_code_page`). If copied over, when supported formats increase only
    /// the branching of the entry points is left behind.
    fn editor(&self) -> Option<&dyn ArchiveEditor> {
        None
    }

    /// Enumerates all entries in the archive flatly.
    ///
    /// Even for an archive in which directory entries are not explicit (implicit directories), an
    /// implementation that infers the parent directories from the file paths and returns them is
    /// preferable.
    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError>;

    /// Enumerates the entries directly under `internal_path` (getting the contents of a directory).
    ///
    /// If `internal_path` is an empty string or denotes the root, returns what is directly under the
    /// archive root. The `path` field of the returned entries is a path relative to the archive root
    /// (`/`-separated).
    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError>;

    /// Returns whether an entry corresponding to `entry_path` exists in the archive.
    ///
    /// An implementation that checks in order a match as a file, a match as a directory (with a
    /// trailing `/`), and an implicit directory (inferred from the existence of child entries) is
    /// preferable.
    ///
    /// `Ok(true)` = exists, `Ok(false)` = certainly does not exist, `Err` = could not be read
    /// (failure of the read port, a key is needed, canceled). **Do not fold "could not be read" into
    /// `Ok(false)`** (a momentary NAS drop would turn into "does not exist", #2127). The root (empty
    /// path) returns `Ok(true)` without opening the archive — whether it can be read is the job of
    /// enumeration (#1397).
    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError>;

    /// Answers the same as [`exists`](Self::exists), for many paths at once. The result has one
    /// entry per path, in order (#3461).
    ///
    /// The default reads [`list_entries`](Self::list_entries) once and answers a path it holds
    /// (an entry or a folder above one) as present, so that a sequential format (a `.tar.gz` that
    /// is decompressed from the start for each lookup) is not read once per path. A path the
    /// listing does not hold is still asked with [`exists`](Self::exists): a listing can leave
    /// entries out or spell them otherwise, and that must not turn a present file into a gone one.
    /// When the listing fails, every path is asked on its own and keeps its own failure. A format
    /// that can answer the misses from the same scan (ZIP) overrides it.
    fn exists_each(
        &self,
        archive_path: &Path,
        entry_paths: &[PathBuf],
        cancel: Option<&AtomicBool>,
    ) -> Vec<Result<bool, AppError>> {
        if entry_paths.len() <= 1 {
            return exists_one_by_one(self, archive_path, entry_paths, cancel);
        }
        let Ok(entries) = self.list_entries(archive_path, cancel) else {
            return exists_one_by_one(self, archive_path, entry_paths, cancel);
        };
        let present = listed_keys(&entries);
        entry_paths
            .iter()
            .map(|p| {
                let key = entry_key(p);
                if key.is_empty() || present.contains(&key) {
                    Ok(true)
                } else if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                    Err(AppError::OperationCancelled)
                } else {
                    self.exists(archive_path, p, cancel)
                }
            })
            .collect()
    }

    /// Reads the content of the entry at `entry_path` as a byte sequence.
    ///
    /// It is used both for the file viewer display and for the temporary extraction of a nested
    /// archive (getting the bytes of the inner archive), so it is always compiled.
    ///
    /// When introduced it was gated by `feature = "file-viewer"` (#264), but support for nested
    /// archives (#526) made it always necessary. The gate that remained only on the test side was
    /// also removed, and the feature definition that was no longer referenced was deleted from
    /// Cargo.toml (#709 / #710 / #1230).
    ///
    /// **It extracts the whole entry.** For a use that needs only the beginning, use
    /// [`read_entry_bounded`](Self::read_entry_bounded) instead.
    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError>;

    /// Reads the content of the entry at `entry_path` **up to the first `limit` bytes** (#1091).
    ///
    /// The contract is that the length of the returned byte sequence is always at most `limit`, and
    /// that anything beyond `limit` is **not extracted**. A caller that wants to know "whether there
    /// is more past the limit" passes `limit` plus 1 and judges by the length of the return value.
    ///
    /// A pre-guard by size in [`read_entry`](Self::read_entry) cannot establish the defense (zip
    /// reads to the end without looking at the size declared in the header, the enumerated size of a
    /// single-stream `.bz2` / `.xz` / `.zst` / `.lz4` is `0`, and the ISIZE of `.gz` is the
    /// remainder modulo 2^32), so this entry point is provided to **limit the amount of extraction
    /// itself**.
    ///
    /// A format that cannot be read sequentially (RAR) cannot extract only the beginning when the
    /// entry exceeds `limit`. In that case return [`AppError::ArchiveEntryTooLarge`] (#1094). If it
    /// were mixed into the generic [`AppError::ArchiveError`], the caller could not distinguish
    /// "limit exceeded" from corruption and so on, and could not convert it into the wording that
    /// suits the use (for a nested archive, "too large to open").
    ///
    /// The default implementation **returns an error**. If it fell back to `read_entry`, a provider
    /// that forgot to make it bounded would silently go back to extracting everything. A new
    /// provider must override it.
    fn read_entry_bounded(
        &self,
        _archive_path: &Path,
        entry_path: &Path,
        _limit: u64,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            format!(
                "bounded read is not supported by this archive provider: {}",
                entry_path.display()
            ),
        )))
    }

    /// Reads each entry of `entry_paths` in bulk **up to the first `limit` bytes** and delivers them
    /// to `on_entry` (#2636).
    ///
    /// `index` is the subscript into `entry_paths`. The contract is to deliver **exactly once per
    /// subscript**, and the delivery order is arbitrary (a solid format decodes in one pass in the
    /// order inside the archive, so it is not necessarily the requested order). The meaning of
    /// `limit` and the classification of failures are the same as
    /// [`read_entry_bounded`](Self::read_entry_bounded).
    ///
    /// The default implementation calls `read_entry_bounded` one entry at a time. If `cancel` is set
    /// before an entry, it delivers [`AppError::OperationCancelled`] to all the rest and finishes.
    /// **A provider of a solid format must override it and decode the archive in one pass** — left as
    /// the default, it would decode again from the beginning for every entry, which is O(N²) for N
    /// entries.
    fn read_entries_bounded(
        &self,
        archive_path: &Path,
        entry_paths: &[&Path],
        limit: u64,
        cancel: Option<&AtomicBool>,
        on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    ) {
        for (index, entry_path) in entry_paths.iter().enumerate() {
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                for rest in index..entry_paths.len() {
                    on_entry(rest, Err(AppError::OperationCancelled));
                }
                return;
            }
            on_entry(
                index,
                self.read_entry_bounded(archive_path, entry_path, limit, cancel),
            );
        }
    }
}

/// Reads up to the first `limit` bytes of `reader`. A common helper for providers that implement
/// [`ArchiveProvider::read_entry_bounded`] with sequential reading ([`Read`]).
///
/// It does not pre-allocate (if it trusted the declared size and did `Vec::with_capacity`, a false
/// header could trigger a huge allocation).
pub fn read_prefix(reader: impl Read, limit: u64) -> Result<Vec<u8>, AppError> {
    let mut buffer = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut buffer)
        .map_err(AppError::Io)?;
    Ok(buffer)
}

/// Rebuilds an already-delivered failure to deliver it to another subscript (`AppError` cannot be
/// `Clone`d).
///
/// The error kinds of the key and cancellation keep their type. Otherwise, for `Io` the kind and
/// the message are carried over, and for the rest the message is.
fn duplicate_error(error: &AppError) -> AppError {
    match error {
        AppError::Io(e) => AppError::Io(crate::domain::error::duplicate_io_error(e)),
        AppError::ArchiveError(detail) => AppError::ArchiveError(detail.clone()),
        AppError::ArchivePasswordRequired(name) => AppError::ArchivePasswordRequired(name.clone()),
        AppError::ArchivePasswordIncorrect(name) => {
            AppError::ArchivePasswordIncorrect(name.clone())
        }
        AppError::OperationCancelled => AppError::OperationCancelled,
        other => AppError::ArchiveError(other.as_detail()),
    }
}

/// In an override of [`ArchiveProvider::read_entries_bounded`], delivers `error` to the subscripts
/// of `targets` that have not been delivered yet (shared by 7z / rar. #2636 / #2640). The original
/// value is passed as is to the last one (keeping `raw_os_error` and so on. #2074 / #2082), and a
/// rebuilt value is passed to the others.
pub fn fail_undelivered(
    on_entry: &mut dyn FnMut(usize, Result<Vec<u8>, AppError>),
    delivered: &mut [bool],
    targets: &[usize],
    error: AppError,
) {
    let pending: Vec<usize> = targets.iter().copied().filter(|&i| !delivered[i]).collect();
    let Some((&last, rest)) = pending.split_last() else {
        return;
    };
    for &i in rest {
        on_entry(i, Err(duplicate_error(&error)));
        delivered[i] = true;
    }
    on_entry(last, Err(error));
    delivered[last] = true;
}

/// A factory trait that creates an `ArchiveFileSystem`.
///
/// Held by `FileSystemRouter` and used to create an `ArchiveFileSystem` instance when opening an
/// archive. It can be replaced with a mock implementation in tests.
pub trait ArchiveFileSystemFactory: Send + Sync {
    /// Creates a `FileSystem` from the given archive path and provider.
    ///
    /// `temp_guards` are the lifetime-management handles of the temporary directories extracted
    /// when opening a nested archive. The inner archive is written into the temporary directory
    /// under its original file name (because the tar/gz family chooses a decoder by the extension),
    /// so the whole directory is kept. The created `FileSystem` holds them and deletes them when it
    /// is dropped. When opening a physical archive directly, it can be empty.
    ///
    /// `identity` is **the identity of that archive** (`archive_password::identity_of`). It is
    /// `Some` only for nesting, and is a different thing from `archive_path` (a temporary path that
    /// changes every time it is opened). Per-archive values — the key (#1397) — are stored by
    /// identity, so the implementation uses it to connect the lookup from `archive_path` (#1972).
    /// `None` when a physical archive is opened directly.
    fn create(
        &self,
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
        identity: Option<crate::domain::archive_identity::ArchiveIdentity>,
    ) -> Arc<dyn FileSystem>;

    /// A helper for cloning as a trait object.
    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestProvider;
    impl ArchiveProvider for TestProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip", "7z"]
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!()
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path, _: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
            unimplemented!()
        }
        fn read_entry(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            unimplemented!()
        }
    }

    /// A sequential format: a listing that holds `a/b.txt` and `c.txt`, and a lookup that also
    /// finds `hidden.txt`, which the listing leaves out. Counts how it was asked.
    struct SequentialProvider {
        listing: Result<(), ()>,
        listings: std::sync::atomic::AtomicUsize,
        lookups: std::sync::Mutex<Vec<PathBuf>>,
    }

    impl ArchiveProvider for SequentialProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["tgz"]
        }
        fn list_entries(
            &self,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            self.listings
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.listing
                .map_err(|_| AppError::Unknown("listing failed".into()))?;
            let entry = |path: &str| ArchiveEntry {
                name: path.to_string(),
                path: path.to_string(),
                is_dir: false,
                size: 0,
                compressed_size: 0,
                last_modified: None,
            };
            Ok(vec![entry("a/b.txt"), entry("c.txt"), entry("/r/gone.txt")])
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<ArchiveEntry>, AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path, p: &Path, _: Option<&AtomicBool>) -> Result<bool, AppError> {
            self.lookups.lock().unwrap().push(p.to_path_buf());
            Ok(["a/b.txt", "a", "c.txt", "hidden.txt"].contains(&entry_key(p).as_str()))
        }
        fn read_entry(
            &self,
            _: &Path,
            _: &Path,
            _: Option<&AtomicBool>,
        ) -> Result<Vec<u8>, AppError> {
            unimplemented!()
        }
    }

    /// #3461 (PR #3464 review): the default `exists_each` reads the listing once and asks `exists`
    /// only for what the listing does not hold, so a `.tar.gz` is not decompressed once per present
    /// path; the answers are those of `exists`, also for a name the listing leaves out. When the
    /// listing fails, each path is asked. Fails when: every path is looked up, the implicit folder or
    /// the hidden name is answered wrongly, or a failed listing answers without asking.
    #[test]
    fn the_default_exists_each_reads_the_listing_once() {
        let paths: Vec<PathBuf> = [
            "a/b.txt",
            "a",
            "c.txt",
            "hidden.txt",
            "gone.txt",
            "A/b.txt",
            "r/gone.txt",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        let provider = SequentialProvider {
            listing: Ok(()),
            listings: Default::default(),
            lookups: Default::default(),
        };
        let answers: Vec<bool> = provider
            .exists_each(Path::new("x.tgz"), &paths, None)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(answers, [true, true, true, true, false, false, false]);
        assert_eq!(
            provider.listings.load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        assert_eq!(
            *provider.lookups.lock().unwrap(),
            [
                PathBuf::from("hidden.txt"),
                PathBuf::from("gone.txt"),
                PathBuf::from("A/b.txt"),
                // Only `/r/gone.txt` is listed, which is another entry.
                PathBuf::from("r/gone.txt"),
            ]
        );
        let failing = SequentialProvider {
            listing: Err(()),
            listings: Default::default(),
            lookups: Default::default(),
        };
        let answers: Vec<bool> = failing
            .exists_each(Path::new("x.tgz"), &paths, None)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(answers, [true, true, true, true, false, false, false]);
        assert_eq!(failing.lookups.lock().unwrap().len(), paths.len());
    }

    #[test]
    fn test_supports_matching_extension() {
        let provider = TestProvider;
        assert!(provider.supports(Path::new("test.zip")));
        assert!(provider.supports(Path::new("archive.7z")));
    }

    #[test]
    fn test_supports_case_insensitive() {
        let provider = TestProvider;
        assert!(provider.supports(Path::new("test.ZIP")));
        assert!(provider.supports(Path::new("archive.7Z")));
        assert!(provider.supports(Path::new("Mixed.ZiP")));
    }

    #[test]
    fn test_supports_non_matching_extension() {
        let provider = TestProvider;
        assert!(!provider.supports(Path::new("test.txt")));
        assert!(!provider.supports(Path::new("image.png")));
        assert!(!provider.supports(Path::new("archive.rar"))); // Not in supported list
    }

    #[test]
    fn test_supports_no_extension() {
        let provider = TestProvider;
        assert!(!provider.supports(Path::new("test")));
        assert!(!provider.supports(Path::new("/path/to/file")));
    }
}
