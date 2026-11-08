use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::dos_time;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io, io_or_recorded,
};
use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[derive(Default)]
pub struct CabArchiveProvider;

fn normalize_cab_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// The date/time fields of CFFILE are in MS-DOS format, i.e. local time that carries no time zone
/// information. The `cab` crate's `datetime_from_bits` only reassembles the bit string into a
/// `PrimitiveDateTime`, so it is interpreted as local time here (#1154).
fn cab_datetime_to_system_time(dt: Option<time::PrimitiveDateTime>) -> Option<SystemTime> {
    let primitive = dt?;
    dos_time::dos_ymd_hms_to_system_time(
        primitive.year(),
        primitive.month() as u32,
        u32::from(primitive.day()),
        u32::from(primitive.hour()),
        u32::from(primitive.minute()),
        u32::from(primitive.second()),
    )
}

/// Reads the raw file name byte strings and the UTF flag directly from the CAB binary.
///
/// The cab crate ignores the `_A_NAME_IS_UTF` flag and always decodes with `from_utf8_lossy`, so
/// file names in the OEM code page (Shift-JIS) become garbled.
/// This function returns the raw bytes as they are, and the caller does the correct decoding.
///
/// `f` is the reader just after opening (position 0). The position after reading is not rewound
/// to the start — the caller ([`open_cabinet_with`]) rewinds it before passing it to
/// `Cabinet::new`.
fn read_raw_file_names(f: &mut (impl Read + Seek)) -> Result<Vec<(Vec<u8>, bool)>, AppError> {
    // Verify the CFHEADER signature
    let mut sig = [0u8; 4];
    f.read_exact(&mut sig).map_err(AppError::Io)?;
    if &sig != b"MSCF" {
        return Err(AppError::ArchiveError(ErrorDetail::key(
            "error-detail-archive-invalid-cab",
        )));
    }

    // coffFiles (offset 16): the offset of the first CFFILE entry
    f.seek(SeekFrom::Start(16)).map_err(AppError::Io)?;
    let mut buf4 = [0u8; 4];
    f.read_exact(&mut buf4).map_err(AppError::Io)?;
    let coff_files = u32::from_le_bytes(buf4) as u64;

    // cFiles (offset 28): the total number of file entries
    f.seek(SeekFrom::Start(28)).map_err(AppError::Io)?;
    let mut buf2 = [0u8; 2];
    f.read_exact(&mut buf2).map_err(AppError::Io)?;
    let c_files = u16::from_le_bytes(buf2) as usize;

    // Seek to the CFFILE section
    f.seek(SeekFrom::Start(coff_files)).map_err(AppError::Io)?;

    let mut results = Vec::with_capacity(c_files);
    for _ in 0..c_files {
        // Skip 14 bytes: cbFile(4) + uoffFolderStart(4) + iFolder(2) + date(2) + time(2)
        let mut skip = [0u8; 14];
        f.read_exact(&mut skip).map_err(AppError::Io)?;

        // attribs (2 bytes): bit 0x80 = ATTR_NAME_IS_UTF
        f.read_exact(&mut buf2).map_err(AppError::Io)?;
        let attribs = u16::from_le_bytes(buf2);
        let is_utf8 = (attribs & 0x80) != 0;

        // szName: the null-terminated file name byte string
        let mut name_bytes = Vec::new();
        let mut b = [0u8; 1];
        loop {
            f.read_exact(&mut b).map_err(AppError::Io)?;
            if b[0] == 0 {
                break;
            }
            name_bytes.push(b[0]);
        }

        results.push((name_bytes, is_utf8));
    }

    Ok(results)
}

/// Decodes a file name byte string according to its encoding.
fn decode_cab_name(bytes: &[u8], is_utf8: bool) -> String {
    if is_utf8 {
        String::from_utf8_lossy(bytes).to_string()
    } else {
        oem_bytes_to_string(bytes)
    }
}

/// Converts a byte string in the OEM code page (CP_OEMCP) to a UTF-8 string.
/// On Japanese Windows, CP932 (Shift-JIS) is the OEM code page.
fn oem_bytes_to_string(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};

    if bytes.is_empty() {
        return String::new();
    }

    const CP_OEMCP: u32 = 1;

    unsafe {
        // First call: get the required wide-character buffer size
        let wide_len = MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if wide_len <= 0 {
            return String::from_utf8_lossy(bytes).to_string();
        }

        // Second call: do the actual conversion
        let mut wide_buf = vec![0u16; wide_len as usize];
        MultiByteToWideChar(
            CP_OEMCP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide_buf),
        );

        String::from_utf16_lossy(&wide_buf)
    }
}

/// An opened CAB. Prepares the raw file names ([`read_raw_file_names`]) and the `cab` crate's
/// `Cabinet` **from the same reader** in a single open.
struct OpenedCabinet<R: Read + Seek> {
    cabinet: cab::Cabinet<R>,
    raw_names: Vec<(Vec<u8>, bool)>,
    /// The record of reader failures. Needed to pass failures of `read_file` / extraction through
    /// [`failure_or_io`].
    failure: SourceFailure,
}

/// Opens `archive_path` via [`ArchiveSource`] (#2088). A transient network error on a NAS is
/// automatically reopened and resumed by `ArchiveSource`.
fn open_cabinet<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<OpenedCabinet<ArchiveSource<'a>>, AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_cabinet_with(source)
}

/// Reads the raw file names from the reader, rewinds it to the start, and builds the `Cabinet`.
///
/// **Look at the reader's record first** (#2088). When the reader runs out of resumes in the
/// middle of reading the header, `cab::Cabinet::new` returns that I/O failure as an `io::Error`.
/// If it were flattened into a string and dropped into `ArchiveError`, a failure on the
/// environment's side would turn into "corrupted".
fn open_cabinet_with<'a, O: SourceOpener>(
    mut source: ArchiveSource<'a, O>,
) -> Result<OpenedCabinet<ArchiveSource<'a, O>>, AppError> {
    let failure = source.failure();
    let raw_names = read_raw_file_names(&mut source)?;
    source.seek(SeekFrom::Start(0)).map_err(AppError::Io)?;
    let cabinet = cab::Cabinet::new(source).map_err(|e| {
        failure_or_io(&failure, e, |e| {
            AppError::ArchiveError(e.to_string().into())
        })
    })?;
    Ok(OpenedCabinet {
        cabinet,
        raw_names,
        failure,
    })
}

/// All entries of an opened CAB (the body of `list_entries`). It is separate from the opening
/// step so that tests that swap the reader can call it.
fn entries_from<R: Read + Seek>(opened: &OpenedCabinet<R>) -> Vec<ArchiveEntry> {
    let OpenedCabinet {
        cabinet, raw_names, ..
    } = opened;
    let mut entries = Vec::new();
    let mut name_idx = 0;

    for folder in cabinet.folder_entries() {
        for file_entry in folder.file_entries() {
            // The cab crate's name() garbles OEM names, so decode from the raw bytes
            let path = raw_names
                .get(name_idx)
                .map(|(raw, is_utf8)| normalize_cab_path(&decode_cab_name(raw, *is_utf8)))
                .unwrap_or_else(|| normalize_cab_path(file_entry.name()));
            name_idx += 1;

            entries.push(ArchiveEntry {
                name: path.clone(),
                path,
                is_dir: false,
                size: file_entry.uncompressed_size() as u64,
                compressed_size: 0,
                last_modified: cab_datetime_to_system_time(file_entry.datetime()),
            });
        }
    }
    entries
}

fn collect_all_entries(
    archive_path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    Ok(entries_from(&open_cabinet(archive_path, cancel)?))
}

impl ArchiveProvider for CabArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["cab"]
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        collect_all_entries(archive_path, cancel)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let all_entries = collect_all_entries(archive_path, cancel)?;

        let target_dir = normalize_cab_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let mut entries = all_entries
            .into_iter()
            .filter_map(|entry| {
                let full_path = &entry.path;

                if !target_prefix.is_empty() && !full_path.starts_with(&target_prefix) {
                    return None;
                }

                let relative_path = if target_prefix.is_empty() {
                    full_path.as_str()
                } else {
                    &full_path[target_prefix.len()..]
                };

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
                        path: full_path.clone(),
                        is_dir: false,
                        size: entry.size,
                        compressed_size: 0,
                        last_modified: entry.last_modified,
                    })
                }
            })
            .fold(
                (HashSet::new(), Vec::new()),
                |(mut seen, mut acc), entry| {
                    if seen.insert(entry.name.clone()) {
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
        let path_str = normalize_cab_path(&entry_path.to_string_lossy());
        if path_str.is_empty() {
            return Ok(true);
        }

        let entries = collect_all_entries(archive_path, cancel)?;

        if entries.iter().any(|e| e.path == path_str) {
            return Ok(true);
        }

        let dir_prefix = format!("{}/", path_str);
        Ok(entries.iter().any(|e| e.path.starts_with(&dir_prefix)))
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, u64::MAX, cancel)
    }

    /// Does not look at the size declared in the header; bounds the number of bytes actually
    /// extracted by `limit` (#1091).
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, limit, cancel)
    }
}

/// Reads the entry contents up to the first `limit` bytes. The body of `read_entry` /
/// `read_entry_bounded`.
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: u64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    read_entry_from(&mut open_cabinet(archive_path, cancel)?, entry_path, limit)
}

/// Reads the entry contents from an opened CAB up to the first `limit` bytes (the body of
/// [`read_entry_limited`]). The name matching and the extraction are done **in the same single
/// open** (#2088; it used to open three times).
fn read_entry_from<R: Read + Seek>(
    opened: &mut OpenedCabinet<R>,
    entry_path: &Path,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    let OpenedCabinet {
        cabinet,
        raw_names,
        failure,
    } = opened;
    let target_path = normalize_cab_path(&entry_path.to_string_lossy());

    // From the correctly decoded name, identify the lossily converted name the cab crate keeps
    // internally
    let cab_internal_name = {
        let mut found: Option<String> = None;
        let mut idx = 0;
        'outer: for folder in cabinet.folder_entries() {
            for file_entry in folder.file_entries() {
                if let Some((raw, is_utf8)) = raw_names.get(idx) {
                    let decoded = normalize_cab_path(&decode_cab_name(raw, *is_utf8));
                    if decoded == target_path {
                        found = Some(file_entry.name().to_string());
                        break 'outer;
                    }
                }
                idx += 1;
            }
        }

        let name = found.ok_or_else(|| {
            AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-entry-not-found",
                vec![("path", target_path.to_string())],
            ))
        })?;

        // If several files end up with the same internal name after the lossy conversion of the
        // OEM encoding, read_file returns the first entry and misreads, so a duplicate is an error
        let duplicate_count = cabinet
            .folder_entries()
            .flat_map(|f| f.file_entries())
            .filter(|fe| fe.name() == name)
            .count();
        if duplicate_count > 1 {
            return Err(AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-name-collision",
                vec![("name", target_path.to_string())],
            )));
        }

        name
    };

    // **Look at the reader's record first** (#2088). Both `read_file` (positioning the folder
    // data) and the `read` of extraction read the reader, so they go through `failure_or_io` /
    // `io_or_recorded` so that a failure that ran out of resumes does not turn into "corrupted".
    let reader = cabinet
        .read_file(&cab_internal_name)
        .map_err(|e| failure_or_io(failure, e, |e| AppError::ArchiveError(e.to_string().into())))?;

    io_or_recorded(failure, read_prefix(reader, limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn test_supported_extensions() {
        let provider = CabArchiveProvider;
        assert!(provider.supported_extensions().contains(&"cab"));
    }

    #[test]
    fn test_normalize_cab_path_backslash() {
        assert_eq!(normalize_cab_path("folder\\file.txt"), "folder/file.txt");
        assert_eq!(normalize_cab_path("a\\b\\c.txt"), "a/b/c.txt");
        assert_eq!(normalize_cab_path("file.txt"), "file.txt");
    }

    #[test]
    fn test_normalize_cab_path_trailing_slash() {
        assert_eq!(normalize_cab_path("folder/"), "folder");
        assert_eq!(normalize_cab_path("a/b/"), "a/b");
    }

    /// An entry that exceeds the limit is extracted only up to the first `limit` bytes (#1091).
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let cab_path = dir.path().join("prefix.cab");
        let content: Vec<u8> = std::iter::repeat_n(b'c', 8192).collect();

        let mut builder = cab::CabinetBuilder::new();
        builder
            .add_folder(cab::CompressionType::MsZip)
            .add_file("big.bin");
        let mut writer = builder
            .build(File::create(&cab_path).unwrap())
            .expect("build cabinet");
        while let Some(mut file_writer) = writer.next_file().expect("next_file") {
            file_writer.write_all(&content).unwrap();
        }
        writer.finish().expect("finish cabinet");

        let provider = CabArchiveProvider;
        assert_eq!(
            provider
                .read_entry_bounded(&cab_path, Path::new("big.bin"), 64, None)
                .expect("read_entry_bounded"),
            &content[..64]
        );
        assert_eq!(
            provider
                .read_entry_bounded(&cab_path, Path::new("big.bin"), 1 << 20, None)
                .expect("read_entry_bounded"),
            content
        );
    }

    /// The MS-DOS date-time of a CAB is interpreted as local time (#1154).
    ///
    /// Tests run only in the time zone of the machine running them
    /// (docs/dev/development/testing_strategy.md, "Time zone and code page"), so this verifies
    /// not "what hour it is in UTC" but that, when turned back into `DateTime<Local>` like the
    /// display side does, it gives **the same wall clock as the input**.
    #[test]
    fn list_entries_reads_dos_timestamp_as_local_wall_clock() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let cab_path = dir.path().join("stamped.cab");

        let mut builder = cab::CabinetBuilder::new();
        builder
            .add_folder(cab::CompressionType::None)
            .add_file("stamped.txt")
            .set_datetime(time::macros::datetime!(2026-07-30 18:45:00));
        let mut writer = builder
            .build(File::create(&cab_path).unwrap())
            .expect("build cabinet");
        while let Some(mut file_writer) = writer.next_file().expect("next_file") {
            file_writer.write_all(b"stamped").unwrap();
        }
        writer.finish().expect("finish cabinet");

        let entry = CabArchiveProvider
            .list_entries(&cab_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "stamped.txt")
            .expect("entry not found");

        let local: chrono::DateTime<chrono::Local> =
            entry.last_modified.expect("no modification time").into();
        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-07-30 18:45:00"
        );
    }

    #[test]
    fn test_cab_provider_nonexistent_file() {
        let provider = CabArchiveProvider;
        let result = provider.list_entries(Path::new("nonexistent.cab"), None);
        assert!(result.is_err());
    }

    // ── The reader's record (#2088) ─────────────────────────────────────────

    use crate::infrastructure::local_filesystem::archive_source::testing::Script;
    use std::time::Duration;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

    /// A deterministic pseudo-random sequence (LCG). The same generator formula as
    /// `archive_source::tests::pseudo_random_bytes`.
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

    /// The byte string of a CAB that holds a single `name` (`content`) compressed with MSZIP.
    fn build_cab(name: &str, content: &[u8]) -> Vec<u8> {
        use std::io::Write;

        let mut builder = cab::CabinetBuilder::new();
        builder
            .add_folder(cab::CompressionType::MsZip)
            .add_file(name);
        let mut writer = builder
            .build(std::io::Cursor::new(Vec::new()))
            .expect("build cabinet");
        while let Some(mut file_writer) = writer.next_file().expect("next_file") {
            file_writer.write_all(content).unwrap();
        }
        writer.finish().expect("finish cabinet").into_inner()
    }

    fn assert_io_59(err: &AppError) {
        assert!(
            matches!(err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "came back with a different classification instead of Io(59): {err:?}"
        );
    }

    /// **If the reader cannot resume in the middle of reading the header, it comes back as `Io`,
    /// not as "corrupted"** (#2088). `cab::Cabinet::new` returns an `io::Error`, but with the
    /// previous classification that flattened it into a string, a failure on the environment's
    /// side turned into `ArchiveError`.
    #[test]
    fn a_source_failure_while_reading_the_header_is_reported_as_io() {
        let script = Script::new(build_cab("a.txt", b"hello"));
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let err = open_cabinet_with(source)
            .map(|_| ())
            .expect_err("it opened even though the reader keeps failing");
        assert_io_59(&err);
    }

    /// A transient failure is reopened and resumed, and the listing comes out normally.
    /// `opens == 2` pins down that it goes through `ArchiveSource`.
    #[test]
    fn a_transient_source_failure_is_retried_while_listing() {
        let script = Script::new(build_cab("big.bin", &pseudo_random_bytes(64 * 1024)));
        // Listing reads only the header and CFFILE, so drop once at the start.
        script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let opened = open_cabinet_with(source).expect("can resume and open");
        let entries = entries_from(&opened);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "big.bin");
        assert_eq!(opens.get(), 2, "should be the first open + 1 resume");
    }

    /// **If the reader cannot resume during extraction, it comes back as `Io`** (#2088). A failure
    /// after opening comes as an `io::Error` from `read_file` / the `read` of extraction, so the
    /// same rule is needed there too.
    #[test]
    fn a_source_failure_while_reading_an_entry_is_reported_as_io() {
        let content = pseudo_random_bytes(64 * 1024);
        let bytes = build_cab("big.bin", &content);
        let script = Script::new(bytes.clone());
        let scheduler = script.scheduler();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");

        let mut opened = open_cabinet_with(source).expect("the header can be read");
        // Schedule the failure **after** opening — drop it during extraction, not while reading
        // the header.
        for _ in 0..10 {
            scheduler.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }

        let err = read_entry_from(&mut opened, Path::new("big.bin"), u64::MAX)
            .expect_err("it extracted even though the reader keeps failing");
        assert_io_59(&err);

        // A single transient failure can be resumed and read to the end.
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open succeeds");
        let mut opened = open_cabinet_with(source).expect("the header can be read");
        let read = read_entry_from(&mut opened, Path::new("big.bin"), u64::MAX)
            .expect("a transient failure should be resumed and extracted");
        assert_eq!(read, content);
        assert_eq!(opens.get(), 2);
    }
}
