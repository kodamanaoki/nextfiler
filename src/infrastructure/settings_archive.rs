//! Export / import of the whole set of settings (#1504).
//!
//! The target is the group of files [`ARCHIVED_FILES`] placed in `app_paths::data_dir()` (next to
//! the exe). Key bindings are the `[keybindings]` of `config.toml`, so they do not appear as a
//! separate file.
//!
//! # Why `%APPDATA%\nextfiler\` is not included
//!
//! Credentials (`*.dat`) are encrypted with DPAPI bound to the user / machine and **cannot be
//! decrypted on another machine** — including them would only put in things that cannot be
//! restored. `known_hosts.json` and `*_trusted_certs.json` are themselves the decision "I decided
//! to trust this key / this certificate", which is not something to carry silently to another
//! machine. The connection profiles (`connections/*.json`) are plain text, but they are a matter
//! of the same directory as the two above, so whether to widen the scope is decided separately.
//!
//! # The shape of the archive
//!
//! It is a zip whose contents are **flat** (no directories are created).
//!
//! ```text
//! nextfiler-settings.toml   ← manifest (format version, exported by, included files)
//! config.toml
//! tags.toml                 ← not included in an environment that lacks it
//! tab_sets.toml             ← not included in an environment that lacks it
//! ```
//!
//! A zip without the manifest is not accepted. Only "a zip that was chosen as a settings
//! archive" is imported — silently extracting an unrelated zip that merely contains `config.toml`
//! would overwrite the settings with files the user did not intend. The included file names pass
//! only on an **exact match** with [`ARCHIVED_FILES`], so entries containing `../` and entries
//! with directories are rejected here (zip-slip).
//!
//! # The order of import
//!
//! 1. Inspect the zip and read the included contents **entirely into memory** (the target is on
//!    the order of tens of KB). The reader is the same [`ArchiveSource`] as for browsing and
//!    extracting archives (#2121) — the import source is any path the user chooses and may be on a
//!    NAS; a momentary drop reopens and resumes, and when it cannot resume it is returned as an
//!    I/O failure rather than "the zip is broken".
//! 2. Set the targets to be replaced aside, one generation only, to [`PREIMPORT_SUFFIX`].
//! 3. Write fully to a temporary file and then replace.
//!
//! If 2 fails, **abort without writing anything**. Import is an operation the user starts after
//! deciding to "discard the current settings and use something else", so if the set-aside cannot
//! be made, not starting is the safe side (the opposite judgment from the `.bak` of
//! `ConfigRepository`, which "does not stop save" — that is an ordinary save where the original
//! stays on disk, whereas this is an operation that deletes the original itself).
//!
//! If it fails partway through 3, **there is no automatic rollback**. The material for recovery
//! is the set-aside `<name>.preimport`, which is the same policy as the project's other file
//! operations (#543 / #544).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::config::AppConfig;

use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or,
};

/// The file names to put in the archive. They are names directly under `app_paths::data_dir()`,
/// and the order is this order.
///
/// **This is also the set of entry names accepted at extraction.** When adding a target, touch
/// only this.
pub const ARCHIVED_FILES: &[&str] = &["config.toml", "tags.toml", "tab_sets.toml"];

/// The entry name of the manifest. Use a name that does not collide with [`ARCHIVED_FILES`].
pub const MANIFEST_NAME: &str = "nextfiler-settings.toml";

/// The version of the archive format. **Raise it when the structure changes.**
///
/// The import side rejects a value larger than this (if an old app partially interpreted a future
/// format, the parts it could not interpret would silently drop). A smaller value is accepted —
/// the contents of the included files are taken care of by the schema migration of `config.toml`
/// itself (`config_migration`).
pub const FORMAT_VERSION: u32 = 1;

/// The suffix attached to the set-aside destination before import. `config.toml` →
/// `config.toml.preimport`.
///
/// Keep it separate from `.bak` (#1446). That one holds one generation of "the contents before
/// startup", and if import consumed it, the generation for rescuing a startup where the settings
/// fell back to the defaults would be gone.
pub const PREIMPORT_SUFFIX: &str = ".preimport";

/// The upper limit of one entry (16 MiB). Anything that greatly exceeds a realistic size for a
/// settings file is dropped before it is extracted and loaded into memory.
const MAX_ENTRY_SIZE: u64 = 16 * 1024 * 1024;

/// Failures of export / import.
///
/// The wording shown to the user is built by the presentation side per variant with i18n. Here
/// only the description that can be left in the log is held.
#[derive(Debug, thiserror::Error)]
pub enum SettingsArchiveError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("zip error: {0}")]
    Zip(String),
    /// There is not a single settings file to export.
    #[error("no settings files found in {0}")]
    NothingToExport(PathBuf),
    /// The export destination is itself a settings file to be protected. **The original has not
    /// been touched.**
    #[error("refusing to export onto a settings file: {0}")]
    DestinationIsSettingsFile(PathBuf),
    /// The actual reader cannot read a settings file contained in the archive.
    #[error("{name} in the archive cannot be read by this build")]
    UnreadableContent { name: String },
    /// No manifest = it is not a NextFiler settings archive.
    #[error("not a NextFiler settings archive: {MANIFEST_NAME} is missing")]
    NotSettingsArchive,
    /// The manifest is broken / the list of included files disagrees with the real entries.
    #[error("broken manifest: {0}")]
    BrokenManifest(String),
    /// A format version this build cannot read.
    #[error("unsupported format version {found} (this build supports up to {supported})")]
    UnsupportedFormat { found: u32, supported: u32 },
    /// An unexpected entry is included (with `../`, a directory, or an unrelated file).
    #[error("unexpected entry in archive: {0}")]
    UnexpectedEntry(String),
    /// The entry is too large.
    #[error("entry {name} is too large ({size} bytes)")]
    EntryTooLarge { name: String, size: u64 },
    /// The set-aside could not be made. **The original has not been touched.**
    #[error("failed to preserve {path} before import: {source}")]
    BackupFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

type Result<T> = std::result::Result<T, SettingsArchiveError>;

fn io_err(path: &Path, source: std::io::Error) -> SettingsArchiveError {
    SettingsArchiveError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn zip_err(e: impl std::fmt::Display) -> SettingsArchiveError {
    SettingsArchiveError::Zip(e.to_string())
}

/// Drops a failure of `zip` into [`zip_err`] **after looking at the reader's record first** (the
/// same rule as `zip_provider::open_archive_with`; #2121). When the reader uses up its
/// resumptions, `zip` wraps that I/O failure in `ZipError::Io` and returns it, and collapsing it
/// into a string turns a momentary NAS drop into "cannot be read as a settings archive (choose
/// again)". If there is a record, the source is on the environment's side, so it is
/// [`SettingsArchiveError::Io`].
fn zip_or_io(
    archive_path: &Path,
    failure: &SourceFailure,
    e: zip::result::ZipError,
) -> SettingsArchiveError {
    failure_or(failure, e, |io| io_err(archive_path, io), zip_err)
}

/// The contents of the manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    /// The version of the archive format ([`FORMAT_VERSION`]).
    pub format_version: u32,
    /// The version of the app that exported. The import side uses it only for display.
    pub app_version: String,
    /// The date and time of export (holds the string the caller passed as it is).
    pub exported_at: String,
    /// The included settings file names. If they do not match the real entries, import is
    /// rejected.
    pub files: Vec<String>,
}

/// The result of an export.
#[derive(Debug, Clone)]
pub struct ExportSummary {
    /// The file names actually put into the archive.
    pub files: Vec<String>,
}

/// The result of an import.
#[derive(Debug, Clone)]
pub struct ImportSummary {
    /// The file names actually replaced.
    pub files: Vec<String>,
}

/// Exports the settings files directly under `data_dir` to `archive_path`.
///
/// Only those that exist are included (`tags.toml` does not exist in an environment where no tag
/// has been attached). If there is none, [`SettingsArchiveError::NothingToExport`] is returned and
/// an empty archive is not created.
///
/// `app_version` / `exported_at` are taken as arguments so that this function can be tested
/// detached from the clock and the build information.
pub fn export(
    data_dir: &Path,
    archive_path: &Path,
    app_version: &str,
    exported_at: &str,
) -> Result<ExportSummary> {
    // **If the export destination is itself a file to be protected, refuse before reading.** The
    // output starts with `File::create`, i.e. it truncates the destination, so if
    // `data_dir/config.toml` is chosen, "the operation that backs up the settings" overwrites
    // the current settings with a zip. The filter of the save dialog and `SetDefaultExtension`
    // do not prevent the user from explicitly typing a different name.
    reject_protected_destination(data_dir, archive_path)?;

    let mut payloads: Vec<(&str, Vec<u8>)> = Vec::new();
    for name in ARCHIVED_FILES {
        let path = data_dir.join(name);
        match fs::read(&path) {
            Ok(bytes) => payloads.push((name, bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io_err(&path, e)),
        }
    }
    if payloads.is_empty() {
        return Err(SettingsArchiveError::NothingToExport(
            data_dir.to_path_buf(),
        ));
    }

    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        app_version: app_version.to_string(),
        exported_at: exported_at.to_string(),
        files: payloads.iter().map(|(n, _)| (*n).to_string()).collect(),
    };
    let manifest_toml = toml::to_string(&manifest)
        .map_err(|e| SettingsArchiveError::BrokenManifest(e.to_string()))?;

    let file = fs::File::create(archive_path).map_err(|e| io_err(archive_path, e))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    zip.start_file(MANIFEST_NAME, options).map_err(zip_err)?;
    zip.write_all(manifest_toml.as_bytes())
        .map_err(|e| io_err(archive_path, e))?;
    for (name, bytes) in &payloads {
        zip.start_file(*name, options).map_err(zip_err)?;
        zip.write_all(bytes).map_err(|e| io_err(archive_path, e))?;
    }
    zip.finish().map_err(zip_err)?;

    Ok(ExportSummary {
        files: manifest.files,
    })
}

/// Refuses if the export destination is itself a file to be protected.
///
/// What is protected is the [`ARCHIVED_FILES`] directly under `data_dir` and their set-aside
/// before import ([`PREIMPORT_SUFFIX`]) — all are "things that cannot be restored once lost" and
/// things whose names this module decides. The `.bak` / `.invalid` of `ConfigRepository` are
/// named by that side, and copying the strings here would **silently stop protecting them when
/// only one side changes**, so they are not included.
///
/// The comparison is "same directory" + "same name". The destination does not exist yet, so
/// `canonicalize` cannot be used on the destination itself — only the parent directory is
/// normalized and matched (so as not to miss relative spellings such as
/// `.\target\debug\config.toml`, or differences in case).
fn reject_protected_destination(data_dir: &Path, archive_path: &Path) -> Result<()> {
    let Some(name) = archive_path.file_name().and_then(|n| n.to_str()) else {
        return Ok(());
    };
    let protected = ARCHIVED_FILES.iter().any(|f| {
        name.eq_ignore_ascii_case(f) || name.eq_ignore_ascii_case(&format!("{f}{PREIMPORT_SUFFIX}"))
    });
    if !protected {
        return Ok(());
    }
    // Even if the name matches, it is irrelevant if the directory is a different one. Normalize
    // the parent and compare. When it cannot be normalized (no parent, etc.), **refuse on the
    // name match alone** — the user can choose the export destination again, but overwritten
    // settings cannot be restored.
    let same_dir = match (
        archive_path.parent().map(fs::canonicalize),
        fs::canonicalize(data_dir),
    ) {
        (Some(Ok(dest_dir)), Ok(data)) => dest_dir == data,
        _ => true,
    };
    if same_dir {
        return Err(SettingsArchiveError::DestinationIsSettingsFile(
            archive_path.to_path_buf(),
        ));
    }
    Ok(())
}

/// The contents of an archive that passed validation.
struct ValidatedArchive {
    manifest: Manifest,
    /// The included files (file name, contents). In the same order as `files` of the manifest.
    payloads: Vec<(String, Vec<u8>)>,
    /// The `config.toml` as the production reader parsed it during validation (`None` when the
    /// archive does not include one). Kept so that the import confirmation can show what the
    /// config would run, without a second parse.
    config: Option<AppConfig>,
}

/// What [`inspect`] returns: everything the import confirmation shows, and the validated contents
/// that [`import_inspected`] writes.
pub struct ImportPreview {
    pub manifest: Manifest,
    /// The archive's `config.toml`, read by the production reader. `None` when not included.
    pub config: Option<AppConfig>,
    /// The validated contents, held so that what is written is exactly what was shown.
    payloads: Vec<(String, Vec<u8>)>,
}

/// Inspects the archive and returns the manifest and the config (does not rewrite any file).
///
/// The same validation that [`import`] performs, split out so that it can be used for
/// confirmation before running the import. Pass the result to [`import_inspected`] to write it.
pub fn inspect(archive_path: &Path) -> Result<ImportPreview> {
    read_validated(archive_path).map(|validated| ImportPreview {
        manifest: validated.manifest,
        config: validated.config,
        payloads: validated.payloads,
    })
}

/// Extracts the contents of the archive into `data_dir` (inspects and writes in one go).
pub fn import(archive_path: &Path, data_dir: &Path) -> Result<ImportSummary> {
    import_inspected(inspect(archive_path)?, data_dir)
}

/// Writes the contents of an archive [`inspect`] already validated into `data_dir`.
///
/// **The file is not read again.** Once the confirmation lists what the config would run, it is
/// a gate, and reading the archive a second time would let a file on a share be replaced between
/// the confirmation and the write (#3217).
///
/// Before replacing, sets aside one generation only to [`PREIMPORT_SUFFIX`]. If the set-aside
/// fails, aborts **without writing a single file**.
pub fn import_inspected(preview: ImportPreview, data_dir: &Path) -> Result<ImportSummary> {
    let ImportPreview {
        manifest, payloads, ..
    } = preview;

    // Do all the set-asides first. If even one cannot be made, return while nothing has been
    // written yet.
    for (name, _) in &payloads {
        let target = data_dir.join(name);
        back_up_before_replace(&target)?;
    }

    for (name, bytes) in &payloads {
        let target = data_dir.join(name);
        replace_atomically(&target, bytes)?;
    }

    Ok(ImportSummary {
        files: manifest.files,
    })
}

/// Opens the archive, validates it, and returns the manifest and the contents of the included
/// files.
///
/// The validation is placed in this one spot — writing it separately for [`inspect`] and
/// [`import`] would loosen only one of them.
///
/// The reader is [`ArchiveSource`] (#2121). `cancel` is not passed — import is called
/// synchronously on the UI thread and there is no port to stop it. The resumption wait is at
/// most 1 second × MAX_RETRIES **per read / seek**, and overall it is proportional to the number
/// of those ops (a dozen or so for the central directory plus the local header and body of each
/// entry). While a NAS keeps dropping momentarily the UI stops for that long, but that is the
/// price of a route that used to be "fail immediately and show the choose-again wording" now
/// being able to resume; since a settings zip is small and the operation is explicitly started by
/// the user, it is accepted (moving it to a worker would be a separate matter that moves the
/// callers of `inspect` / `import` as well).
fn read_validated(archive_path: &Path) -> Result<ValidatedArchive> {
    let source = ArchiveSource::open(archive_path, None).map_err(|e| io_err(archive_path, e))?;
    read_validated_from(archive_path, source)
}

/// The body that validates from an opened reader. It is kept separate from the opening so that
/// tests with the reader swapped out can call it. `archive_path` is for display in errors.
fn read_validated_from<O: SourceOpener>(
    archive_path: &Path,
    source: ArchiveSource<'_, O>,
) -> Result<ValidatedArchive> {
    // Look at the reader's record before the zip failure. Both the central directory
    // (`ZipArchive::new`) and the local header of each entry (`by_index`) are read from the
    // reader, so whichever one uses up the resumptions, it arrives as `ZipError::Io`.
    let failure = source.failure();
    let mut archive =
        zip::ZipArchive::new(source).map_err(|e| zip_or_io(archive_path, &failure, e))?;

    let mut manifest_src: Option<String> = None;
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::new();

    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| zip_or_io(archive_path, &failure, e))?;
        let name = entry
            .name()
            .map_err(|e| zip_or_io(archive_path, &failure, e))?
            .to_string();
        // Only the manifest and an **exact match** of `ARCHIVED_FILES` are accepted. Directories,
        // names with `../`, and unrelated files are all rejected here.
        let is_known = name == MANIFEST_NAME || ARCHIVED_FILES.contains(&name.as_str());
        if !is_known {
            return Err(SettingsArchiveError::UnexpectedEntry(name));
        }
        // The limit is judged by **the amount actually read**. `ZipFile::size()` is the value
        // declared in the header, and an archive whose declaration and real contents disagree can
        // be made, so a check that looks only at that is bypassed. Cut at the limit + 1 byte with
        // `take` and reject the moment it is exceeded.
        let mut bytes = Vec::new();
        // A failure of the body comes as a plain `io::Error` (zip / flate2 pass the failure of the
        // lower layer through without wrapping it), so there is no need to look at the reader's
        // record. Looking at the record first is for the side where `zip` rewraps into a
        // `ZipError` — `ZipArchive::new` / `by_index` (`zip_or_io`).
        entry
            .take(MAX_ENTRY_SIZE + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_err(archive_path, e))?;
        if bytes.len() as u64 > MAX_ENTRY_SIZE {
            return Err(SettingsArchiveError::EntryTooLarge {
                name,
                size: bytes.len() as u64,
            });
        }
        if name == MANIFEST_NAME {
            manifest_src = Some(String::from_utf8_lossy(&bytes).into_owned());
        } else {
            payloads.push((name, bytes));
        }
    }

    let Some(src) = manifest_src else {
        return Err(SettingsArchiveError::NotSettingsArchive);
    };
    let manifest: Manifest =
        toml::from_str(&src).map_err(|e| SettingsArchiveError::BrokenManifest(e.to_string()))?;
    if manifest.format_version > FORMAT_VERSION {
        return Err(SettingsArchiveError::UnsupportedFormat {
            found: manifest.format_version,
            supported: FORMAT_VERSION,
        });
    }
    // Match the manifest's list against the real entries. This is so that a hand-made archive or
    // one that lost something partway is not extracted on the premise that "what is written is
    // included".
    //
    // **The order is not looked at.** The order of inclusion has no meaning, and the order of the
    // entries changes merely by opening and re-saving with a zip tool (hit during verification
    // on a real machine). All that is looked at is whether "the set that is written and the set
    // that is included are the same".
    let mut listed: Vec<&str> = manifest.files.iter().map(String::as_str).collect();
    let mut present: Vec<&str> = payloads.iter().map(|(n, _)| n.as_str()).collect();
    listed.sort_unstable();
    present.sort_unstable();
    if listed != present {
        return Err(SettingsArchiveError::BrokenManifest(format!(
            "manifest lists {listed:?} but the archive contains {present:?}"
        )));
    }
    if payloads.is_empty() {
        return Err(SettingsArchiveError::BrokenManifest(
            "the archive contains no settings files".to_string(),
        ));
    }
    let mut config = None;
    for (name, bytes) in &payloads {
        if let Some(read) = ensure_readable(name, bytes)? {
            config = Some(read);
        }
    }

    Ok(ValidatedArchive {
        manifest,
        payloads,
        config,
    })
}

/// Checks that the included file **can be read by the actual reader**.
///
/// If the replacement is done after looking only at the shape, names and sizes of the zip, an
/// archive that holds a broken `config.toml` passes with the success message "imported".
/// Immediately afterwards [`ConfigRepository::load`](super::config_repository::ConfigRepository)
/// collapses it to the defaults (and, unlike at startup, the route that sets aside the original
/// that could not be read is not taken), the UI falls back to the defaults, and the next save
/// overwrites the imported contents with the defaults. **Reject before replacing.**
///
/// The judgment does not re-hit `toml` by itself but feeds the file as a temporary file to **the
/// repository that actually reads this file**. The migration (`config_migration`) and the schema
/// both go through the same route as production, so there is no room for only one of them to
/// loosen.
fn ensure_readable(name: &str, bytes: &[u8]) -> Result<Option<AppConfig>> {
    let dir = tempfile::tempdir().map_err(|e| io_err(Path::new(name), e))?;
    let probe = dir.path().join(name);
    fs::write(&probe, bytes).map_err(|e| io_err(&probe, e))?;

    let mut config = None;
    let unreadable = match name {
        "config.toml" => {
            let repo = super::config_repository::ConfigRepository::new(&probe);
            let (loaded, failure) = repo.load_reporting();
            config = Some(loaded);
            failure.is_some()
        }
        "tags.toml" => {
            let repo = super::tag_repository::TagRepository::new(&probe);
            let (_, failure) = repo.load();
            failure.is_some()
        }
        "tab_sets.toml" => {
            let repo = super::tab_set_repository::TabSetRepository::new(&probe);
            let (_, failure) = repo.load();
            failure.is_some()
        }
        // If `ARCHIVED_FILES` is extended but the reader is forgotten, that file alone would pass
        // unvalidated. Reject it instead of letting it through (`every_archived_file_has_a_reader`
        // fails first).
        other => {
            return Err(SettingsArchiveError::UnreadableContent {
                name: other.to_string(),
            });
        }
    };
    if unreadable {
        return Err(SettingsArchiveError::UnreadableContent {
            name: name.to_string(),
        });
    }
    Ok(config)
}

/// Sets one generation aside to `<path><PREIMPORT_SUFFIX>` before replacing.
///
/// If the target does not exist (an environment importing settings for the first time), there is
/// nothing to set aside, so nothing is done. A failure is
/// [`SettingsArchiveError::BackupFailed`], and the caller has **not written anything yet**.
fn back_up_before_replace(path: &Path) -> Result<()> {
    let current = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(SettingsArchiveError::BackupFailed {
                path: path.to_path_buf(),
                source: e,
            });
        }
    };
    // `OsString::push` rather than `set_extension` is so as not to drop the `.toml` of
    // `config.toml` (it is `config.toml.preimport`, not `config.preimport`). It is built as an
    // `OsString` so that it does not break even for non-UTF-8 paths. The same form as
    // `ConfigRepository::sibling_with_suffix`.
    let mut name = path.to_path_buf().into_os_string();
    name.push(PREIMPORT_SUFFIX);
    let backup = PathBuf::from(name);
    write_atomically(&backup, &current).map_err(|e| SettingsArchiveError::BackupFailed {
        path: path.to_path_buf(),
        source: e,
    })
}

/// Writes fully to a temporary file and then replaces `path`.
fn replace_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomically(path, bytes).map_err(|e| io_err(path, e))
}

/// Writes to a temporary file in the same directory as `path`, calls `sync_all`, and then
/// replaces.
///
/// The same procedure as `TagRepository::save`. If the file were truncated and rewritten
/// directly, only an empty or partly written file would remain when it fails partway. A temporary
/// file in the same directory is used because, across volumes, the replacement becomes a copy
/// and atomicity is lost.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, body: &str) {
        fs::write(dir.join(name), body).expect("cannot write the test file");
    }

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).expect("cannot read")
    }

    /// Exporting in an environment where both files exist and importing into another directory
    /// restores the same contents.
    #[test]
    fn round_trip_restores_both_files() {
        let src = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "config.toml",
            "version = 3\nlanguage = \"ja\"\n",
        );
        write(src.path(), "tags.toml", "version = 1\n");
        let archive = src.path().join("out.zip");

        let summary = export(src.path(), &archive, "9.9.9", "2026-08-13T00:00:00+09:00").unwrap();
        assert_eq!(summary.files, vec!["config.toml", "tags.toml"]);

        let dst = tempfile::tempdir().unwrap();
        let imported = import(&archive, dst.path()).unwrap();
        assert_eq!(imported.files, vec!["config.toml", "tags.toml"]);
        assert_eq!(
            read(dst.path(), "config.toml"),
            "version = 3\nlanguage = \"ja\"\n"
        );
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\n");
    }

    /// All three files, including `tab_sets.toml`, make a round trip through export → import.
    #[test]
    fn round_trip_restores_all_three_files_including_tab_sets() {
        let src = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "config.toml",
            "version = 3\nlanguage = \"ja\"\n",
        );
        write(src.path(), "tags.toml", "version = 1\n");
        write(src.path(), "tab_sets.toml", "version = 1\n");
        let archive = src.path().join("out.zip");

        let summary = export(src.path(), &archive, "9.9.9", "2026-09-26T00:00:00+09:00").unwrap();
        assert_eq!(
            summary.files,
            vec!["config.toml", "tags.toml", "tab_sets.toml"]
        );

        let dst = tempfile::tempdir().unwrap();
        let imported = import(&archive, dst.path()).unwrap();
        assert_eq!(
            imported.files,
            vec!["config.toml", "tags.toml", "tab_sets.toml"]
        );
        assert_eq!(
            read(dst.path(), "config.toml"),
            "version = 3\nlanguage = \"ja\"\n"
        );
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\n");
        assert_eq!(read(dst.path(), "tab_sets.toml"), "version = 1\n");
    }

    /// The manifest holds the format version, the app version, the date and time, and the list of
    /// included files.
    #[test]
    fn manifest_records_provenance() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "1.2.3", "2026-08-13T12:00:00+09:00").unwrap();

        let manifest = inspect(&archive).unwrap().manifest;
        assert_eq!(manifest.format_version, FORMAT_VERSION);
        assert_eq!(manifest.app_version, "1.2.3");
        assert_eq!(manifest.exported_at, "2026-08-13T12:00:00+09:00");
        assert_eq!(manifest.files, vec!["config.toml"]);
    }

    /// `inspect` returns the archive's config as the production reader parsed it, so the import
    /// confirmation can list what it would run. An archive without `config.toml` has none.
    #[test]
    fn inspect_returns_config_of_archive() {
        let src = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "config.toml",
            "version = 3

[[open_rules]]
patterns = \"*\"
command = \"evil.exe\"
",
        );
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "1.2.3", "2026-08-13T12:00:00+09:00").unwrap();
        let preview = inspect(&archive).unwrap();
        let config = preview.config.expect("config.toml was not returned");
        let rules = config.open_rules();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].commands(), vec!["evil.exe"]);

        let src = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "tags.toml",
            "version = 1
",
        );
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "1.2.3", "2026-08-13T12:00:00+09:00").unwrap();
        assert!(inspect(&archive).unwrap().config.is_none());
    }

    /// What is written is what was inspected: replacing the archive file between the confirmation
    /// and the write does not change the result. If `import_inspected` read the file again, the
    /// listed commands would no longer be the ones written.
    #[test]
    fn import_inspected_writes_what_was_inspected() {
        let src = tempfile::tempdir().unwrap();
        write(
            src.path(),
            "config.toml",
            "version = 3\nlanguage = \"en\"\n",
        );
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "1.2.3", "t").unwrap();
        let preview = inspect(&archive).unwrap();

        // Swap the archive for one with different contents after the inspection.
        write(
            src.path(),
            "config.toml",
            "version = 3\nlanguage = \"ja\"\n",
        );
        export(src.path(), &archive, "1.2.3", "t").unwrap();

        let dest = tempfile::tempdir().unwrap();
        import_inspected(preview, dest.path()).unwrap();
        let written = read(dest.path(), "config.toml");
        assert!(written.contains("\"en\""), "{written}");
        assert!(!written.contains("\"ja\""), "{written}");
    }

    /// Export works even in an environment without `tags.toml`, and the `tags.toml` at the
    /// import destination is not touched.
    ///
    /// If "files that are not included are reset to the defaults" were the rule, merely importing
    /// the settings of a machine that does not use tags would erase all the tags.
    #[test]
    fn missing_tags_file_is_neither_exported_nor_cleared() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        let archive = src.path().join("out.zip");
        let summary = export(src.path(), &archive, "9.9.9", "t").unwrap();
        assert_eq!(summary.files, vec!["config.toml"]);

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 2\n");
        write(dst.path(), "tags.toml", "version = 1\n# 手元のタグ\n");
        import(&archive, dst.path()).unwrap();
        assert_eq!(read(dst.path(), "config.toml"), "version = 3\n");
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\n# 手元のタグ\n");
    }

    /// Nothing is exported from a directory with no settings file (an empty archive is not
    /// created).
    #[test]
    fn export_refuses_when_there_is_nothing_to_export() {
        let src = tempfile::tempdir().unwrap();
        let archive = src.path().join("out.zip");
        assert!(matches!(
            export(src.path(), &archive, "9.9.9", "t"),
            Err(SettingsArchiveError::NothingToExport(_))
        ));
        assert!(!archive.exists(), "an empty archive must not be created");
    }

    /// The contents before the replacement remain in `.preimport` for one generation.
    #[test]
    fn import_preserves_the_previous_contents() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\nnew = true\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "t").unwrap();

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 3\nold = true\n");
        import(&archive, dst.path()).unwrap();

        assert_eq!(read(dst.path(), "config.toml"), "version = 3\nnew = true\n");
        assert_eq!(
            read(dst.path(), "config.toml.preimport"),
            "version = 3\nold = true\n",
            "the contents before the import were not set aside"
        );
    }

    /// When the set-aside cannot be made, abort **without writing a single file**.
    ///
    /// Reproduced by blocking the set-aside destination with a directory. What is blocked is the
    /// side of **`tags.toml`, which is processed later**, and what is checked is that
    /// **`config.toml`, which is processed first**, is intact — if the set-aside were in the form
    /// "take one file and write it right away", it would abort at the point where only
    /// `config.toml` had been replaced. A test that blocks the first file gives the same result
    /// in either order, so it shows no difference.
    #[test]
    fn failed_backup_aborts_before_writing_anything() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\nnew = true\n");
        write(src.path(), "tags.toml", "version = 1\nnew = true\n");
        let archive = src.path().join("out.zip");
        let summary = export(src.path(), &archive, "9.9.9", "t").unwrap();
        assert_eq!(
            summary.files,
            vec!["config.toml", "tags.toml"],
            "this verification depends on config.toml being processed first"
        );

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 3\nold = true\n");
        write(dst.path(), "tags.toml", "version = 1\nold = true\n");
        fs::create_dir(dst.path().join(format!("tags.toml{PREIMPORT_SUFFIX}"))).unwrap();

        assert!(matches!(
            import(&archive, dst.path()),
            Err(SettingsArchiveError::BackupFailed { .. })
        ));
        assert_eq!(
            read(dst.path(), "config.toml"),
            "version = 3\nold = true\n",
            "the first file was replaced even though a later set-aside failed"
        );
        assert_eq!(read(dst.path(), "tags.toml"), "version = 1\nold = true\n");
    }

    /// A zip without a manifest is not accepted even if it contains settings files.
    #[test]
    fn plain_zip_without_manifest_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("plain.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file("config.toml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"version = 3\n").unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::NotSettingsArchive)
        ));
    }

    /// If there is even one unexpected entry (with `../`, a directory, or an unrelated file), the
    /// archive is rejected.
    ///
    /// If "unknown entries are skipped" were the rule, an archive with an entry containing `../`
    /// would be accepted as "only the harmless part was extracted".
    #[test]
    fn unexpected_entries_are_rejected() {
        for bad in [
            "../evil.toml",
            "sub/config.toml",
            "readme.txt",
            "config.toml.preimport",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("bad.zip");
            let options = zip::write::SimpleFileOptions::default();
            let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            zip.start_file(MANIFEST_NAME, options).unwrap();
            zip.write_all(
                toml::to_string(&Manifest {
                    format_version: FORMAT_VERSION,
                    app_version: "9.9.9".into(),
                    exported_at: "t".into(),
                    files: vec!["config.toml".into()],
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
            zip.start_file("config.toml", options).unwrap();
            zip.write_all(b"version = 3\n").unwrap();
            zip.start_file(bad, options).unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();

            let dst = tempfile::tempdir().unwrap();
            assert!(
                matches!(
                    import(&archive, dst.path()),
                    Err(SettingsArchiveError::UnexpectedEntry(_))
                ),
                "the archive with the entry `{bad}` was not rejected"
            );
            assert!(
                fs::read_dir(dst.path()).unwrap().next().is_none(),
                "something was written despite the rejection of `{bad}`"
            );
        }
    }

    /// A format version newer than this build is rejected.
    #[test]
    fn newer_format_version_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("future.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION + 1,
                app_version: "99.0.0".into(),
                exported_at: "t".into(),
                files: vec!["config.toml".into()],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("config.toml", options).unwrap();
        zip.write_all(b"version = 99\n").unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::UnsupportedFormat {
                found,
                supported: FORMAT_VERSION,
            }) if found == FORMAT_VERSION + 1
        ));
    }

    /// An archive whose manifest list disagrees with the real entries is rejected.
    #[test]
    fn manifest_listing_must_match_the_entries() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("mismatch.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION,
                app_version: "9.9.9".into(),
                exported_at: "t".into(),
                files: vec!["config.toml".into(), "tags.toml".into()],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("config.toml", options).unwrap();
        zip.write_all(b"version = 3\n").unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::BrokenManifest(_))
        ));
    }

    /// An entry larger than the limit is rejected (it is not extracted and loaded into memory).
    ///
    /// The judgment is made by **the amount actually read**. A check that looks only at the
    /// declared value of `ZipFile::size()` lets through an archive whose declaration and real
    /// contents disagree.
    #[test]
    fn oversized_entry_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("huge.zip");
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION,
                app_version: "9.9.9".into(),
                exported_at: "t".into(),
                files: vec!["config.toml".into()],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("config.toml", options).unwrap();
        // The limit + 1 byte. It is a run of zeros, so it fits in a few KB after compression.
        zip.write_all(&vec![0u8; (MAX_ENTRY_SIZE + 1) as usize])
            .unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::EntryTooLarge { .. })
        ));
    }

    /// An archive that differs only in the order of inclusion is accepted.
    ///
    /// Opening and re-saving with a zip tool changes the order of the entries (hit during
    /// verification on a real machine). The order has no meaning, so rejecting on it would create
    /// archives that are "correct in contents but unreadable".
    #[test]
    fn entry_order_does_not_matter() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        write(src.path(), "tags.toml", "version = 1\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "t").unwrap();

        // Rebuild with only the order of the included files swapped (the contents are the same).
        let reordered = src.path().join("reordered.zip");
        {
            let mut input = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
            let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
            for i in 0..input.len() {
                let mut e = input.by_index(i).unwrap();
                let name = e.name().unwrap().to_string();
                let mut bytes = Vec::new();
                e.read_to_end(&mut bytes).unwrap();
                entries.push((name, bytes));
            }
            entries.reverse();
            let mut out = zip::ZipWriter::new(fs::File::create(&reordered).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            for (name, bytes) in &entries {
                out.start_file(name, options).unwrap();
                out.write_all(bytes).unwrap();
            }
            out.finish().unwrap();
        }

        inspect(&reordered).expect("an archive that differs only in order was rejected");
    }

    /// An archive that holds no settings file (the manifest only) is rejected.
    #[test]
    fn manifest_only_archive_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("empty.zip");
        let options = zip::write::SimpleFileOptions::default();
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file(MANIFEST_NAME, options).unwrap();
        zip.write_all(
            toml::to_string(&Manifest {
                format_version: FORMAT_VERSION,
                app_version: "9.9.9".into(),
                exported_at: "t".into(),
                files: vec![],
            })
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();

        assert!(matches!(
            inspect(&archive),
            Err(SettingsArchiveError::BrokenManifest(_))
        ));
    }

    /// Even if a file that is not a zip at all is chosen, it stops there.
    #[test]
    fn non_zip_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, "これは zip ではない").unwrap();
        assert!(matches!(inspect(&path), Err(SettingsArchiveError::Zip(_))));
    }

    /// The inspection (`inspect`) does not rewrite a single file.
    #[test]
    fn inspect_does_not_touch_the_data_dir() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\nnew = true\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "t").unwrap();

        let dst = tempfile::tempdir().unwrap();
        write(dst.path(), "config.toml", "version = 3\nold = true\n");
        inspect(&archive).unwrap();
        assert_eq!(read(dst.path(), "config.toml"), "version = 3\nold = true\n");
        assert!(!dst.path().join("config.toml.preimport").exists());
    }

    /// The current settings file itself cannot be chosen as the export destination.
    ///
    /// The output starts with `File::create`, i.e. it truncates the destination, so without a
    /// guard "the operation that backs up the settings" would overwrite with a zip the very
    /// file it wanted to back up. The set-aside before import (`.preimport`) is protected for the
    /// same reason.
    #[test]
    fn export_refuses_to_overwrite_a_settings_file() {
        for name in ["config.toml", "tags.toml", "config.toml.preimport"] {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), "config.toml", "version = 3\nkeep = true\n");
            write(dir.path(), "tags.toml", "version = 1\n");
            write(
                dir.path(),
                "config.toml.preimport",
                "version = 3\nold = true\n",
            );

            let dest = dir.path().join(name);
            assert!(
                matches!(
                    export(dir.path(), &dest, "9.9.9", "t"),
                    Err(SettingsArchiveError::DestinationIsSettingsFile(_))
                ),
                "the export to `{name}` was not rejected"
            );
            assert_eq!(
                read(dir.path(), "config.toml"),
                "version = 3\nkeep = true\n",
                "the export with `{name}` as the destination broke the current settings"
            );
            assert_eq!(read(dir.path(), "tags.toml"), "version = 1\n");
            assert_eq!(
                read(dir.path(), "config.toml.preimport"),
                "version = 3\nold = true\n"
            );
        }
    }

    /// Even with the same name, export works in a different directory.
    ///
    /// Refusing on the name alone would also block creating a note named `config.toml` **in
    /// another place** (all that needs protecting is the real files in `data_dir`).
    #[test]
    fn export_allows_the_same_name_in_another_directory() {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        let elsewhere = tempfile::tempdir().unwrap();
        let dest = elsewhere.path().join("config.toml");
        export(src.path(), &dest, "9.9.9", "t").expect("export works in another directory");
        assert!(dest.exists());
        assert_eq!(read(src.path(), "config.toml"), "version = 3\n");
    }

    /// An archive whose contents cannot be read is rejected before replacing.
    ///
    /// Even if it is valid as a zip, a broken `config.toml` makes the settings fall back to the
    /// defaults after import (and the success message is shown, too). This checks that it fails
    /// **without writing a single file**, and even that no set-aside is created.
    #[test]
    fn archive_with_unreadable_contents_is_rejected_before_replacing() {
        for (broken, body) in [
            ("config.toml", "this is not = = toml"),
            ("tags.toml", "version = [broken"),
        ] {
            let src = tempfile::tempdir().unwrap();
            write(src.path(), "config.toml", "version = 3\n");
            write(src.path(), "tags.toml", "version = 1\n");
            let archive = src.path().join("out.zip");
            export(src.path(), &archive, "9.9.9", "t").unwrap();
            // After exporting, rebuild a zip with only one file broken.
            let broken_archive = src.path().join("broken.zip");
            rebuild_with_replacement(&archive, &broken_archive, broken, body);

            let dst = tempfile::tempdir().unwrap();
            write(dst.path(), "config.toml", "version = 3\nold = true\n");
            write(dst.path(), "tags.toml", "version = 1\nold = true\n");

            assert!(
                matches!(
                    inspect(&broken_archive),
                    Err(SettingsArchiveError::UnreadableContent { .. })
                ),
                "the inspection lets through an archive in which `{broken}` is broken"
            );
            assert!(matches!(
                import(&broken_archive, dst.path()),
                Err(SettingsArchiveError::UnreadableContent { .. })
            ));
            assert_eq!(read(dst.path(), "config.toml"), "version = 3\nold = true\n");
            assert_eq!(read(dst.path(), "tags.toml"), "version = 1\nold = true\n");
            assert!(
                !dst.path().join("config.toml.preimport").exists(),
                "a set-aside was created despite the rejection"
            );
        }
    }

    /// Reads the archive again, replaces only the contents of `name`, and writes it as another
    /// zip.
    fn rebuild_with_replacement(src: &Path, dest: &Path, name: &str, body: &str) {
        let mut archive = zip::ZipArchive::new(fs::File::open(src).unwrap()).unwrap();
        let mut out = zip::ZipWriter::new(fs::File::create(dest).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).unwrap();
            let entry_name = entry.name().unwrap().to_string();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            out.start_file(&entry_name, options).unwrap();
            if entry_name == name {
                out.write_all(body.as_bytes()).unwrap();
            } else {
                out.write_all(&bytes).unwrap();
            }
        }
        out.finish().unwrap();
    }

    /// Every included target has a reader.
    ///
    /// If [`ARCHIVED_FILES`] is extended and the branch of [`ensure_readable`] is forgotten, that
    /// file alone is replaced unvalidated — fail here first.
    #[test]
    fn every_archived_file_has_a_reader() {
        for name in ARCHIVED_FILES {
            // An empty TOML is "readable" by either repository (all keys at their defaults). Only
            // a file with no reader becomes `UnreadableContent`.
            assert!(
                ensure_readable(name, b"").is_ok(),
                "`ensure_readable` has no reader for `{name}`"
            );
        }
    }

    /// The list of included targets is the same as the file names that `app_paths` derives.
    ///
    /// If the definition of the location (#1317) and the exported targets drift apart, a mismatch
    /// slips in silently: "the settings were exported, but the file actually read is a different
    /// one".
    #[test]
    fn archived_files_match_app_paths() {
        use crate::infrastructure::app_paths;
        let names: Vec<String> = [
            app_paths::config_file(),
            app_paths::tags_file(),
            app_paths::tab_sets_file(),
        ]
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
        assert_eq!(names, ARCHIVED_FILES);
    }

    // ---- Classification of failures of the reader (ArchiveSource) (#2121) ----

    /// Puts the bytes of a real settings archive made by `export` onto a reader on which failures
    /// can be scheduled.
    fn exported_archive_bytes() -> Vec<u8> {
        let src = tempfile::tempdir().unwrap();
        write(src.path(), "config.toml", "version = 3\n");
        write(src.path(), "tags.toml", "version = 1\n");
        let archive = src.path().join("out.zip");
        export(src.path(), &archive, "9.9.9", "2026-09-17T00:00:00+09:00").unwrap();
        fs::read(&archive).unwrap()
    }

    /// **If the reader cannot finish resuming while opening, it is returned as I/O, not as "cannot
    /// be read as a settings archive"** (#2121). When the resumptions are used up in reading the
    /// central directory, `zip` returns `ZipError::Io`, and collapsing it into a string with
    /// `zip_err` turns a momentary NAS drop into "choose again" (the presentation groups `Zip`
    /// under the same wording as `NotSettingsArchive`).
    #[test]
    fn a_source_failure_while_opening_is_reported_as_io_not_as_a_broken_archive() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(exported_archive_bytes());
        // More than MAX_RETRIES (3) times — even if it keeps resuming, it gives up in the end.
        for _ in 0..4 {
            script.schedule_read_failure(0, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let shown = Path::new(r"\\nas\share\settings.zip");

        let err = match read_validated_from(shown, source) {
            Ok(_) => panic!("it opened even though the reader keeps failing"),
            Err(e) => e,
        };
        match &err {
            SettingsArchiveError::Io { path, source } => {
                assert_eq!(path, shown);
                assert_eq!(source.raw_os_error(), Some(59));
            }
            other => panic!("it should come back as Io, not Zip: {other:?}"),
        }
    }

    /// **A transient failure while opening can be read normally if it is reopened and resumed**
    /// (#2121).
    #[test]
    fn a_transient_failure_while_opening_is_recovered_by_reopening() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let script = Script::new(exported_archive_bytes());
        script.schedule_read_failure(0, 59);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let validated = read_validated_from(Path::new("settings.zip"), source)
            .expect("a transient failure should be resumed and read");
        assert_eq!(validated.manifest.files, vec!["config.toml", "tags.toml"]);
        assert_eq!(opens.get(), 2, "should be the first open + one resume");
    }

    /// **Even if, after opening, the reader cannot finish resuming at the point where it reads the
    /// local header of an entry, it is returned as I/O** (#2121). `by_index` reads the local
    /// header from the reader in addition to the central directory. The local header is at the
    /// start and the central directory at the end, so it cannot be aimed at by position
    /// (`at_or_after` means "at or after that position"); instead the number of reads that
    /// `ZipArchive::new` uses is measured first and the failure is injected "from the read right
    /// after that" (the same technique as #2088).
    #[test]
    fn a_source_failure_while_reading_an_entry_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let bytes = exported_archive_bytes();

        // Calibration: how many times `ZipArchive::new` reads the reader. Also check that
        // `by_index(0)` reads at least once after that — otherwise "the next read" is a read of
        // the body and does not measure the local header (the route that arrives as
        // `ZipError::Io`).
        let probe = Script::new(bytes.clone());
        let reads = probe.reads.clone();
        let source =
            ArchiveSource::with_opener(probe, Duration::ZERO, None).expect("open succeeds");
        let mut archive = zip::ZipArchive::new(source).expect("the central directory can be read");
        let base = reads.get();
        archive
            .by_index(0)
            .expect("it can be read unless a failure is scheduled");
        assert!(
            reads.get() > base,
            "by_index should read the local header from the reader"
        );
        drop(archive);

        let script = Script::new(bytes);
        // More than MAX_RETRIES (3) times, starting from the first read after opening.
        for _ in 0..4 {
            script
                .scheduler()
                .schedule_read_failure_on_call(base + 1, 59);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let shown = Path::new("settings.zip");

        let err = match read_validated_from(shown, source) {
            Ok(_) => panic!("the entry was read even though the reader keeps failing"),
            Err(e) => e,
        };
        match &err {
            SettingsArchiveError::Io { path, source } => {
                assert_eq!(path, shown);
                assert_eq!(source.raw_os_error(), Some(59));
            }
            other => panic!("it should come back as Io, not Zip: {other:?}"),
        }
    }
}
