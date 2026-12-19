use crate::domain::archive_format::{
    ArchiveFormat, CompressOptions, CompressionLevel, ExtractOptions,
};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{ByteProgressScope, PasswordSource};
use crate::infrastructure::local_filesystem::archive_source::{ArchiveSource, SourceFailure};
use crate::infrastructure::local_filesystem::extract_output::{
    ExtractOutput, OutputMode, OutputOpener, retry_transient_io,
};
use crate::infrastructure::local_filesystem::fat_limit;
use crate::infrastructure::local_filesystem::write_denied;
use crate::infrastructure::sevenz_provider::sevenz_failure_or_io;
use crate::infrastructure::transfer_utils::{
    ProgressCallback, check_cancellation, notify_progress,
};
use crate::infrastructure::zip_provider::{archive_error, zip_failure_or_io};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;

/// One item to write into the archive, expressed independently of the format (#866).
struct PlannedEntry {
    /// Path of the real file or directory.
    path: PathBuf,
    /// Name inside the archive. The separator is always `/`.
    name: String,
    is_dir: bool,
}

/// Context shared by the writers of every format.
struct WriteContext<'a> {
    /// Denominator of the progress display. Directory entries are not included (counted the same
    /// way as when only ZIP existed).
    total_files: usize,
    progress_callback: ProgressCallback<'a>,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
}

/// Walks `srcs` and hands the items to `visit` one at a time, in the order they are written into
/// the archive.
///
/// If the walk were written out per format, the rule "a directory builds its names from the origin
/// `src.parent()`" would be duplicated once per branch, and a fix could land in only one of them,
/// so the walk lives in exactly one place, here. The cancellation check is gathered here for the
/// same reason (the individual writers do not look at it).
///
/// **The items are passed one by one instead of building a list** so that a huge tree given in
/// `srcs` does not make us hold one `PathBuf` + `String` per entry. Even when only ZIP existed,
/// there were two passes, a "counting walk" and a "writing walk", and neither kept the entries.
fn for_each_entry<F>(
    srcs: &[PathBuf],
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    mut visit: F,
) -> Result<(), AppError>
where
    F: FnMut(PlannedEntry) -> Result<(), AppError>,
{
    for src in srcs {
        check_cancellation(cancellation_token)?;

        if !src.exists() {
            continue;
        }

        if src.is_dir() {
            for entry in walkdir::WalkDir::new(src) {
                check_cancellation(cancellation_token)?;

                let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
                let path = entry.path();

                let root_parent = src.parent().unwrap_or(src);
                let name = path
                    .strip_prefix(root_parent)
                    .map_err(|e| AppError::ArchiveError(e.to_string().into()))?
                    .to_string_lossy()
                    .replace('\\', "/");

                if path.is_file() {
                    visit(PlannedEntry {
                        path: path.to_path_buf(),
                        name,
                        is_dir: false,
                    })?;
                } else if !name.is_empty() {
                    visit(PlannedEntry {
                        path: path.to_path_buf(),
                        name,
                        is_dir: true,
                    })?;
                }
            }
        } else if let Some(name) = src.file_name() {
            visit(PlannedEntry {
                path: src.clone(),
                name: name.to_string_lossy().into_owned(),
                is_dir: false,
            })?;
        }
    }

    Ok(())
}

/// Counts the denominator of the progress display (the number of files) up front. Directory
/// entries are not included.
fn count_files(
    srcs: &[PathBuf],
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<usize, AppError> {
    let mut total = 0;
    for_each_entry(srcs, cancellation_token, |entry| {
        if !entry.is_dir {
            total += 1;
        }
        Ok(())
    })?;
    Ok(total)
}

/// Brackets the writing of one file with progress notifications.
///
/// The progress dialog has assumed, since the ZIP-only days, a notification contract of two calls:
/// `processed_bytes = 0` at the start and `processed_bytes = file_size` at completion. So every
/// format goes through this same helper.
fn with_file_progress<F>(
    entry: &PlannedEntry,
    ctx: &WriteContext<'_>,
    processed: &mut usize,
    write: F,
) -> Result<(), AppError>
where
    F: FnOnce() -> Result<(), AppError>,
{
    let file_size = entry.path.metadata().map(|m| m.len()).unwrap_or(0);
    notify_progress(
        ctx.progress_callback,
        ctx.total_files,
        *processed,
        file_size,
        0,
        entry.name.clone(),
        ByteProgressScope::Item,
    );
    write()?;
    *processed += 1;
    notify_progress(
        ctx.progress_callback,
        ctx.total_files,
        *processed,
        file_size,
        file_size,
        entry.name.clone(),
        ByteProgressScope::Item,
    );
    Ok(())
}

// Translates the compression level (#1454) into the number each crate uses.
//
// **Every function has an arm for all 6 levels.** A level that the format does not offer as a
// choice can still arrive (an extension typed into the name field takes precedence over the format
// combo box). `compress_items` snaps the level at its entry via [`ArchiveFormat::nearest_level`],
// but writing `_ => ` or `unreachable!()` here would mean that a future one-line change to how the
// level is snapped silently breaks things or panics. In particular **bzip2 panics outside 1..=9**
// (`bzip2::Compression::new(0)`), so the values themselves are defined rather than relying on
// "this should not happen".
//
// The numbers follow roughly what 7-Zip / DOpus assign to the same step. The priority is that the
// names of the steps ("Fastest", "Normal", "Best") read the same across formats; they are
// not matched to the crates' own defaults.

/// The ZIP compression method and the Deflate level. No compression makes the method itself
/// `Stored` (Deflate level 0 is "a Deflate stream that does not compress", and is slightly larger
/// than storing).
fn zip_method_and_level(level: CompressionLevel) -> (zip::CompressionMethod, Option<i64>) {
    match level {
        CompressionLevel::Store => (zip::CompressionMethod::Stored, None),
        CompressionLevel::Fastest => (zip::CompressionMethod::Deflated, Some(1)),
        CompressionLevel::Fast => (zip::CompressionMethod::Deflated, Some(3)),
        CompressionLevel::Normal => (zip::CompressionMethod::Deflated, Some(6)),
        CompressionLevel::Good => (zip::CompressionMethod::Deflated, Some(8)),
        CompressionLevel::Best => (zip::CompressionMethod::Deflated, Some(9)),
    }
}

/// The content method of 7z. No compression is `COPY`; anything else is an LZMA2 preset.
fn sevenz_content_method(level: CompressionLevel) -> sevenz_rust2::EncoderConfiguration {
    use sevenz_rust2::EncoderMethod;
    use sevenz_rust2::encoder_options::Lzma2Options;

    let preset = match level {
        CompressionLevel::Store => return EncoderMethod::COPY.into(),
        CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    };
    Lzma2Options::from_level(preset).into()
}

/// gzip (Deflate) 0-9. No compression cannot be chosen for the tar family, so it is treated the
/// same as fastest.
fn gzip_level(level: CompressionLevel) -> u32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    }
}

/// bzip2 1-9 (**0 and 10 or more panic**). The value is also the block size (in units of 100 KiB).
fn bzip2_level(level: CompressionLevel) -> u32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    }
}

/// xz presets 0-9. Preset 0 also compresses (it only has a smaller dictionary), so no compression
/// is treated the same as fastest.
fn xz_level(level: CompressionLevel) -> u32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 0,
        CompressionLevel::Fast => 2,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 8,
        CompressionLevel::Best => 9,
    }
}

/// zstd 1-22. Best compression is 19 rather than 22 because 20 and above is "ultra", i.e. the
/// range that also demands a large amount of memory on the extracting side, which is too strong
/// as a default for distributing archives.
fn zstd_level(level: CompressionLevel) -> i32 {
    match level {
        CompressionLevel::Store | CompressionLevel::Fastest => 1,
        CompressionLevel::Fast => 3,
        CompressionLevel::Normal => 6,
        CompressionLevel::Good => 12,
        CompressionLevel::Best => 19,
    }
}

/// Creates the output file of the archive. It is a direct write, so it cannot be elevated. Access
/// denial gets a dedicated message (#2343).
fn create_archive_file(dest: &Path) -> Result<File, AppError> {
    File::create(dest).map_err(|e| write_denied::admin_required_or(AppError::Io(e), dest))
}

fn write_zip(
    srcs: &[PathBuf],
    dest: &Path,
    password: Option<&str>,
    level: CompressionLevel,
    ctx: &WriteContext<'_>,
) -> Result<(), AppError> {
    let file = create_archive_file(dest)?;
    let mut zip = zip::ZipWriter::new(file);
    let (method, compression_level) = zip_method_and_level(level);
    let options = SimpleFileOptions::default()
        .compression_method(method)
        .compression_level(compression_level)
        .unix_permissions(0o755);
    // Directory entries are not locked with the key (#1650). Their content is 0 bytes, so there is
    // no secret in them, while the interpretation of "a zero-length AES stream" varies between
    // implementations. Being able to open the archive in 7-Zip / Explorer takes priority, so
    // encryption is applied to file entries only.
    // The key is turned into a byte string in the ANSI code page (#2178.
    // [`zip_utils::password_bytes`]). ZIP does not define how the key is encoded, and 7-Zip /
    // Explorer / bsdtar on the same machine read `秘密` in the ACP (measurement), so encrypting
    // in UTF-8 would make an archive created by NextFiler with a non-ASCII key impossible to open
    // in other tools.
    //
    // [`zip_utils::password_bytes`]: crate::infrastructure::zip_utils::password_bytes
    let key = password.map(|pw| {
        crate::infrastructure::zip_utils::password_bytes(
            pw,
            crate::infrastructure::zip_utils::ansi_code_page(),
        )
    });
    let file_options = match &key {
        Some(key) => options.with_aes_encryption_bytes(zip::AesMode::Aes256, key),
        None => options,
    };

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return zip
                .add_directory(entry.name.as_str(), options)
                .map_err(|e| AppError::ArchiveError(e.to_string().into()));
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            zip.start_file(entry.name.as_str(), file_options)
                .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
            // Stream the data in, the same as for 7z / the tar family (#1276). `read_to_end` would
            // allocate a `Vec` of the input size at once and break outright on a huge file.
            // `ZipWriter` is a `Write` after `start_file`, so `io::copy` can be used as it is.
            let mut f =
                ArchiveSource::open(&entry.path, ctx.cancellation_token).map_err(AppError::Io)?;
            std::io::copy(&mut f, &mut zip).map_err(AppError::Io)?;
            Ok(())
        })
    })?;

    zip.finish()
        .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
    Ok(())
}

fn write_7z(
    srcs: &[PathBuf],
    dest: &Path,
    password: Option<&str>,
    level: CompressionLevel,
    ctx: &WriteContext<'_>,
) -> Result<(), AppError> {
    let file = create_archive_file(dest)?;
    let mut writer = sevenz_rust2::ArchiveWriter::new(file)
        .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;

    // `set_content_methods` **replaces** the default (LZMA2 preset 6). Before #1454 it was called
    // only when encrypting, but now that the level can be chosen we always build the list.
    //
    // **The order is "the one closest to the file comes first"** (`ArchiveWriter::create_writer`
    // wraps the output side starting from the head, so the element that receives the raw data
    // first is the **last** one). Putting the key first and the compression last gives "compress,
    // then encrypt". The reverse order would compress ciphertext and produce an archive that does
    // not shrink (#1650 measured interoperability with 7-Zip with this very order).
    let mut methods = Vec::new();
    if let Some(pw) = password {
        use sevenz_rust2::Password;
        use sevenz_rust2::encoder_options::AesEncoderOptions;

        // **The header is not encrypted** (matching the 7-Zip GUI, where "Encrypt file names" is
        // off by default). Turning it on makes an archive that cannot even be listed without the
        // key, which is too strong as a default. A 7z with only its content encrypted still shows
        // its listing without the key, and only extracting the content fails.
        writer.set_encrypt_header(false);
        methods.push(AesEncoderOptions::new(Password::new(pw)).into());
    }
    methods.push(sevenz_content_method(level));
    writer.set_content_methods(methods);

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return writer
                .push_archive_entry::<ArchiveSource<'_>>(
                    sevenz_rust2::ArchiveEntry::new_directory(&entry.name),
                    None,
                )
                .map(|_| ())
                .map_err(|e| AppError::ArchiveError(e.to_string().into()));
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            let f =
                ArchiveSource::open(&entry.path, ctx.cancellation_token).map_err(AppError::Io)?;
            push_7z_file(
                &mut writer,
                sevenz_rust2::ArchiveEntry::from_path(&entry.path, entry.name.clone()),
                f,
            )
        })
    })?;

    writer.finish().map_err(AppError::Io)?;
    Ok(())
}

/// Adds one file to a 7z being written.
///
/// A failure of the source goes through the reader's record rather than the error of
/// `sevenz-rust2`, whose `Display` is its `Debug`: flattening that would show the structure of the
/// `io::Error`, and the raw key of what it carries, on screen (#2972).
fn push_7z_file<W: Write + std::io::Seek, O: super::archive_source::SourceOpener>(
    writer: &mut sevenz_rust2::ArchiveWriter<W>,
    entry: sevenz_rust2::ArchiveEntry,
    source: ArchiveSource<'_, O>,
) -> Result<(), AppError> {
    let failure = source.failure();
    writer
        .push_archive_entry(entry, Some(source))
        .map(|_| ())
        .map_err(|e| {
            sevenz_failure_or_io(&failure, e, |e| {
                AppError::ArchiveError(e.to_string().into())
            })
        })
}

/// Streams the tar entries into `w` and returns `w` after writing through the trailer.
///
/// For a format that applies compression, the caller wraps `w` in the encoder before passing it
/// in, and calls `finish()` on the returned value. The assembly of the tar part is exactly the
/// same for every tar-family format, so only that part is shared here.
fn write_tar_into<W: Write>(w: W, srcs: &[PathBuf], ctx: &WriteContext<'_>) -> Result<W, AppError> {
    write_tar_with(w, srcs, ctx, |path| {
        let src = ArchiveSource::open(path, ctx.cancellation_token)?;
        // The header comes from the metadata of the opened handle itself. Taking
        // `fs::metadata(path)` separately would, if the target is replaced in between, combine
        // the size of the old file with the body of the new file.
        let meta = src.metadata()?;
        Ok((meta, src))
    })
}

/// The body of [`write_tar_into`]. It receives from outside the `open` function that opens the
/// source to compress.
///
/// `open` returns, as a pair, the reader of the body and the metadata **of the same file as that
/// reader** (the header's size / mtime / mode are taken from this metadata). It must not return
/// metadata taken separately from the path — if the target is atomically replaced (sync software,
/// a temp+rename save) before the reader is opened, the header carrying the old file's size is
/// followed by the new file's body, and `tar::Builder::append_data` does not check that, so a
/// broken archive is produced as `Ok` (PR#2101 review). In production it is
/// [`ArchiveSource::open`] + [`ArchiveSource::metadata`] (a reader that reopens and resumes after
/// a transient NAS error, #2074). The tests return a mock that injects failures, to measure
/// directly that "os error 59 during tar writing is resumed". In #2082 the sources of zip / 7z
/// moved onto `ArchiveSource`, but the tar family left it to
/// `tar::Builder::append_path_with_name`, whose `File::open` is inside the crate, so the reader
/// could not be swapped (#2089).
///
/// **The header is assembled by the same steps as the file arm of `append_path_with_name`** —
/// metadata of the opened handle → `Header::new_gnu` → `set_metadata` (fixed to
/// `HeaderMode::Complete`. `Builder::mode` is not consulted, but it currently equals the
/// `Builder` default) → `append_data` (writing the name, the GNU LongLink for long names, the
/// checksum, the body, and padding to a 512-byte boundary). The only difference from the crate is
/// the sparse-file check, which always falls to "not sparse" on Windows (`find_sparse_entries`
/// returns `Ok(None)` on anything other than Linux / FreeBSD / Android), so the output bytes match
/// those from before the replacement (`tar_headers_match_the_crate_own_append_path_with_name`).
///
/// **If the length of the body disagrees with the size in the header, it is a failure.** tar
/// writes the size in the header first, and `append_data` only copies the reader through to EOF,
/// so if the file grows or shrinks during writing, an archive whose next entry boundary is shifted
/// is silently produced (zip is settled by its data descriptor and 7z by the length written, so
/// they are self-consistent; this is a weakness of the tar family only). This gate **looks only at
/// the length**, so it lets through the case where the resumption of the reader (`ArchiveSource`
/// reopen+seek) hits a different file **of the same length**. That case is handled by
/// `ArchiveSource` itself, which checks the identity of what it reopened against the first open and
/// aborts (#2102) — the division of labor is: "the length changed" is caught here, "the content
/// changed at the same length" is caught by the reader.
fn write_tar_with<W, S, F>(
    w: W,
    srcs: &[PathBuf],
    ctx: &WriteContext<'_>,
    mut open: F,
) -> Result<W, AppError>
where
    W: Write,
    S: Read,
    F: FnMut(&Path) -> std::io::Result<(std::fs::Metadata, S)>,
{
    let mut builder = tar::Builder::new(w);

    let mut processed = 0;
    for_each_entry(srcs, ctx.cancellation_token, |entry| {
        if entry.is_dir {
            return builder
                .append_dir(&entry.name, &entry.path)
                .map_err(AppError::Io);
        }
        with_file_progress(&entry, ctx, &mut processed, || {
            let (meta, mut src) = open(&entry.path).map_err(AppError::Io)?;
            let expected = meta.len();
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&meta);
            // Use `take` so that we do not copy beyond the size in the header (going beyond it
            // shifts the position of the next header).
            let mut body = (&mut src).take(expected);
            builder
                .append_data(&mut header, &entry.name, &mut body)
                .map_err(AppError::Io)?;
            let short_by = body.limit();
            // Shrunk: the amount the header declared could not be read. Grown: the body still
            // has data left after copying `size` bytes.
            let grew = short_by == 0 && src.read(&mut [0u8; 1]).map_err(AppError::Io)? != 0;
            if short_by != 0 || grew {
                log::warn!(
                    "source changed while archiving ({}): header says {expected} bytes, body {}",
                    entry.path.display(),
                    if grew { "is longer" } else { "is shorter" },
                );
                return Err(AppError::ArchiveError(ErrorDetail::key_with(
                    "error-detail-archive-source-changed",
                    vec![("path", entry.path.display().to_string())],
                )));
            }
            Ok(())
        })
    })?;

    builder.into_inner().map_err(AppError::Io)
}

/// Creates an archive. A failure after cancellation is folded into a cancel at the boundary
/// ([`cancelled_or`]).
pub fn compress_items(
    srcs: &[PathBuf],
    dest: &Path,
    options: &CompressOptions,
    owner: Option<isize>,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    compress_items_inner(
        srcs,
        dest,
        options,
        owner,
        progress_callback,
        cancellation_token,
    )
    .map_err(|e| cancelled_or(cancellation_token, e))
}

fn compress_items_inner(
    srcs: &[PathBuf],
    dest: &Path,
    options: &CompressOptions,
    _owner: Option<isize>,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let format = options.format();
    let password = options.password();

    // The tar-family arms do not look at `password` (the format has no encryption). If a key
    // reached them, it would **silently produce a plaintext archive**, but `CompressOptions` is
    // built so that a key cannot be attached to a format that does not support one, so this cannot
    // happen. It is a `debug_assert!` rather than a runtime rejection because this is not a check
    // on user input but **a confirmation that a type invariant has not been broken** — if another
    // way of constructing `CompressOptions` sprouts in the future, tests and debug builds will
    // notice.
    debug_assert!(
        password.is_none() || format.supports_password(),
        "a key was passed for {format:?}, which has no encryption (the CompressOptions invariant is broken)"
    );

    // **A level that the format does not offer is snapped here, exactly once** (#1454). The
    // extension typed into the name field takes precedence over the format combo box, so choosing
    // "no compression" for ZIP and then typing `backup.tar.gz` makes no compression reach the tar
    // family. How the target is chosen (`nearest_level`) uses the same rule the dialog uses to
    // keep the combo box selection — writing a different rule here would make the level shown on
    // screen differ from the level actually applied.
    let level = format
        .nearest_level(options.level())
        .unwrap_or(options.level());

    // Count the denominator first, then write (the same two passes as when only ZIP existed).
    let ctx = WriteContext {
        total_files: count_files(srcs, cancellation_token)?,
        progress_callback,
        cancellation_token,
    };

    match format {
        ArchiveFormat::Zip => write_zip(srcs, dest, password, level, &ctx),
        ArchiveFormat::SevenZ => write_7z(srcs, dest, password, level, &ctx),
        // TAR is only a container and has no compression (`compression_levels()` is empty). The
        // level is not used.
        ArchiveFormat::Tar => {
            let file = create_archive_file(dest)?;
            write_tar_into(file, srcs, &ctx)?;
            Ok(())
        }
        ArchiveFormat::TarGz => {
            let file = create_archive_file(dest)?;
            let encoder =
                flate2::write::GzEncoder::new(file, flate2::Compression::new(gzip_level(level)));
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarBz2 => {
            let file = create_archive_file(dest)?;
            let encoder =
                bzip2::write::BzEncoder::new(file, bzip2::Compression::new(bzip2_level(level)));
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarXz => {
            let file = create_archive_file(dest)?;
            let encoder = liblzma::write::XzEncoder::new(file, xz_level(level));
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
        ArchiveFormat::TarZst => {
            let file = create_archive_file(dest)?;
            let encoder =
                zstd::stream::write::Encoder::new(file, zstd_level(level)).map_err(AppError::Io)?;
            write_tar_into(encoder, srcs, &ctx)?
                .finish()
                .map_err(AppError::Io)?;
            Ok(())
        }
    }
}

/// Context shared by the extraction of every format.
struct ExtractContext<'a> {
    /// Destination directory for the extraction.
    dest: &'a Path,
    /// The extraction destination resolved to a real path (`canonicalize`). It is the reference
    /// for confirming that a write target really lies under it, and is used for comparison after
    /// following a junction / symlink.
    dest_real: PathBuf,
    /// Denominator of the progress display. The total number of entries in the archive,
    /// **directory entries included** (counted the same way as `ZipArchive::len()` when only ZIP
    /// existed).
    total_items: usize,
    /// Display name of the archive put into error messages ([`archive_name`]). It is put into
    /// [`AppError::ArchiveIntegrityFailed`] when the amount written disagrees with the declared
    /// amount (#1691).
    archive_name: String,
    /// Name of the single root folder to strip from every entry (#1364). `None` means nothing is
    /// stripped.
    ///
    /// [`SingleRootProbe`] decides it, and [`extract_entry`] is the only place that strips it.
    strip_root: Option<String>,
    /// How to write to the destination (#2081). For a NAS destination it is
    /// [`OutputMode::Unbuffered`], which resumes after a transient network error during writing.
    /// The destination is the same across entries, so it is decided just once in
    /// [`ExtractRequest::context`] (`GetDriveTypeW` is not called per entry).
    output_mode: OutputMode,
    /// The Mark of the Web zone of the archive itself, written on every extracted file (#3213).
    /// `None` when the archive has no mark (then nothing is written, as in Explorer). Read once
    /// with [`zone_identifier::read_as_origin`](crate::infrastructure::zone_identifier::read_as_origin),
    /// so a mark that cannot be read counts as Internet rather than as "no mark".
    zone: Option<crate::domain::zone_identifier::ZoneId>,
    progress_callback: ProgressCallback<'a>,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
}

/// Retry interval for I/O on the destination side (existence check, real-path resolution,
/// directory creation). One second, the same as the writer (`ExtractOutput`) and the deletion of
/// half-written files.
const DEST_IO_PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// One operation on the destination side. For a NAS destination ([`OutputMode::Unbuffered`]) a
/// transient network error is retried with [`retry_transient_io`]; for a local destination
/// ([`OutputMode::Cached`]) it runs just once, as before. **Every operation that touches the
/// destination, per entry, goes through here** — applying it only to `create_dir_all` and not to
/// `canonicalize` would let the same momentary outage misjudge an entry as "outside the
/// destination" and silently skip it (self-review high).
fn dest_io<T>(
    mode: OutputMode,
    pause: std::time::Duration,
    token: Option<&std::sync::atomic::AtomicBool>,
    what: &str,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    match mode {
        OutputMode::Unbuffered => retry_transient_io(what, pause, token, op),
        OutputMode::Cached => op(),
    }
}

/// After a failure, checks for cancellation **first**: `OperationCancelled` if it is set,
/// otherwise `Io(e)`. Both the reader and the writer return a failure without resuming once the
/// token is set, so reporting that failure as an I/O error would show the user who stopped the
/// operation an "I/O error" modal.
fn cancelled_or_io(token: Option<&std::sync::atomic::AtomicBool>, e: std::io::Error) -> AppError {
    cancelled_or(token, AppError::Io(e))
}

/// The form of [`cancelled_or_io`] for a failure that is already an `AppError` (#2126).
///
/// The job entry points ([`compress_items`] / [`extract_items`]) fold their result with this. The
/// reader (`ArchiveSource`) returns the original I/O failure without resuming once the token is
/// set, but the places on the receiving side that look at the token themselves are only three:
/// [`write_entry`] for the extracted body (`cancelled_or_io`), [`extract_entry`] for the
/// existence check, real-path resolution, directory creation and file creation on the destination
/// side (likewise), and [`drain_for_verification`] for verification (it looks at
/// `check_cancellation` directly and yields `VerifyStop::Cancelled`). The reading of the source to
/// compress and the opening and header reading of extraction (`ZipArchive::new` /
/// `ArchiveReader::new` / the tar `entries()`) passed through as `map_err(AppError::Io)` or as a
/// decoder failure. If a failure right after cancellation rides into the completion notification
/// as `Io(59)`, the user who stopped the job sees an "I/O error" modal and the job history also
/// says "failed". Instead of copying the rule into the intermediate `map_err`s (a dozen or so
/// places, and it would be missed every time a format is added), the failure is folded **just
/// once at the boundary**, the same as `ArchiveFileSystem::list_directory`, the merge point on the
/// browsing side (#2090). The three inner checks remain as they are, to stop early and to suppress
/// asking for the key again.
fn cancelled_or(token: Option<&std::sync::atomic::AtomicBool>, e: AppError) -> AppError {
    match check_cancellation(token) {
        Err(cancelled) => cancelled,
        Ok(()) => e,
    }
}

impl ExtractContext<'_> {
    /// Creates a directory at the destination (`create_dir_all` does no harm when retried even if
    /// part of it was already created).
    fn create_dir_all(&self, path: &Path) -> std::io::Result<()> {
        dest_io(
            self.output_mode,
            DEST_IO_PAUSE,
            self.cancellation_token,
            "creating a directory at the extraction destination",
            || std::fs::create_dir_all(path),
        )
    }

    /// Whether `outpath` resolves to somewhere under the real destination
    /// ([`resolves_within_dest_with`]).
    fn resolves_within_dest(&self, outpath: &Path) -> std::io::Result<bool> {
        resolves_within_dest_with(
            &self.dest_real,
            outpath,
            self.output_mode,
            DEST_IO_PAUSE,
            self.cancellation_token,
            |p: &Path| std::fs::symlink_metadata(p).map(|_| ()),
            |p: &Path| std::fs::canonicalize(p),
        )
    }
}

/// Decides whether the content of an archive is "just one single folder" by feeding it the entry
/// names one at a time (#1364).
///
/// # Why the names are not accumulated
///
/// All the decision needs is two facts — "is the first segment the same for every entry" and "is
/// there an entry under it" — so it can be folded as soon as each name is seen. Holding the names
/// of all entries would make the tar **counting pass** ([`extract_tar`]) hold one `String` per
/// entry of the archive — the same reason that the creating side's [`for_each_entry`] passes items
/// one by one instead of building a list.
///
/// # Conditions for stripping (all three are required)
///
/// - **The first segment is the same for every entry.** If there are two or more, it is not "a
///   single folder".
/// - **There is at least one entry under that segment.** If the archive has only the root's
///   directory entry (an archive of an empty folder), stripping leaves nothing after extraction.
///   An archive with just one file at the top level (`foo.txt`) also drops out here, since the
///   file itself is the first segment.
/// - **Every entry name is in a form that can be dropped under the destination as it is**
///   ([`is_strippable_name`]). If even one name contains `..`, an absolute path, a drive letter or
///   a UNC prefix, nothing is stripped. This is because it would **let a name that
///   [`safe_out_path`] should reject through the check after stripping**; since the name is
///   shortened before the guard, this side has to close the hole itself.
struct SingleRootProbe {
    /// The first segment seen first. `None` if no entry has been seen yet.
    root: Option<String>,
    /// Whether the first segment is the same for every entry.
    single: bool,
    /// Whether there is an entry under the first segment (whether an entry with two or more
    /// segments has been seen).
    has_child: bool,
}

impl SingleRootProbe {
    fn new() -> Self {
        Self {
            root: None,
            single: true,
            has_child: false,
        }
    }

    /// Feeds one entry name. A name with no segments (empty, or just `.`) is ignored.
    fn observe(&mut self, name: &str) {
        // **If even one name that cannot be dropped under the destination is seen, nothing is
        // stripped** (PR#1812 review P2). The point is to look at the whole name here —
        // [`name_segments`] only splits at separators and discards empty parts, so for
        // `/root/a.txt` the leading `RootDir` vanishes and it **looks like the same sequence** as
        // `root/a.txt`. Stripping would give `a.txt`, and an entry that [`safe_out_path`] should
        // reject would be created at the destination (the UNC `\\server\share\a.txt` also loses
        // its `Prefix` and becomes `share/a.txt`).
        if !is_strippable_name(name) {
            self.single = false;
        }
        let mut segments = name_segments(name);
        let Some(first) = segments.next() else {
            return;
        };
        match &self.root {
            None => self.root = Some(first.to_string()),
            Some(root) if root != first => self.single = false,
            Some(_) => {}
        }
        if segments.next().is_some() {
            self.has_child = true;
        }
    }

    /// The folder name that may be stripped. `None` if nothing is stripped.
    fn finish(self) -> Option<String> {
        let root = self.root?;
        // That the first segment is a plain name is already guaranteed for every entry by
        // [`is_strippable_name`] (only the spelling of a `Component::Normal` becomes a segment),
        // so it is not checked here.
        (self.single && self.has_child).then_some(root)
    }
}

/// Splits an archive entry name into segments. The separators are both `/` and `\`, and empty
/// parts and `.` are dropped.
///
/// It is written to give the **same result** as the decomposition that [`safe_out_path`] performs
/// with `Path::components()` (a Windows `Path` splits at both separators and skips `.`). If the
/// stripping side and the checking side split differently, the stripped result slips through the
/// check.
fn name_segments(name: &str) -> impl Iterator<Item = &str> {
    name.split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
}

/// Whether this name can be dropped under the destination **as it is** (#1364 / PR#1812 review
/// P2).
///
/// It is true for a name made only of `Component::Normal` and `CurDir`. It is false if the name
/// contains `..` (`ParentDir`), an absolute path (`RootDir`), or a drive letter or UNC (`Prefix`),
/// and [`SingleRootProbe`] stops stripping the moment it sees even one such name.
///
/// **It looks at the whole name, not the segments.** [`name_segments`] only splits at separators
/// and discards empty parts, so a leading `RootDir` or `Prefix` does not appear in the segment
/// sequence — `/root/a.txt` becomes indistinguishable from `root/a.txt`, and `\\server\share\a.txt`
/// from `server/share/a.txt`. If only the segments were checked, these two would be stripped as a
/// single plain-named root, and an entry that [`safe_out_path`] should reject would be created at
/// the destination.
///
/// The decision is delegated to the same `Path::components()` as [`safe_out_path`]. Enumerating
/// spellings ourselves would leave combinations where this side lets through a spelling that the
/// other side rejects.
fn is_strippable_name(name: &str) -> bool {
    use std::path::Component;

    Path::new(name).components().all(|c| match c {
        Component::Normal(part) => is_plain_component(part),
        Component::CurDir => true,
        _ => false,
    })
}

/// Whether a `Component::Normal` can be pushed onto the destination as a plain name (#3212).
///
/// A Windows `Path` parses a drive prefix only at the start of a path, so the `C:x` of `sub/C:x`
/// arrives as a `Normal` component — and pushing it replaces the whole path with the current
/// directory of drive C. A `:` anywhere else (`a.txt:stream`) names an alternate data stream of
/// another file. Neither is a name of its own under the destination, so any `:` is refused here,
/// lexically, instead of relying on the real-path check that follows.
fn is_plain_component(part: &std::ffi::OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;

    !part.encode_wide().any(|unit| unit == u16::from(b':'))
}

/// If the first segment is `root`, returns the name with it stripped (#1364).
///
/// `Some("")` means "that entry is the root itself", i.e. no entity is created. `None` means the
/// first segment is not `root` (it does not happen in an archive for which [`SingleRootProbe`]
/// returned true, but the shape is kept for names that have no segments).
///
/// The separator used to reassemble is `/`. [`safe_out_path`] splits again at both separators, so
/// the result is the same whichever one joins them.
fn strip_leading_segment(name: &str, root: &str) -> Option<String> {
    let mut segments = name_segments(name);
    if segments.next()? != root {
        return None;
    }
    Some(segments.collect::<Vec<_>>().join("/"))
}

/// Maps a name inside the archive to a real path at the destination. A name that points outside
/// the destination yields `None`.
///
/// It prevents the attack (zip-slip) of making an entry name containing `..`, an absolute path or
/// a drive letter write outside the destination. For ZIP, the `zip` crate's `enclosed_name()` did
/// the same check, but the tar and 7z crates hand over the raw name as it is, so the check is
/// placed **in exactly one spot before writing** and every format goes through it (writing it per
/// format would leave a hole when a format is added and the check is forgotten).
///
/// A name is rejected if it contains even one component other than `Component::Normal`
/// (`RootDir` / `Prefix` / `ParentDir`), or a `Normal` one that is not a plain name
/// ([`is_plain_component`]: `sub/C:x`, `a.txt:stream`). A Windows `Path` decomposes at both `/`
/// and `\`, so a name written with backslashes such as `..\..\x` goes through the same decision.
fn safe_out_path(dest: &Path, name: &str) -> Option<PathBuf> {
    use std::path::Component;

    let mut out = dest.to_path_buf();
    let mut pushed = false;
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) if is_plain_component(part) => {
                out.push(part);
                pushed = true;
            }
            // The `.` of `./foo` is harmless, so it is skipped.
            Component::CurDir => {}
            _ => return None,
        }
    }
    // The name is empty, or just `.` (it points at the destination itself).
    pushed.then_some(out)
}

/// Confirms **by resolving down to the real path** that `outpath` is really written under
/// `dest_real`.
///
/// [`safe_out_path`] looks at the name only lexically, so it alone is not enough (PR#1282 review
/// P2). If the destination already contains a directory junction `link` (whose target is
/// `C:\outside`), `link/victim.txt` in the archive contains neither `..` nor an absolute path, so
/// it passes the lexical check and creates `C:\outside\victim.txt`. A junction cannot be created
/// from the archive side, but this works if it was already at the destination.
///
/// What is checked is **the deepest ancestor of `outpath` that already exists**. Below that are
/// directories we create ourselves, so they cannot be reparse points. `canonicalize` follows
/// junctions / symlinks, so it can reject a target that lies outside `dest_real`. The case where
/// `outpath` itself is an existing link (overwriting an existing file through the link) also
/// fails the same check.
///
/// **The existence check is `symlink_metadata`** (not `exists()`). `exists()` follows links, so it
/// answers "does not exist" for a dangling symlink whose target is not there yet. If
/// `dest\victim.txt` is a dangling file symlink to `C:\outside\victim.txt`, `exists()` walks back
/// up to the destination and judges it "inside", and the following `File::create` follows the link
/// and **creates the entity on the outside** (PR#1282 review follow-up). `symlink_metadata` looks
/// at the link itself, so it detects even a dangling one, and the subsequent `canonicalize` fails
/// to resolve and lands on the rejecting side.
///
/// **A transient network error is not evidence that the path "points outside"** (#2081). When the
/// destination is a NAS, `symlink_metadata` / `canonicalize` can also return the same os error 59
/// as writing. Treating that as "cannot resolve = skip" would make the extraction **succeed** with
/// an output that lacks only that entry (with nothing but a warning log as a trace). For a NAS
/// destination, [`dest_io`] retries, and if the error is still transient the extraction is stopped
/// with `Err`. It is skipped (`Ok(false)`) only when it is known to point outside, or when it
/// cannot be resolved for a non-transient reason (a dangling link, vanished, access denied).
///
/// The means of existence checking and resolution can be swapped (tests run it with closures that
/// inject failures).
fn resolves_within_dest_with(
    dest_real: &Path,
    outpath: &Path,
    mode: OutputMode,
    pause: std::time::Duration,
    token: Option<&std::sync::atomic::AtomicBool>,
    mut exists: impl FnMut(&Path) -> std::io::Result<()>,
    mut canonicalize: impl FnMut(&Path) -> std::io::Result<PathBuf>,
) -> std::io::Result<bool> {
    use crate::infrastructure::local_filesystem::archive_source::is_transient_network_error;

    let mut existing = outpath;
    loop {
        match dest_io(mode, pause, token, "destination existence check", || {
            exists(existing)
        }) {
            Ok(()) => break,
            Err(e) if is_transient_network_error(&e) => return Err(e),
            // Absent (or cannot be inspected). Walk up to the parent.
            Err(_) => {}
        }
        match existing.parent() {
            Some(parent) => existing = parent,
            // Even walking up to the destination, nothing exists (it does not happen, because
            // the caller creates the destination before coming here).
            None => return Ok(false),
        }
    }

    match dest_io(mode, pause, token, "destination resolution", || {
        canonicalize(existing)
    }) {
        Ok(real) => Ok(real.starts_with(dest_real)),
        Err(e) if is_transient_network_error(&e) => Err(e),
        // Do not write to what cannot be resolved (a dangling link, vanished, access denied).
        Err(e) => {
            log::warn!(
                "failed to resolve the extraction destination ({}): {e}",
                existing.display()
            );
            Ok(false)
        }
    }
}

/// What to create at the destination. Representing "create nothing" with `None` could not be told
/// apart from a directory, and a tar symbolic link would become a directory named after the link.
enum EntryBody<'a> {
    Directory,
    File(&'a mut dyn Read),
    /// Skip it without creating an entity. Only the count advances.
    Skip,
}

/// How much to read from the reader at a time. 64 KiB rather than the 8 KiB of `io::copy` (#2074.
/// The same reason as `VERIFY_READ_CHUNK` on the verification side: fewer requests to the NAS).
/// The granularity of writing is decided by [`ExtractOutput`] with its own window (256 KiB).
const EXTRACT_READ_CHUNK: usize = 64 * 1024;

/// Writes `reader` through to `out` (up to `finish`) and returns **the number of bytes written**.
///
/// `io::copy` is not used for two reasons: to decide the chunk size ourselves, and to **check for
/// cancellation per chunk** (checking only at the start of an entry would leave the button
/// ineffective until one huge entry is fully written). Both the reader (`ArchiveSource`) and the
/// writer ([`ExtractOutput`]) return a failure without resuming once the token is set, so on a
/// read / write failure the cancellation is checked **first** and `OperationCancelled` takes
/// priority (reporting it as an I/O error would show the user who stopped the operation an "I/O
/// error" modal).
fn write_entry<O: OutputOpener>(
    reader: &mut dyn Read,
    out: &mut ExtractOutput<'_, O>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<u64, AppError> {
    let mut buffer = vec![0u8; EXTRACT_READ_CHUNK].into_boxed_slice();
    let mut copied = 0u64;
    loop {
        check_cancellation(cancellation_token)?;
        let n = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(cancelled_or_io(cancellation_token, e)),
        };
        out.write(&buffer[..n])
            .map_err(|e| cancelled_or_io(cancellation_token, e))?;
        copied += n as u64;
    }
    out.finish()
        .map_err(|e| cancelled_or_io(cancellation_token, e))?;
    Ok(copied)
}

/// Interval for retrying the deletion of a half-written file. The number of attempts is
/// `MAX_RETRIES` (3), the same as the resumption of the reader and the writer.
const DISCARD_PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// Deletes the remains of a write that failed or was canceled midway (#2074).
///
/// A truncated file cannot be told apart from a complete file by its appearance. As with the
/// split / join of #868, "if it ends midway, do not leave the half-written file". When deletion
/// fails, the original failure is not overwritten and it stays a warning (the original failure is
/// the information the user needs).
///
/// **The deletion itself is also retried on a transient network error.** When the destination is
/// a NAS, the momentary outage that broke the write hits the deletion in the same way — on a real
/// machine, the `remove_file` right after the write failed (after reading had been resumed) failed
/// with the same os error 59, leaving a truncated file (the in-app verification of #2074).
fn discard_partial_output(outpath: &Path, name: &str) {
    discard_partial_output_with(name, DISCARD_PAUSE, || std::fs::remove_file(outpath));
}

/// The body of [`discard_partial_output`]. The means of deletion and the wait time can be swapped
/// (tests run it with a closure that injects failures and a zero wait).
fn discard_partial_output_with(
    name: &str,
    pause: std::time::Duration,
    remove: impl FnMut() -> std::io::Result<()>,
) {
    // The cancellation token is not passed — it is precisely after being stopped that we want to
    // finish removing the half-written file.
    if let Err(e) = retry_transient_io(
        &format!("deletion of the half-written output ({name})"),
        pause,
        None,
        remove,
    ) {
        log::warn!("could not delete the half-written output: {name} ({e})");
    }
}

/// Writes one entry's worth to the destination and notifies progress.
///
/// The notification contract of "one notification per entry, sent after writing with
/// `processed_bytes = total_bytes = the size of the entry`" has been assumed by the progress
/// dialog since the ZIP-only days, so every format goes through here.
///
/// # Fail if the amount written differs from the declared amount (#1691)
///
/// **That `io::copy` did not return an error does not mean "everything was written".** A decoder
/// can misread a broken stream as a normal end and return `Ok(0)` (see the doc of
/// [`drain_for_verification`]), and letting that through would **write an empty file and say
/// "extracted successfully"**. The inner CRC check runs only when "the planned number of bytes
/// was read in full", so an EOF that comes early is not caught there either. This is the only
/// place that can count.
///
/// The declared size matches "the amount actually readable" in every format — for ZIP it is the
/// uncompressed size in the central directory, for 7z the value in the header, and for tar, a
/// sparse file is replaced by its size after expansion (the `tar` side rejects a mismatch by
/// itself). **The merge point of writing is this one place**, so adding a format leaves no hole
/// (the granularity of reading and writing is gathered in [`write_entry`]).
///
/// # Do not leave a half-written file (#2074)
///
/// An output file that ended by failing or being canceled midway is harmful because it cannot be
/// told apart from a complete file by its appearance. In the File branch, when [`write_entry`]
/// returns a failure, the opened handle is closed, the output is deleted, and then the same
/// failure is returned (the same convention as the split / join of #868).
///
/// # If the destination is a NAS, resume after a momentary outage during writing (#2081)
///
/// The writer is [`ExtractOutput`]. When `ExtractContext::output_mode` is `Unbuffered` (the
/// destination is a network path), writing is synchronous with NO_BUFFERING, and a transient
/// network error in `create` / `write` / the final truncation is handled by reopening and writing
/// on from where it stopped. Directory creation follows the same rule
/// ([`ExtractContext::create_dir_all`]). Only when resuming could not complete does it fall into
/// "Do not leave a half-written file" above.
///
/// **The count advances even for a skipped entry.** The denominator is the total number of
/// entries in the archive, so if it did not advance, `processed_items` would never reach the
/// denominator, and the side that judges completion (`FileOperationWindowsNotifier`) could never
/// detect completion.
///
/// # Stripping the single root is done here (#1364)
///
/// If [`ExtractContext::strip_root`] is set, the first segment is dropped from the name to write.
/// **The per-format functions do not strip.** The stripped name has to pass through all of the
/// zip-slip guard, the real-path check and the progress notification, and the merge point of
/// writing is this one place (writing it per format would forget to strip in a format that is
/// added, or make the name differ before and after the check).
///
/// An entry whose stripped result is empty (i.e. the root's directory entry itself) is skipped
/// without creating an entity. The count advances as for the other skips.
fn extract_entry(
    ctx: &ExtractContext<'_>,
    processed: &mut usize,
    name: &str,
    size: u64,
    body: EntryBody<'_>,
) -> Result<(), AppError> {
    check_cancellation(ctx.cancellation_token)?;

    // Strip the single root (#1364). Do it **before the checks** — the checks are meaningless
    // unless performed on the name that is written. If stripping leaves it empty, it is the root
    // itself, so no entity is created.
    let stripped = ctx
        .strip_root
        .as_deref()
        .and_then(|root| strip_leading_segment(name, root));
    let (name, body) = match stripped.as_deref() {
        Some("") => (name, EntryBody::Skip),
        Some(rest) => (rest, body),
        None => (name, body),
    };

    // **Both** the lexical check (`..` / absolute path) and the real-path check (junction /
    // symlink) are required. With only one of them, writing outside the destination is possible.
    // The real-path check must always be done before creating or writing (because
    // `create_dir_all` itself follows a junction and creates a directory outside).
    //
    // A failure on the destination side (existence check, resolution, directory creation,
    // creation) **checks for cancellation first**, the same as writing — a retry for a NAS
    // destination returns the last failure without waiting once the token is set, so reporting it
    // as an I/O error would show the user who stopped the operation an "I/O error" modal.
    let io = |e| cancelled_or_io(ctx.cancellation_token, e);
    let target = match safe_out_path(ctx.dest, name) {
        Some(outpath) => ctx
            .resolves_within_dest(&outpath)
            .map_err(io)?
            .then_some(outpath),
        None => None,
    };

    match (target, body) {
        (_, EntryBody::Skip) => {}
        (Some(outpath), EntryBody::Directory) => {
            // This is a direct write, so it cannot be elevated. Access denial gets a dedicated
            // message (#2343).
            ctx.create_dir_all(&outpath)
                .map_err(|e| write_denied::admin_required_or(io(e), &outpath))?;
        }
        (Some(outpath), EntryBody::File(reader)) => {
            // A file the FAT family cannot hold stops the extraction before anything of it is
            // created (#3375). Measured, the write otherwise ran about 4 GB and failed with OS
            // error 112 ("not enough space on the disk"), which is misleading. The extraction
            // keeps its rule of stopping at the first failure (the owner's decision); the volume
            // is asked of the real destination, which exists, rather than of a parent folder
            // that may not yet.
            fat_limit::check_fits(&ctx.dest_real, name, Some(size))?;
            if let Some(parent) = outpath.parent()
                && !parent.exists()
            {
                ctx.create_dir_all(parent)
                    .map_err(|e| write_denied::admin_required_or(io(e), parent))?;
            }
            // The writer (#2081). For a NAS destination, a transient network error in `create` /
            // `write` / the final truncation is handled by reopening and resuming. A local
            // destination behaves as before.
            let mut out = ExtractOutput::create(&outpath, ctx.output_mode, ctx.cancellation_token)
                .map_err(|e| write_denied::admin_required_or(io(e), &outpath))?;
            let outcome =
                write_entry(reader, &mut out, ctx.cancellation_token).and_then(|copied| {
                    // **If the amount written differs from the declared amount, do not return
                    // success** (#1691). A decoder can misread a broken stream as a normal end
                    // and return `Ok(0)` with 0 bytes, and letting that through would write an
                    // empty file and say "extracted successfully".
                    if copied != size {
                        log::warn!(
                            "the number of extracted bytes differs from the archive's declaration: {name} (declared {size} / actual {copied})"
                        );
                        return Err(AppError::ArchiveIntegrityFailed(ctx.archive_name.clone()));
                    }
                    Ok(())
                });
            // Close the handle before deleting (it cannot be deleted on Windows while open).
            drop(out);
            if let Err(e) = outcome {
                discard_partial_output(&outpath, name);
                return Err(e);
            }
            // Carry the archive's own mark over to the extracted file (#3213), as Explorer's
            // extraction does — otherwise a program or a macro document from a downloaded archive
            // opens without SmartScreen or Office's block. Written only once the file is complete.
            // Best effort: a destination without alternate data streams (FAT) cannot hold it, and
            // that must not fail the extraction, so a failure is only logged.
            //
            // The body went through `std::fs` in the normal Win32 namespace, which strips a
            // trailing `.` / space from the last segment (`x.txt.` becomes `x.txt`), whereas the
            // stream functions build a verbatim path. They must address the same entity: opening
            // `x.txt.:Zone.Identifier` verbatim would create a stray empty `x.txt.` and leave
            // `x.txt` unmarked. `std::path::absolute` applies the same `GetFullPathNameW`
            // normalization, so the name it returns is the one the body actually got.
            match std::path::absolute(&outpath) {
                Ok(written) => match ctx.zone {
                    Some(zone) => {
                        if let Err(e) =
                            crate::infrastructure::zone_identifier::write(&written, zone)
                        {
                            log::warn!(
                                "extract: could not write the Mark of the Web on {written:?}: {e}"
                            );
                        }
                    }
                    // An unmarked archive over an existing file: extraction overwrites by
                    // truncation, which leaves the old named stream alone, so drop the stale mark
                    // (PR#3237 review). Always removing is cheaper than probing for existence first.
                    None => {
                        if let Err(e) = crate::infrastructure::zone_identifier::remove(&written) {
                            log::warn!(
                                "extract: could not remove the old Mark of the Web on {written:?}: {e}"
                            );
                        }
                    }
                },
                Err(e) => {
                    log::warn!("extract: could not resolve the written name of {outpath:?}: {e}");
                }
            }
        }
        (None, _) => {
            log::warn!("skipped an entry that points outside the extraction destination: {name}");
        }
    }

    *processed += 1;
    notify_progress(
        ctx.progress_callback,
        ctx.total_items,
        *processed,
        size,
        size,
        name.to_string(),
        ByteProgressScope::Item,
    );
    Ok(())
}

/// The full set of arguments for extraction. The per-format functions count the total number of
/// entries themselves before building an [`ExtractContext`], so they receive the materials needed
/// before opening all together.
struct ExtractRequest<'a> {
    src: &'a Path,
    dest: &'a Path,
    dest_real: PathBuf,
    /// The code page used to decode ZIP entry names whose UTF-8 flag is not set. Formats other
    /// than ZIP do not use it.
    zip_code_page: u32,
    /// Where the key of an encrypted archive is obtained from (#1397). A route with `None` cannot
    /// open an encrypted archive.
    password_source: PasswordSource<'a>,
    /// The extraction specification chosen in the UI (#1364).
    options: ExtractOptions,
    progress_callback: ProgressCallback<'a>,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
}

/// The display name of the archive put into error messages. It shows only the file name, not the
/// path (the same name that [`extract_items`] uses to determine the format).
fn archive_name(src: &Path) -> String {
    src.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Runs the extraction of a format that may need a key (ZIP / 7z), **including obtaining the key
/// and retrying** (#1397).
///
/// `attempt` means "try extracting with this key". Only when it returns "a key is needed" /
/// "the key is wrong" is the source asked again; any other result (success, corruption,
/// cancellation) is returned as it is.
///
/// # The first round is always tried without a key
///
/// The remembered key is not handed over ahead of time so that **the source is not touched for an
/// unencrypted archive**. If it were touched, an implementation that "asks" while holding no key
/// at all would show a prompt, and the user would be asked for a password every time an ordinary
/// archive is extracted. The cost of throwing away the first round is practically zero, because
/// the format side returns "a key is needed" **before writing anything** (`extract_zip` looks at
/// the central directory, and `extract_7z` decides right after opening).
///
/// # Only a key that worked may be remembered
///
/// [`ArchivePasswordSource::accept`] is called only on success. An implementation that remembers
/// a key the moment it is typed would carry a typo straight into the next listing or preview, and
/// that archive would stay unopenable.
///
/// [`ArchivePasswordSource::accept`]:
///     crate::domain::file_system::ArchivePasswordSource::accept
/// # An ambiguous failure is asked again only once (PR#1649 review P2)
///
/// `attempt` receives as its second argument whether "the key now being passed was **obtained by
/// asking again**". It is needed because **there are formats that cannot tell a key from
/// corruption** — a 7z with a plaintext header has nothing to authenticate the key with, so both a
/// wrong key and a correct key plus corruption end in the same "the decrypted result does not
/// pass the check". The first time, it is taken as a typo and asked again; **if the key obtained
/// by asking again gives the same result, it is judged not to be a problem with the key**, and the
/// extraction ends as corruption. Otherwise the prompt would never end as long as the user kept
/// entering the correct key.
///
/// Formats that can verify the key itself (the ZIP password verification value, the 7z header
/// encryption) are not subject to this limit — their "Incorrect password" is definitive, so a typo
/// can be retried any number of times.
fn with_archive_password<F>(req: &ExtractRequest<'_>, mut attempt: F) -> Result<(), AppError>
where
    F: FnMut(Option<&str>, bool) -> Result<(), AppError>,
{
    let mut password: Option<String> = None;
    // "A key that was handed over once has been rejected." The source looks at this, stops
    // returning the remembered value and asks the user (returning the remembered value while it
    // stays true would go back and forth forever with the same key).
    let mut retry = false;
    // **How many times we have asked.** It is off by one from `retry` — `retry` becomes true right
    // after the first ask (to tell the source "ask, do not use the remembered value"), so passing
    // it as is for "is this a key obtained by asking again" would make **the first input look
    // like the second**.
    let mut asks = 0usize;

    loop {
        let outcome = attempt(password.as_deref(), asks >= 2);
        if !matches!(
            outcome,
            Err(AppError::ArchivePasswordRequired(_) | AppError::ArchivePasswordIncorrect(_))
        ) {
            if outcome.is_ok()
                && let (Some(source), Some(password)) = (req.password_source, password.as_deref())
            {
                source.accept(req.src, password);
            }
            return outcome;
        }

        // A route without a source (tests, headless) ends with that result without asking.
        let Some(source) = req.password_source else {
            return outcome;
        };
        let Some(next) = source.password(req.src, retry) else {
            // No result from asking = the user aborted. End as "a key is needed" — turning the
            // cancellation into `OperationCancelled` would leave the caller unable to say "what
            // was missing".
            return Err(AppError::ArchivePasswordRequired(archive_name(req.src)));
        };
        password = Some(next);
        retry = true;
        asks += 1;
    }
}

impl<'a> ExtractRequest<'a> {
    /// Builds the extraction context. `probe` is the decider that the format side has fed every
    /// entry name (#1364).
    ///
    /// **This is the one place that decides whether to strip.** The format side only has to keep
    /// the rule "feed every name seen", and the matching against the setting
    /// ([`ExtractOptions::skip_single_root`]) does not have to be copied into three formats.
    fn context(&self, total_items: usize, probe: SingleRootProbe) -> ExtractContext<'a> {
        ExtractContext {
            dest: self.dest,
            dest_real: self.dest_real.clone(),
            total_items,
            archive_name: archive_name(self.src),
            strip_root: self
                .options
                .skip_single_root
                .then(|| probe.finish())
                .flatten(),
            output_mode: OutputMode::for_dest(self.dest),
            zone: crate::infrastructure::zone_identifier::read_as_origin(self.src),
            progress_callback: self.progress_callback,
            cancellation_token: self.cancellation_token,
        }
    }
}

/// Walks every entry of a 7z, and **ends the whole walk** when `each` returns `false` (#3123).
///
/// This is the only way the archive-wide walks below may iterate.
/// `ArchiveReader::for_each_entries` never ended the walk on `false`: up to sevenz-rust2 0.24 it
/// dropped each block's answer and went on with the next block, and 0.25 spells the same thing as
/// `EntryDecision::SkipBlock` — "drop the rest of this block and go on with the next one". A 7z
/// written by this application puts every file in a block of its own, so through
/// `for_each_entries` a stop after the first entry still visited every later file (and then every
/// empty one): an extraction that failed on its first file kept writing the rest, and the reported
/// error became the last one instead of the first. Only 0.25's `EntryDecision::Stop` ends the walk,
/// so it is spelled out here.
///
/// `BlockDecoder::for_each_entries` (`sevenz_provider`) is not routed through here: it walks one
/// block, where skipping the rest of that block is exactly what its `false` means.
fn walk_7z_entries<R: Read + std::io::Seek>(
    reader: &mut sevenz_rust2::ArchiveReader<R>,
    mut each: impl FnMut(
        &sevenz_rust2::ArchiveEntry,
        &mut dyn Read,
    ) -> Result<bool, sevenz_rust2::Error>,
) -> Result<(), sevenz_rust2::Error> {
    reader.for_each_entries_with_decision(|entry, body| {
        Ok(if each(entry, body)? {
            sevenz_rust2::EntryDecision::Continue
        } else {
            sevenz_rust2::EntryDecision::Stop
        })
    })
}

/// Tries the decryption through to the end **before writing**, to confirm that the key works
/// (#1397).
///
/// Unlike ZIP, 7z has a form where whether the key is right cannot be known "at the time of
/// opening". For an archive with a plaintext header, `ArchiveReader::new` succeeds even with a
/// wrong key, and it fails as a broken stream **only once the content starts being read**. Since
/// that failure comes out of the `io::copy` of the extraction loop, letting it through would
/// mean
///
/// - retrying while leaving half-written files at the destination, and
/// - "the key is wrong" turning into a generic I/O error that does not enter the ask-again route.
///
/// Folding every failure of the extraction loop into "the key is wrong" would be wrong too — it
/// would blame the key for a **genuine I/O error** such as a full disk, and the prompt would keep
/// appearing. So the decision is isolated here, so that a failure after it passes can be treated
/// as genuine.
///
/// # The beginning alone is not a decision (PR#1649 review P1)
///
/// **Every entry is streamed to the sink to the end.** An earlier form cut off after the first few
/// KiB, but that **misjudges a wrong key as success**:
///
/// - The AES output decrypted with a wrong key is as good as random, but for **storage without
///   inflation (`Copy`)** there is no decoder to misread it, so no error occurs however many bytes
///   are read. Only the **CRC**, which is checked after reading to the end, can say whether the
///   data is broken, and cutting off midway never reaches that check.
/// - In an archive with several blocks whose **first block is unencrypted**, reading the first
///   entry does not touch the key at all.
///
/// The cost is **one extra round of decrypting again** for an encrypted 7z (the writing stays at
/// once). Only archives that need a key pay it, and in exchange not a single byte is written with
/// a wrong key.
///
/// Note that **a 7z without a CRC cannot have a wrong key detected even by this check** (there is
/// nothing to compare against). An archive with header encryption (`-mhe=on`) is unaffected,
/// because the header itself verifies the key.
///
/// # After asking again, do not blame the key (PR#1649 review P2)
///
/// A 7z with a plaintext header has nothing to authenticate the key with, so whether "the
/// decrypted result does not pass the check" means a wrong key or a correct key plus corruption
/// **cannot be decided in principle**. If `asked_again` is false (the first time), it is treated
/// as a wrong key to rescue a typo; if it is true (the key obtained by asking again gives the same
/// result), it is judged not to be a problem with the key, and the extraction ends as corruption.
/// Otherwise the prompt would never end as long as the user kept entering the correct key.
fn verify_7z_password(
    src: &Path,
    password: &str,
    asked_again: bool,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    use sevenz_rust2::{ArchiveReader, Password};

    // First decide **whether the key has not yet been checked against anything** (PR#1649 review
    // P2).
    //
    // For an archive with header encryption (`-mhe=on`), the moment it is opened with a key,
    // **the header itself authenticates the key**. A failure after that is corruption of the
    // content, not the key, so asking again with "Incorrect password" would never end as long
    // as the user kept entering the correct key. Conversely, if the header is plaintext, nothing
    // has verified the key at this point, and it is right to read a failure as a wrong key. Whether
    // it opens with an empty key is exactly the boundary.
    let header_source = ArchiveSource::open(src, cancellation_token).map_err(AppError::Io)?;
    let header_failure = header_source.failure();
    let header_authenticated = ArchiveReader::new(header_source, Password::empty()).is_err();
    // If the reader itself failed, "could not open" is not a key check (#2074 / PR#2080 review
    // P2). Reading a failure on the environment side as `header_authenticated = true` here would
    // shift every decision that follows.
    if let Some(io) = header_failure.take() {
        return Err(AppError::Io(io));
    }

    // A failure at the time of opening is **the result of the header checking the key**, so it can
    // be taken as a wrong key (if the header is plaintext, this does not fail in the first place).
    // However, a broken header yields the same `MaybeBadPassword`, so the same cut-off rule is
    // applied. The reader's record is looked at first ([`sevenz_failure_or_io`]).
    let source = ArchiveSource::open(src, cancellation_token).map_err(AppError::Io)?;
    let failure = source.failure();
    let mut reader = ArchiveReader::new(source, Password::new(password))
        .map_err(|e| sevenz_failure_or_io(&failure, e, |e| sevenz_failure(src, e, !asked_again)))?;

    // The check alone decrypts a whole archive, so make it stoppable midway (the same convention as
    // the extraction loop). The first stop ends the walk ([`walk_7z_entries`]).
    let mut stopped: Option<VerifyStop> = None;
    let walked = walk_7z_entries(
        &mut reader,
        |entry: &sevenz_rust2::ArchiveEntry, body: &mut dyn Read| {
            if entry.is_directory() {
                return Ok(true);
            }
            // **Do not `take`.** The CRC is checked only once the data is read to the end.
            // Cancellation is checked at every `read` — checking only at the start of an entry
            // would leave the button ineffective until one huge entry (a huge block if solid) is
            // fully decrypted.
            match drain_for_verification(body, entry.size(), cancellation_token, &failure) {
                Ok(()) => Ok(true),
                Err(stop) => {
                    stopped = Some(stop);
                    Ok(false)
                }
            }
        },
    );

    // A failure can be the key's fault only when "nothing has authenticated the key yet" and "we
    // have not asked again yet".
    let key_may_be_wrong = !header_authenticated && !asked_again;

    if let Some(stop) = stopped {
        return Err(verification_failure(src, stop, key_may_be_wrong));
    }
    // **A failure before entering the callback is handled by the same rule** (PR#1649 review P2).
    // `for_each_entries` builds the decoder stages before calling the callback. For a plaintext
    // header 7z whose stage after AES is LZMA, a wrong key or corruption makes that
    // **construction** fail, and `sevenz-rust2` converts it to `MaybeBadPassword` if the key is
    // non-empty. Letting it through here would bypass the cut-off applied above, and "never ends as
    // long as the user keeps entering the correct key" would remain **in this common form only**
    // (with AES + Copy the construction does not fail, so the tests for that form cannot see it).
    // The reader's record is looked at first ([`sevenz_failure_or_io`]).
    walked.map_err(|e| {
        sevenz_failure_or_io(&failure, e, |e| sevenz_failure(src, e, key_may_be_wrong))
    })?;
    Ok(())
}

/// Converts a failure of `sevenz-rust2` **including the cut-off rule** (#1397 / PR#1649 review
/// P2).
///
/// After [`password_error`] sorts `MaybeBadPassword` into a wrong key, if `key_may_be_wrong` is
/// false it is turned into corruption. **Do not create a route that bypasses this function** — if
/// even one spot lets it through, "never ends as long as the user keeps entering the correct key"
/// remains there.
///
/// [`password_error`]: crate::infrastructure::sevenz_provider::password_error
fn sevenz_failure(src: &Path, error: sevenz_rust2::Error, key_may_be_wrong: bool) -> AppError {
    match crate::infrastructure::sevenz_provider::password_error(error, src) {
        AppError::ArchivePasswordIncorrect(name) if !key_may_be_wrong => {
            AppError::ArchiveIntegrityFailed(name)
        }
        other => other,
    }
}

/// Converts a [`VerifyStop`] into the error returned to the user (#1397 / PR#1649 review P2).
///
/// There is just one axis for branching: **"can that failure be the key's fault"**.
///
/// - `Io` — an I/O failure that happened before decryption. It is **unrelated to the key**, so
///   the cause is returned as it is.
/// - `Content` and **the key is already authenticated** (the ZIP password verification value, the
///   7z header encryption) → the key passed, so it is corruption. Showing "Incorrect password"
///   would **never end as long as the user kept entering the same correct key**.
/// - `Content` and **nothing has verified the key yet** (a 7z with a plaintext header) → it is not
///   decided whether it is a wrong key or corruption. **Only once** is it treated as a wrong key
///   and asked again (to rescue a typo), and **if the key obtained by asking again gives the same
///   result**, it is judged not to be a problem with the key and ends as corruption.
///
/// Even on the side where the key is authenticated, a wrong key that happened to slip past the
/// verification value (1/65536 for AES, 1/256 for ZipCrypto) can be mixed in. It still ends as
/// corruption because **ending a failure that asking again would not fix does less real harm**
/// (in either case no partial output is left, and a key that did not work is not remembered; the
/// user can enter it again by redoing the operation).
fn verification_failure(src: &Path, stop: VerifyStop, key_may_be_wrong: bool) -> AppError {
    match stop {
        VerifyStop::Cancelled => AppError::OperationCancelled,
        VerifyStop::Io(e) => AppError::Io(e),
        VerifyStop::Content if key_may_be_wrong => {
            AppError::ArchivePasswordIncorrect(archive_name(src))
        }
        VerifyStop::Content => AppError::ArchiveIntegrityFailed(archive_name(src)),
    }
}

/// The reason [`drain_for_verification`] stopped midway (#1397 / PR#1649 review P2).
///
/// **Do not mix the three.** All of them are "could not read", but the answer to return to the user
/// differs: if it was merely stopped, end silently; for a real I/O failure, show its cause; only a
/// failed content check can be a matter of the key. Lumping them together would show "the password
/// is incorrect" and ask again for something that was merely stopped or a disk that was just
/// broken.
enum VerifyStop {
    Cancelled,
    /// The decrypted result did not pass the check (CRC / authentication code / the decoder failed
    /// to interpret it). **Whether the key is wrong or the content is broken cannot be decided
    /// from this alone.**
    Content,
    /// The I/O itself, before decryption, failed. It is returned **with its cause preserved**.
    Io(std::io::Error),
}

/// The size of one read-and-discard of the verification. 64 KiB rather than 8 KiB to reduce the
/// number of requests to the NAS (#2074).
const VERIFY_READ_CHUNK: usize = 64 * 1024;

/// Reads and discards `reader` **to the end** for verification, and **returns the number of bytes
/// read** (#1397 / #1691).
///
/// Reading to the end is itself the verification — the ZIP AES authentication code, and the CRC of
/// ZipCrypto and 7z, are checked **only after reading to the very end**, so cutting off midway
/// misjudges a wrong key as success.
///
/// # "No error appeared" does not mean "read to the end" (#1691)
///
/// A decoder can **misread the byte sequence that comes out of a wrong key, which is as good as
/// random, as a normal end and finish normally with 0 bytes**. In a measurement, with a 7z whose
/// header is plaintext (AES + LZMA2), when **the first byte** of the decrypted result with a wrong
/// key was `0x00`, LZMA2 interpreted it as the stream end marker and returned `Ok(0)` without
/// producing a single byte. The probability is 1/256, and a measurement with 20 threads × 100
/// runs gave 6 to 14 cases per 2000 trials.
///
/// In that case the CRC is **not checked**. The `Crc32VerifyingReader` of `sevenz-rust2` checks
/// only when "the planned number of bytes was read in full", so an EOF that comes early slips
/// through. In other words, the inner gatekeeper cannot be relied on, and **there is no way to say
/// "really read to the end" other than counting the amount read**. Letting it through would
/// remember a wrong key as "a key that worked" with probability 1/256, and the extraction result
/// would be an empty file (the check on the [`extract_entry`] side is the last line of defense).
///
/// # The check is done here (not distributed to the callers)
///
/// `expected` (the entry size that the header declares) is **received as an argument and compared
/// inside**. If the amount read were returned and the callers asked to check it, the moment even
/// one of the per-format calls (ZIP / 7z) forgot, a hole would remain there — and since it does
/// not fire for an ordinary archive, the tests would not notice either. **The room for forgetting
/// is removed by the shape of the argument.**
///
/// # Classify by source (#2074)
///
/// It used to catch the environment side with an allow list of `io::ErrorKind`, but a kind not on
/// the list (os error 59, seen with an archive over a NAS, is `ErrorKind::Uncategorized`) was
/// missed and misdiagnosed as "the archive is broken". The reader ([`ArchiveSource`]) records its
/// own failures in [`SourceFailure`], so `source` is [`clear`](SourceFailure::clear)ed **right
/// before** a read, and when the read fails, the **source** decides: if the record is set, the
/// source is the reader = the environment side; if not, the source is the decoder = the content.
/// The decoder-side failure kinds (`Other` / `InvalidData` / `UnexpectedEof`, etc.) are no longer
/// enumerated.
///
/// Cancellation is checked **at every read**. Checking only at the start of an entry would leave
/// the cancel button ineffective until one huge entry is fully decrypted (and after that, it is
/// decrypted once more for the real extraction).
fn drain_for_verification(
    reader: &mut dyn Read,
    expected: u64,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    source: &SourceFailure,
) -> Result<(), VerifyStop> {
    let mut drained = 0u64;
    // Loop with 64 KiB to reduce the number of requests to the NAS.
    let mut buffer = vec![0u8; VERIFY_READ_CHUNK].into_boxed_slice();
    loop {
        if check_cancellation(cancellation_token).is_err() {
            return Err(VerifyStop::Cancelled);
        }
        // Clear it right before the read — what remains here must not be a failure from the
        // previous iteration.
        source.clear();
        match reader.read(&mut buffer) {
            // An EOF that comes early is a **check failure**, not a normal end (see the doc).
            Ok(0) if drained == expected => return Ok(()),
            // If the reader itself failed (the decoder swallowed it and it turned into an early
            // EOF), the source is the environment side.
            Ok(0) => return Err(source.take().map_or(VerifyStop::Content, VerifyStop::Io)),
            Ok(n) => drained += n as u64,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                // A failure the reader returned without waiting is treated as a cancellation
                // (`ArchiveSource` returns without resuming once the token is set).
                if check_cancellation(cancellation_token).is_err() {
                    return Err(VerifyStop::Cancelled);
                }
                return Err(match source.take() {
                    Some(io) => VerifyStop::Io(io),
                    None => {
                        log::warn!(
                            "the decoder failed while verifying the archive (treated as a problem with the archive's content): {e}"
                        );
                        VerifyStop::Content
                    }
                });
            }
        }
    }
}

/// Whether this 7z encrypts its content with AES256 (#1397).
///
/// An archive with a plaintext header **can be opened and listed** even without a key, so whether
/// `ArchiveReader::new` succeeds does not tell whether a key is needed. The decision is made by
/// whether an encryption method is mixed into the block's coder chain, so that it can return
/// before anything is written.
fn sevenz_is_encrypted(archive: &sevenz_rust2::Archive) -> bool {
    archive.blocks.iter().any(|block| {
        block.ordered_coder_iter().any(|(_, coder)| {
            coder.encoder_method_id() == sevenz_rust2::EncoderMethod::ID_AES256_SHA256
        })
    })
}

/// Extracts a ZIP.
///
/// Entry names are **decoded by the same route as the browsing side** (#1283). `ZipFile::name()`
/// returns the name decoded as CP437 when the UTF-8 flag is not set, so for an archive whose names
/// were written in Shift-JIS and the like, the file names would differ between the listing (when
/// opened via `archive://`) and the extraction result.
///
/// The names fed to the single-root stripping decision (#1364) are likewise **passed through the
/// same decoding**.
///
/// Decoding is done in **this one spot** where the name is taken out. [`extract_entry`] uses the
/// name it receives for all of the zip-slip guard, the real-path check and the progress
/// notification, so if the name passed from here is the decoded one, the discrepancy of "checking
/// with the name before decoding and writing with the name after decoding" cannot arise in the
/// first place.
///
/// `password` is the key for encrypted entries (#1397). When an encrypted archive is passed with
/// `None`, it returns [`AppError::ArchivePasswordRequired`] without writing anything.
fn extract_zip(req: &ExtractRequest<'_>, password: Option<&str>) -> Result<(), AppError> {
    use crate::infrastructure::zip_utils;

    let source = ArchiveSource::open(req.src, req.cancellation_token).map_err(AppError::Io)?;
    let failure = source.failure();
    // The reader's record is looked at first (the same rule as [`zip_failure_or_io`] on the
    // browsing side. #2082). The per-entry `by_index_*` also read the local header through the
    // reader, so the same rule is applied everywhere below.
    let mut archive =
        zip::ZipArchive::new(source).map_err(|e| zip_failure_or_io(&failure, e, archive_error))?;
    // For ZIP, the count is known once the central directory has been read.
    let total_items = archive.len();
    // The single-root decision (#1364) is made by feeding it the names seen in the pre-scan below
    // as they are. The names go through **the same decoding as writing** — deciding with the crate
    // default (CP437) would make the spelling used for the decision differ from the spelling that
    // is stripped, for an archive whose names were written in CP932, and nothing would be stripped.
    let mut probe = SingleRootProbe::new();

    // **Decide both whether a key is needed and whether it works before writing** (#1397 / PR#1649
    // review P1).
    //
    // If we notice while proceeding, we end up leaving the files extracted so far. In particular,
    // for a **mixed ZIP with an encrypted entry after a plaintext entry**, the preceding files are
    // extracted with a wrong key (overwriting too, if the destination already exists) and then it
    // fails, and a partial output remains even if the re-entry is canceled. This is why **it runs
    // even when there is a key** — a scan only for `password.is_none()` looks at nothing but "is
    // one needed".
    //
    // The encryption flag is stored in plaintext in the central directory, so it can be read with
    // `by_index_raw` (an entry point that attempts no decryption at all). No inflation is involved
    // up to here.
    //
    // **"Can the reader be built" is not enough to tell whether the key works** (PR#1649 review P1,
    // raised again). What `by_index_decrypt` looks at at construction is only the password
    // verification value, 2 bytes for AES and 1 byte for ZipCrypto, so it accepts a wrong key with
    // probability 1/65536 and 1/256 respectively. **The 1/256 of ZipCrypto is a probability that
    // really happens**, and passing it writes the preceding plaintext entries and then fails on a
    // CRC mismatch of the body = the partial output we had closed off comes straight back. Only
    // **reading and discarding to the end** (the AES authentication code and the ZipCrypto CRC are
    // checked) decides it. The cost is one extra round of inflating the encrypted entries again,
    // and only archives that need a key pay it.
    //
    // **The byte string of the key is not unique** (#2178). ZIP does not define how the key is
    // encoded, and whether it is the ANSI code page or UTF-8 differs by the creating tool, so the
    // candidates ([`zip_utils::password_candidates`]) are tried in turn for each encrypted entry
    // ([`resolve_zip_key`]), and **the candidate that passed is noted per entry and the real
    // extraction uses it**. The real extraction does not choose a candidate again because, if it
    // picked another candidate that slipped past the verification value there, the partial output
    // that the pre-check closed off would come straight back.
    //
    // **It is not fixed to one for the whole archive** (PR#2179 review P2). The ZIP key is per
    // entry, and when something is appended to an existing archive by another tool or in another
    // environment, a legitimate archive can arise where, with a key of the same spelling, the
    // existing entries are CP932 and the appended ones are UTF-8. Fixing it to the candidate that
    // passed first would try only that candidate for the following entries, and "Incorrect
    // password" would repeat deterministically even if the correct key were entered again. Deciding
    // per entry also makes a 0-byte entry no problem (in ZipCrypto the CRC is 0 and the
    // verification value is `0x00`, so the end-of-data check cannot reject a wrong candidate) — 0
    // bytes decrypted with a candidate that passed the verification value is the correct content
    // itself.
    let candidates = password.map(|password| {
        zip_utils::password_candidates(password, req.zip_code_page, zip_utils::ansi_code_page())
    });
    // The candidate that passed for each encrypted entry. A plaintext entry is `None` (no key is
    // used).
    let mut keys: Vec<Option<&[u8]>> = vec![None; total_items];
    // Try the candidate that passed for the previous entry first for the next entry too (within one
    // archive the same encoding normally continues, so a wrong candidate is not tried first every
    // time).
    let mut hint = 0usize;
    for (i, slot) in keys.iter_mut().enumerate() {
        let (name, encrypted) = {
            let entry = archive
                .by_index_raw(i)
                .map_err(|e| zip_failure_or_io(&failure, e, archive_error))?;
            (
                zip_utils::decode_entry_name(
                    entry.name_raw(),
                    zip_utils::has_utf8_flag(entry.flags().as_u16()),
                    req.zip_code_page,
                ),
                entry.encrypted(),
            )
        };
        probe.observe(&name);
        if !encrypted {
            continue;
        }
        let Some(candidates) = &candidates else {
            return Err(AppError::ArchivePasswordRequired(archive_name(req.src)));
        };
        let which = resolve_zip_key(&mut archive, i, candidates, hint, req, &failure)?;
        *slot = Some(&candidates[which]);
        hint = which;
    }

    let ctx = req.context(total_items, probe);

    let mut processed = 0;
    for (i, key) in keys.iter().enumerate() {
        // An encrypted entry is opened with the candidate that passed the pre-check. A plaintext
        // entry needs no key.
        let mut entry = match *key {
            Some(key) => archive.by_index_decrypt(i, key),
            None => archive.by_index(i),
        }
        .map_err(|e| zip_failure_or_io(&failure, e, |e| zip_utils::password_error(e, req.src)))?;
        let name = zip_utils::decode_entry_name(
            entry.name_raw(),
            zip_utils::has_utf8_flag(entry.flags().as_u16()),
            req.zip_code_page,
        );
        let size = entry.size();
        // The directory decision is also made with the **decoded name** (see the doc of
        // [`zip_utils::is_dir_entry_name`] for why `ZipFile::is_dir()` is not used). Going through
        // the same helper as the browsing side prevents the discrepancy of the listing treating
        // an entry as a directory and the extraction treating it as a file.
        let body = if zip_utils::is_dir_entry_name(&name) {
            EntryBody::Directory
        } else {
            EntryBody::File(&mut entry)
        };
        extract_entry(&ctx, &mut processed, &name, size, body)?;
    }
    Ok(())
}

/// Tries the candidate key byte strings in turn on encrypted entry `index`, and returns **the one
/// that passed through to the end** (#2178. The order and rules of the candidates are in the doc
/// of [`zip_utils::password_candidates`]).
///
/// - Failed at the verification value (`InvalidPassword`) → the next candidate. If it is the last
///   candidate too, then if a candidate that passed the verification value earlier failed at the
///   end, that failure (the key is already authenticated, so it is not "Incorrect password".
///   #1397); if there is none, "Incorrect password".
/// - Passed the verification value but failed at the end-of-data check (`Content`) → it might be
///   a wrong candidate that slipped through, so go to the next one if any remain. If none remain,
///   it is corruption. Cancellation and a reader failure are not fixed by changing the candidate,
///   so they are returned on the spot.
///
/// What is returned is the index into `candidates`. `first` is tried first and the rest in their
/// order — so that the candidate that passed for the previous entry is tried first for the next
/// entry too (the `hint` of [`extract_zip`]).
///
/// [`zip_utils::password_candidates`]: crate::infrastructure::zip_utils::password_candidates
fn resolve_zip_key<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
    candidates: &[Vec<u8>],
    first: usize,
    req: &ExtractRequest<'_>,
    failure: &SourceFailure,
) -> Result<usize, AppError> {
    use crate::infrastructure::zip_utils;
    use zip::result::ZipError;

    let order: Vec<usize> = std::iter::once(first)
        .chain((0..candidates.len()).filter(|&c| c != first))
        .collect();
    let mut after_verification: Option<AppError> = None;
    let last = order.len() - 1;
    for (n, &which) in order.iter().enumerate() {
        let mut entry = match archive.by_index_decrypt(index, &candidates[which]) {
            Ok(entry) => entry,
            Err(ZipError::InvalidPassword) if n < last => continue,
            Err(e @ ZipError::InvalidPassword) => {
                return Err(
                    after_verification.unwrap_or_else(|| zip_utils::password_error(e, req.src))
                );
            }
            Err(e) => {
                return Err(zip_failure_or_io(failure, e, |e| {
                    zip_utils::password_error(e, req.src)
                }));
            }
        };
        let expected = entry.size();
        match drain_for_verification(&mut entry, expected, req.cancellation_token, failure) {
            Ok(()) => return Ok(which),
            Err(VerifyStop::Content) if n < last => {
                after_verification =
                    Some(verification_failure(req.src, VerifyStop::Content, false));
            }
            Err(stop) => return Err(verification_failure(req.src, stop, false)),
        }
    }
    unreachable!("password_candidates is never empty")
}

/// Extracts a 7z.
///
/// Directories are created first from the header's listing, and the file bodies are written in
/// **one pass** of `for_each_entries`. Reopening for each entry (the `read_entry` form) would, for
/// a solid archive, decode the preceding entries again every time until the target is reached,
/// and the cost grows with the square of the number of entries.
fn extract_7z(
    req: &ExtractRequest<'_>,
    password: Option<&str>,
    asked_again: bool,
) -> Result<(), AppError> {
    use sevenz_rust2::{ArchiveReader, Password};

    let key = password.map_or_else(Password::empty, Password::new);
    let source = ArchiveSource::open(req.src, req.cancellation_token).map_err(AppError::Io)?;
    // The reader's record is looked at first ([`sevenz_failure_or_io`]).
    let source_failure = source.failure();
    let mut reader = ArchiveReader::new(source, key).map_err(|e| {
        sevenz_failure_or_io(&source_failure, e, |e| {
            crate::infrastructure::sevenz_provider::password_error(e, req.src)
        })
    })?;

    // Even when the header is plaintext, the content may be encrypted. Decide both whether a key
    // is needed and whether it works **before writing** (noticing while proceeding would mean
    // retrying and rewriting while leaving the files written so far).
    if sevenz_is_encrypted(reader.archive()) {
        match password {
            None => return Err(AppError::ArchivePasswordRequired(archive_name(req.src))),
            Some(password) => {
                verify_7z_password(req.src, password, asked_again, req.cancellation_token)?
            }
        }
    }

    // The header alone reveals every entry, so both the denominator and the single-root decision
    // (#1364) are settled before extraction.
    let mut probe = SingleRootProbe::new();
    let mut directories: Vec<String> = Vec::new();
    for entry in &reader.archive().files {
        let name = sevenz_entry_name(entry);
        probe.observe(&name);
        if entry.is_directory() {
            directories.push(name);
        }
    }
    let ctx = req.context(reader.archive().files.len(), probe);

    let mut processed = 0;
    for name in &directories {
        extract_entry(&ctx, &mut processed, name, 0, EntryBody::Directory)?;
    }

    // The walk runs per block, so the callback cannot exit with an error (the return value is only
    // a bool for "continue or not"). The reason for stopping is carried outside and judged after
    // the call; the first stop ends the walk ([`walk_7z_entries`]), so it is the first failure.
    let mut failure: Option<AppError> = None;
    let walked = walk_7z_entries(
        &mut reader,
        |entry: &sevenz_rust2::ArchiveEntry, body: &mut dyn Read| {
            // Directories were already created above. Do not count them twice.
            if entry.is_directory() {
                return Ok(true);
            }
            let name = sevenz_entry_name(entry);
            let size = entry.size();
            match extract_entry(&ctx, &mut processed, &name, size, EntryBody::File(body)) {
                Ok(()) => Ok(true),
                Err(e) => {
                    failure = Some(e);
                    Ok(false)
                }
            }
        },
    );

    // **Look at this one first.** If the crate returns with a different error after we cut it off,
    // applying `?` to `walked` first would turn the cancellation (`OperationCancelled`) into an
    // `ArchiveError`, and the caller could no longer tell "the user stopped it" from "the archive
    // is broken".
    if let Some(e) = failure {
        return Err(e);
    }
    // With a wrong key, decryption fails here (an archive with a plaintext header). Unless it is
    // sorted into the same two as a failure at the time of opening, a typo would become "the
    // archive is broken" and the chance to re-enter would vanish. The reader's record is looked at
    // first ([`sevenz_failure_or_io`]).
    walked.map_err(|e| {
        sevenz_failure_or_io(&source_failure, e, |e| {
            crate::infrastructure::sevenz_provider::password_error(e, req.src)
        })
    })?;
    Ok(())
}

/// Aligns a 7z entry name to the spelling that extraction uses.
///
/// This is the one place for **sharing the expression that derives the name between the decision
/// side ([`SingleRootProbe`]) and the writing side**. Written separately, fixing the separator
/// replacement on only one side would cause the discrepancy of "the decision said to strip, but
/// nothing is stripped" (the same type as #1645).
fn sevenz_entry_name(entry: &sevenz_rust2::ArchiveEntry) -> String {
    entry.name().replace('\\', "/")
}

/// Aligns a tar entry name to the spelling that extraction uses.
///
/// The name is the tar byte string as it is, and is not necessarily UTF-8. It is read lossily, the
/// same as the browsing side. The reason for sharing is the same as [`sevenz_entry_name`] — tar has
/// **two passes, a counting pass and a writing pass**, so writing the spelling in two places leaves
/// room for only one of them to drift.
fn tar_entry_name<R: Read>(entry: &tar::Entry<'_, R>) -> String {
    String::from_utf8_lossy(&entry.path_bytes()).replace('\\', "/")
}

/// Opens the stream that reads out the tar body. A format with compression is wrapped in a
/// decoder.
///
/// The choice of decoder is the same as the browsing side (`tar_provider::open_tar`). In
/// particular, unless gzip is aligned to the single-member `GzDecoder` (not the
/// `MultiGzDecoder`, which reads concatenated members), the "number of entries visible in the
/// listing" and the "number of entries extracted" would differ for the same archive.
fn open_tar_stream<'a>(
    src: &Path,
    format: ArchiveFormat,
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
) -> Result<Box<dyn Read + 'a>, AppError> {
    let file = ArchiveSource::open(src, cancellation_token).map_err(AppError::Io)?;
    Ok(match format {
        ArchiveFormat::Tar => Box::new(file),
        ArchiveFormat::TarGz => Box::new(flate2::read::GzDecoder::new(file)),
        ArchiveFormat::TarBz2 => Box::new(bzip2::read::BzDecoder::new(file)),
        ArchiveFormat::TarXz => Box::new(liblzma::read::XzDecoder::new(file)),
        ArchiveFormat::TarZst => Box::new(zstd::Decoder::new(file).map_err(AppError::Io)?),
        ArchiveFormat::Zip | ArchiveFormat::SevenZ => {
            return Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
                "error-detail-archive-damaged",
                format!("not a tar-family format: {format:?}"),
            )));
        }
    })
}

/// Extracts the tar family.
///
/// The number of entries of a tar is unknown until it is read to the end, so **two passes, a
/// counting pass and a writing pass,** are run (the same form as `compress_items` on the creating
/// side). Giving up on the denominator and sending "the number seen so far" would make
/// `processed_items >= total_items` hold every time, and both the completion decision and the
/// progress display would break. For a format with compression, the counting pass also decodes the
/// stream to the end, but nothing is written.
fn extract_tar(req: &ExtractRequest<'_>, format: ArchiveFormat) -> Result<(), AppError> {
    let mut total_items = 0;
    // The single-root decision (#1364) is also made **in this pass**. The names are not
    // accumulated, so what the counting pass holds is unchanged from before (see the doc of
    // [`SingleRootProbe`]).
    let mut probe = SingleRootProbe::new();
    for entry in tar::Archive::new(open_tar_stream(req.src, format, req.cancellation_token)?)
        .entries()
        .map_err(AppError::Io)?
    {
        check_cancellation(req.cancellation_token)?;
        probe.observe(&tar_entry_name(&entry.map_err(AppError::Io)?));
        total_items += 1;
    }
    let ctx = req.context(total_items, probe);

    let mut processed = 0;
    for entry in tar::Archive::new(open_tar_stream(req.src, format, req.cancellation_token)?)
        .entries()
        .map_err(AppError::Io)?
    {
        let mut entry = entry.map_err(AppError::Io)?;
        let name = tar_entry_name(&entry);
        let size = entry.size();
        let entry_type = entry.header().entry_type();
        // Symbolic links, hard links, devices and the like have no body. On Windows a matching
        // entity cannot be created, so they are skipped, but `extract_entry` advances the count,
        // so it does not disagree with the denominator. **Do not skip them as `Directory`** — a
        // directory named after the link would be created.
        let body = if entry_type.is_dir() || name.ends_with('/') {
            EntryBody::Directory
        } else if entry_type.is_file() {
            EntryBody::File(&mut entry)
        } else {
            log::warn!(
                "skipped an entry of a type that cannot be extracted: {name} ({entry_type:?})"
            );
            EntryBody::Skip
        };
        extract_entry(&ctx, &mut processed, &name, size, body)?;
    }
    Ok(())
}

/// Extracts an archive (#1275).
///
/// The targets are the **7 formats that can be created** ([`ArchiveFormat`]). The format is
/// decided from the archive's file name (the creating side carries the format chosen in the UI as
/// an explicit parameter, but on the extracting side nothing other than the name tells "what this
/// archive is"). `.rar` / `.iso` / `.lzh` / `.cab` / single-file compression, which can only be
/// browsed, yield [`AppError::UnsupportedArchiveFormat`] and are handled, as before, by opening
/// them as `archive://` and copying the content out.
///
/// `zip_code_page` is the code page used to decode ZIP entry names whose UTF-8 flag is not set
/// (the setting `zip_filename_encoding`). Passing **the same value** as the browsing side's
/// `ZipArchiveProvider` makes the names shown in the listing match the file names that are
/// extracted (#1283). Formats other than ZIP do not use it — tar reads the byte string lossily,
/// and 7z holds names in UTF-16 in its header.
///
/// `options` is the extraction specification chosen in the UI (#1364). Even if
/// [`ExtractOptions::skip_single_root`] is true, **whether an archive can be stripped is decided by
/// the archive** (an archive that does not satisfy the conditions of [`SingleRootProbe`] is
/// extracted as before).
///
/// A failure after cancellation is folded into a cancel at the boundary ([`cancelled_or`]).
#[allow(clippy::too_many_arguments)]
pub fn extract_items(
    src: &Path,
    dest: &Path,
    owner: Option<isize>,
    zip_code_page: u32,
    password_source: PasswordSource<'_>,
    options: ExtractOptions,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    extract_items_inner(
        src,
        dest,
        owner,
        zip_code_page,
        password_source,
        options,
        progress_callback,
        cancellation_token,
    )
    .map_err(|e| cancelled_or(cancellation_token, e))
}

#[allow(clippy::too_many_arguments)]
fn extract_items_inner(
    src: &Path,
    dest: &Path,
    _owner: Option<isize>,
    zip_code_page: u32,
    password_source: PasswordSource<'_>,
    options: ExtractOptions,
    progress_callback: ProgressCallback<'_>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), AppError> {
    let file_name = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let format = ArchiveFormat::from_file_name(&file_name)
        .ok_or_else(|| AppError::UnsupportedArchiveFormat(file_name.clone()))?;

    // Obtain the real path of the destination just once, and check every later entry against it
    // (PR#1282 review P2). `canonicalize` can only be used on a path that exists, so create it
    // first. It is not resolved again per entry so that the reference does not waver even if the
    // destination itself is swapped midway. Creating the destination root is a write. The
    // canonicalize right after is a read, so it is not carried over (#2343).
    std::fs::create_dir_all(dest)
        .map_err(|e| write_denied::admin_required_or(AppError::Io(e), dest))?;
    let dest_real = std::fs::canonicalize(dest).map_err(AppError::Io)?;

    let req = ExtractRequest {
        src,
        dest,
        dest_real,
        zip_code_page,
        password_source,
        options,
        progress_callback,
        cancellation_token,
    };

    // Only ZIP and 7z can hold a key (#1397). The tar family has no encryption, so even if a
    // source is passed, the route that asks is not taken at all.
    match format {
        ArchiveFormat::Zip => {
            // ZIP can verify the key itself with the password verification value, so the number
            // of times we asked again is not needed.
            with_archive_password(&req, |password, _| extract_zip(&req, password))
        }
        ArchiveFormat::SevenZ => with_archive_password(&req, |password, asked_again| {
            extract_7z(&req, password, asked_again)
        }),
        ArchiveFormat::Tar
        | ArchiveFormat::TarGz
        | ArchiveFormat::TarBz2
        | ArchiveFormat::TarXz
        | ArchiveFormat::TarZst => extract_tar(&req, format),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveProvider;
    use crate::domain::file_system::ProgressInfo;
    use crate::infrastructure::code_page::CP_UTF8;
    use crate::tests::zip_fixtures::{
        CP437_HYOU_DIR, CP437_NIHONGO_TXT, SJIS_HYOU, SJIS_NIHONGO_TXT,
        make_zip_with_raw_entry_names,
    };
    use std::fs;
    use std::io::Read;

    /// Extracts with the default specification (the single root is not stripped) (#1364).
    ///
    /// Tests that pin the previous behavior go through this entry point. Tests that measure the
    /// stripping side call [`super::extract_items`] directly and specify [`ExtractOptions`]
    /// explicitly — writing both with a helper that hides the default would make it unreadable
    /// which convention is being measured.
    fn extract_with_defaults(
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        zip_code_page: u32,
        password_source: PasswordSource<'_>,
        progress_callback: ProgressCallback<'_>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        extract_items(
            src,
            dest,
            owner,
            zip_code_page,
            password_source,
            ExtractOptions::default(),
            progress_callback,
            cancellation_token,
        )
    }

    /// The Windows code page number of CP932 (Shift-JIS).
    const CP932: u32 = 932;
    /// The number of CP437 (the default the `zip` crate uses when there is no UTF-8 flag).
    const CP437: u32 = 437;

    /// The reading provider that corresponds to a format.
    ///
    /// Writing the `match` exhaustively means that adding a format to `ArchiveFormat` stops
    /// compiling until this table is filled in too. The callers iterate `ArchiveFormat::ALL`, so
    /// **adding a format becomes adding a round-trip test as it is** (there is no hole of adding a
    /// format and forgetting to write the test).
    fn reader_for(format: ArchiveFormat) -> Box<dyn ArchiveProvider> {
        use crate::infrastructure::sevenz_provider::SevenZArchiveProvider;
        use crate::infrastructure::tar_provider::TarArchiveProvider;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;

        match format {
            ArchiveFormat::Zip => Box::new(ZipArchiveProvider::default()),
            ArchiveFormat::SevenZ => Box::new(SevenZArchiveProvider::default()),
            ArchiveFormat::Tar
            | ArchiveFormat::TarGz
            | ArchiveFormat::TarBz2
            | ArchiveFormat::TarXz
            | ArchiveFormat::TarZst => Box::new(TarArchiveProvider),
        }
    }

    /// Creates a tree holding `src/file1.txt` and `src/sub/file2.txt`, and returns the path of
    /// `src`.
    fn make_source_tree(root: &Path) -> PathBuf {
        let src_dir = root.join("src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("file1.txt"), b"Content 1").unwrap();
        let sub_dir = src_dir.join("sub");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(sub_dir.join("file2.txt"), b"Content 2").unwrap();
        src_dir
    }

    /// Confirms that for every format "what was written can be read back with the application's
    /// own reading provider".
    ///
    /// With only "the file was produced" and "no error occurred", the test would stay green even
    /// when a broken archive is created. Checking down to the content with the browsing side's
    /// implementation detects, all at once, per-format header and trailer problems and a missing
    /// encoder `finish()`.
    #[test]
    fn compress_round_trips_through_the_matching_provider_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compression failed: {e}"));
            assert!(
                archive_path.exists(),
                "{format:?}: the archive was not created"
            );

            let provider = reader_for(*format);
            assert!(
                provider.supports(&archive_path),
                "{format:?}: the reading provider does not accept the extension it wrote itself"
            );

            let entries = provider
                .list_entries(&archive_path, None)
                .unwrap_or_else(|e| panic!("{format:?}: reading back failed: {e}"));

            for (path, expected) in [
                ("src/file1.txt", &b"Content 1"[..]),
                ("src/sub/file2.txt", &b"Content 2"[..]),
            ] {
                let entry = entries
                    .iter()
                    .find(|e| e.path == path && !e.is_dir)
                    .unwrap_or_else(|| {
                        panic!(
                            "{format:?}: {path} is missing (actual entries: {:?})",
                            entries.iter().map(|e| &e.path).collect::<Vec<_>>()
                        )
                    });
                assert_eq!(
                    entry.size,
                    expected.len() as u64,
                    "{format:?}: the size of {path} is wrong"
                );
                assert_eq!(
                    provider
                        .read_entry(&archive_path, Path::new(path), None)
                        .unwrap_or_else(|e| panic!("{format:?}: cannot read {path}: {e}")),
                    expected,
                    "{format:?}: the content of {path} is wrong"
                );
            }
        }
    }

    /// A tree for measuring the equivalence of tar headers. It has a regular file, a read-only
    /// file, a subdirectory and a name longer than 100 bytes (which needs the GNU LongLink).
    ///
    /// The return value is the path of `src` and the path of the file made read-only (its
    /// attribute is restored in cleanup).
    fn make_tar_header_tree(root: &Path) -> (PathBuf, PathBuf) {
        let src_dir = make_source_tree(root);
        let readonly = src_dir.join("readonly.txt");
        fs::write(&readonly, b"Read only").unwrap();
        let mut perms = fs::metadata(&readonly).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&readonly, perms).unwrap();
        let long_name = format!("{}.txt", "a".repeat(110));
        fs::write(src_dir.join(long_name), b"Long name").unwrap();
        (src_dir, readonly)
    }

    fn clear_readonly(path: &Path) {
        let mut perms = fs::metadata(path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(path, perms).unwrap();
    }

    /// The modification time rounded to UNIX seconds (the same unit as the tar mtime field).
    fn mtime_secs(path: &Path) -> u64 {
        fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// **The tar-family writing produces an archive that is byte-for-byte the same as the
    /// `append_path_with_name` it replaced** (#2089). To swap the source reader for
    /// `ArchiveSource`, the header assembly was moved to our own code (`Header::new_gnu` +
    /// `set_metadata` + `append_data`), so if any of mode / mtime / uid / gid / size / entry_type /
    /// the LongLink for long names departs from the crate's own procedure, a difference shows up
    /// here. The reference side is built by calling the crate's `append_path_with_name` directly in
    /// the same walk order.
    #[test]
    fn tar_headers_match_the_crate_own_append_path_with_name() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (src_dir, readonly) = make_tar_header_tree(temp_dir.path());
        let archive_path = temp_dir.path().join("ours.tar");

        let mut reference = tar::Builder::new(Vec::new());
        for_each_entry(std::slice::from_ref(&src_dir), None, |entry| {
            if entry.is_dir {
                reference.append_dir(&entry.name, &entry.path)
            } else {
                reference.append_path_with_name(&entry.path, &entry.name)
            }
            .map_err(AppError::Io)
        })
        .unwrap();
        let reference = reference.into_inner().unwrap();

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Tar),
            None,
            None,
            None,
        )
        .expect("compress failed");
        let ours = fs::read(&archive_path).unwrap();
        clear_readonly(&readonly);

        assert_eq!(
            ours.len(),
            reference.len(),
            "the length of the archive differs from the crate's own append_path_with_name"
        );
        if let Some(offset) = ours.iter().zip(&reference).position(|(a, b)| a != b) {
            panic!(
                "differs from the crate's own append_path_with_name at offset {offset} (block {})",
                offset / 512
            );
        }
    }

    /// **Entries carry the source file's mtime and mode** (#2089). The byte match above alone
    /// would let through "being wrong in the same way as the reference" (e.g. both are 0 because
    /// `set_metadata` is not called), so the values themselves are taken directly from the source
    /// file's attributes and compared. The Windows mode is the tar crate's mapping (regular 0o644,
    /// read-only 0o444, directory 0o755).
    #[test]
    fn tar_entries_carry_the_source_mtime_and_mode() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (src_dir, readonly) = make_tar_header_tree(temp_dir.path());
        let archive_path = temp_dir.path().join("attrs.tar");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Tar),
            None,
            None,
            None,
        )
        .expect("compress failed");

        let bytes = fs::read(&archive_path).unwrap();
        let mut archive = tar::Archive::new(&bytes[..]);
        let mut seen: std::collections::HashMap<String, (u32, u64, u64, tar::EntryType)> =
            std::collections::HashMap::new();
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let header = entry.header();
            seen.insert(
                entry.path().unwrap().to_string_lossy().replace('\\', "/"),
                (
                    header.mode().unwrap(),
                    header.mtime().unwrap(),
                    header.size().unwrap(),
                    header.entry_type(),
                ),
            );
        }
        clear_readonly(&readonly);

        let long_name = format!("{}.txt", "a".repeat(110));
        let expectations = [
            (
                "src/file1.txt",
                "file1.txt",
                0o644,
                9,
                tar::EntryType::Regular,
            ),
            (
                "src/readonly.txt",
                "readonly.txt",
                0o444,
                9,
                tar::EntryType::Regular,
            ),
            (
                "src/sub/file2.txt",
                "sub/file2.txt",
                0o644,
                9,
                tar::EntryType::Regular,
            ),
            ("src/sub", "sub", 0o755, 0, tar::EntryType::Directory),
        ];
        for (name, rel, mode, size, kind) in expectations {
            let (got_mode, got_mtime, got_size, got_kind) = seen.get(name).unwrap_or_else(|| {
                panic!("{name} is missing ({:?})", seen.keys().collect::<Vec<_>>())
            });
            assert_eq!(*got_mode, mode, "mode of {name}");
            assert_eq!(*got_size, size, "size of {name}");
            assert_eq!(*got_kind, kind, "entry_type of {name}");
            assert_eq!(
                *got_mtime,
                mtime_secs(&src_dir.join(rel)),
                "mtime of {name}"
            );
            assert!(
                *got_mtime > 0,
                "mtime of {name} is 0 (set_metadata is not taking effect)"
            );
        }
        let long_entry = format!("src/{long_name}");
        let (mode, _, size, _) = seen
            .get(&long_entry)
            .unwrap_or_else(|| panic!("the entry with a long name cannot be read via LongLink"));
        assert_eq!((*mode, *size), (0o644, 9), "mode / size of {long_entry}");
    }

    /// **A transient network error during tar writing is handled by the reader reopening and
    /// resuming from the same position** (#2089). The reader of `write_tar_with` is given a mock,
    /// wrapped in `ArchiveSource`, that returns os error 59 once midway. The test pins that the
    /// body is written without gaps or duplicates, and that the reopen happened exactly once. If
    /// the reader did not go through `ArchiveSource`, the 59 would come back as a failure as it is.
    #[test]
    fn tar_source_reopens_on_a_transient_network_error_while_compressing() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("big.bin");
        let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(&file_path, &payload).unwrap();

        let opens = std::cell::RefCell::new(Vec::new());
        let ctx = WriteContext {
            total_files: 1,
            progress_callback: None,
            cancellation_token: None,
        };
        let bytes = write_tar_with(Vec::new(), std::slice::from_ref(&file_path), &ctx, |path| {
            let script = Script::new(fs::read(path)?);
            // Fail midway (after 10,000 or more bytes have been read) rather than from the head —
            // so that restoring the resume position is measured too.
            script.schedule_read_failure(10_000, 59);
            opens.borrow_mut().push(script.opens.clone());
            let source = ArchiveSource::with_opener(script, Duration::ZERO, None)?;
            Ok((fs::metadata(path)?, source))
        })
        .expect("a transient failure should be resumed and written through");

        let opens = opens.borrow();
        assert_eq!(opens.len(), 1, "the source is opened for just one file");
        assert_eq!(opens[0].get(), 2, "should be the first open + 1 resume");

        let mut archive = tar::Archive::new(&bytes[..]);
        let mut entries = archive.entries().unwrap();
        let mut entry = entries.next().unwrap().unwrap();
        assert_eq!(entry.path().unwrap().to_string_lossy(), "big.bin");
        let mut content = Vec::new();
        entry.read_to_end(&mut content).unwrap();
        assert_eq!(
            content, payload,
            "the body after resuming has a gap or a duplicate"
        );
        assert!(entries.next().is_none());
    }

    /// The same replacement while writing a 7z comes back as the reader's own failure, not as the
    /// `Debug` text of the `sevenz-rust2` error with the raw key inside it (#2972).
    #[test]
    fn seven_z_reports_a_same_length_replacement_as_the_readers_failure() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let replacement: Vec<u8> = payload.iter().map(|b| !b).collect();
        let script = Script::new(payload);
        script.schedule_read_failure(10_000, 59);
        let replacer = script.replacer();
        let source = ArchiveSource::with_opener(script, Duration::ZERO, None).unwrap();
        replacer.replace(replacement);

        let mut writer =
            sevenz_rust2::ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
        let result = push_7z_file(
            &mut writer,
            sevenz_rust2::ArchiveEntry::new_file("big.bin"),
            source,
        );

        match result {
            Err(AppError::Io(e)) => assert!(
                e.to_string().contains(
                    &crate::domain::error::ErrorDetail::key(
                        "error-detail-source-replaced-during-retry"
                    )
                    .to_string()
                ),
                "a failure other than the reader's identity mismatch: {e}"
            ),
            other => panic!("{other:?} instead of AppError::Io"),
        }
    }

    /// **If resuming during tar writing hits a different file of the same length, it must not be
    /// `Ok`** (#2102 / PR#2101 review P2). A 59 occurs midway, and before the retry the path is
    /// replaced by B, which has the same length and different content. The length gate (the
    /// remainder of `take` plus the look-ahead) lets it through with `short_by == 0` and EOF, and
    /// without the reader's identity check, a plausible-looking tar whose body has the prefix of A
    /// + the suffix of B is produced as `Ok`.
    #[test]
    fn tar_refuses_to_resume_onto_a_same_length_replacement() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use std::time::Duration;

        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("big.bin");
        let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let replacement: Vec<u8> = payload.iter().map(|b| !b).collect();
        fs::write(&file_path, &payload).unwrap();

        let replacers = std::cell::RefCell::new(Vec::new());
        let ctx = WriteContext {
            total_files: 1,
            progress_callback: None,
            cancellation_token: None,
        };
        let result = write_tar_with(Vec::new(), std::slice::from_ref(&file_path), &ctx, |path| {
            let script = Script::new(fs::read(path)?);
            script.schedule_read_failure(10_000, 59);
            let replacer = script.replacer();
            let source = ArchiveSource::with_opener(script, Duration::ZERO, None)?;
            // After opening and before the retry, replace the content at the path with a different
            // file of the same length.
            replacer.replace(replacement.clone());
            replacers.borrow_mut().push(replacer);
            Ok((fs::metadata(path)?, source))
        });

        assert_eq!(
            replacers.borrow().len(),
            1,
            "the source is opened for just one file"
        );
        match result {
            Err(AppError::Io(e)) => {
                assert!(
                    e.to_string().contains(
                        &crate::domain::error::ErrorDetail::key(
                            "error-detail-source-replaced-during-retry"
                        )
                        .to_string()
                    ),
                    "a failure other than the reader's identity mismatch: {e}"
                );
            }
            Err(other) => panic!("{other:?} instead of AppError::Io"),
            Ok(bytes) => {
                // Attach what was produced — a body that mixes prefix+suffix means the check is
                // missing.
                let mut archive = tar::Archive::new(&bytes[..]);
                let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
                let mut content = Vec::new();
                entry.read_to_end(&mut content).unwrap();
                panic!(
                    "resuming onto a different file of the same length was written as Ok (body {} bytes, matches A: {}, matches B: {})",
                    content.len(),
                    content == payload,
                    content == replacement,
                );
            }
        }
    }

    /// **A source whose header size and body length disagree is made a failure instead of
    /// returning a broken archive as `Ok`** (PR#2101 review). The state where the target was
    /// atomically replaced between taking the metadata and opening the body — the pair of "the
    /// metadata carrying the old file's size" and "the new file's body" — is injected directly from
    /// `open`. `tar::Builder::append_data` only copies the body to EOF and does not check that it
    /// matches the size, so without the gate, the shrunk side would give a short body plus padding,
    /// and the grown side an archive whose next header position is shifted, as `Ok`.
    #[test]
    fn tar_refuses_a_source_whose_body_length_differs_from_its_header() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("swapped.txt");
        fs::write(&file_path, b"nine byte").unwrap();
        let stale = fs::metadata(&file_path).unwrap();
        assert_eq!(stale.len(), 9);

        for (label, replaced_body) in [("shrunk", &b"short"[..]), ("grown", &b"a longer body"[..])]
        {
            let ctx = WriteContext {
                total_files: 1,
                progress_callback: None,
                cancellation_token: None,
            };
            let result = write_tar_with(Vec::new(), std::slice::from_ref(&file_path), &ctx, |_| {
                Ok((stale.clone(), std::io::Cursor::new(replaced_body.to_vec())))
            });
            match result {
                Err(AppError::ArchiveError(detail)) => {
                    let msg = detail.to_string();
                    assert!(
                        msg.contains(
                            &crate::domain::error::ErrorDetail::key(
                                "error-detail-archive-source-changed"
                            )
                            .to_string()
                        ) && msg.contains("swapped.txt"),
                        "{label}: the message lacks the path and the reason: {msg}"
                    );
                }
                Err(other) => panic!("{label}: {other:?} instead of ArchiveError"),
                Ok(_) => panic!(
                    "{label}: written as Ok although the body length differs from the header"
                ),
            }
        }
    }

    /// The chosen format takes effect independently of the extension of the destination name (the
    /// contract of `CompressibleFileSystem`).
    #[test]
    fn format_parameter_wins_over_the_destination_extension() {
        let temp_dir = tempfile::tempdir().unwrap();
        let src_dir = make_source_tree(temp_dir.path());
        // The extension is `.zip` but it is written as 7z.
        let archive_path = temp_dir.path().join("misleading.zip");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::SevenZ),
            None,
            None,
            None,
        )
        .expect("compress failed");

        let mut signature = [0u8; 6];
        let mut f = File::open(&archive_path).unwrap();
        f.read_exact(&mut signature).unwrap();
        assert_eq!(
            signature,
            [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C],
            "should be written in the specified format (7z), not by the destination's extension"
        );
    }

    #[test]
    fn test_compress_and_extract_items() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let zip_path = temp_dir.path().join("test.zip");
        let src_dir = make_source_tree(temp_dir.path());

        // Test compress
        compress_items(
            std::slice::from_ref(&src_dir),
            &zip_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("Failed to compress");
        assert!(zip_path.exists());

        // Test extract
        fs::create_dir_all(&dest_dir).unwrap();
        extract_with_defaults(&zip_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect("Failed to extract");

        // Verify extracted content
        // Note: compress_items uses the full name including "src" because of how we passed it
        let extracted_file1 = dest_dir.join("src").join("file1.txt");
        let extracted_file2 = dest_dir.join("src").join("sub").join("file2.txt");

        assert_eq!(fs::read_to_string(extracted_file1).unwrap(), "Content 1");
        assert_eq!(fs::read_to_string(extracted_file2).unwrap(), "Content 2");
    }

    /// Confirms that the tree restored at the destination matches `make_source_tree`.
    fn assert_source_tree_extracted(dest: &Path, format: ArchiveFormat) {
        for (rel, expected) in [
            ("src/file1.txt", "Content 1"),
            ("src/sub/file2.txt", "Content 2"),
        ] {
            let path = dest.join(rel.replace('/', "\\"));
            assert!(path.exists(), "{format:?}: {rel} was not extracted");
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                expected,
                "{format:?}: the content of {rel} is wrong"
            );
        }
        assert!(
            dest.join("src").join("sub").is_dir(),
            "{format:?}: the directory structure was not restored"
        );
    }

    /// Every format that can be created can be restored to the original tree by the extract
    /// command (the acceptance criterion of #1275).
    ///
    /// It iterates `ArchiveFormat::ALL`, so adding a format with one line automatically widens
    /// this check too.
    #[test]
    fn extract_round_trips_for_every_created_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compression failed: {e}"));

            extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
                .unwrap_or_else(|e| panic!("{format:?}: extraction failed: {e}"));

            assert_source_tree_extracted(&dest_dir, *format);
        }
    }

    /// An archive **written by another implementation** can be extracted too (#1275).
    ///
    /// The 7 files in `tests/fixtures/third_party/` are archives with the same layout as
    /// `make_source_tree`, made with libarchive (the `bsdtar` bundled with Windows). Checking only
    /// round trips of self-made archives would stay green even for an implementation that "can read
    /// only what it wrote itself" — the way headers are chosen (tar PAX extensions, ZIP data
    /// descriptors, the 7z block layout) differs between implementations, and if those cannot be
    /// read, a real user's archive cannot be opened. They are committed statically, so the
    /// expected values can be pinned.
    #[test]
    fn extract_handles_archives_written_by_another_implementation() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("third_party");

        for format in ArchiveFormat::ALL {
            let archive_path = fixtures.join(format!("test.{}", format.extension()));
            assert!(
                archive_path.exists(),
                "{format:?}: the fixture is missing ({}). When adding a format, create it with bsdtar and add it",
                archive_path.display()
            );

            let temp_dir = tempfile::tempdir().unwrap();
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
                .unwrap_or_else(|e| panic!("{format:?}: cannot extract third-party archives: {e}"));

            assert_source_tree_extracted(&dest_dir, *format);
        }
    }

    /// Empty files and empty directories are restored too.
    ///
    /// Entries without a body are handled differently per format (for 7z, `for_each_entries` may
    /// iterate only the entries that have a stream). Checking only an ordinary tree would stay
    /// green even if they were dropped. It also checks that the progress reaches the denominator.
    #[test]
    fn extract_restores_empty_files_and_directories_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = temp_dir.path().join("src");
            fs::create_dir_all(src_dir.join("emptydir")).unwrap();
            fs::write(src_dir.join("empty.txt"), b"").unwrap();
            fs::write(src_dir.join("filled.txt"), b"x").unwrap();

            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compression failed: {e}"));

            let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
            extract_with_defaults(
                &archive_path,
                &dest_dir,
                None,
                CP_UTF8,
                None,
                Some(&|info: ProgressInfo| {
                    events
                        .lock()
                        .unwrap()
                        .push((info.total_items, info.processed_items));
                }),
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: extraction failed: {e}"));

            let empty = dest_dir.join("src").join("empty.txt");
            assert!(
                empty.is_file(),
                "{format:?}: the empty file was not restored"
            );
            assert_eq!(
                empty.metadata().unwrap().len(),
                0,
                "{format:?}: the size of the empty file is not 0"
            );
            assert!(
                dest_dir.join("src").join("emptydir").is_dir(),
                "{format:?}: the empty directory was not restored"
            );

            let events = events.into_inner().unwrap();
            let (total, _) = events[0];
            assert_eq!(
                events.last().copied(),
                Some((total, total)),
                "{format:?}: dropping an entry without a body means the denominator is never reached: {events:?}"
            );
        }
    }

    /// An archive with an alias extension (such as `.tgz`) can be extracted too. The format can
    /// only be decided from the name, so if the extracting side misses a spelling that the browsing
    /// side can open, "it is visible but cannot be extracted" arises.
    #[test]
    fn extract_accepts_alias_extensions() {
        let mut checked = 0;
        for format in ArchiveFormat::ALL {
            for alias in &format.extensions()[1..] {
                let temp_dir = tempfile::tempdir().unwrap();
                let src_dir = make_source_tree(temp_dir.path());
                let archive_path = temp_dir.path().join(format!("test.{alias}"));
                let dest_dir = temp_dir.path().join("dest");
                fs::create_dir_all(&dest_dir).unwrap();

                compress_items(
                    std::slice::from_ref(&src_dir),
                    &archive_path,
                    &CompressOptions::plain(*format),
                    None,
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/.{alias}: compression failed: {e}"));

                extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
                    .unwrap_or_else(|e| panic!("{format:?}/.{alias}: extraction failed: {e}"));

                assert_source_tree_extracted(&dest_dir, *format);
                checked += 1;
            }
        }
        assert!(
            checked > 0,
            "there is no format with an alias (this check would be vacuous)"
        );
    }

    /// Every extension of a format that can be created (aliases included) is also accepted by the
    /// browsing provider.
    ///
    /// If the list of formats that can be extracted and the list of formats that can be browsed
    /// disagree, "the inside is visible in the listing but cannot be extracted", or the reverse,
    /// arises. The two sides are compared so that adding a spelling to `ArchiveFormat` is noticed.
    #[test]
    fn every_format_extension_is_also_accepted_by_the_browsing_provider() {
        for format in ArchiveFormat::ALL {
            let provider = reader_for(*format);
            for ext in format.extensions() {
                let name = PathBuf::from(format!("archive.{ext}"));
                assert!(
                    provider.supports(&name),
                    "{format:?}: the browsing provider does not accept .{ext}"
                );
            }
        }
    }

    /// A format that cannot be extracted yields `UnsupportedArchiveFormat`. Mixing it with
    /// `ArchiveError`, which represents corruption, would stop the caller from guiding the user
    /// with "open it as `archive://` to take it out".
    #[test]
    fn extract_rejects_formats_it_cannot_handle() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        fs::create_dir_all(&dest_dir).unwrap();

        // Formats that can be browsed but not created, and a name without an extension.
        for name in ["archive.rar", "disc.iso", "old.lzh", "data.cab", "noext"] {
            let path = temp_dir.path().join(name);
            fs::write(&path, b"not really an archive").unwrap();

            let err = extract_with_defaults(&path, &dest_dir, None, CP_UTF8, None, None, None)
                .expect_err("{name}: an unsupported format should be Err");
            assert!(
                matches!(&err, AppError::UnsupportedArchiveFormat(n) if n == name),
                "{name}: returned something other than UnsupportedArchiveFormat: {err:?}"
            );
        }
    }

    // ---- Do not create the single-root hierarchy (#1364) ----

    /// Pins the rules of [`SingleRootProbe`] with a set of names alone.
    ///
    /// Whether to strip is decided by **the shape of the entry names only**, so it can be measured
    /// without creating an archive. Measuring only through archives would bury "under which
    /// condition did it drop out" in per-format circumstances.
    #[test]
    fn the_probe_skips_a_root_only_when_one_plain_folder_holds_everything() {
        let probe = |names: &[&str]| {
            let mut probe = SingleRootProbe::new();
            for name in names {
                probe.observe(name);
            }
            probe.finish()
        };

        // A single folder holds everything. The root's directory entry may or may not be present.
        assert_eq!(
            probe(&["src/", "src/a.txt", "src/sub/b.txt"]),
            Some("src".into())
        );
        assert_eq!(probe(&["src/a.txt"]), Some("src".into()));
        // The same holds when the separator is `\` (tar / 7z pass the names after replacing them,
        // but the rule is kept the same here too).
        assert_eq!(
            probe(&["src\\a.txt", "src\\sub\\b.txt"]),
            Some("src".into())
        );
        // `./` is ignored (aligned with `safe_out_path` skipping `CurDir`).
        assert_eq!(probe(&["./src/a.txt", "src/b.txt"]), Some("src".into()));

        // Two kinds of first segment = not a single folder.
        assert_eq!(probe(&["src/a.txt", "docs/b.txt"]), None);
        // A file is mixed in at the top level = likewise (that name itself becomes another first
        // segment).
        assert_eq!(probe(&["src/a.txt", "readme.md"]), None);
        // Only one file at the top level. Stripping would make the extraction result vanish.
        assert_eq!(probe(&["readme.md"]), None);
        // Only an archive of an empty folder. Stripping would leave nothing.
        assert_eq!(probe(&["empty/"]), None);
        // There are only entries without a name.
        assert_eq!(probe(&["", "./"]), None);

        // **A form that cannot be dropped under the destination is not stripped.** Stripping would
        // shorten a name that `safe_out_path` should reject, and it would pass the check.
        assert_eq!(probe(&["../a.txt", "../b.txt"]), None);
        assert_eq!(probe(&["C:/a.txt", "C:/b.txt"]), None);
        // **Absolute paths and UNC** (PR#1812 review P2). Splitting at separators removes the
        // leading `RootDir` / `Prefix`, so they look like the same sequence as `root/a.txt` /
        // `server/share/a.txt`, and a form that looks only at segments would let them through as a
        // single plain-named root.
        assert_eq!(probe(&["/root/a.txt", "/root/b.txt"]), None);
        assert_eq!(probe(&["\\root\\a.txt", "\\root\\b.txt"]), None);
        assert_eq!(
            probe(&["\\\\server\\share\\a.txt", "\\\\server\\share\\b.txt"]),
            None
        );
        // If even one is mixed in, nothing is stripped (even if the rest are uniform).
        assert_eq!(probe(&["root/a.txt", "/root/b.txt"]), None);
    }

    /// Extracting with the strip option does not create the single-root folder, and the contents
    /// line up directly under the destination.
    ///
    /// An archive of the whole `make_source_tree` holds only `src/`, so it is a target of this
    /// option. It is run with **both self-made archives and libarchive-made ones** because an
    /// implementation whose stripping decision fits only "the way we name things ourselves" would
    /// stay green with the self-made ones alone (the same reason as #1275).
    #[test]
    fn skipping_the_single_root_flattens_the_archive_for_every_format() {
        let third_party = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("third_party");

        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let own = temp_dir.path().join(format!("test.{}", format.extension()));
            compress_items(
                std::slice::from_ref(&src_dir),
                &own,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compression failed: {e}"));

            for (origin, archive_path) in [
                ("自作", own),
                (
                    "libarchive",
                    third_party.join(format!("test.{}", format.extension())),
                ),
            ] {
                let dest = temp_dir.path().join(format!("dest-{origin}"));
                fs::create_dir_all(&dest).unwrap();
                extract_items(
                    &archive_path,
                    &dest,
                    None,
                    CP_UTF8,
                    None,
                    ExtractOptions {
                        skip_single_root: true,
                    },
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/{origin}: extraction failed: {e}"));

                assert_eq!(
                    extracted_relative_paths(&dest),
                    vec![
                        "file1.txt".to_string(),
                        "sub".to_string(),
                        "sub/file2.txt".to_string(),
                    ],
                    "{format:?}/{origin}: the single root was not stripped"
                );
                assert_eq!(
                    fs::read_to_string(dest.join("sub").join("file2.txt")).unwrap(),
                    "Content 2",
                    "{format:?}/{origin}: the content after stripping is wrong"
                );
            }
        }
    }

    /// **Nothing is stripped unless it is specified.** The default is as before, and the hierarchy
    /// remains even for an archive that could be a target.
    #[test]
    fn the_single_root_stays_when_the_option_is_off() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest = temp_dir.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compression failed: {e}"));
            extract_with_defaults(&archive_path, &dest, None, CP_UTF8, None, None, None)
                .unwrap_or_else(|e| panic!("{format:?}: extraction failed: {e}"));

            assert_source_tree_extracted(&dest, *format);
        }
    }

    /// An archive with two kinds of first segment is extracted as it is, even with the strip
    /// option.
    #[test]
    fn an_archive_with_more_than_one_top_level_entry_is_left_alone() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("two-roots.zip");
        make_zip_with_entry_names(&archive_path, &["src/a.txt", "docs/b.txt"]);

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("extraction failed");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec![
                "docs".to_string(),
                "docs/b.txt".to_string(),
                "src".to_string(),
                "src/a.txt".to_string(),
            ]
        );
    }

    /// Extracted files carry the archive's own mark (#3213); the folders do not. Trusted rather
    /// than Internet, so an implementation that hardcodes Internet fails too. Fails when: the mark
    /// is not written, or a file below the top level is missed.
    #[test]
    fn extract_marks_files_with_the_archive_zone() {
        use crate::domain::zone_identifier::ZoneId;
        use crate::infrastructure::zone_identifier;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("marked.zip");
        make_zip_with_entry_names(&archive_path, &["d/a.txt", "b.txt"]);
        zone_identifier::write(&archive_path, ZoneId::Trusted).unwrap();

        let dest = temp_dir.path().join("dest");
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("extraction failed");

        assert_eq!(
            zone_identifier::read(&dest.join("d").join("a.txt")),
            Some(ZoneId::Trusted)
        );
        assert_eq!(
            zone_identifier::read(&dest.join("b.txt")),
            Some(ZoneId::Trusted)
        );
        assert_eq!(zone_identifier::read(&dest.join("d")), None);
    }

    /// An archive without a mark gives unmarked files (as Explorer's extraction does). Fails when:
    /// a mark is written regardless of the archive.
    #[test]
    fn extract_from_unmarked_archive_leaves_no_mark() {
        use crate::infrastructure::zone_identifier;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("plain.zip");
        make_zip_with_entry_names(&archive_path, &["a.txt"]);

        let dest = temp_dir.path().join("dest");
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("extraction failed");

        assert!(dest.join("a.txt").exists());
        assert_eq!(zone_identifier::read(&dest.join("a.txt")), None);
    }

    /// The body of `x.txt.` lands as `x.txt` (the normal Win32 namespace strips the trailing dot),
    /// so the mark must go to `x.txt` too, and no stray `x.txt.` may be created by a verbatim
    /// stream open (PR#3237 review). Fails when: the mark is written on the unnormalized name.
    #[test]
    fn extract_marks_a_name_with_a_trailing_dot_on_the_file_it_wrote() {
        use crate::domain::zone_identifier::ZoneId;
        use crate::infrastructure::zone_identifier;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("marked.zip");
        make_zip_with_entry_names(&archive_path, &["x.txt."]);
        zone_identifier::write(&archive_path, ZoneId::Trusted).unwrap();

        let dest = temp_dir.path().join("dest");
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("extraction failed");

        assert_eq!(
            zone_identifier::read(&dest.join("x.txt")),
            Some(ZoneId::Trusted)
        );
        let names: Vec<String> = fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["x.txt".to_string()]);
    }

    /// An unmarked archive extracted over a marked file must not leave the old mark behind
    /// (truncation keeps named streams; PR#3237 review). Fails when: the old mark is not removed.
    #[test]
    fn extract_from_unmarked_archive_removes_the_old_mark_of_an_overwritten_file() {
        use crate::domain::zone_identifier::ZoneId;
        use crate::infrastructure::zone_identifier;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("plain.zip");
        make_zip_with_entry_names(&archive_path, &["a.txt"]);
        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("a.txt"), b"old").unwrap();
        zone_identifier::write(&dest.join("a.txt"), ZoneId::Internet).unwrap();

        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("extraction failed");

        assert_eq!(zone_identifier::read(&dest.join("a.txt")), None);
    }

    /// The mark is best effort (#3213): a destination that cannot take it (FAT, a share without
    /// streams) must still get the extracted file. The failure is made by holding the target's
    /// mark stream with delete sharing only (sharing is per stream, so the body is still
    /// written). Fails when: a failure to write the mark fails the extraction or removes the file.
    #[test]
    fn extract_succeeds_when_the_mark_cannot_be_written() {
        use crate::domain::zone_identifier::ZoneId;
        use crate::infrastructure::zone_identifier;
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_DELETE: u32 = 0x4;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("marked.zip");
        make_zip_with_entry_names(&archive_path, &["a.txt"]);
        zone_identifier::write(&archive_path, ZoneId::Internet).unwrap();
        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let target = dest.join("a.txt");
        fs::write(&target, b"old content that is longer than the entry").unwrap();
        let holder = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(FILE_SHARE_DELETE)
            .open(format!("{}:Zone.Identifier", target.display()))
            .expect("hold the mark stream");

        let result = extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions::default(),
            None,
            None,
        );

        drop(holder);
        assert!(result.is_ok(), "the extraction failed: {result:?}");
        assert_ne!(
            fs::read(&target).unwrap(),
            b"old content that is longer than the entry"
        );
    }

    /// **If even one entry tries to get out, that archive is not stripped** (PR#1812 review P2).
    ///
    /// `root/../../escaped.txt` has `root` as its first segment, but it contains `..`, so
    /// [`is_strippable_name`] returns false and the whole archive is removed from the stripping
    /// target. The result is **the same as extracting without stripping** — `ok.txt` comes out
    /// under `root/`, and the entry that tried to get out is skipped by [`safe_out_path`].
    ///
    /// When the stripping side decided only by "is the first segment a plain name", it stripped
    /// here and handed `../../escaped.txt` to the check (it was still rejected, but the decision
    /// to shorten the name was also made for an archive containing a dangerous entry).
    #[test]
    fn an_archive_with_an_escaping_entry_is_not_flattened() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["root/ok.txt", "root/../../escaped.txt"]);

        let dest = temp_dir.path().join("nested").join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("extraction failed");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["root".to_string(), "root/ok.txt".to_string()],
            "an archive containing a dangerous entry is not made a stripping target"
        );
        assert!(
            !temp_dir.path().join("escaped.txt").exists(),
            "something was written outside the destination"
        );
    }

    /// **The real-path check works on the name after stripping** (#1364).
    ///
    /// The destination already has a junction `dest\link` (whose target is outside), and the
    /// archive holds `root/link/victim.txt`. Stripping gives `link/victim.txt`, so
    /// [`resolves_within_dest`] follows the junction, judges it to be outside, and skips it.
    ///
    /// **If stripping were placed after the check, this route would write outside as it is** — the
    /// check would look at `dest\root\link\victim.txt`, but `dest\root` does not exist, so the
    /// deepest existing ancestor would be `dest` itself and it would pass as "inside", while only
    /// the write goes to the stripped `dest\link\…`. Swapping the order leaves the other tests
    /// green, so this is the only gatekeeper.
    #[test]
    fn the_real_path_check_sees_the_name_after_the_root_is_skipped() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let link = dest_dir.join("link");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside_dir)
            .status()
            .expect("cannot launch mklink");
        assert!(status.success(), "could not create the junction: {status}");
        assert_eq!(
            std::fs::canonicalize(&link).unwrap(),
            std::fs::canonicalize(&outside_dir).unwrap(),
            "the junction does not point outside the destination"
        );

        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["root/link/victim.txt", "root/safe.txt"]);

        extract_items(
            &archive_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("the extraction itself succeeds, and only the dangerous entry is skipped");

        assert!(
            !outside_dir.join("victim.txt").exists(),
            "the stripped name did not go through the check, and was written outside by following the junction"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "root/safe.txt",
            "a safe entry is extracted in its stripped form"
        );
    }

    /// **Do not strip a first segment that is not a plain name, which would revive an entry that
    /// should be skipped.**
    ///
    /// An archive whose entries all start with `../` satisfies two of the stripping conditions,
    /// "the first segment is the same for every entry" and "there is an entry under it". Stripping
    /// `..` here gives `a.txt`, and an entry that [`safe_out_path`] should reject **is written
    /// inside the destination** — it does not get out, but a file that would not have existed
    /// without stripping appears. This is why the decision side requires a plain name.
    #[test]
    fn a_root_that_is_not_a_plain_name_is_never_skipped() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dotdot.zip");
        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = SimpleFileOptions::default();
            for name in ["../a.txt", "../b.txt"] {
                writer.start_file(name, options).unwrap();
                writer.write_all(b"pwned").unwrap();
            }
            writer.finish().unwrap();
        }

        let dest = temp_dir.path().join("nested").join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("extraction failed");

        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "an entry that should be skipped was written after stripping `..`: {:?}",
            extracted_relative_paths(&dest)
        );
        assert!(
            !temp_dir.path().join("nested").join("a.txt").exists(),
            "something was written outside the destination"
        );
    }

    /// **Absolute-path and UNC entries do not appear at the destination even with the strip
    /// option** (PR#1812 review P2).
    ///
    /// Splitting `/root/ok.txt` at separators gives `root`, `ok.txt`, and the leading `RootDir`
    /// vanishes. If the decision were made on segments alone, it would look like "a single
    /// plain-named root" and be stripped, and `ok.txt` would be created at the destination —
    /// an entry that **[`safe_out_path`] would have rejected because of `RootDir` without
    /// stripping** becomes writable because of the stripping. This checks that the decision is
    /// made on the whole name.
    #[test]
    fn absolute_and_unc_entries_are_not_turned_into_writable_names_by_skipping() {
        for (label, names) in [
            ("absolute path", &["/root/ok.txt", "/root/sub/deep.txt"][..]),
            (
                "UNC",
                &["//server/share/ok.txt", "//server/share/sub/deep.txt"][..],
            ),
        ] {
            let temp_dir = tempfile::tempdir().unwrap();
            let archive_path = temp_dir.path().join("absolute.zip");
            make_zip_with_entry_names(&archive_path, names);

            let dest = temp_dir.path().join("nested").join("dest");
            fs::create_dir_all(&dest).unwrap();
            extract_items(
                &archive_path,
                &dest,
                None,
                CP_UTF8,
                None,
                ExtractOptions {
                    skip_single_root: true,
                },
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{label}: extraction failed: {e}"));

            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{label}: became writable because of the stripping: {:?}",
                extracted_relative_paths(&dest)
            );
        }
    }

    /// The progress reaches the denominator when stripping too (the root's own entry is not
    /// written, but the count advances).
    ///
    /// If it did not advance, `processed_items >= total_items` would never hold, and the side
    /// waiting for completion could never finish (see the doc of [`extract_entry`]).
    #[test]
    fn progress_reaches_the_total_even_though_the_root_entry_is_not_written() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("single-root.zip");
        {
            // Create an archive that explicitly has the root's **directory entry**. It is the only
            // entry that becomes empty when stripped, and whether the count advances can be
            // measured only here.
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = SimpleFileOptions::default();
            writer.add_directory("root", options).unwrap();
            writer.start_file("root/a.txt", options).unwrap();
            writer.write_all(b"a").unwrap();
            writer.start_file("root/sub/b.txt", options).unwrap();
            writer.write_all(b"b").unwrap();
            writer.finish().unwrap();
        }

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let last = std::sync::Mutex::new(None::<(usize, usize)>);
        extract_items(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            Some(&|info: ProgressInfo| {
                *last.lock().unwrap() = Some((info.processed_items, info.total_items));
            }),
            None,
        )
        .expect("extraction failed");

        assert_eq!(
            last.lock().unwrap().take(),
            Some((3, 3)),
            "the count did not advance for the skipped root"
        );
        assert_eq!(
            extracted_relative_paths(&dest),
            vec![
                "a.txt".to_string(),
                "sub".to_string(),
                "sub/b.txt".to_string()
            ]
        );
    }

    /// The names used for the decision are **passed through the same decoding as writing** (the
    /// same convention as #1283).
    ///
    /// If the crate default (CP437) spelling were used for the decision on an archive whose names
    /// were written in CP932, the spelling to strip and the spelling to match against would
    /// disagree, and nothing would be stripped. A form that fails only for Japanese folder names
    /// is one whose cause the user cannot see.
    #[test]
    fn the_root_is_matched_with_the_decoded_entry_name() {
        // The CP932 `フォルダ/` and `フォルダ/日本語.txt`.
        const SJIS_FOLDER: &[u8] = b"\x83\x74\x83\x48\x83\x8b\x83\x5f/";
        const SJIS_FOLDER_CHILD: &[u8] =
            b"\x83\x74\x83\x48\x83\x8b\x83\x5f/\x93\xfa\x96\x7b\x8c\xea.txt";

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(
            &archive_path,
            &[(SJIS_FOLDER, b""), (SJIS_FOLDER_CHILD, b"child")],
        );

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_items(
            &archive_path,
            &dest,
            None,
            CP932,
            None,
            ExtractOptions {
                skip_single_root: true,
            },
            None,
            None,
        )
        .expect("extraction failed");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["日本語.txt".to_string()],
            "the single root could not be stripped with a CP932 name"
        );
    }

    /// An entry that points outside the destination (zip-slip) is skipped without being written.
    #[test]
    fn extract_skips_entries_that_escape_the_destination() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("evil.zip");
        let dest_dir = temp_dir.path().join("dest");
        fs::create_dir_all(&dest_dir).unwrap();

        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = SimpleFileOptions::default();
            writer.start_file("../escaped.txt", options).unwrap();
            writer.write_all(b"pwned").unwrap();
            writer.start_file("safe.txt", options).unwrap();
            writer.write_all(b"ok").unwrap();
            writer.finish().unwrap();
        }

        // If the crate had normalized the names, this check would not be testing zip-slip at all.
        // First confirm that "a name containing `..` really exists in the archive", then extract.
        let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        assert!(
            names.iter().any(|n| n.contains("..")),
            "the archive has no entry containing `..` (zip-slip is not being tested): {names:?}"
        );

        let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
        extract_with_defaults(
            &archive_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            Some(&|info: ProgressInfo| {
                events
                    .lock()
                    .unwrap()
                    .push((info.total_items, info.processed_items));
            }),
            None,
        )
        .expect("the extraction itself succeeds, and only the dangerous entry is skipped");

        assert!(
            !temp_dir.path().join("escaped.txt").exists(),
            "something was written outside the destination"
        );
        assert!(
            !dest_dir.join("escaped.txt").exists(),
            "a dangerous entry must not be remapped into the destination and written"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "ok",
            "a safe entry is extracted as usual"
        );

        // The count advances even for a skipped entry. If it did not, the completion decision would
        // never hold.
        let events = events.into_inner().unwrap();
        assert_eq!(
            events.last().copied(),
            Some((2, 2)),
            "the skipped ones should also be counted and reach the denominator: {events:?}"
        );
    }

    /// Creates a ZIP with entry names `names` (the content is the name itself). Dangerous names
    /// are written too, without being checked.
    fn make_zip_with_entry_names(archive_path: &Path, names: &[&str]) {
        let file = File::create(archive_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for name in names {
            writer.start_file(*name, options).unwrap();
            writer.write_all(name.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        // If the crate had normalized the names, this archive would not have the intended shape.
        let mut archive = zip::ZipArchive::new(File::open(archive_path).unwrap()).unwrap();
        let actual: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        for name in names {
            assert!(
                actual.iter().any(|a| a == name),
                "{name} is not in the archive as it is (actual: {actual:?})"
            );
        }
    }

    /// **Do not follow a junction that already exists at the destination** (PR#1282 review P2).
    ///
    /// `link/victim.txt` contains neither `..` nor an absolute path, so it passes the lexical check
    /// (`safe_out_path`). If `link` at the destination is a directory junction pointing at
    /// `C:\outside`, writing as it is would create a file outside the destination. A junction
    /// cannot be created from the archive side, but this works if it was already at the
    /// destination.
    #[test]
    fn extract_does_not_follow_a_junction_out_of_the_destination() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        // A directory junction can be created without elevation (unlike a directory symlink).
        let link = dest_dir.join("link");
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside_dir)
            .status()
            .expect("cannot launch mklink");
        assert!(status.success(), "could not create the junction: {status}");
        // If it was not created, this check tests nothing. Confirm even that the target points
        // outside.
        assert_eq!(
            std::fs::canonicalize(&link).unwrap(),
            std::fs::canonicalize(&outside_dir).unwrap(),
            "the junction does not point outside the destination"
        );

        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["link/victim.txt", "safe.txt"]);

        let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
        extract_with_defaults(
            &archive_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            Some(&|info: ProgressInfo| {
                events
                    .lock()
                    .unwrap()
                    .push((info.total_items, info.processed_items));
            }),
            None,
        )
        .expect("the extraction itself succeeds, and only the dangerous entry is skipped");

        assert!(
            !outside_dir.join("victim.txt").exists(),
            "something was written outside the destination by following the junction"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "safe.txt",
            "a safe entry is extracted as usual"
        );
        assert_eq!(
            events.into_inner().unwrap().last().copied(),
            Some((2, 2)),
            "the skipped ones should also be counted and reach the denominator"
        );
    }

    /// **Do not follow a symlink whose target does not exist yet either** (PR#1282 review
    /// follow-up).
    ///
    /// When `dest\victim.txt` is a dangling file symlink to `outside\victim.txt`, using `exists()`
    /// for the existence check follows the link and answers "absent", so it is misjudged as inside
    /// the destination, and the following `File::create` follows the link and **creates the entity
    /// outside**. A check using only a junction cannot tell whether this route is closed (since
    /// even the `exists()` version rejects a junction).
    #[test]
    fn extract_does_not_follow_a_dangling_symlink_out_of_the_destination() {
        let temp_dir = tempfile::tempdir().unwrap();
        let dest_dir = temp_dir.path().join("dest");
        let outside_dir = temp_dir.path().join("outside");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        // Do not create the target yet. The core of the hole is that `File::create` creates the
        // entity at the place it follows to.
        let link = dest_dir.join("victim.txt");
        let target = outside_dir.join("victim.txt");
        std::os::windows::fs::symlink_file(&target, &link).unwrap_or_else(|e| {
            panic!(
                "cannot create a file symlink (Developer Mode or elevation is required): {e}. \
                 This check can test nothing unless it can create a dangling link, so it does not pass silently"
            )
        });
        // Is it the intended shape — the link itself exists and its target does not.
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "the symlink was not created"
        );
        assert!(
            !link.exists(),
            "if the target already exists, dangling is not being tested"
        );
        assert!(!target.exists(), "the target already exists");

        let archive_path = temp_dir.path().join("evil.zip");
        make_zip_with_entry_names(&archive_path, &["victim.txt", "safe.txt"]);

        extract_with_defaults(&archive_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect("the extraction itself succeeds, and only the dangerous entry is skipped");

        assert!(
            !target.exists(),
            "an entity was created outside the destination by following the dangling symlink"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("safe.txt")).unwrap(),
            "safe.txt",
            "a safe entry is extracted as usual"
        );
    }

    /// Even when the destination itself is a junction, extraction under it goes through (it does
    /// not over-reject).
    ///
    /// This holds because the reference is taken as "the `canonicalize`d destination". Comparing
    /// with the raw `dest` would reject every entry, and a folder opened through a junction could
    /// not be extracted into.
    #[test]
    fn extract_works_when_the_destination_itself_is_a_junction() {
        let temp_dir = tempfile::tempdir().unwrap();
        let real_dir = temp_dir.path().join("real");
        fs::create_dir_all(&real_dir).unwrap();
        let dest_link = temp_dir.path().join("dest_link");

        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&dest_link)
            .arg(&real_dir)
            .status()
            .expect("cannot launch mklink");
        assert!(status.success(), "could not create the junction: {status}");

        let src_dir = make_source_tree(temp_dir.path());
        let archive_path = temp_dir.path().join("test.zip");
        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("compress failed");

        extract_with_defaults(&archive_path, &dest_link, None, CP_UTF8, None, None, None)
            .expect("extraction should work even into a destination reached through a junction");

        assert_eq!(
            fs::read_to_string(real_dir.join("src").join("file1.txt")).unwrap(),
            "Content 1",
            "should be extracted to the real side of the junction"
        );
    }

    /// The extraction progress uses **the total number of entries in the archive** as the
    /// denominator and reaches it with the last notification.
    ///
    /// If it did not reach it, the side that watches completion via `processed_items >=
    /// total_items` (`FileOperationWindowsNotifier`) could not lift the throttling. Conversely,
    /// sending `total_items == processed_items` every time would treat it as complete at the first
    /// entry.
    #[test]
    fn extract_reports_progress_that_reaches_the_total_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compression failed: {e}"));

            let events: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
            extract_with_defaults(
                &archive_path,
                &dest_dir,
                None,
                CP_UTF8,
                None,
                Some(&|info: ProgressInfo| {
                    events
                        .lock()
                        .unwrap()
                        .push((info.total_items, info.processed_items));
                }),
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: extraction failed: {e}"));

            let events = events.into_inner().unwrap();
            let (total, _) = events[0];
            assert!(
                total >= 2,
                "{format:?}: the denominator is too small (an archive containing 2 files): {events:?}"
            );
            assert_eq!(
                events.len(),
                total,
                "{format:?}: one notification per entry: {events:?}"
            );
            for (i, (t, p)) in events.iter().enumerate() {
                assert_eq!(
                    *t, total,
                    "{format:?}: the denominator changed midway: {events:?}"
                );
                assert_eq!(
                    *p,
                    i + 1,
                    "{format:?}: the count should advance monotonically by 1: {events:?}"
                );
            }
            assert_eq!(
                events.last().copied(),
                Some((total, total)),
                "{format:?}: should reach the denominator with the last notification"
            );
        }
    }

    /// Passing an already-canceled token returns `OperationCancelled` for any format, without
    /// writing a single item.
    #[test]
    fn extract_honors_cancellation_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir.path().join(format!("test.{}", format.extension()));
            let dest_dir = temp_dir.path().join("dest");
            fs::create_dir_all(&dest_dir).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compression failed: {e}"));

            let token = std::sync::atomic::AtomicBool::new(true);
            let err = extract_with_defaults(
                &archive_path,
                &dest_dir,
                None,
                CP_UTF8,
                None,
                None,
                Some(&token),
            )
            .expect_err("an already-canceled operation should be Err");

            assert!(
                matches!(err, AppError::OperationCancelled),
                "{format:?}: returned something other than OperationCancelled: {err}"
            );
            assert_eq!(
                fs::read_dir(&dest_dir).unwrap().count(),
                0,
                "{format:?}: nothing is written when already canceled"
            );
        }
    }

    /// Lists the items actually created at the destination, in ascending order of relative path
    /// (the separator is `/`).
    fn extracted_relative_paths(dest: &Path) -> Vec<String> {
        extracted_entries(dest)
            .into_iter()
            .map(|(p, _)| p)
            .collect()
    }

    /// Lists the items actually created at the destination, in ascending order of `(relative path,
    /// is a directory)`.
    fn extracted_entries(dest: &Path) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = walkdir::WalkDir::new(dest)
            .min_depth(1)
            .into_iter()
            .map(|e| {
                let e = e.unwrap();
                let rel = e
                    .path()
                    .strip_prefix(dest)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                (rel, e.file_type().is_dir())
            })
            .collect();
        out.sort();
        out
    }

    /// A ZIP without the UTF-8 flag is written with the entry names decoded in **the configured
    /// code page** (#1283).
    #[test]
    fn extract_decodes_zip_entry_names_with_the_configured_code_page() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(&archive_path, &[(SJIS_NIHONGO_TXT, b"content")]);

        let dest_932 = temp_dir.path().join("dest932");
        fs::create_dir_all(&dest_932).unwrap();
        extract_with_defaults(&archive_path, &dest_932, None, CP932, None, None, None)
            .expect("extraction failed");
        assert_eq!(
            fs::read_to_string(dest_932.join("日本語.txt")).unwrap_or_else(|e| panic!(
                "not written with the CP932 name ({e}): {:?}",
                extracted_relative_paths(&dest_932)
            )),
            "content"
        );

        // **Contrast**: passing a different code page changes the name too. Without this, an
        // implementation with the name hard-coded (e.g. always CP932) would stay green.
        let dest_437 = temp_dir.path().join("dest437");
        fs::create_dir_all(&dest_437).unwrap();
        extract_with_defaults(&archive_path, &dest_437, None, CP437, None, None, None)
            .expect("extraction failed");
        assert_eq!(
            extracted_relative_paths(&dest_437),
            vec![CP437_NIHONGO_TXT.to_string()],
            "CP437 was passed but it was not written with the CP437 name"
        );
    }

    /// The extracted file names **match the names shown in the listing** (the acceptance
    /// criterion of #1283).
    ///
    /// The browsing side (`ZipArchiveProvider`) and the extracting side are separate
    /// implementations, so when both are given the same code page, we directly compare that they
    /// yield the same name and the same kind (file / directory). The expected values are written
    /// alongside too — if both sides broke in the same way, the comparison alone would not notice.
    ///
    /// **The kind is checked as well** because, even if only the names are aligned, a misaligned
    /// classification makes that item impossible to open from the browsing side (PR#1284 review
    /// P2). The CP932 `表` (`0x95 0x5C`) has `\` as its second byte, so deciding by the
    /// CP437-decoded name turns the file into a directory.
    ///
    /// What is compared is **the name decoding and the kind**; it is not a claim that both sides
    /// return the same set of entries (the listing side excludes `__MACOSX/` but the extracting
    /// side writes it. That is a separate matter from #1283).
    #[test]
    fn extracted_entries_match_the_entries_listed_by_the_browsing_provider() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;

        // The CP932 `フォルダ/`, `フォルダ/日本語.txt` and `日本語.txt`.
        const SJIS_FOLDER: &[u8] = b"\x83\x74\x83\x48\x83\x8b\x83\x5f/";
        const SJIS_FOLDER_CHILD: &[u8] =
            b"\x83\x74\x83\x48\x83\x8b\x83\x5f/\x93\xfa\x96\x7b\x8c\xea.txt";

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(
            &archive_path,
            &[
                (SJIS_FOLDER, b""),
                (SJIS_FOLDER_CHILD, b"child"),
                (SJIS_NIHONGO_TXT, b"top"),
                (SJIS_HYOU, b"hyou"),
            ],
        );

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_with_defaults(&archive_path, &dest, None, CP932, None, None, None)
            .expect("extraction failed");
        let extracted = extracted_entries(&dest);

        assert_eq!(
            extracted,
            vec![
                ("フォルダ".to_string(), true),
                ("フォルダ/日本語.txt".to_string(), false),
                ("日本語.txt".to_string(), false),
                ("表".to_string(), false),
            ],
            "not extracted with the CP932 name and kind"
        );

        // The listing side (a directory entry has a trailing `/`, so drop it before comparing).
        let mut listed: Vec<(String, bool)> = ZipArchiveProvider::with_code_page(CP932)
            .list_entries(&archive_path, None)
            .expect("listing failed")
            .into_iter()
            .map(|e| (e.path.trim_end_matches('/').to_string(), e.is_dir))
            .collect();
        listed.sort();
        assert_eq!(
            listed, extracted,
            "the names and kinds shown in the listing disagree with the extraction result"
        );
    }

    /// An archive with the UTF-8 flag OFF is extracted with the configured code page even if the
    /// raw byte string happens to be valid UTF-8. The `name()` of zip 9 does not look at the flag,
    /// so a port that uses `name()` would give `©.txt`.
    #[test]
    fn extract_flag_off_accidental_utf8_name_uses_code_page() {
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "premise: happens to be valid UTF-8"
        );
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("accidental.zip");
        make_zip_with_raw_entry_names(&archive_path, &[(raw, b"body")]);

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_with_defaults(&archive_path, &dest, None, CP437, None, None, None)
            .expect("extraction failed");
        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["┬⌐.txt".to_string()],
            "not decoded with the configured code page (CP437)"
        );
    }

    /// A ZIP with the UTF-8 flag does not have its names degraded under any code page setting
    /// (#1283).
    #[test]
    fn extract_keeps_utf8_flagged_names_regardless_of_the_code_page() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("utf8.zip");
        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("日本語.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"utf8").unwrap();
            writer.finish().unwrap();
        }
        // Premise: the UTF-8 flag is set (general purpose bit flag 11 is ON). If it were not set,
        // this check would go through the code page decoding route and be looking at something
        // other than what it aims at.
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            let entry = archive.by_index(0).unwrap();
            assert!(
                crate::infrastructure::zip_utils::has_utf8_flag(entry.flags().as_u16()),
                "the UTF-8 flag is not set"
            );
        }

        for code_page in [CP932, CP437, CP_UTF8] {
            let dest = temp_dir.path().join(format!("dest{code_page}"));
            fs::create_dir_all(&dest).unwrap();
            extract_with_defaults(&archive_path, &dest, None, code_page, None, None, None)
                .unwrap_or_else(|e| panic!("cp{code_page}: extraction failed: {e}"));
            assert_eq!(
                extracted_relative_paths(&dest),
                vec!["日本語.txt".to_string()],
                "cp{code_page}: the name with the UTF-8 flag was broken"
            );
        }
    }

    /// Both the directory decision and the check for going outside the destination are made with
    /// **the decoded name** (#1283).
    ///
    /// The CP932 `表` is `0x95 0x5C`, with `\` as its **second byte**. `ZipFile::is_dir()` looks at
    /// the end of the name that the crate decoded as CP437, so a file with this name looks like a
    /// "directory", and using it as it is would discard the content. A name containing `..` points
    /// outside the destination even after decoding, so it is skipped (doing the check on the
    /// pre-decoding name would disagree with the name that is written).
    #[test]
    fn directory_and_escape_decisions_use_the_decoded_name() {
        // `..\` + the CP932 `日本語.txt`.
        const SJIS_ESCAPING: &[u8] = b"..\\\x93\xfa\x96\x7b\x8c\xea.txt";

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("sjis.zip");
        make_zip_with_raw_entry_names(
            &archive_path,
            &[(SJIS_HYOU, b"hyou"), (SJIS_ESCAPING, b"pwned")],
        );

        let dest = temp_dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        extract_with_defaults(&archive_path, &dest, None, CP932, None, None, None)
            .expect("extraction failed");

        assert_eq!(
            extracted_relative_paths(&dest),
            vec!["表".to_string()],
            "`表` is a file (deciding by the CP437 name would make it a directory). \
             An entry that points outside the destination is not written"
        );
        assert_eq!(
            fs::read_to_string(dest.join("表")).unwrap(),
            "hyou",
            "misjudging it as a directory discards the content"
        );
        assert!(
            !temp_dir.path().join("日本語.txt").exists(),
            "something was written outside the destination"
        );

        // **Contrast**: read as CP437, the same entry becomes a directory (the flip side of the
        // decoded name taking effect in the decision).
        let dest_437 = temp_dir.path().join("dest437");
        fs::create_dir_all(&dest_437).unwrap();
        extract_with_defaults(&archive_path, &dest_437, None, CP437, None, None, None)
            .expect("extraction failed");
        assert!(
            dest_437.join(CP437_HYOU_DIR).is_dir(),
            "under CP437 it should become a directory by ending in `ò\\`: {:?}",
            extracted_relative_paths(&dest_437)
        );
    }

    #[test]
    fn safe_out_path_rejects_names_that_escape_the_destination() {
        let dest = Path::new("C:\\dest");

        for name in [
            "../escaped.txt",
            "sub/../../escaped.txt",
            "..\\escaped.txt",
            "/absolute.txt",
            "C:\\absolute.txt",
            "",
            ".",
            // #3212: a drive prefix is parsed only at the start, so these arrive as `Normal`.
            "sub/C:escaped.txt",
            "sub\\C:escaped.txt",
            "C:escaped.txt",
            "a.txt:stream",
        ] {
            assert_eq!(
                safe_out_path(dest, name),
                None,
                "{name:?}: a name that points outside the destination / has no entity should be rejected"
            );
        }

        assert_eq!(
            safe_out_path(dest, "sub/file.txt"),
            Some(dest.join("sub").join("file.txt"))
        );
        assert_eq!(
            safe_out_path(dest, "./sub/file.txt"),
            Some(dest.join("sub").join("file.txt")),
            "the leading `./` is harmless, so it is skipped"
        );
        assert_eq!(
            safe_out_path(dest, "trailing/"),
            Some(dest.join("trailing")),
            "the trailing `/` of a directory entry is dropped"
        );
    }

    /// **Stripping a single root decides names the same way as [`safe_out_path`]** (#3212).
    ///
    /// If the stripping side accepted a name the checking side refuses, the root segment holding
    /// the refused part (`ab:c` of `ab:c/a.txt`) would be stripped away and the rest would pass
    /// the check.
    #[test]
    fn is_strippable_name_agrees_with_safe_out_path() {
        let dest = Path::new("C:\\dest");

        for name in [
            "root/a.txt",
            "./root/a.txt",
            "../a.txt",
            "/root/a.txt",
            "C:\\root\\a.txt",
            "root/C:a.txt",
            "ab:c/a.txt",
            "root/a.txt:stream",
        ] {
            assert_eq!(
                is_strippable_name(name),
                safe_out_path(dest, name).is_some(),
                "{name:?}: the stripping side and the checking side disagree"
            );
        }
    }

    /// **The numbers passed to each codec stay inside the range the crate accepts** (#1454).
    ///
    /// The translation table has arms even for the steps a format does not offer. Those are
    /// normally not reached, because `compress_items` snaps with [`ArchiveFormat::nearest_level`],
    /// so **even if they were broken, the writing checks would stay green** (confirmed by a
    /// mutation). The range itself is pinned directly so that a future one-line change to how the
    /// level is snapped does not silently bring the panic back.
    ///
    /// In particular **bzip2 panics outside 1..=9** (`bzip2::Compression::new(0)`). The other
    /// crates accept 0, but with different meanings (for xz it is the fastest preset; for zstd it
    /// means "use the default").
    #[test]
    fn codec_levels_stay_inside_each_crates_valid_range() {
        for level in CompressionLevel::ALL {
            let (method, deflate) = zip_method_and_level(*level);
            match deflate {
                // Deflate is 0-9 (zopfli is not enabled, so the upper limit is 9).
                Some(value) => {
                    assert!((0..=9).contains(&value), "zip/{level:?}: {value}");
                    assert_eq!(method, zip::CompressionMethod::Deflated);
                }
                None => assert_eq!(
                    method,
                    zip::CompressionMethod::Stored,
                    "zip/{level:?}: no level is passed only for storing"
                ),
            }
            assert!((0..=9).contains(&gzip_level(*level)), "gzip/{level:?}");
            assert!(
                (1..=9).contains(&bzip2_level(*level)),
                "bzip2/{level:?}: out of range panics"
            );
            assert!((0..=9).contains(&xz_level(*level)), "xz/{level:?}");
            assert!((1..=22).contains(&zstd_level(*level)), "zstd/{level:?}");
        }
    }

    /// The stronger the step, the number passed **does not get weaker** (#1454).
    ///
    /// A typo in the table (e.g. only "Good" being 3) slips through a check that
    /// looks at the size of the result, because that compares only the two end steps.
    #[test]
    fn codec_levels_never_decrease_as_the_step_gets_stronger() {
        /// "Step → number" for one codec. Aligned so that the table can be run by a single loop.
        type ToNumber = fn(CompressionLevel) -> i64;

        let numeric: [(&str, ToNumber); 5] = [
            ("zip", |l| zip_method_and_level(l).1.unwrap_or(0)),
            ("gzip", |l| gzip_level(l) as i64),
            ("bzip2", |l| bzip2_level(l) as i64),
            ("xz", |l| xz_level(l) as i64),
            ("zstd", |l| zstd_level(l) as i64),
        ];
        for (name, to_number) in numeric {
            for pair in CompressionLevel::ALL.windows(2) {
                let (weaker, stronger) = (pair[0], pair[1]);
                assert!(
                    to_number(weaker) <= to_number(stronger),
                    "{name}: {weaker:?} ({}) has a stronger number than {stronger:?} ({})",
                    to_number(weaker),
                    to_number(stronger)
                );
            }
        }
    }

    /// Creates data that is compressible but not a simple repetition (#1454).
    ///
    /// To see the effect of the level, an input is needed whose **result changes between a weak
    /// setting and a strong setting**. A run of the same byte shrinks to almost the same size at
    /// every step, so even an implementation that ignores the level shows no difference. Words are
    /// chosen from a vocabulary with pseudo-random numbers, and **the same paragraphs reappear at
    /// distant positions**, so that both the search depth (the Deflate/LZMA level) and the window /
    /// block size (the xz dictionary, the bzip2 block) show up in the result. The random numbers
    /// are an LCG with a fixed seed, so they are the same every time.
    fn compressible_payload(len: usize) -> Vec<u8> {
        let vocabulary: Vec<String> = (0..64).map(|i| format!("token{i:03}word")).collect();
        let mut state: u32 = 0x1234_5678;
        let mut next = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as usize
        };

        // Make paragraphs in advance and build the body by choosing among them (= the same
        // sequence appears at distant positions).
        let paragraphs: Vec<String> = (0..8)
            .map(|_| {
                (0..256)
                    .map(|_| vocabulary[next() % vocabulary.len()].as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();

        let mut out = Vec::with_capacity(len + 4096);
        while out.len() < len {
            out.extend_from_slice(paragraphs[next() % paragraphs.len()].as_bytes());
            out.push(b'\n');
        }
        out.truncate(len);
        out
    }

    /// Creates an archive of just one file and returns its size.
    fn compressed_size(dir: &Path, format: ArchiveFormat, level: CompressionLevel) -> u64 {
        let archive_path = dir.join(format!(
            "level-{}.{}",
            level.config_key(),
            format.extension()
        ));
        compress_items(
            &[dir.join("payload").join("payload.txt")],
            &archive_path,
            &CompressOptions::new(format, None, level).expect("can be created without a key"),
            None,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("{format:?}/{level:?}: compression failed: {e}"));
        fs::metadata(&archive_path)
            .unwrap_or_else(|e| panic!("{format:?}/{level:?}: the archive is missing: {e}"))
            .len()
    }

    /// Measures by the size of the result that **the chosen level really reaches the codec**
    /// (#1454).
    ///
    /// Round trips are not enough — an implementation that discards the level and writes with each
    /// crate's default can also be read back identically and stay green (the paired counterpart of
    /// #1650's "cannot be opened without a key"). For each format, it writes with **the weakest and
    /// the strongest step that the format offers**, and confirms that the former is indeed larger.
    /// TAR has no compression, so it is excluded (its steps are empty).
    ///
    /// **No compression is excluded** from the weaker side being compared because including it
    /// would make the difference come only from "whether it is stored", and the test would stay
    /// green even when the numeric step is not passed to the codec (this actually happens with
    /// ZIP / 7z). No compression itself is checked separately by
    /// [`the_store_level_does_not_compress`].
    #[test]
    fn a_stronger_level_produces_a_smaller_archive_for_every_compressing_format() {
        let temp_dir = tempfile::tempdir().unwrap();
        let payload_dir = temp_dir.path().join("payload");
        fs::create_dir_all(&payload_dir).unwrap();
        let payload = compressible_payload(512 * 1024);
        fs::write(payload_dir.join("payload.txt"), &payload).unwrap();

        for format in ArchiveFormat::ALL {
            let levels = format.compression_levels();
            let (Some(weakest), Some(strongest)) = (
                levels.iter().find(|l| **l != CompressionLevel::Store),
                levels.last(),
            ) else {
                continue;
            };
            let weak_size = compressed_size(temp_dir.path(), *format, *weakest);
            let strong_size = compressed_size(temp_dir.path(), *format, *strongest);
            assert!(
                weak_size > strong_size,
                "{format:?}: {weakest:?} ({weak_size} bytes) should be larger than {strongest:?} \
                 ({strong_size} bytes) — if they are the same, the chosen level does not \
                 reach the codec"
            );
        }
    }

    /// For the formats that offer no compression (ZIP / 7z), it is **really storing** (#1454).
    ///
    /// It prevents the mix-up where "the weakest step" is actually just weak compression. It is
    /// measured by the result not getting smaller than the content (it grows by the archive
    /// header).
    #[test]
    fn the_store_level_does_not_compress() {
        let temp_dir = tempfile::tempdir().unwrap();
        let payload_dir = temp_dir.path().join("payload");
        fs::create_dir_all(&payload_dir).unwrap();
        let payload = compressible_payload(128 * 1024);
        fs::write(payload_dir.join("payload.txt"), &payload).unwrap();

        for format in ArchiveFormat::ALL
            .iter()
            .filter(|f| f.offers_level(CompressionLevel::Store))
        {
            let size = compressed_size(temp_dir.path(), *format, CompressionLevel::Store);
            assert!(
                size >= payload.len() as u64,
                "{format:?}: supposed to be uncompressed but shrank to {size} bytes (originally {} bytes)",
                payload.len()
            );
        }
    }

    /// For every format × every level that format offers, what was written can be read back
    /// (#1454).
    ///
    /// The level translation is a separate `match` per format, so checking one format says nothing
    /// about the others (**bzip2 panics on an out-of-range value**). Everything also passes through
    /// here when a step is added.
    #[test]
    fn compress_round_trips_for_every_format_and_level() {
        for format in ArchiveFormat::ALL {
            for level in format.compression_levels() {
                let temp_dir = tempfile::tempdir().unwrap();
                let src_dir = make_source_tree(temp_dir.path());
                let archive_path = temp_dir.path().join(format!(
                    "test-{}.{}",
                    level.config_key(),
                    format.extension()
                ));

                compress_items(
                    std::slice::from_ref(&src_dir),
                    &archive_path,
                    &CompressOptions::new(*format, None, *level)
                        .expect("can be created without a key"),
                    None,
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/{level:?}: compression failed: {e}"));

                let provider = reader_for(*format);
                for (path, expected) in [
                    ("src/file1.txt", &b"Content 1"[..]),
                    ("src/sub/file2.txt", &b"Content 2"[..]),
                ] {
                    assert_eq!(
                        provider
                            .read_entry(&archive_path, Path::new(path), None)
                            .unwrap_or_else(|e| panic!("{format:?}/{level:?}: {path}: {e}")),
                        expected,
                        "{format:?}/{level:?}: the content of {path} is wrong"
                    );
                }
            }
        }
    }

    /// Even when a level the format does not offer arrives, **it writes at the nearest step
    /// without panicking** (#1454).
    ///
    /// The extension typed into the name field takes precedence over the format combo box, so the
    /// route of choosing no compression for ZIP and then typing `backup.tar.bz2` remains. Level 0
    /// of bzip2 panics, so this cannot be dismissed with "this should not happen".
    #[test]
    fn a_level_the_format_does_not_offer_still_writes_a_readable_archive() {
        for format in ArchiveFormat::ALL {
            for level in CompressionLevel::ALL
                .iter()
                .filter(|level| !format.offers_level(**level))
            {
                let temp_dir = tempfile::tempdir().unwrap();
                let src_dir = make_source_tree(temp_dir.path());
                let archive_path = temp_dir.path().join(format!("x.{}", format.extension()));

                compress_items(
                    std::slice::from_ref(&src_dir),
                    &archive_path,
                    &CompressOptions::new(*format, None, *level)
                        .expect("can be created without a key"),
                    None,
                    None,
                    None,
                )
                .unwrap_or_else(|e| panic!("{format:?}/{level:?}: compression failed: {e}"));

                assert_eq!(
                    reader_for(*format)
                        .read_entry(&archive_path, Path::new("src/file1.txt"), None)
                        .unwrap_or_else(|e| panic!("{format:?}/{level:?}: cannot read back: {e}")),
                    b"Content 1",
                );
            }
        }
    }

    /// The progress notification contract (two calls, start → completion) is the same regardless
    /// of the format. Checking with ZIP alone would not notice if the writing of a new format
    /// skipped the notification.
    #[test]
    fn compress_reports_the_same_progress_contract_for_every_format() {
        let content = b"Hello, progress!";
        let file_size = content.len() as u64;

        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let file_path = temp_dir.path().join("progress_test.txt");
            let archive_path = temp_dir
                .path()
                .join(format!("progress_test.{}", format.extension()));
            fs::write(&file_path, content).unwrap();

            let events: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());
            compress_items(
                std::slice::from_ref(&file_path),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                Some(&|info: ProgressInfo| {
                    events
                        .lock()
                        .unwrap()
                        .push((info.total_bytes, info.processed_bytes));
                }),
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: compress failed: {e}"));

            let events = events.into_inner().unwrap();
            assert_eq!(
                events.len(),
                2,
                "{format:?}: the callback is called twice, at the start and at completion"
            );
            assert_eq!(
                events[0],
                (file_size, 0),
                "{format:?}: at the start, processed_bytes=0"
            );
            assert_eq!(
                events[1],
                (file_size, file_size),
                "{format:?}: at completion, processed_bytes=file_size"
            );
        }
    }

    /// Passing an already-canceled token returns `OperationCancelled` for any format, without
    /// writing a single item.
    #[test]
    fn compress_honors_cancellation_for_every_format() {
        for format in ArchiveFormat::ALL {
            let temp_dir = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp_dir.path());
            let archive_path = temp_dir
                .path()
                .join(format!("cancelled.{}", format.extension()));
            let token = std::sync::atomic::AtomicBool::new(true);

            let err = compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(*format),
                None,
                None,
                Some(&token),
            )
            .expect_err("an already-canceled operation should be Err");

            assert!(
                matches!(err, AppError::OperationCancelled),
                "{format:?}: returned something other than OperationCancelled: {err}"
            );
            assert!(
                !archive_path.exists(),
                "{format:?}: it is cut off at the walking stage, so the archive file is not created"
            );
        }
    }

    #[test]
    fn test_extract_items_progress_callback() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("extract_progress_test.txt");
        let zip_path = temp_dir.path().join("extract_progress_test.zip");
        let dest_dir = temp_dir.path().join("dest_extract_progress");
        let content = b"Hello, extract progress!";
        fs::write(&file_path, content).unwrap();
        let file_size = content.len() as u64;

        compress_items(
            std::slice::from_ref(&file_path),
            &zip_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("compress failed");

        fs::create_dir_all(&dest_dir).unwrap();
        let events: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());
        extract_with_defaults(
            &zip_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            Some(&|info: ProgressInfo| {
                events
                    .lock()
                    .unwrap()
                    .push((info.total_bytes, info.processed_bytes));
            }),
            None,
        )
        .expect("extract failed");

        let events = events.into_inner().unwrap();
        assert_eq!(
            events.len(),
            1,
            "the callback is called once after extraction"
        );
        assert_eq!(
            events[0],
            (file_size, file_size),
            "after extraction, total_bytes=processed_bytes=file_size"
        );
    }

    #[test]
    fn test_compress_single_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        let zip_path = temp_dir.path().join("single.zip");
        let dest_dir = temp_dir.path().join("dest_single");

        fs::write(&file_path, b"Single File Content").unwrap();

        // Test compress
        compress_items(
            std::slice::from_ref(&file_path),
            &zip_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect("Failed to compress single file");
        assert!(zip_path.exists());

        // Test extract
        fs::create_dir_all(&dest_dir).unwrap();
        extract_with_defaults(&zip_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect("Failed to extract single file");

        let extracted_file = dest_dir.join("test.txt");
        assert_eq!(
            fs::read_to_string(extracted_file).unwrap(),
            "Single File Content"
        );
    }

    // ── Encrypted archives (#1397) ────────────────────────────────────────────

    /// A source that records how many times it was asked and the `retry` flag, and returns the
    /// prepared answers in order.
    ///
    /// **It also keeps the record of `accept`** because the contract "only a key that worked is
    /// remembered" lives on the [`with_archive_password`] side. Without looking at whether it was
    /// called or not, an implementation that remembers a typo would also stay green.
    struct RecordingPasswordSource {
        asked: std::sync::Mutex<Vec<bool>>,
        accepted: std::sync::Mutex<Vec<String>>,
        answers: std::sync::Mutex<Vec<Option<String>>>,
    }

    impl RecordingPasswordSource {
        fn new(answers: &[Option<&str>]) -> Self {
            Self {
                asked: std::sync::Mutex::new(Vec::new()),
                accepted: std::sync::Mutex::new(Vec::new()),
                // They are taken from the front, so they are stacked in reverse order.
                answers: std::sync::Mutex::new(
                    answers
                        .iter()
                        .rev()
                        .map(|a| a.map(|s| s.to_string()))
                        .collect(),
                ),
            }
        }

        fn asked(&self) -> Vec<bool> {
            self.asked.lock().unwrap().clone()
        }

        fn accepted(&self) -> Vec<String> {
            self.accepted.lock().unwrap().clone()
        }
    }

    impl crate::domain::file_system::ArchivePasswordSource for RecordingPasswordSource {
        fn password(&self, _archive_path: &Path, retry: bool) -> Option<String> {
            self.asked.lock().unwrap().push(retry);
            self.answers.lock().unwrap().pop().flatten()
        }

        fn accept(&self, _archive_path: &Path, password: &str) {
            self.accepted.lock().unwrap().push(password.to_string());
        }
    }

    /// Creates a ZIP in which the single entry `secret.txt` is encrypted with AES-256.
    fn make_encrypted_zip(path: &Path, password: &str) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, password);
        writer.start_file("secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();

        // Confirm the premise: the encryption flag is really set (if not, nothing is being tested).
        let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        assert!(
            archive.by_index_raw(0).unwrap().encrypted(),
            "the material is a ZIP that is not encrypted"
        );
    }

    /// Creates a 7z in which the single entry `secret.txt` is encrypted with AES-256.
    ///
    /// If `encrypt_header` is true, the header is encrypted along with it (equivalent to 7-Zip's
    /// `-mhe=on`; the default of `sevenz-rust2`). If false, it becomes an archive whose **listing
    /// appears without a key but whose content cannot be read**, which is the material for the
    /// side where the decision of `sevenz_is_encrypted` is needed.
    fn make_encrypted_7z(path: &Path, password: &str, encrypt_header: bool) {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let source = path.parent().unwrap().join("secret.txt");
        fs::write(&source, b"Top Secret").unwrap();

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
        fs::remove_file(&source).unwrap();

        // Confirm the premise: is it the intended shape (with header encryption, it cannot be
        // opened without a key).
        let opened = sevenz_rust2::ArchiveReader::open(path, Password::empty());
        assert_eq!(
            opened.is_err(),
            encrypt_header,
            "whether the header is encrypted differs from the intent (the material is not in the shape we want to test)"
        );
    }

    /// The set of material makers (a ZIP / a 7z with header encryption / a 7z with only its content
    /// encrypted).
    ///
    /// The third is included because it is **the only form where whether a key is needed cannot
    /// be known at the time of opening**. Removing the decision of `sevenz_is_encrypted` turns only
    /// this one red.
    ///
    /// What is returned is `(display name, extension, the procedure that creates it)`. **The
    /// display name is kept separately from the extension** because there are two 7z entries and
    /// the extension alone cannot tell them apart (#1691). If only the extension were in the
    /// failure message, it could not be determined which 7z the failing one was, and the isolation
    /// of the cause would stop there (indeed, at the time #1691 was filed it could not be
    /// determined).
    #[allow(clippy::type_complexity)]
    fn encrypted_archive_makers() -> Vec<(&'static str, &'static str, Box<dyn Fn(&Path, &str)>)> {
        vec![
            (
                "zip",
                "zip",
                Box::new(|p: &Path, pw: &str| make_encrypted_zip(p, pw)),
            ),
            (
                "7z (encrypted header)",
                "7z",
                Box::new(|p: &Path, pw: &str| make_encrypted_7z(p, pw, true)),
            ),
            (
                "7z (plaintext header)",
                "7z",
                Box::new(|p: &Path, pw: &str| make_encrypted_7z(p, pw, false)),
            ),
        ]
    }

    /// Creates an encrypted archive and extracts it. The return value is `(result, source,
    /// destination)`.
    fn extract_encrypted(
        make: impl FnOnce(&Path),
        extension: &str,
        answers: &[Option<&str>],
        temp: &Path,
    ) -> (Result<(), AppError>, RecordingPasswordSource, PathBuf) {
        let archive_path = temp.join(format!("secret.{extension}"));
        make(&archive_path);
        let dest = temp.join("dest");
        fs::create_dir_all(&dest).unwrap();

        let source = RecordingPasswordSource::new(answers);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );
        (result, source, dest)
    }

    /// A **7z with a plaintext header** holding `secret.txt` (`Top Secret`) under the key `hunter2`
    /// (#1691).
    ///
    /// This is not mere material. It was chosen by brute force to satisfy the property that
    /// **decrypting with the wrong key `wrong` makes the first byte `0x00`**. LZMA2 reads that
    /// `0x00` as the stream end marker, so even with a wrong key it **ends normally with 0 bytes
    /// without raising an error**. The CRC is checked only when "the planned number of bytes was
    /// read in full", so it is slipped past here too.
    ///
    /// This property depends on the salt and the IV, so recreating the archive reproduces it only
    /// with probability 1/256 (in the measurement it hit on the 129th try). **Material that is
    /// created on the spot cannot serve as a gatekeeper**, so the one that hit is baked in as it is
    /// and used to probe deterministically. The byte string must not be replaced.
    ///
    /// Since sevenz-rust2 0.25 the crate itself compares the decoded length with the declared one
    /// and reports this early end as `MaybeBadPassword` (`UnexpectedEof`), so the wrong key is now
    /// stopped by the crate before our own comparison sees it (#3123). The material stays: the
    /// tests below check the end-to-end behavior, which must hold whichever layer catches it, and
    /// our own comparison is pinned without an archive by
    /// `a_stream_that_ends_before_its_declared_size_is_a_content_failure`.
    const EARLY_EOF_7Z: &[u8] = &[
        0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c, 0x00, 0x04, 0x82, 0xdf, 0x5d, 0x70, 0x10, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x8f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xfc, 0x05,
        0x63, 0x0c, 0xc9, 0x8a, 0x2a, 0x12, 0x51, 0xf9, 0xf1, 0x49, 0xfc, 0xb2, 0x5a, 0xf3, 0x90,
        0x12, 0x24, 0x82, 0x01, 0x04, 0x06, 0x00, 0x01, 0x09, 0x10, 0x0a, 0x01, 0x0b, 0xb4, 0x3f,
        0x94, 0x00, 0x07, 0x0b, 0x01, 0x00, 0x02, 0x24, 0x06, 0xf1, 0x07, 0x01, 0x22, 0xc8, 0xff,
        0x3f, 0xee, 0x2f, 0x17, 0x4f, 0x0e, 0x5c, 0x0a, 0x38, 0x56, 0x71, 0x34, 0xed, 0x4d, 0xf1,
        0x41, 0x26, 0xb1, 0x3f, 0x66, 0xb6, 0xeb, 0x93, 0x5e, 0xda, 0x1a, 0x31, 0x49, 0x43, 0xaa,
        0xa9, 0xae, 0x21, 0x21, 0x01, 0x16, 0x01, 0x00, 0x0c, 0x0e, 0x0a, 0x00, 0x08, 0x0a, 0x01,
        0x4d, 0xe4, 0x8e, 0x59, 0x00, 0x00, 0x05, 0x01, 0x11, 0x17, 0x00, 0x73, 0x00, 0x65, 0x00,
        0x63, 0x00, 0x72, 0x00, 0x65, 0x00, 0x74, 0x00, 0x2e, 0x00, 0x74, 0x00, 0x78, 0x00, 0x74,
        0x00, 0x00, 0x00, 0x12, 0x0a, 0x01, 0x00, 0x83, 0xaa, 0x21, 0x34, 0xbb, 0x2c, 0xdd, 0x01,
        0x13, 0x0a, 0x01, 0x00, 0x83, 0xaa, 0x21, 0x34, 0xbb, 0x2c, 0xdd, 0x01, 0x14, 0x0a, 0x01,
        0x00, 0x83, 0xaa, 0x21, 0x34, 0xbb, 0x2c, 0xdd, 0x01, 0x00, 0x00,
    ];

    /// Places [`EARLY_EOF_7Z`] together with a destination. The return value is `(archive path,
    /// destination)`.
    fn place_early_eof_7z(temp: &Path) -> (PathBuf, PathBuf) {
        let archive_path = temp.join("secret.7z");
        fs::write(&archive_path, EARLY_EOF_7Z).unwrap();
        let dest = temp.join("dest");
        fs::create_dir_all(&dest).unwrap();

        // Confirm the material: does it have the intended property (the header is plaintext = it
        // can be opened even with a wrong key).
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, sevenz_rust2::Password::empty())
                .is_ok(),
            "the material does not have a plaintext header (a wrong key would be rejected at open)"
        );

        // **Confirm even the essential property.** That the wrong key `wrong` decodes to an early
        // end — 0 bytes — is the reason this material exists, and if it breaks, the tests stay
        // green while protecting nothing (this can happen if an update of the decoder changes the
        // interpretation of the stream end). Two forms count: the end passes silently (up to
        // sevenz-rust2 0.24; our own length comparison is what rejects it) or the crate reports it
        // as `MaybeBadPassword` (0.25 and later).
        let mut reader =
            sevenz_rust2::ArchiveReader::open(&archive_path, sevenz_rust2::Password::new("wrong"))
                .expect("the header is plaintext, so it should open even with a wrong key");
        let mut drained = 0u64;
        let mut errored = false;
        let walked = walk_7z_entries(
            &mut reader,
            |_entry: &sevenz_rust2::ArchiveEntry, body: &mut dyn std::io::Read| {
                let mut buffer = [0u8; 8192];
                loop {
                    match body.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => drained += n as u64,
                        Err(_) => {
                            errored = true;
                            break;
                        }
                    }
                }
                Ok(true)
            },
        );
        let silent_early_end = walked.is_ok() && !errored;
        let reported_early_end = matches!(walked, Err(sevenz_rust2::Error::MaybeBadPassword(_)));
        assert!(
            drained == 0 && (silent_early_end || reported_early_end),
            "the material no longer turns a wrong key into an early end of 0 bytes \
             (walked={walked:?} errored={errored} drained={drained}). \
             This property can be produced only with probability 1/256, so the byte string must not be recreated and replaced",
        );

        (archive_path, dest)
    }

    /// **Even if the decryption result of a wrong key turns into an "immediate EOF", it is not
    /// treated as having passed** (#1691).
    ///
    /// [`EARLY_EOF_7Z`] decodes to 0 bytes under the wrong key `wrong`. If nothing compared the
    /// amount read with the declared size, **the wrong key would simply pass, an empty file would
    /// be written and success returned, and that key would even be remembered as "a key that
    /// worked"**. The comparison is made by the crate since sevenz-rust2 0.25 and by
    /// [`drain_for_verification`] regardless.
    #[test]
    fn a_wrong_password_that_decodes_to_an_early_eof_is_asked_again() {
        let temp = tempfile::tempdir().unwrap();
        let (archive_path, dest) = place_early_eof_7z(temp.path());

        let source = RecordingPasswordSource::new(&[Some("wrong"), Some("hunter2")]);
        extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("should pass on the second attempt: {e}"));

        assert_eq!(
            fs::read_to_string(dest.join("secret.txt")).unwrap(),
            "Top Secret",
            "the wrong key passed, and success was returned with an empty file"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "the wrong key was not rejected, and we did not come to ask again"
        );
        assert_eq!(
            source.accepted(),
            vec!["hunter2".to_string()],
            "a key that did not work was remembered"
        );
    }

    /// **On a route that can only supply a wrong key, it ends without leaving an empty file**
    /// (#1691).
    ///
    /// It is paired with [`a_wrong_password_that_decodes_to_an_early_eof_is_asked_again`]. That one
    /// checks "do we come to ask again", and this one checks "**is nothing left at the
    /// destination**". An implementation where the wrong key passes breaks both, but if the fix
    /// were made for only one of them (e.g. it asks again but the write remains), the other would
    /// not be protected.
    #[test]
    fn a_wrong_password_that_decodes_to_an_early_eof_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let (archive_path, dest) = place_early_eof_7z(temp.path());

        let source = RecordingPasswordSource::new(&[Some("wrong"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "extraction succeeded with a wrong key: {result:?}"
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "something was written to the destination although the key was wrong"
        );
        assert!(
            source.accepted().is_empty(),
            "a key that did not work was remembered: {:?}",
            source.accepted()
        );
    }

    /// **A body shorter than declared is not counted as "extracted"** (#1691).
    ///
    /// The last line of defense for a failure that slipped past the check on the
    /// [`drain_for_verification`] side. A per-format decoder can misread a broken stream as a
    /// normal end, so **the merge point of writing** counts "was it written as declared". Without
    /// this, an extraction that ended short would pass silently.
    #[test]
    fn an_entry_that_ends_before_its_declared_size_fails() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.7z");

        // The scaffolding goes through the same construction function as production (building an
        // `ExtractContext` by hand would not notice if the way the archive name is carried drifts).
        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: None,
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut body = &b"short"[..];
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.txt",
            10,
            EntryBody::File(&mut body),
        )
        .expect_err("succeeded although there are only 5 bytes against a declared 10");
        assert!(
            matches!(&err, AppError::ArchiveIntegrityFailed(name) if name == "broken.7z"),
            "did not fail with an integrity error carrying the archive name: {err:?}"
        );

        // Also check that it passes when it is as declared (so that making the check "always fail"
        // does not stay green).
        let mut body = &b"0123456789"[..];
        extract_entry(
            &ctx,
            &mut processed,
            "b.txt",
            10,
            EntryBody::File(&mut body),
        )
        .expect("rejects even a body that is as declared");
    }

    /// **An entry FAT32 cannot hold is refused before anything is created** (#3375).
    ///
    /// Fails when: `extract_entry` does not call `fat_limit::check_fits` (or calls it after the
    /// parent folder / the output file are created), or the control (NTFS) is refused too.
    #[test]
    fn extract_entry_refuses_a_large_entry_on_fat32_before_creating_anything() {
        use crate::infrastructure::local_filesystem::fat_limit::test_override::ForcedFileSystem;
        const FIVE_GIB: u64 = 5 * 1024 * 1024 * 1024;
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("big.zip");
        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: None,
        };
        let ctx = req.context(1, SingleRootProbe::new());
        let mut processed = 0;

        {
            let _forced = ForcedFileSystem::new("FAT32");
            let mut body = &b""[..];
            let err = extract_entry(
                &ctx,
                &mut processed,
                "sub/big.bin",
                FIVE_GIB,
                EntryBody::File(&mut body),
            )
            .expect_err("a 5 GiB entry was accepted for FAT32");
            assert!(
                matches!(&err, AppError::FileTooLargeForFileSystem { .. }),
                "{err:?}"
            );
            assert!(!dest.join("sub").exists(), "the parent folder was created");
            assert!(!dest.join("sub").join("big.bin").exists());
        }

        // The control: on NTFS the same call is not refused for its size (it fails later, as the
        // body is shorter than declared).
        {
            let _forced = ForcedFileSystem::new("NTFS");
            let mut body = &b""[..];
            let err = extract_entry(
                &ctx,
                &mut processed,
                "sub/big.bin",
                FIVE_GIB,
                EntryBody::File(&mut body),
            )
            .expect_err("an empty body against 5 GiB succeeded");
            assert!(
                !matches!(&err, AppError::FileTooLargeForFileSystem { .. }),
                "{err:?}"
            );
        }
    }

    /// A `Read` whose reading fails midway. It returns 1024 bytes three times, and returns os error
    /// 59 (the kind measured with an archive over a NAS) on the fourth.
    struct FailAfterReads {
        reads: usize,
    }

    impl Read for FailAfterReads {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.reads < 3 {
                self.reads += 1;
                let n = 1024.min(buf.len());
                buf[..n].fill(0);
                Ok(n)
            } else {
                Err(std::io::Error::from_raw_os_error(59))
            }
        }
    }

    /// **The deletion of a half-written file is also retried on a transient network error** (the
    /// in-app verification of #2074). When the destination is a NAS, the momentary outage that
    /// broke the write hits the `remove_file` right after as well. Giving up after one try leaves a
    /// truncated file (on a real machine, `f23.bin` = 458752 bytes remained).
    #[test]
    fn discarding_partial_output_retries_a_transient_network_error() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let mut calls = 0u32;
        discard_partial_output_with("a.bin", std::time::Duration::ZERO, || {
            calls += 1;
            if calls <= 2 {
                Err(std::io::Error::from_raw_os_error(
                    ERROR_UNEXP_NET_ERR.0 as i32,
                ))
            } else {
                Ok(())
            }
        });
        assert_eq!(
            calls, 3,
            "did not retry until it was deleted on the third attempt after two momentary outages"
        );
    }

    /// Retries stop at 3. If it cannot be deleted, it stays a warning and returns (the original
    /// failure is not overwritten).
    #[test]
    fn discarding_partial_output_gives_up_after_three_retries() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let mut calls = 0u32;
        discard_partial_output_with("a.bin", std::time::Duration::ZERO, || {
            calls += 1;
            Err(std::io::Error::from_raw_os_error(
                ERROR_UNEXP_NET_ERR.0 as i32,
            ))
        });
        assert_eq!(calls, 4, "did not stop at the first attempt + 3 retries");
    }

    /// A failure that is not a network outage (absent, no permission) is not retried.
    #[test]
    fn discarding_partial_output_does_not_retry_a_non_network_error() {
        let mut calls = 0u32;
        discard_partial_output_with("a.bin", std::time::Duration::ZERO, || {
            calls += 1;
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"))
        });
        assert_eq!(calls, 1);
    }

    /// **If reading fails midway, the half-written output is deleted** (#2074).
    ///
    /// The same convention as the split / join of #868 — an output that ended midway cannot be told
    /// apart from a complete file by its appearance, so it is not left.
    #[test]
    fn extract_entry_removes_the_partial_output_when_the_read_fails_midway() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: None,
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = FailAfterReads { reads: 0 };
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            4096,
            EntryBody::File(&mut reader),
        )
        .expect_err("succeeded although the read failed");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "was not propagated as os error 59: {err:?}"
        );
        assert!(
            !dest.join("a.bin").exists(),
            "the half-written output remains although the read failed"
        );
        assert_eq!(processed, 0, "the count advanced although it failed");
    }

    /// A `Read` that can read only the specified length. It creates the situation of ending
    /// shorter than the declared size.
    struct ShortRead {
        remaining: usize,
    }

    impl Read for ShortRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Ok(0);
            }
            let n = self.remaining.min(buf.len());
            buf[..n].fill(0xAB);
            self.remaining -= n;
            Ok(n)
        }
    }

    /// **Even for a body that ends earlier than declared (`Ok(0)`), the half-written output is
    /// deleted** (#2074).
    ///
    /// [`an_entry_that_ends_before_its_declared_size_fails`] looks at the failure itself. This one
    /// checks that no remains are left after the failure. As a contrast, it also confirms that the
    /// output remains when it is as declared (so that making the check "always fail" does not stay
    /// green).
    #[test]
    fn extract_entry_removes_the_partial_output_when_the_entry_ends_short() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: None,
        };
        let ctx = req.context(2, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = ShortRead { remaining: 1024 };
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            4096,
            EntryBody::File(&mut reader),
        )
        .expect_err("succeeded although there are only 1024 bytes against a declared 4096");
        assert!(
            matches!(&err, AppError::ArchiveIntegrityFailed(_)),
            "did not fail with an integrity error: {err:?}"
        );
        assert!(
            !dest.join("a.bin").exists(),
            "the half-written output remains although the body ended early"
        );

        // Contrast: the output remains when it is as declared.
        let mut reader = ShortRead { remaining: 1024 };
        extract_entry(
            &ctx,
            &mut processed,
            "b.bin",
            1024,
            EntryBody::File(&mut reader),
        )
        .expect("rejects even a body that is as declared");
        assert_eq!(
            fs::metadata(dest.join("b.bin")).unwrap().len(),
            1024,
            "the body as declared was not written"
        );
        assert_eq!(processed, 1, "the count of successes did not advance");
    }

    /// **If canceled midway through an entry, the half-written output is deleted** (#2074).
    ///
    /// [`CancelAfterFirstRead`] is a deterministic mock that sets the cancellation token right
    /// after the first `read` (reused as it is from the tests on the verification side).
    /// `write_entry` checks for cancellation per chunk, so it should stop before the second
    /// `read`.
    #[test]
    fn extract_entry_returns_cancelled_and_leaves_nothing_when_cancelled_mid_entry() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");
        let token = std::sync::atomic::AtomicBool::new(false);

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: Some(&token),
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = CancelAfterFirstRead {
            token: &token,
            reads: 0,
        };
        let size = (CancelAfterFirstRead::MAX_READS * EXTRACT_READ_CHUNK) as u64;
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            size,
            EntryBody::File(&mut reader),
        )
        .expect_err("succeeded although it was canceled");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "was not returned as a cancellation: {err:?}"
        );
        assert!(
            !dest.join("a.bin").exists(),
            "the half-written output remains although it was canceled"
        );
    }

    /// A `Read` where cancellation is set right after a `read`, and then the `read` itself also
    /// returns an error. It checks the priority when a "read failure" and a "cancellation" occur at
    /// the same time.
    struct CancelThenFail<'a> {
        token: &'a std::sync::atomic::AtomicBool,
        reads: usize,
    }

    impl Read for CancelThenFail<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            if self.reads == 1 {
                let n = 1024.min(buf.len());
                buf[..n].fill(0);
                Ok(n)
            } else {
                self.token.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(std::io::Error::from_raw_os_error(59))
            }
        }
    }

    /// **A read failure right after cancellation is returned as a cancellation, not an I/O
    /// error** (#2074).
    ///
    /// So that the user who stopped the operation does not see an "I/O error" modal, the
    /// cancellation is checked even after `read` fails, and only then is the `AppError` chosen.
    #[test]
    fn extract_entry_treats_a_read_failure_after_cancellation_as_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let src = temp.path().join("broken.zip");
        let token = std::sync::atomic::AtomicBool::new(false);

        let req = ExtractRequest {
            src: &src,
            dest: &dest,
            dest_real: fs::canonicalize(&dest).unwrap(),
            zip_code_page: CP_UTF8,
            password_source: None,
            options: ExtractOptions::default(),
            progress_callback: None,
            cancellation_token: Some(&token),
        };
        let ctx = req.context(1, SingleRootProbe::new());

        let mut processed = 0;
        let mut reader = CancelThenFail {
            token: &token,
            reads: 0,
        };
        let err = extract_entry(
            &ctx,
            &mut processed,
            "a.bin",
            8192,
            EntryBody::File(&mut reader),
        )
        .expect_err("succeeded although it failed");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "should be returned as a cancellation, not Io: {err:?}"
        );
        assert!(
            !dest.join("a.bin").exists(),
            "the half-written output remains"
        );
    }

    /// A mock of the writer (#2081). `write` sets the cancellation token and then returns os error
    /// 59 — the shape where a "write failure" and a "cancellation" occur at the same time.
    struct CancelThenFailOutput<'a> {
        token: &'a std::sync::atomic::AtomicBool,
    }

    impl Write for CancelThenFailOutput<'_> {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            self.token.store(true, std::sync::atomic::Ordering::Relaxed);
            Err(std::io::Error::from_raw_os_error(59))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl std::io::Seek for CancelThenFailOutput<'_> {
        fn seek(&mut self, _pos: std::io::SeekFrom) -> std::io::Result<u64> {
            Ok(0)
        }
    }

    impl crate::infrastructure::local_filesystem::extract_output::OutputHandle
        for CancelThenFailOutput<'_>
    {
        fn len(&self) -> std::io::Result<u64> {
            Ok(0)
        }
        fn set_len(&self, _len: u64) -> std::io::Result<()> {
            Ok(())
        }
        fn identity(
            &self,
        ) -> std::io::Result<
            Option<crate::infrastructure::local_filesystem::archive_source::SourceFileId>,
        > {
            Ok(None)
        }
    }

    struct CancelThenFailOpener<'a> {
        token: &'a std::sync::atomic::AtomicBool,
    }

    impl<'a> OutputOpener for CancelThenFailOpener<'a> {
        type Output = CancelThenFailOutput<'a>;
        fn create(&mut self) -> std::io::Result<Self::Output> {
            Ok(CancelThenFailOutput { token: self.token })
        }
        fn reopen(&mut self) -> std::io::Result<Self::Output> {
            panic!("it is already canceled, so it must not be reopened");
        }
    }

    /// **A write failure right after cancellation is also returned as a cancellation, not an I/O
    /// error** (#2081).
    ///
    /// The writer (`ExtractOutput`) returns the failure without resuming once the token is set. As
    /// with a read failure
    /// ([`extract_entry_treats_a_read_failure_after_cancellation_as_cancelled`]), the cancellation
    /// is checked even after `write` fails, and only then is the `AppError` chosen.
    #[test]
    fn write_entry_treats_a_write_failure_after_cancellation_as_cancelled() {
        let token = std::sync::atomic::AtomicBool::new(false);
        let mut out = ExtractOutput::with_opener(
            CancelThenFailOpener { token: &token },
            OutputMode::Unbuffered,
            std::time::Duration::ZERO,
            Some(&token),
        )
        .unwrap();
        // Fill exactly the writer's window (256 KiB), so that it fails inside `write` rather than
        // in `finish`.
        let mut reader = ShortRead {
            remaining: 256 * 1024,
        };

        let err = write_entry(&mut reader, &mut out, Some(&token))
            .expect_err("succeeded although it failed");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "should be returned as a cancellation, not Io: {err:?}"
        );
    }

    /// A failure on the destination side also puts **the cancellation first** (#2081 self-review
    /// medium). If the token is set, it is `OperationCancelled`; otherwise the original I/O error
    /// is returned as it is (preserving its kind).
    #[test]
    fn cancelled_or_io_prefers_cancellation_over_the_io_error() {
        let token = std::sync::atomic::AtomicBool::new(true);
        let err = cancelled_or_io(Some(&token), std::io::Error::from_raw_os_error(59));
        assert!(matches!(err, AppError::OperationCancelled), "{err:?}");

        let token = std::sync::atomic::AtomicBool::new(false);
        let err = cancelled_or_io(Some(&token), std::io::Error::from_raw_os_error(59));
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(59)),
            "{err:?}"
        );
    }

    /// The fold at the boundary (#2126) applies to failures other than I/O too — a failure the
    /// decoder re-wrapped (`ArchiveError`) is also a cancellation if the token is set. If it is not
    /// set, it stays as it is.
    #[test]
    fn cancelled_or_prefers_cancellation_over_any_error() {
        let token = std::sync::atomic::AtomicBool::new(true);
        let err = cancelled_or(Some(&token), AppError::ArchiveError("broken".into()));
        assert!(matches!(err, AppError::OperationCancelled), "{err:?}");

        let token = std::sync::atomic::AtomicBool::new(false);
        let err = cancelled_or(Some(&token), AppError::ArchiveError("broken".into()));
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");

        let err = cancelled_or(None, AppError::ArchiveError("broken".into()));
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");
    }

    /// **A failure to open the source is also returned as a cancellation if it happens after
    /// canceling** (#2126).
    ///
    /// The source reader (`ArchiveSource`) returns the failure without resuming once the token is
    /// set, but the reading on the compression side passed through with `map_err(AppError::Io)`. A
    /// momentary outage cannot be created, so the test holds the source file with no sharing to
    /// make `open` fail with `ERROR_SHARING_VIOLATION` (32), and sets the token at the first call
    /// of the progress callback (which `with_file_progress` calls right before `open`). The walk's
    /// `check_cancellation` has already finished before that, so without the fold at the boundary
    /// it would come out as `Io(32)`.
    #[test]
    fn compress_items_reports_a_source_failure_after_cancellation_as_cancelled() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp_dir = tempfile::tempdir().unwrap();
        let src = temp_dir.path().join("locked.bin");
        fs::write(&src, b"locked").unwrap();
        let _lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&src)
            .unwrap();
        let archive_path = temp_dir.path().join("out.zip");

        let token = std::sync::atomic::AtomicBool::new(false);
        let set_token = |_: ProgressInfo| token.store(true, std::sync::atomic::Ordering::Relaxed);
        let err = compress_items(
            std::slice::from_ref(&src),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            Some(&set_token),
            Some(&token),
        )
        .expect_err("a source file held by someone else cannot be opened");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "should be returned as a cancellation, not Io: {err:?}"
        );

        // Contrast: if it was not canceled, the failure to open comes out as it is.
        let err = compress_items(
            std::slice::from_ref(&src),
            &archive_path,
            &CompressOptions::plain(ArchiveFormat::Zip),
            None,
            None,
            None,
        )
        .expect_err("a source file held by someone else cannot be opened");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(32)),
            "{err:?}"
        );
    }

    /// Compression whose destination is an existing read-only file yields `WriteAccessDenied`
    /// regardless of the format (#2343). ZIP goes through it via `create_archive_file` and 7z via
    /// `write_7z` (reverting to `ArchiveWriter::create` would give a raw `Io(5)`).
    #[test]
    fn compress_to_a_read_only_dest_is_write_access_denied() {
        for (format, name) in [
            (ArchiveFormat::Zip, "out.zip"),
            (ArchiveFormat::SevenZ, "out.7z"),
        ] {
            let temp_dir = tempfile::tempdir().unwrap();
            let src = temp_dir.path().join("a.txt");
            fs::write(&src, b"a").unwrap();
            let dest = temp_dir.path().join(name);
            fs::write(&dest, b"x").unwrap();
            let mut perms = fs::metadata(&dest).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(&dest, perms).unwrap();

            let result = compress_items(
                std::slice::from_ref(&src),
                &dest,
                &CompressOptions::plain(format),
                None,
                None,
                None,
            );

            // For cleanup, restore the attribute before the assertion.
            let mut perms = fs::metadata(&dest).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(&dest, perms).unwrap();

            assert!(
                matches!(&result, Err(AppError::WriteAccessDenied(p)) if p.ends_with(name)),
                "{format:?}: {result:?}"
            );
        }
    }

    /// **A failure at the time of opening the archive is also returned as a cancellation if it
    /// happens after canceling** (#2126).
    ///
    /// In extraction, only the reading and writing of the body (`write_entry`) looked at
    /// cancellation first, and a failure of `ZipArchive::new` (reading the central directory) came
    /// out with the decoder's classification. There is no `check_cancellation` between
    /// `extract_items` and that point, so it is called with the token already set to measure only
    /// the fold at the boundary.
    #[test]
    fn extract_items_reports_an_open_failure_after_cancellation_as_cancelled() {
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("garbage.zip");
        fs::write(&zip_path, b"this is not a zip archive at all").unwrap();
        let dest_dir = temp_dir.path().join("out");

        let token = std::sync::atomic::AtomicBool::new(true);
        let err = extract_with_defaults(
            &zip_path,
            &dest_dir,
            None,
            CP_UTF8,
            None,
            None,
            Some(&token),
        )
        .expect_err("a broken archive cannot be opened");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "should be returned as a cancellation, not as the decoder's failure: {err:?}"
        );

        // Contrast: if it was not canceled, "the archive is broken" comes out as it is.
        let err = extract_with_defaults(&zip_path, &dest_dir, None, CP_UTF8, None, None, None)
            .expect_err("a broken archive cannot be opened");
        assert!(matches!(err, AppError::ArchiveError(_)), "{err:?}");
    }

    /// Runs `resolves_within_dest_with` with failures injected into the existence check and the
    /// resolution. The return value is (result, number of existence-check calls, number of
    /// resolution calls).
    fn resolve_with_failures(
        mode: OutputMode,
        exists_failures: &mut Vec<std::io::Error>,
        canonicalize_failures: &mut Vec<std::io::Error>,
    ) -> (std::io::Result<bool>, usize, usize) {
        let dest_real = PathBuf::from(r"C:\dest");
        let outpath = dest_real.join("a.bin");
        let mut exists_calls = 0;
        let mut canonicalize_calls = 0;
        let result = resolves_within_dest_with(
            &dest_real,
            &outpath,
            mode,
            std::time::Duration::ZERO,
            None,
            |_| {
                exists_calls += 1;
                match exists_failures.pop() {
                    Some(e) => Err(e),
                    None => Ok(()),
                }
            },
            |p| {
                canonicalize_calls += 1;
                match canonicalize_failures.pop() {
                    Some(e) => Err(e),
                    None => Ok(p.to_path_buf()),
                }
            },
        );
        (result, exists_calls, canonicalize_calls)
    }

    fn transient() -> std::io::Error {
        std::io::Error::from_raw_os_error(59)
    }

    /// **A momentary outage in the existence check or resolution of the destination is not
    /// "points outside"** (#2081 self-review high). For a NAS destination it retries, and if that
    /// goes through, it is judged inside.
    #[test]
    fn resolves_within_dest_retries_transient_failures_for_network_destinations() {
        let (result, exists_calls, canonicalize_calls) = resolve_with_failures(
            OutputMode::Unbuffered,
            &mut vec![transient()],
            &mut vec![transient()],
        );
        assert!(
            matches!(result, Ok(true)),
            "after retrying it should be judged inside: {result:?}"
        );
        assert_eq!(exists_calls, 2, "the existence check was not retried");
        assert_eq!(canonicalize_calls, 2, "the resolution was not retried");
    }

    /// If it is still a momentary outage after retrying, the extraction is stopped with a failure
    /// instead of being skipped (`Ok(false)` = succeeding with an output that lacks only that
    /// entry).
    #[test]
    fn resolves_within_dest_fails_instead_of_skipping_when_the_transient_failure_persists() {
        let (result, _, canonicalize_calls) = resolve_with_failures(
            OutputMode::Unbuffered,
            &mut Vec::new(),
            &mut (0..8).map(|_| transient()).collect(),
        );
        let err = result.expect_err("skipped and succeeded although the outage continued");
        assert_eq!(err.raw_os_error(), Some(59));
        assert_eq!(
            canonicalize_calls, 4,
            "did not stop at the first attempt + 3 retries"
        );
    }

    /// What cannot be resolved for a non-transient reason (absent, access denied, a dangling link)
    /// is skipped as before. A local destination (Cached) does not retry either.
    #[test]
    fn resolves_within_dest_still_skips_an_unresolvable_path() {
        let not_found = || std::io::Error::from(std::io::ErrorKind::NotFound);
        let (result, _, canonicalize_calls) = resolve_with_failures(
            OutputMode::Unbuffered,
            &mut Vec::new(),
            &mut vec![not_found()],
        );
        assert!(matches!(result, Ok(false)), "{result:?}");
        assert_eq!(canonicalize_calls, 1);

        let (result, _, canonicalize_calls) = resolve_with_failures(
            OutputMode::Cached,
            &mut Vec::new(),
            &mut vec![transient(), transient()],
        );
        assert!(
            matches!(&result, Err(e) if e.raw_os_error() == Some(59)),
            "even with Cached, a momentary outage is not a reason to skip: {result:?}"
        );
        assert_eq!(canonicalize_calls, 1, "Cached does not retry");
    }

    /// **Giving the right key extracts it** (ZIP / 7z). The first round is without a key, so it is
    /// asked just once.
    #[test]
    fn an_encrypted_archive_extracts_with_the_right_password() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let (result, source, dest) = extract_encrypted(
                |p| make(p, "hunter2"),
                extension,
                &[Some("hunter2")],
                temp.path(),
            );

            result.unwrap_or_else(|e| panic!("{label}: extraction failed: {e}"));
            assert_eq!(
                fs::read_to_string(dest.join("secret.txt")).unwrap(),
                "Top Secret",
                "{label}: the content was not decrypted"
            );
            assert_eq!(
                source.asked(),
                vec![false],
                "{label}: asked once, and not as a re-entry"
            );
            assert_eq!(
                source.accepted(),
                vec!["hunter2".to_string()],
                "{label}: the key that worked was not conveyed as confirmed"
            );
        }
    }

    /// **On a route that cannot obtain a key, it ends with `ArchivePasswordRequired` without
    /// writing anything.**
    ///
    /// "Writes nothing" is checked as well because an implementation that notices midway would
    /// rewrite at every retry.
    #[test]
    fn an_encrypted_archive_without_a_source_writes_nothing() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let archive_path = temp.path().join(format!("secret.{extension}"));
            make(&archive_path, "hunter2");
            let dest = temp.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            let err = extract_with_defaults(&archive_path, &dest, None, CP_UTF8, None, None, None)
                .expect_err("extraction succeeded without a key");
            assert!(
                matches!(err, AppError::ArchivePasswordRequired(_)),
                "{label}: returned something other than ArchivePasswordRequired: {err:?}"
            );
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{label}: something was written to the destination although there is no key"
            );
        }
    }

    /// **If it is wrong, it is asked again as a "re-entry", and the next one goes through.**
    ///
    /// If the first answer is wrong, it is asked again with `retry = true`, and only the key that
    /// worked is remembered.
    #[test]
    fn a_wrong_password_is_asked_again_as_a_retry() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let (result, source, dest) = extract_encrypted(
                |p| make(p, "hunter2"),
                extension,
                &[Some("wrong"), Some("hunter2")],
                temp.path(),
            );

            result.unwrap_or_else(|e| panic!("{label}: should pass on the second attempt: {e}"));
            assert_eq!(
                fs::read_to_string(dest.join("secret.txt")).unwrap(),
                "Top Secret",
                "{label}: the content was not decrypted"
            );
            assert_eq!(
                source.asked(),
                vec![false, true],
                "{label}: the second ask was not made as a \"re-entry\""
            );
            assert_eq!(
                source.accepted(),
                vec!["hunter2".to_string()],
                "{label}: even the rejected key was remembered"
            );
        }
    }

    /// **If aborted, it ends with `ArchivePasswordRequired` and remembers nothing.**
    #[test]
    fn cancelling_the_prompt_ends_the_extraction() {
        for (label, extension, make) in encrypted_archive_makers() {
            let temp = tempfile::tempdir().unwrap();
            let (result, source, dest) =
                extract_encrypted(|p| make(p, "hunter2"), extension, &[None], temp.path());

            assert!(
                matches!(result, Err(AppError::ArchivePasswordRequired(_))),
                "{label}: the abort was not returned as ArchivePasswordRequired"
            );
            assert_eq!(source.asked(), vec![false]);
            assert!(source.accepted().is_empty());
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{label}: something was written to the destination although it was aborted"
            );
        }
    }

    /// Creates a ZIP with the encrypted entry `secret.txt` placed **after** the plaintext entry
    /// `plain.txt`.
    ///
    /// The only form that can reproduce "with a wrong key, only the preceding file is extracted and
    /// then it fails".
    fn make_mixed_zip(path: &Path, password: &str) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file("plain.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"Plain").unwrap();
        writer
            .start_file(
                "secret.txt",
                SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, password),
            )
            .unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();

        // Premise: plaintext first, encrypted after (with the reverse order, "fails after writing
        // the preceding file" cannot be tested).
        let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        assert!(!archive.by_index_raw(0).unwrap().encrypted());
        assert!(archive.by_index_raw(1).unwrap().encrypted());
    }

    /// **With a wrong key, not a single byte is written** (PR#1649 review P1).
    ///
    /// For a ZIP with a plaintext entry first, an implementation that checks whether the key works
    /// while writing would extract `plain.txt` (overwriting too, if the destination already
    /// exists) and then fail. Canceling the re-entry would leave **a partial output behind**, so
    /// whether the key works has to be settled completely before writing.
    #[test]
    fn a_wrong_password_writes_nothing_even_when_plain_entries_come_first() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("mixed.zip");
        make_mixed_zip(&archive_path, "hunter2");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        // A source that supplies only a wrong key = the situation where the user got it wrong once
        // and aborted.
        let source = RecordingPasswordSource::new(&[Some("wrong"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "an abort should end with ArchivePasswordRequired: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "after a wrong key it should be asked again as a \"re-entry\""
        );
        assert!(source.accepted().is_empty());
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "the preceding plaintext entry was extracted with a wrong key: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// With the right key, the mixed ZIP extracts both entries (so that the check above does not
    /// stay green by being "always empty").
    #[test]
    fn a_mixed_zip_extracts_both_entries_with_the_right_password() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("mixed.zip");
        make_mixed_zip(&archive_path, "hunter2");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        let source = RecordingPasswordSource::new(&[Some("hunter2")]);
        extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        )
        .expect("should extract with the right key");

        assert_eq!(fs::read_to_string(dest.join("plain.txt")).unwrap(), "Plain");
        assert_eq!(
            fs::read_to_string(dest.join("secret.txt")).unwrap(),
            "Top Secret"
        );
    }

    // ── Key encoding (#2178) ────────────────────────────────────────────────
    //
    // The key of the material is `秘密` (CP932 `94 E9 96 A7` / UTF-8 `E7 A7 98 E5 AF 86`). The
    // archive code page for extraction is passed as 932, so the candidates are [CP932, (this
    // machine's ACP), UTF-8] — 932 being first and UTF-8 last is the same on any machine (the
    // same premise as the tests of the browsing side's `zip_provider`).

    const HIMITSU: &str = "秘密";
    const SJIS_HIMITSU: &[u8] = b"\x94\xe9\x96\xa7";

    /// Creates a ZIP in which the single entry `secret.txt` is AES-256 encrypted with a **key given
    /// as a raw byte string**.
    fn make_encrypted_zip_with_key_bytes(path: &Path, key: &[u8]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().with_aes_encryption_bytes(zip::AesMode::Aes256, key);
        writer.start_file("secret.txt", options).unwrap();
        writer.write_all(b"Top Secret").unwrap();
        writer.finish().unwrap();
    }

    /// Extracts `archive_path` into `dest` with archive code page 932 and the key `秘密`.
    fn extract_with_himitsu_932(archive_path: &Path, dest: &Path) -> Result<(), AppError> {
        let source = RecordingPasswordSource::new(&[Some(HIMITSU)]);
        extract_with_defaults(archive_path, dest, None, CP932, Some(&source), None, None)
    }

    /// **An archive whose key was encoded in the archive's code page can be extracted** (the form
    /// that bsdtar and old 7-Zip on Japanese Windows create with `秘密`; measurement). The original
    /// implementation, which passed only UTF-8, said "Incorrect password" for the correct key. An
    /// archive with a UTF-8 key (made by Unix tools) can still be extracted.
    #[test]
    fn a_zip_keyed_in_the_archive_code_page_extracts_and_so_does_a_utf8_keyed_one() {
        for (label, key) in [("CP932", SJIS_HIMITSU), ("UTF-8", HIMITSU.as_bytes())] {
            let temp = tempfile::tempdir().unwrap();
            let archive_path = temp.path().join("secret.zip");
            make_encrypted_zip_with_key_bytes(&archive_path, key);
            let dest = temp.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            extract_with_himitsu_932(&archive_path, &dest)
                .unwrap_or_else(|e| panic!("extraction with the {label} key failed: {e}"));
            assert_eq!(
                fs::read_to_string(dest.join("secret.txt")).unwrap(),
                "Top Secret",
                "{label}: the content was not decrypted"
            );
        }
    }

    /// **A wrong candidate that slipped past the verification value must not turn an archive with
    /// a UTF-8 key into "broken".** The ZipCrypto verification value is 1 byte, and an archive with
    /// a UTF-8 key that the CP932 candidate passes is created deterministically (the fixture
    /// searches for it). If the candidate that passed the pre-check fails at the end-of-data CRC,
    /// it should be decided again with the next candidate (UTF-8), and the real extraction should
    /// go through with that key too. Ending with "the key is already authenticated, so it is
    /// corruption" would make an archive that can be opened an `ArchiveIntegrityFailed`.
    #[test]
    fn a_slipped_candidate_does_not_turn_a_utf8_keyed_zip_into_an_integrity_failure() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_slipping_through,
        };

        let content = b"Top Secret";
        let prefix = zipcrypto_prefix_slipping_through(HIMITSU.as_bytes(), SJIS_HIMITSU, content);
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("slip.zip");
        fs::write(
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
        // nothing is being tested).
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(
                archive.by_index_decrypt(0, SJIS_HIMITSU).is_ok(),
                "the CP932 wrong candidate fails at the verification value (the material does not slip through)"
            );
        }
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        extract_with_himitsu_932(&archive_path, &dest)
            .expect("it should extract with UTF-8 after the candidate that slipped through");
        assert_eq!(fs::read(dest.join("secret.txt")).unwrap(), content);
    }

    /// **An archive whose encoding differs per entry can be extracted** (PR#2179 review P2). The
    /// ZIP key is per entry, and when something is appended to an existing archive by another tool,
    /// a legitimate archive arises where, with a key of the same spelling, the existing entries are
    /// CP932 and the appended ones are UTF-8. Fixing the whole archive to the candidate that passed
    /// first would make the second entry "Incorrect password", and the same result would repeat
    /// even if the correct key were entered again.
    #[test]
    fn entries_keyed_in_different_encodings_extract_with_the_same_password() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_rejecting,
        };

        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("appended.zip");
        fs::write(
            &archive_path,
            build_zipcrypto_zip(&[
                ZipCryptoEntry {
                    name: b"old.txt",
                    content: b"Old",
                    password: SJIS_HIMITSU,
                    header_prefix: zipcrypto_prefix_rejecting(
                        SJIS_HIMITSU,
                        HIMITSU.as_bytes(),
                        b"Old",
                    ),
                },
                ZipCryptoEntry {
                    name: b"new.txt",
                    content: b"New",
                    password: HIMITSU.as_bytes(),
                    header_prefix: zipcrypto_prefix_rejecting(
                        HIMITSU.as_bytes(),
                        SJIS_HIMITSU,
                        b"New",
                    ),
                },
            ]),
        )
        .unwrap();
        // Confirm the premise: with either encoding, only one of the entries passes.
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(archive.by_index_decrypt(0, HIMITSU.as_bytes()).is_err());
            assert!(archive.by_index_decrypt(1, SJIS_HIMITSU).is_err());
        }
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        extract_with_himitsu_932(&archive_path, &dest)
            .expect("it should extract with the candidate that passed for each entry");
        assert_eq!(fs::read(dest.join("old.txt")).unwrap(), b"Old");
        assert_eq!(fs::read(dest.join("new.txt")).unwrap(), b"New");
    }

    /// **A wrong candidate that passed the verification value on a 0-byte entry must not drag in
    /// the entries that follow** (self-review medium). An empty ZipCrypto entry has a CRC of 0 and
    /// a verification value of `0x00`, and a wrong candidate cannot be rejected even by reading to
    /// the end. When, in an archive with a UTF-8 key whose first entry is like `.gitkeep`, the
    /// CP932 wrong candidate passes the verification value (1/256, created deterministically by the
    /// fixture), fixing the whole archive to that candidate would make the next entry "Incorrect
    /// password". Because it is decided per entry, the empty entry should use the candidate that
    /// passed (the decrypted result is empty = the correct content), the entry with a body should
    /// use UTF-8, and both should extract.
    #[test]
    fn a_zero_byte_first_entry_does_not_lock_a_slipped_candidate() {
        use crate::tests::zip_fixtures::{
            ZipCryptoEntry, build_zipcrypto_zip, zipcrypto_prefix_rejecting,
            zipcrypto_prefix_slipping_through,
        };

        let content = b"Top Secret";
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("gitkeep_first.zip");
        fs::write(
            &archive_path,
            build_zipcrypto_zip(&[
                ZipCryptoEntry {
                    name: b".gitkeep",
                    content: b"",
                    password: HIMITSU.as_bytes(),
                    header_prefix: zipcrypto_prefix_slipping_through(
                        HIMITSU.as_bytes(),
                        SJIS_HIMITSU,
                        b"",
                    ),
                },
                ZipCryptoEntry {
                    name: b"secret.txt",
                    content,
                    password: HIMITSU.as_bytes(),
                    header_prefix: zipcrypto_prefix_rejecting(
                        HIMITSU.as_bytes(),
                        SJIS_HIMITSU,
                        content,
                    ),
                },
            ]),
        )
        .unwrap();
        // Confirm the premise: for the empty entry the CP932 wrong candidate passes, and for the
        // entry with a body it does not.
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(archive.by_index_decrypt(0, SJIS_HIMITSU).is_ok());
            assert!(archive.by_index_decrypt(1, SJIS_HIMITSU).is_err());
        }
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        extract_with_himitsu_932(&archive_path, &dest)
            .expect("a wrong pick passed on an empty entry should be redecided on one with a body");
        assert_eq!(fs::read(dest.join(".gitkeep")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("secret.txt")).unwrap(), content);
    }

    /// **An archive that fails at the end with an authenticated key stays corruption even when
    /// there are more candidates** (a regression test of the rule of #1397). Break one byte of the
    /// body of a ZipCrypto archive made with a CP932 key: the first candidate (CP932) passes the
    /// verification value and fails at the CRC, and UTF-8 fails at the verification value. If it
    /// were overwritten by the later candidate's "Incorrect password", asking again would never end
    /// as long as the user kept entering the correct key. As before, nothing is written either.
    #[test]
    fn a_corrupt_entry_with_an_authenticated_key_is_still_an_integrity_failure() {
        use crate::tests::zip_fixtures::{ZipCryptoEntry, build_zipcrypto_zip};

        let content = b"Top Secret";
        let mut bytes = build_zipcrypto_zip(&[ZipCryptoEntry {
            name: b"secret.txt",
            content,
            password: SJIS_HIMITSU,
            header_prefix: [0u8; 11],
        }]);
        // After the local header 30 + name 10 + encryption header 12 comes the body. Break the last
        // byte.
        let last = 30 + 10 + 12 + content.len() - 1;
        bytes[last] ^= 0xFF;
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("corrupt.zip");
        fs::write(&archive_path, bytes).unwrap();
        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        let err = extract_with_himitsu_932(&archive_path, &dest)
            .expect_err("the broken body was extracted");
        assert!(
            matches!(err, AppError::ArchiveIntegrityFailed(_)),
            "returned something other than ArchiveIntegrityFailed: {err:?}"
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "something was written to the destination although it failed in the pre-check"
        );
    }

    /// **A wrong key is detected even in storage without inflation (`Copy`)** (PR#1649 review P1).
    ///
    /// The AES output decrypted with a wrong key is as good as random, but `Copy` has no decoder
    /// that could misread it, so no error occurs however many bytes are read. Only the **CRC, which
    /// is checked after reading to the end,** can say whether it is broken, and cutting off the
    /// verification after the first few KiB would **misjudge a wrong key as success**.
    #[test]
    fn a_wrong_password_is_detected_in_a_stored_7z_without_a_decoder() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        // Make it surely longer than the cut-off position (the former 4 KiB).
        fs::write(&source_file, "x".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("stored.7z");

        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            // The header is plaintext (if it were encrypted, the key would be verified at the time
            // of opening, and the content-side decision could not be tested). The content is AES
            // only = no inflation in between.
            writer.set_encrypt_header(false);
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
        // Premise: it can be opened without a key (= an archive that does not verify the key at the
        // time of opening).
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::empty()).is_ok(),
            "the header is encrypted. The content-side decision is not being tested"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let source = RecordingPasswordSource::new(&[Some("wrong"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchivePasswordRequired(_))),
            "the wrong key passed: {result:?}"
        );
        assert!(
            source.accepted().is_empty(),
            "the wrong key was remembered as having \"worked\""
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "the content was written with a wrong key: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// **Even if the password verification value passes, nothing is written unless it can be read
    /// to the end** (PR#1649 review P1, raised again).
    ///
    /// What `by_index_decrypt` looks at at construction is only the password verification value,
    /// 2 bytes for AES and 1 byte for ZipCrypto, so it accepts a wrong key with probability
    /// 1/65536 and 1/256 respectively. Unless the route that **fails after being accepted** is
    /// closed, the preceding plaintext entry is written and then it fails at the body check = the
    /// partial output comes back.
    ///
    /// Deliberately creating a colliding key is probabilistic and makes no test, so **the same
    /// state is created by corrupting the body**: breaking one byte of the ciphertext while the key
    /// stays correct passes construction and fails at the end-of-data authentication code. In other
    /// words, the route "fails after construction passed" itself is pinned.
    ///
    /// **It also checks that it "does not ask again"** (PR#1649 review P2). This is a state where
    /// the key is correct and the content is broken, so showing "Incorrect password" would
    /// **never end as long as the user kept entering the same correct key**. The key is asked for
    /// just once, and ending as corruption is correct.
    #[test]
    fn an_entry_that_fails_after_the_verifier_byte_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("corrupt.zip");

        {
            let file = File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("plain.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"Plain").unwrap();
            writer
                .start_file(
                    "secret.txt",
                    SimpleFileOptions::default()
                        // With compression, the broken byte would become an inflation error and
                        // never reach the authentication code. What we want to see is the route
                        // "fails at the end-of-data check", so it is stored.
                        .compression_method(zip::CompressionMethod::Stored)
                        .with_aes_encryption(zip::AesMode::Aes256, "hunter2"),
                )
                .unwrap();
            writer.write_all(&vec![b'x'; 64 * 1024]).unwrap();
            writer.finish().unwrap();
        }

        // Flip one byte in the middle of the ciphertext (at a position that is neither the header
        // nor the central directory).
        let mut bytes = fs::read(&archive_path).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xFF;
        fs::write(&archive_path, &bytes).unwrap();

        // Premise: the key is correct, so **building the reader passes** (= a state that the
        // verification value alone cannot reject).
        {
            let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
            assert!(
                archive.by_index_decrypt(1, b"hunter2").is_ok(),
                "rejected at construction (this check is not testing the route \"fails after construction\")"
            );
        }

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let source = RecordingPasswordSource::new(&[Some("hunter2"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchiveIntegrityFailed(_))),
            "the content is broken with the correct key, yet the key is blamed: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false],
            "it asks again (it would never end as long as the user kept entering the correct key)"
        );
        assert!(
            source.accepted().is_empty(),
            "the key was remembered as having \"worked\" without checking to the end"
        );
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "the preceding plaintext entry was written: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// **7z is sorted by the same rule** (PR#1649 review P2). In an archive with header
    /// encryption, the key is already authenticated at the time of opening, so a failure after that
    /// is corruption and not the key's fault.
    ///
    /// The contrast is `a_wrong_password_is_asked_again_as_a_retry` (if the header is plaintext,
    /// nothing has verified the key yet, so it is asked again as a wrong key). The two tests pin
    /// that even the same "failure after decryption" means different things.
    #[test]
    fn a_damaged_header_encrypted_7z_is_not_blamed_on_the_password() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        fs::write(&source_file, "x".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("secret.7z");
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

        // **7z puts the header at the end.** What is broken is the pack area that starts right
        // after the signature header (32 bytes); breaking the end would make it unopenable and the
        // route we want to see (it opens but the content fails the check) could not be tested.
        let mut bytes = fs::read(&archive_path).unwrap();
        bytes[1024] ^= 0xFF;
        fs::write(&archive_path, &bytes).unwrap();
        // Premise: even after breaking it, **it opens with a key** (= the header is intact = the
        // key is authenticated).
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::new("hunter2")).is_ok(),
            "the header was broken (the content-side route is not being tested)"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let source = RecordingPasswordSource::new(&[Some("hunter2"), None]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            !matches!(result, Err(AppError::ArchivePasswordIncorrect(_))),
            "returned \"Incorrect password\" although the key is correct: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false],
            "it asks again (it would never end as long as the user kept entering the correct key)"
        );
        assert!(source.accepted().is_empty());
    }

    /// **Even for a 7z with a plaintext header, asking again is cut off after one time** (PR#1649
    /// review P2).
    ///
    /// This format has nothing to authenticate the key with, so whether "the decrypted result does
    /// not pass the check" is a wrong key or a correct key plus corruption **cannot be decided in
    /// principle**. The first time it is taken as a typo and asked again, but **if the key obtained
    /// by asking again gives the same result, it is judged not to be a problem with the key** and
    /// ends as corruption. If it kept treating the result as a wrong key without limit, the prompt
    /// would never end as long as the user kept entering the correct key.
    #[test]
    fn a_damaged_plain_header_7z_stops_asking_after_one_retry() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        fs::write(&source_file, "x".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("secret.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            // The header is plaintext = the side with nothing to verify the key with (the form the
            // review pointed out).
            writer.set_encrypt_header(false);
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
        // Break the pack area that starts right after the signature header (32 bytes) (the 7z
        // header is at the end).
        let mut bytes = fs::read(&archive_path).unwrap();
        bytes[1024] ^= 0xFF;
        fs::write(&archive_path, &bytes).unwrap();
        // Premise: it opens without a key = the header is plaintext = nothing has authenticated the
        // key at this point.
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::empty()).is_ok(),
            "the header is encrypted (the form the review pointed out is not being tested)"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        // A source that supplies the correct key any number of times = the situation where the user
        // keeps entering the correct key.
        let source = RecordingPasswordSource::new(&[Some("hunter2"); 8]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchiveIntegrityFailed(_))),
            "a failure that asking again does not fix was not ended as corruption: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "asking again was not cut off after one time (it would never end as long as the user kept entering the correct key)"
        );
        assert!(source.accepted().is_empty());
        assert!(
            extracted_relative_paths(&dest).is_empty(),
            "the corrupted content was written: {:?}",
            extracted_relative_paths(&dest)
        );
    }

    /// **The cut-off works even in the form that fails before entering the callback** (PR#1649
    /// review P2).
    ///
    /// `for_each_entries` builds the decoder stages before calling the callback. With **LZMA after
    /// AES** (7-Zip's default combination) and a plaintext header, a wrong key makes that
    /// construction fail, and `sevenz-rust2` converts it to `MaybeBadPassword`. If `walked` were
    /// let through, the same loop would remain, **bypassing** the cut-off applied to
    /// `drain_for_verification`.
    ///
    /// The paired `a_damaged_plain_header_7z_stops_asking_after_one_retry` uses AES + `Copy`, where
    /// the construction does not fail, so it **does not go through this route**. The two tests pin
    /// both ways of failing.
    #[test]
    fn a_plain_header_7z_stops_asking_even_when_it_fails_before_the_callback() {
        use sevenz_rust2::encoder_options::AesEncoderOptions;
        use sevenz_rust2::{ArchiveWriter, EncoderMethod, Password};

        let temp = tempfile::tempdir().unwrap();
        let source_file = temp.path().join("secret.txt");
        fs::write(&source_file, "z".repeat(64 * 1024)).unwrap();
        let archive_path = temp.path().join("lzma.7z");
        {
            let mut writer = ArchiveWriter::create(&archive_path).unwrap();
            writer.set_encrypt_header(false);
            // **Use LZMA1.** Its props are 5 bytes, so the random sequence obtained with a wrong
            // key is rejected at the construction of `LzmaReader::new_with_props` = it fails before
            // entering the callback. The props of LZMA2 are 1 byte and almost any value passes, so
            // the failure shifts to the middle of reading (inside the callback) and this route
            // cannot be tested (confirmed by measurement).
            writer.set_content_methods(vec![
                AesEncoderOptions::new(Password::new("hunter2")).into(),
                EncoderMethod::LZMA.into(),
            ]);
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::from_path(&source_file, "secret.txt".to_string()),
                    Some(File::open(&source_file).unwrap()),
                )
                .unwrap();
            writer.finish().unwrap();
        }
        // Premise: the header is plaintext (the side with nothing to authenticate the key with).
        assert!(
            sevenz_rust2::ArchiveReader::open(&archive_path, Password::empty()).is_ok(),
            "the header is encrypted (the form the review pointed out is not being tested)"
        );

        let dest = temp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        // A source that supplies the same key any number of times = to see whether it "never ends
        // as long as the user keeps entering it".
        let source = RecordingPasswordSource::new(&[Some("wrong"); 8]);
        let result = extract_with_defaults(
            &archive_path,
            &dest,
            None,
            CP_UTF8,
            Some(&source),
            None,
            None,
        );

        assert!(
            matches!(result, Err(AppError::ArchiveIntegrityFailed(_))),
            "the cut-off is bypassed: {result:?}"
        );
        assert_eq!(
            source.asked(),
            vec![false, true],
            "asking again was not cut off after one time (a failure before the callback bypasses the limit)"
        );
        assert!(source.accepted().is_empty());
        assert!(extracted_relative_paths(&dest).is_empty());
    }

    /// A reader simulator for [`drain_for_verification`]. It consumes the `Step`s in order.
    ///
    /// `FailRecording` is the form where "`ArchiveSource::read` records its own failure and then
    /// the decoder rounds it to `Other` and returns it" — it pins that, whatever the actual failure
    /// kind is, the source can be decided by the presence of the record alone. `FailSilently`
    /// represents the decoder's own failure (nothing happened to the reader).
    enum Step {
        Ok,
        FailRecording(i32),
        FailSilently,
    }

    struct SourcedReader {
        failure: SourceFailure,
        steps: std::collections::VecDeque<Step>,
    }

    impl Read for SourcedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.steps.pop_front().expect("scripted steps exhausted") {
                Step::Ok => {
                    buf[0] = 0;
                    Ok(1)
                }
                Step::FailRecording(code) => {
                    self.failure
                        .record(&std::io::Error::from_raw_os_error(code));
                    Err(std::io::Error::other("decoder failure"))
                }
                Step::FailSilently => Err(std::io::Error::other("decoder failure")),
            }
        }
    }

    /// **Classify by source** (#2074). Even for a failure the decoder rounded to `Other`, if the
    /// reader (`ArchiveSource`) recorded its own failure, it becomes `Io` — in reflection of the
    /// misdiagnosis where the NAS os error 59 (`ErrorKind::Uncategorized`) was not on the allow
    /// list of kinds, the decision is made by the presence of the record, not by the kind.
    #[test]
    fn a_source_failure_is_reported_as_io_even_when_the_decoder_reports_other() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let code = ERROR_UNEXP_NET_ERR.0 as i32;

        let failure = SourceFailure::new();
        let mut reader = SourcedReader {
            failure: failure.clone(),
            steps: std::collections::VecDeque::from([Step::FailRecording(code)]),
        };
        match drain_for_verification(&mut reader, 0, None, &failure) {
            Err(VerifyStop::Io(e)) => assert_eq!(e.raw_os_error(), Some(code)),
            _ => panic!("the failure recorded by the reader was not classified as Io"),
        }

        // The classification becomes the error type as it is (it does not fall to the type that
        // asks for the key again).
        let io_error = std::io::Error::from_raw_os_error(code);
        assert!(matches!(
            verification_failure(Path::new("a.7z"), VerifyStop::Io(io_error), true),
            AppError::Io(_)
        ));

        // **`clear` runs right before a read.** A value recorded before the call is already gone in
        // the next iteration, after one successful read in between — if the next failure is not
        // accompanied by a record, it becomes `Content`.
        let failure = SourceFailure::new();
        failure.record(&std::io::Error::from_raw_os_error(code));
        let mut reader = SourcedReader {
            failure: failure.clone(),
            steps: std::collections::VecDeque::from([Step::Ok, Step::FailSilently]),
        };
        assert!(
            matches!(
                drain_for_verification(&mut reader, 100, None, &failure),
                Err(VerifyStop::Content)
            ),
            "a value recorded before the call was not cleared before the read and was misclassified as Io"
        );
    }

    /// **The environment side is not decided by the kind alone** (#2074, a deliberate reversal from
    /// `is_environmental_io_error`). If `SourceFailure` is empty, even a kind that "looks like an
    /// environmental cause" such as `PermissionDenied` / `NotConnected` is `Content` — it is
    /// decided only by the source (whether the reader recorded it).
    #[test]
    fn a_decoder_failure_without_a_source_failure_is_content() {
        struct FailingReader(std::io::ErrorKind);
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(self.0, "decoder failure"))
            }
        }

        for kind in [
            std::io::ErrorKind::InvalidData,
            std::io::ErrorKind::UnexpectedEof,
            std::io::ErrorKind::Other,
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::NotConnected,
        ] {
            let mut reader = FailingReader(kind);
            let failure = SourceFailure::new();
            assert!(
                matches!(
                    drain_for_verification(&mut reader, 0, None, &failure),
                    Err(VerifyStop::Content)
                ),
                "{kind:?} should be treated as Content when SourceFailure is empty"
            );
        }
    }

    /// Even for an `Ok(0)` that comes earlier than declared (the same situation as
    /// [`a_stream_that_ends_before_its_declared_size_is_a_content_failure`]), if the reader
    /// recorded its own failure, it is `Io` — treated as the form where the decoder swallowed the
    /// reader's failure and misread it as a normal end (#2074).
    #[test]
    fn an_early_eof_with_a_source_failure_is_io() {
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;
        let code = ERROR_UNEXP_NET_ERR.0 as i32;

        struct EarlyEofReader {
            remaining: Vec<u8>,
            failure: Option<SourceFailure>,
            code: i32,
        }
        impl Read for EarlyEofReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.remaining.is_empty() {
                    if let Some(f) = &self.failure {
                        f.record(&std::io::Error::from_raw_os_error(self.code));
                    }
                    return Ok(0);
                }
                let n = self.remaining.len().min(buf.len());
                buf[..n].copy_from_slice(&self.remaining[..n]);
                self.remaining.drain(..n);
                Ok(n)
            }
        }

        // With a record: an early EOF becomes Io as the form where the reader's failure was
        // swallowed.
        let failure = SourceFailure::new();
        let mut reader = EarlyEofReader {
            remaining: vec![0u8; 5],
            failure: Some(failure.clone()),
            code,
        };
        match drain_for_verification(&mut reader, 10, None, &failure) {
            Err(VerifyStop::Io(e)) => assert_eq!(e.raw_os_error(), Some(code)),
            _ => panic!("an early EOF with the reader's record was not classified as Io"),
        }

        // Without a record: the same treatment as the existing "an early EOF is Content" (the
        // `_short` test).
        let failure = SourceFailure::new();
        let mut reader = EarlyEofReader {
            remaining: vec![0u8; 5],
            failure: None,
            code,
        };
        assert!(matches!(
            drain_for_verification(&mut reader, 10, None, &failure),
            Err(VerifyStop::Content)
        ));
    }

    /// Writes a 7z holding `names` (each with the content `content of <name>`) **one block per
    /// file** — the shape [`write_7z`] produces — and confirms that shape, which the tests that use
    /// it rely on (#3123).
    fn write_one_block_per_file_7z(path: &Path, names: &[&str]) {
        let mut writer = sevenz_rust2::ArchiveWriter::create(path).unwrap();
        for name in names {
            writer
                .push_archive_entry(
                    sevenz_rust2::ArchiveEntry::new_file(name),
                    Some(std::io::Cursor::new(
                        format!("content of {name}").into_bytes(),
                    )),
                )
                .unwrap();
        }
        writer.finish().unwrap();

        let reader =
            sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty()).unwrap();
        assert_eq!(
            reader.archive().blocks.len(),
            names.len(),
            "the material does not put every file in a block of its own"
        );
    }

    /// **`false` from the callback ends the whole walk**, not just the current block (#3123).
    ///
    /// `ArchiveReader::for_each_entries` reads `false` as "skip the rest of this block" (0.24 did
    /// the same without naming it). In an archive with one block per file that skips nothing, so
    /// walking through it would call the callback for all three entries.
    #[test]
    fn walk_7z_entries_ends_the_walk_at_the_first_false() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("three.7z");
        write_one_block_per_file_7z(&archive_path, &["a.txt", "b.txt", "c.txt"]);

        let mut reader =
            sevenz_rust2::ArchiveReader::open(&archive_path, sevenz_rust2::Password::empty())
                .unwrap();
        let mut visited = Vec::new();
        walk_7z_entries(&mut reader, |entry, _body| {
            visited.push(entry.name().to_string());
            Ok(false)
        })
        .unwrap();

        assert_eq!(
            visited,
            vec!["a.txt".to_string()],
            "the walk went on past the entry that asked to stop"
        );
    }

    /// **An extraction that fails on a file writes no later file, and reports that first
    /// failure** (#3123).
    ///
    /// The first file cannot be written because a non-empty folder of the same name is in the way.
    /// If the walk only skipped the rest of the block, the next blocks would still be extracted —
    /// `b.txt` and `c.txt` would appear — and the stored failure would be overwritten by whatever
    /// came last. That was the behavior before #3123, with sevenz-rust2 0.24 as well.
    #[test]
    fn a_7z_extraction_stops_at_the_first_failing_file_across_blocks() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("three.7z");
        write_one_block_per_file_7z(&archive_path, &["a.txt", "b.txt", "c.txt"]);
        let dest = temp.path().join("dest");
        fs::create_dir_all(dest.join("a.txt")).unwrap();
        fs::write(dest.join("a.txt").join("keep.txt"), b"keep").unwrap();

        let result = extract_with_defaults(&archive_path, &dest, None, CP_UTF8, None, None, None);

        assert!(
            result.is_err(),
            "the extraction succeeded although a.txt could not be written"
        );
        assert!(
            !dest.join("b.txt").exists() && !dest.join("c.txt").exists(),
            "files after the failing one were extracted: {:?}",
            extracted_relative_paths(&dest)
        );
        assert_eq!(
            fs::read(dest.join("a.txt").join("keep.txt")).unwrap(),
            b"keep",
            "the folder in the way was touched"
        );
    }

    /// A deterministic `Read` that sets cancellation after the first `read`.
    ///
    /// **It is given an end** (`Ok(0)` at `MAX_READS`). Without one, an implementation whose
    /// cut-off does not work would make the test **hang without stopping** — it would be red, but
    /// the shape of the failure could not be read.
    struct CancelAfterFirstRead<'a> {
        token: &'a std::sync::atomic::AtomicBool,
        reads: usize,
    }

    impl CancelAfterFirstRead<'_> {
        /// A stand-in for a "huge entry". If the cut-off works, it stops after one read.
        const MAX_READS: usize = 1000;
    }

    impl Read for CancelAfterFirstRead<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.reads >= Self::MAX_READS {
                return Ok(0);
            }
            self.reads += 1;
            // The situation where "stop" arrives right after the first read is returned. It can
            // still be read after that (= if the cut-off does not work, it keeps reading to the
            // end).
            self.token.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(buf.len())
        }
    }

    /// **Cancellation works even in the middle of verification** (PR#1649 review P2).
    ///
    /// If it were checked only at the start of an entry, the cancel button would be ineffective
    /// until one huge entry (a huge block if solid) is fully decrypted — and after that, it is
    /// decrypted once more for the real extraction. Looking at it at every `read` lets it exit in
    /// the middle of the same entry.
    #[test]
    fn verification_stops_in_the_middle_of_a_single_entry() {
        let token = std::sync::atomic::AtomicBool::new(false);
        let mut reader = CancelAfterFirstRead {
            token: &token,
            reads: 0,
        };

        // The declared size is set to a value that "suffices if read through". What we want to see
        // here is the **cut-off**, not a size mismatch, so the side that did not stop must not turn
        // into `Content`.
        let expected = (CancelAfterFirstRead::MAX_READS * 8192) as u64;
        let stopped =
            drain_for_verification(&mut reader, expected, Some(&token), &SourceFailure::new());

        assert!(
            matches!(stopped, Err(VerifyStop::Cancelled)),
            "did not exit as a cancellation"
        );
        assert_eq!(
            reader.reads, 1,
            "did not stop at the cancellation set after the first read (it read to the end of the entry)"
        );
    }

    /// If cancellation is not set, it reads through to the end (`Ok(0)`) — a contrast so that the
    /// check above does not stay green by "always stopping".
    #[test]
    fn verification_reads_to_the_end_when_nothing_cancels() {
        let data = vec![0u8; 40 * 1024];
        let mut reader = data.as_slice();
        assert!(
            drain_for_verification(&mut reader, data.len() as u64, None, &SourceFailure::new())
                .is_ok()
        );
        assert!(reader.is_empty(), "did not read through to the end");
    }

    /// **An `Ok(0)` that comes earlier than declared is a check failure** (#1691).
    ///
    /// There are decoders that finish with 0 bytes and no error (LZMA2 with a wrong key). If "no
    /// error occurred" were the condition for passing, that would be **the passage for a wrong
    /// key**. That the decision is made by the amount read is pinned directly here, without going
    /// through an archive.
    #[test]
    fn a_stream_that_ends_before_its_declared_size_is_a_content_failure() {
        // Finishes without producing a single byte (LZMA2 with a wrong key takes this form).
        let mut empty = &b""[..];
        assert!(
            matches!(
                drain_for_verification(&mut empty, 10, None, &SourceFailure::new()),
                Err(VerifyStop::Content)
            ),
            "it passed although it finished with 0 bytes"
        );

        // Finishes after producing part of it (a truncated stream).
        let mut short = &b"0123"[..];
        assert!(
            matches!(
                drain_for_verification(&mut short, 10, None, &SourceFailure::new()),
                Err(VerifyStop::Content)
            ),
            "it passed although it is shorter than declared"
        );

        // It passes when it is as declared (a contrast so that "always failing" does not stay
        // green).
        let mut exact = &b"0123456789"[..];
        assert!(drain_for_verification(&mut exact, 10, None, &SourceFailure::new()).is_ok());
    }

    /// **For an unencrypted archive, the source is not touched at all.**
    ///
    /// If it were touched, an implementation that holds no remembered key would show a prompt every
    /// time an ordinary archive is extracted. This is the very contract of
    /// [`with_archive_password`], "the first round is always tried without a key".
    #[test]
    fn a_plain_archive_never_touches_the_password_source() {
        for format in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
            let temp = tempfile::tempdir().unwrap();
            let src_dir = make_source_tree(temp.path());
            let archive_path = temp.path().join(format!("plain.{}", format.extension()));
            let dest = temp.path().join("dest");
            fs::create_dir_all(&dest).unwrap();

            compress_items(
                std::slice::from_ref(&src_dir),
                &archive_path,
                &CompressOptions::plain(format),
                None,
                None,
                None,
            )
            .unwrap();

            let source = RecordingPasswordSource::new(&[Some("never used")]);
            extract_with_defaults(
                &archive_path,
                &dest,
                None,
                CP_UTF8,
                Some(&source),
                None,
                None,
            )
            .unwrap_or_else(|e| panic!("{format:?}: extraction failed: {e}"));

            assert!(
                source.asked().is_empty(),
                "{format:?}: asked for a key on an unencrypted archive"
            );
            assert!(source.accepted().is_empty());
            assert_source_tree_extracted(&dest, format);
        }
    }

    // ── Creating a password-protected archive (#1650) ───────────────────────

    /// Reads back an archive created with a specified key through the application's own extraction
    /// route. The return value is the destination.
    fn compress_encrypted_then_extract(
        format: ArchiveFormat,
        password: &str,
        temp: &Path,
        source: PasswordSource<'_>,
    ) -> (PathBuf, Result<(), AppError>) {
        let src_dir = make_source_tree(temp);
        let archive_path = temp.join(format!("secret.{}", format.extension()));
        let dest = temp.join("dest");
        fs::create_dir_all(&dest).unwrap();

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::new(
                format,
                Some(password.to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("{format:?}: compression with a key failed: {e}"));

        let result = extract_with_defaults(&archive_path, &dest, None, CP_UTF8, source, None, None);
        (dest, result)
    }

    /// **An archive created with a specified key opens with that key, down to a matching
    /// content** (ZIP / 7z).
    ///
    /// The reading back goes through the application's own extraction route because looking only at
    /// the creating side cannot establish that it has not created "a broken encrypted archive" (the
    /// same reason as the round trip of #866).
    #[test]
    fn a_password_protected_archive_opens_with_that_password() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let temp = tempfile::tempdir().unwrap();
            let source = RecordingPasswordSource::new(&[Some("hunter2")]);
            let (dest, result) =
                compress_encrypted_then_extract(*format, "hunter2", temp.path(), Some(&source));

            result.unwrap_or_else(|e| panic!("{format:?}: cannot extract with the right key: {e}"));
            assert_source_tree_extracted(&dest, *format);
            assert_eq!(
                source.accepted(),
                vec!["hunter2".to_string()],
                "{format:?}: the key that was passed was not confirmed as having worked"
            );
        }
    }

    /// **It cannot be opened without a key.**
    ///
    /// This is the real check, and the round trip above is not enough — even if
    /// `with_aes_encryption` / `set_content_methods` were dropped and **a plaintext archive were
    /// written**, the check on the side that passes the right key would stay green with just "it
    /// could be read without using the key". Only by seeing that it cannot be opened can we say "it
    /// was really encrypted".
    #[test]
    fn a_password_protected_archive_cannot_be_opened_without_the_password() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let temp = tempfile::tempdir().unwrap();
            let (dest, result) =
                compress_encrypted_then_extract(*format, "hunter2", temp.path(), None);

            let err = result.expect_err("extraction succeeded without a key = it is not encrypted");
            assert!(
                matches!(err, AppError::ArchivePasswordRequired(_)),
                "{format:?}: returned something other than ArchivePasswordRequired: {err:?}"
            );
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{format:?}: something was written to the destination although there is no key"
            );
        }
    }

    /// **It cannot be opened with a wrong key.** With only "it fails without a key", an
    /// implementation that makes the mere existence of the archive the key (= any key passes) would
    /// be missed.
    ///
    /// **How it ends differs per format** (measurement; the decision convention of #1397 applies as
    /// it is):
    ///
    /// - ZIP has a password verification value, so a wrong key is clearly recognized, and if asking
    ///   again is still wrong it ends with [`AppError::ArchivePasswordRequired`].
    /// - The 7z we create has a **plaintext header**, so the archive has nothing to authenticate
    ///   the key with. A wrong key and corruption cannot be distinguished in principle, so asking
    ///   again is cut off after one time and it falls to [`AppError::ArchiveIntegrityFailed`]. If
    ///   this were moved to "Incorrect password", a user trying to open a broken archive with the
    ///   correct key would keep entering the same key.
    ///
    /// The expected values are written out per format because this difference is intended as **a
    /// consequence of turning header encryption off**. Bundling them with a loose `matches!` would
    /// not notice if either one broke for another reason.
    #[test]
    fn a_password_protected_archive_rejects_the_wrong_password() {
        for format in ArchiveFormat::ALL.iter().filter(|f| f.supports_password()) {
            let temp = tempfile::tempdir().unwrap();
            // Return the same wrong key for the ask-again too (mixing in the right answer would let
            // it pass and test nothing).
            let source = RecordingPasswordSource::new(&[Some("wrong"), Some("wrong")]);
            let (dest, result) =
                compress_encrypted_then_extract(*format, "hunter2", temp.path(), Some(&source));

            let err = result.expect_err("extraction succeeded with a wrong key");
            let ok = match format {
                ArchiveFormat::Zip => matches!(err, AppError::ArchivePasswordRequired(_)),
                ArchiveFormat::SevenZ => matches!(err, AppError::ArchiveIntegrityFailed(_)),
                _ => unreachable!("only ZIP and 7z support a key"),
            };
            assert!(ok, "{format:?}: ended in an unexpected way: {err:?}");
            assert!(
                source.accepted().is_empty(),
                "{format:?}: a key that did not work was treated as confirmed"
            );
            assert!(
                extracted_relative_paths(&dest).is_empty(),
                "{format:?}: something was written to the destination although the key was wrong"
            );
        }
    }

    /// **The 7z header is not encrypted** (aligned with the default-off "Encrypt file names" of the
    /// 7-Zip GUI).
    ///
    /// That the listing appears without a key is checked directly with the browsing-side provider.
    /// Encrypting the header along with it would make an archive that shows a prompt the moment it
    /// is opened as `archive://`, which is too strong as a default.
    #[test]
    fn a_password_protected_7z_still_lists_its_entries_without_the_password() {
        let temp = tempfile::tempdir().unwrap();
        let src_dir = make_source_tree(temp.path());
        let archive_path = temp.path().join("secret.7z");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::new(
                ArchiveFormat::SevenZ,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap();

        let opened =
            sevenz_rust2::ArchiveReader::open(&archive_path, sevenz_rust2::Password::empty());
        assert!(
            opened.is_ok(),
            "cannot be opened without a key = even the header is encrypted"
        );
    }

    /// **Only the file entries of a ZIP are encrypted** (the directory entries are not locked).
    ///
    /// Locking them would not add any secrecy (their content is 0 bytes), while the interpretation
    /// of a zero-length AES stream varies between implementations. Unless this is pinned, an
    /// interoperability failure would surface far away as an extraction failure.
    #[test]
    fn a_password_protected_zip_encrypts_files_but_not_directory_entries() {
        let temp = tempfile::tempdir().unwrap();
        let src_dir = make_source_tree(temp.path());
        let archive_path = temp.path().join("secret.zip");

        compress_items(
            std::slice::from_ref(&src_dir),
            &archive_path,
            &CompressOptions::new(
                ArchiveFormat::Zip,
                Some("hunter2".to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap();

        let mut archive = zip::ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
        let mut files = 0;
        let mut dirs = 0;
        for i in 0..archive.len() {
            let entry = archive.by_index_raw(i).unwrap();
            let name = entry.name().unwrap().to_string();
            if name.ends_with('/') {
                dirs += 1;
                assert!(
                    !entry.encrypted(),
                    "{name}: a directory is locked with a key"
                );
            } else {
                files += 1;
                assert!(entry.encrypted(), "{name}: the file is not encrypted");
            }
        }
        assert!(files > 0 && dirs > 0, "the material does not contain both");
    }

    /// Creates a ZIP with the single entry `secret.txt` (`Top Secret`) under the key `password`.
    /// The entry is the single one at index 0.
    fn make_zip_with_password(temp: &Path, password: &str) -> PathBuf {
        let src = temp.join("secret.txt");
        fs::write(&src, b"Top Secret").unwrap();
        let archive_path = temp.join("created.zip");
        compress_items(
            std::slice::from_ref(&src),
            &archive_path,
            &CompressOptions::new(
                ArchiveFormat::Zip,
                Some(password.to_string()),
                CompressionLevel::default(),
            )
            .unwrap(),
            None,
            None,
            None,
        )
        .unwrap();
        archive_path
    }

    /// Whether the entry of `make_zip_with_password` can be read **to the end** with the key byte
    /// string `key` (construction alone passes the 2-byte AES verification value with probability
    /// 1/65536, so it reads through and looks even at the authentication code).
    fn opens_with_key_bytes(archive_path: &Path, key: &[u8]) -> bool {
        let mut archive = zip::ZipArchive::new(File::open(archive_path).unwrap()).unwrap();
        let Ok(mut entry) = archive.by_index_decrypt(0, key) else {
            return false;
        };
        let mut sink = Vec::new();
        entry.read_to_end(&mut sink).is_ok() && sink == b"Top Secret"
    }

    /// **The key of a created ZIP is a byte string in the ANSI code page** (#2178). This is the
    /// form that 7-Zip / bsdtar on the same machine can open with `秘密` (measurement). With the
    /// original implementation that encrypted in UTF-8, an archive created by NextFiler with a
    /// non-ASCII key would give "Incorrect password" in other tools.
    ///
    /// The `§` of the key exists in every one of 932 / 1252 / 1250 / 1251 / 936 / 949 / 950, and
    /// its byte string differs from UTF-8 (`C2 A7`), so regardless of the machine's ACP we can
    /// even confirm that "it cannot be opened with UTF-8" (only when the ACP is 65001 do the two
    /// coincide, and that check is trivially skipped).
    #[test]
    fn a_created_zip_is_keyed_in_the_ansi_code_page() {
        use crate::infrastructure::zip_utils::{ansi_code_page, password_bytes};

        let temp = tempfile::tempdir().unwrap();
        let password = "§key";
        let archive_path = make_zip_with_password(temp.path(), password);

        let acp_key = password_bytes(password, ansi_code_page());
        assert!(
            opens_with_key_bytes(&archive_path, &acp_key),
            "cannot be opened with the ACP byte string"
        );
        if acp_key != password.as_bytes() {
            assert!(
                !opens_with_key_bytes(&archive_path, password.as_bytes()),
                "it opens with the UTF-8 byte string too = it was not encrypted in the ACP"
            );
        }
    }

    /// **A key containing a character the ACP cannot represent is encrypted in UTF-8** — unlike
    /// rar, the entry point is not a `char*`, so it is not rejected. It can be opened by NextFiler
    /// itself (the UTF-8 candidate) and by Unix tools.
    #[test]
    fn a_key_the_code_page_cannot_carry_is_written_as_utf8() {
        let temp = tempfile::tempdir().unwrap();
        let password = "pass\u{1F511}word";
        let archive_path = make_zip_with_password(temp.path(), password);

        assert!(
            opens_with_key_bytes(&archive_path, password.as_bytes()),
            "cannot be opened with the UTF-8 byte string"
        );
    }
}
