//! A contract test harness shared by the single-file compression providers (#709).
//!
//! `.gz` / `.bz2` / `.xz` / `.lz4` / `.zst` share one contract: "when opened as an archive, return
//! just one entry, named after the file without its extension". Each `*_provider.rs` used to repeat
//! the verification of this contract as same-shaped tests, so it is unified here. Each provider
//! keeps only the format-specific differences (header parsing, stream concatenation, bounded
//! reading).
//!
//! When a new single-file compression format is added, writing one [`SingleFileArchiveCase`] and
//! calling [`assert_single_file_archive_provider`] completes the contract tests.

use crate::domain::archive_provider::ArchiveProvider;
use std::path::Path;

/// The whole set of extensions an archive provider might handle.
///
/// That "`supports()` returns false for an extension it does not handle" is checked over all the
/// rest of this set after removing [`SingleFileArchiveCase::expected_extensions`]. When one
/// negative example was written per test, the extensions each provider looked at were scattered.
const KNOWN_ARCHIVE_EXTENSIONS: &[&str] = &["gz", "bz2", "xz", "lz4", "zst", "zip", "7z", "rar"];

/// The contents of the archive the harness creates.
const CONTENT: &[u8] = b"Hello World";

/// The information for one format, passed to the harness.
pub struct SingleFileArchiveCase {
    /// The format name shown in failure messages (`"gz"` / `"bz2"` / …).
    pub label: &'static str,
    /// The extension (no dot, lowercase). Used for the file name of the archive the harness
    /// creates.
    pub ext: &'static str,
    /// The expected value of the extensions this provider should handle, written in declaration
    /// order **independently of the implementation**.
    ///
    /// If `supported_extensions()` were used as the correct answer as is, then even when an
    /// extension that is not the provider's own crept into the implementation, it would pass
    /// self-referentially as "affirmed because it is on the affirmative list, and excluded from
    /// the negative list" (the individual test's `!supports("file.zip")` used to fail). The
    /// expected value is held independently, and the match with `supported_extensions()` is also
    /// checked here.
    pub expected_extensions: &'static [&'static str],
    /// A generator function that compresses the contents and writes them to `path`.
    ///
    /// The contract is that last_modified is "always obtainable", so for a format that uses the
    /// timestamp field of the format itself (`.gz`), pass a generator function that writes a
    /// non-zero value.
    pub create: fn(&Path, &[u8]),
    /// The `inner_name` of the target module. It is module-private, so it is received as a
    /// function pointer (dropping to indirect observation through `list_entries` would make it
    /// unreadable what is being verified).
    pub inner_name: fn(&Path) -> String,
    /// Whether the format can report the extracted size at listing time. If `false`, `size == 0`
    /// is required.
    pub reports_size: bool,
    /// Whether the format reports the compressed size at listing time. If `false`,
    /// `compressed_size == 0` is required.
    pub reports_compressed_size: bool,
}

/// Verifies the whole contract of a single-file compression provider.
pub fn assert_single_file_archive_provider(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
) {
    assert_inner_name(case);
    assert_supports(provider, case);

    let temp_dir = tempfile::tempdir().unwrap();
    let archive_path = temp_dir.path().join(format!("data.txt.{}", case.ext));
    (case.create)(&archive_path, CONTENT);

    assert_list_entries(provider, case, &archive_path);
    assert_list_directory(provider, case, &archive_path);
    assert_exists(provider, case, &archive_path);
    assert_read_entry(provider, case, &archive_path);
}

/// The inner file name "drops only the extension and does not change the original spelling".
fn assert_inner_name(case: &SingleFileArchiveCase) {
    let SingleFileArchiveCase {
        label,
        ext,
        inner_name,
        ..
    } = case;
    let upper_ext = ext.to_uppercase();

    assert_eq!(
        inner_name(Path::new(&format!("data.txt.{ext}"))),
        "data.txt",
        "{label}: should drop only .{ext}, keeping the extension from before compression"
    );
    assert_eq!(
        inner_name(Path::new(&format!("archive.{ext}"))),
        "archive",
        "{label}: should drop .{ext} even when it is not a double extension"
    );
    assert_eq!(
        inner_name(Path::new(&format!("DATA.TXT.{upper_ext}"))),
        "DATA.TXT",
        "{label}: the extension check should ignore case and keep the rest of the spelling"
    );
    assert_eq!(
        inner_name(Path::new("plain.txt")),
        "plain.txt",
        "{label}: an extension it does not handle should be returned as is, not stripped"
    );
}

/// The separation between the extensions it handles and the ones it does not.
fn assert_supports(provider: &dyn ArchiveProvider, case: &SingleFileArchiveCase) {
    let label = case.label;
    let expected = case.expected_extensions;

    assert_eq!(
        provider.supported_extensions(),
        expected,
        "{label}: supported_extensions should match the expected value, order included"
    );

    for ext in expected {
        assert!(
            provider.supports(Path::new(&format!("file.{ext}"))),
            "{label}: should handle .{ext}, which is listed in supported_extensions"
        );
        assert!(
            provider.supports(Path::new(&format!("file.{}", ext.to_uppercase()))),
            "{label}: should also handle the uppercase spelling of .{ext}"
        );
        assert!(
            !provider.supports(Path::new(&format!("file.tar.{ext}"))),
            "{label}: .tar.{ext} belongs to TarArchiveProvider, so it should be excluded"
        );
    }

    for ext in KNOWN_ARCHIVE_EXTENSIONS {
        if expected.contains(ext) {
            continue;
        }
        assert!(
            !provider.supports(Path::new(&format!("file.{ext}"))),
            "{label}: .{ext} belongs to another provider, so it must not be picked up"
        );
    }
}

/// The listing result is always one entry, and the size and date-time it reports follow the
/// information the format holds.
fn assert_list_entries(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;
    let entries = provider
        .list_entries(archive_path, None)
        .unwrap_or_else(|e| panic!("{label}: list_entries failed: {e}"));

    assert_eq!(
        entries.len(),
        1,
        "{label}: a single-file compression returns exactly one entry"
    );
    let entry = &entries[0];
    assert_eq!(entry.name, "data.txt", "{label}: entry name");
    assert_eq!(
        entry.path, entry.name,
        "{label}: the path of list_entries is the full path (= the same value as name)"
    );
    assert!(!entry.is_dir, "{label}: a single file is not a directory");

    if case.reports_size {
        assert_eq!(
            entry.size,
            CONTENT.len() as u64,
            "{label}: the extracted size should be read from the format"
        );
    } else {
        assert_eq!(
            entry.size, 0,
            "{label}: a format with no extracted size gives 0 (not filled with a guess)"
        );
    }

    let archive_size = std::fs::metadata(archive_path)
        .unwrap_or_else(|e| panic!("{label}: cannot get the metadata of the archive: {e}"))
        .len();
    if case.reports_compressed_size {
        assert_eq!(
            entry.compressed_size, archive_size,
            "{label}: the compressed size is the size of the archive file itself"
        );
    } else {
        assert_eq!(
            entry.compressed_size, 0,
            "{label}: a format that does not report the compressed size gives 0"
        );
    }

    assert!(
        entry.last_modified.is_some(),
        "{label}: the last modification time should be obtainable"
    );
}

/// The root is the listing result itself, and a lower directory is always empty.
fn assert_list_directory(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;

    let root = provider
        .list_directory(archive_path, Path::new(""), None)
        .unwrap_or_else(|e| panic!("{label}: list_directory(root) failed: {e}"));
    assert_eq!(
        root.len(),
        1,
        "{label}: directly under the root is one entry only"
    );
    assert_eq!(
        root[0].name, "data.txt",
        "{label}: the name of the entry directly under the root"
    );
    assert!(
        !root[0].is_dir,
        "{label}: the entry directly under the root is not a directory"
    );

    let sub = provider
        .list_directory(archive_path, Path::new("some/dir"), None)
        .unwrap_or_else(|e| panic!("{label}: list_directory(lower) failed: {e}"));
    assert!(
        sub.is_empty(),
        "{label}: a single-file compression has no lower directory"
    );
}

/// Only the root and the sole entry exist.
fn assert_exists(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;
    assert!(
        provider.exists(archive_path, Path::new(""), None).unwrap(),
        "{label}: the root (empty path) always exists"
    );
    assert!(
        provider
            .exists(archive_path, Path::new("data.txt"), None)
            .unwrap(),
        "{label}: the sole entry exists"
    );
    assert!(
        !provider
            .exists(archive_path, Path::new("other.txt"), None)
            .unwrap(),
        "{label}: an entry with a different name does not exist"
    );
}

/// The extraction result matches the original contents, and a different name is an error.
///
/// The `test_*_read_entry` of each provider used to be wrapped in `feature = "file-viewer"`, but
/// `read_entry` is also used to take out nested archives, so it is always compiled (see the doc of
/// `ArchiveProvider::read_entry`). CI runs with the default features, so if it stayed gated, only
/// this part of the contract would go unverified.
fn assert_read_entry(
    provider: &dyn ArchiveProvider,
    case: &SingleFileArchiveCase,
    archive_path: &Path,
) {
    let label = case.label;
    let content = provider
        .read_entry(archive_path, Path::new("data.txt"), None)
        .unwrap_or_else(|e| panic!("{label}: read_entry failed: {e}"));
    assert_eq!(
        content, CONTENT,
        "{label}: the extraction result should match the original contents"
    );

    assert!(
        provider
            .read_entry(archive_path, Path::new("other.txt"), None)
            .is_err(),
        "{label}: reading an entry with a different name should be an error"
    );
}
