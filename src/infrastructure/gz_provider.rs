use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceOpener, io_or_recorded,
};
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// A provider for standalone .gz / .bz2 files.
/// When opened as an archive, it returns one entry: the file before compression (the name without
/// the extension).
#[derive(Default)]
pub struct GzArchiveProvider;

/// Returns the inner file name with the `.gz` / `.bz2` extension removed.
fn inner_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower = file_name.to_lowercase();
    if lower.ends_with(".gz") {
        file_name[..file_name.len() - 3].to_string()
    } else if lower.ends_with(".bz2") {
        file_name[..file_name.len() - 4].to_string()
    } else {
        file_name.to_string()
    }
}

impl ArchiveProvider for GzArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["gz", "bz2"]
    }

    // .tar.gz / .tar.bz2 are handled by TarArchiveProvider, so they are excluded
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = file_name.to_lowercase();
        (lower.ends_with(".gz") && !lower.ends_with(".tar.gz"))
            || (lower.ends_with(".bz2") && !lower.ends_with(".tar.bz2"))
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        use std::io::{Read, Seek, SeekFrom};

        let name = inner_name(archive_path);
        let ext = archive_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let (size, last_modified) = match ext.as_str() {
            "gz" => {
                let mut file = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
                // gzip header: bytes 4-7 = MTIME (little-endian u32, Unix timestamp)
                let mut buf = [0u8; 8];
                file.read_exact(&mut buf).map_err(AppError::Io)?;
                let mtime = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
                // gzip trailer, last 4 bytes = ISIZE (original file size mod 2^32)
                file.seek(SeekFrom::End(-4)).map_err(AppError::Io)?;
                let mut isize_buf = [0u8; 4];
                file.read_exact(&mut isize_buf).map_err(AppError::Io)?;
                let size = u32::from_le_bytes(isize_buf) as u64;
                let last_modified = if mtime != 0 {
                    use std::time::{Duration, UNIX_EPOCH};
                    UNIX_EPOCH.checked_add(Duration::from_secs(mtime as u64))
                } else {
                    None
                };
                (size, last_modified)
            }
            _ => {
                // bz2 has no size information in the format, so size=0, and
                // last_modified is taken from the fs metadata, as with xz/zst/lz4
                let last_modified = std::fs::metadata(archive_path)
                    .ok()
                    .and_then(|m| m.modified().ok());
                (0u64, last_modified)
            }
        };

        Ok(vec![ArchiveEntry {
            name: name.clone(),
            path: name,
            is_dir: false,
            size,
            compressed_size: 0,
            last_modified,
        }])
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let target = internal_path.to_string_lossy();
        if target.is_empty() {
            self.list_entries(archive_path, cancel)
        } else {
            Ok(Vec::new())
        }
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let path_str = entry_path.to_string_lossy();
        if path_str.is_empty() {
            return Ok(true);
        }
        Ok(path_str == inner_name(archive_path))
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, u64::MAX, cancel)
    }

    /// The size at listing time cannot be relied on (`.bz2` gives `0`, and the ISIZE of `.gz` is
    /// a remainder modulo 2^32), so the number of bytes actually extracted is bounded by `limit`
    /// (#1091).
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
    let expected = inner_name(archive_path);
    let path_str = entry_path.to_string_lossy();
    if path_str != expected {
        return Err(AppError::ArchiveError(ErrorDetail::key_with(
            "error-detail-archive-entry-not-found",
            vec![("path", path_str.to_string())],
        )));
    }
    let ext = archive_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    decode_prefix(source, &ext, limit)
}

/// Reads the first `limit` bytes through the decoder chosen by `ext`. **Look at the reader's
/// record first** (#2088). When `ArchiveSource` runs out of resumes during decoding,
/// `read_prefix` returns a failure re-wrapped by the decoder, but if the reader has recorded its
/// own failure, the source is on the environment's side and the cause is returned as it is.
fn decode_prefix<'a, O: SourceOpener + 'a>(
    source: ArchiveSource<'a, O>,
    ext: &str,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    let failure = source.failure();
    let reader: Box<dyn Read + 'a> = match ext {
        "gz" => Box::new(GzDecoder::new(source)),
        "bz2" => Box::new(BzDecoder::new(source)),
        _ => {
            return Err(AppError::ArchiveError(ErrorDetail::key_with(
                "error-detail-archive-unsupported-extension",
                vec![("ext", ext.to_string())],
            )));
        }
    };
    io_or_recorded(&failure, read_prefix(reader, limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::single_file_archive_test_support::{
        SingleFileArchiveCase, assert_single_file_archive_provider,
    };
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::fs::File;
    use std::io::Write;

    /// The gzip timestamp for the contract harness. With `0` (= no date-time), the shared contract
    /// "last_modified is obtainable" cannot be checked, so it is filled in explicitly.
    const HARNESS_MTIME: u32 = 1_700_000_000;

    fn create_gz(path: &Path, content: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = GzEncoder::new(file, Compression::default());
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    fn create_gz_with_mtime(path: &Path, content: &[u8], mtime: u32) {
        use flate2::GzBuilder;
        let file = File::create(path).unwrap();
        let mut enc = GzBuilder::new()
            .mtime(mtime)
            .write(file, Compression::default());
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    fn create_bz2(path: &Path, content: &[u8]) {
        use bzip2::Compression;
        use bzip2::write::BzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = BzEncoder::new(file, Compression::default());
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    fn create_gz_with_harness_mtime(path: &Path, content: &[u8]) {
        create_gz_with_mtime(path, content, HARNESS_MTIME);
    }

    /// `.gz` has the extracted size (ISIZE), but does not report the compressed size.
    #[test]
    fn gz_satisfies_the_single_file_archive_contract() {
        assert_single_file_archive_provider(
            &GzArchiveProvider,
            &SingleFileArchiveCase {
                label: "gz",
                ext: "gz",
                expected_extensions: &["gz", "bz2"],
                create: create_gz_with_harness_mtime,
                inner_name,
                reports_size: true,
                reports_compressed_size: false,
            },
        );
    }

    /// `.bz2` has no size information in the format, so both the extracted and the compressed
    /// size are `0`.
    #[test]
    fn bz2_satisfies_the_single_file_archive_contract() {
        assert_single_file_archive_provider(
            &GzArchiveProvider,
            &SingleFileArchiveCase {
                label: "bz2",
                ext: "bz2",
                expected_extensions: &["gz", "bz2"],
                create: create_bz2,
                inner_name,
                reports_size: false,
                reports_compressed_size: false,
            },
        );
    }

    /// Verifies, at the **read boundary**, that `read_entry_bounded()` does not decode to the end
    /// of the stream (#1091).
    ///
    /// Creates a gzip file with its tail cut off (lacking the CRC32 + ISIZE). An implementation
    /// that reads to the end reaches the trailer and fails, so the difference from an
    /// implementation that takes only the head shows up as success or failure rather than as a byte
    /// count. A standalone compression cannot rely on the listed size, so the only defense on this
    /// route is the limit.
    #[test]
    fn bounded_read_stops_before_the_end_of_the_stream() {
        let dir = tempfile::tempdir().unwrap();
        let gz_path = dir.path().join("data.txt.gz");
        let content: Vec<u8> = std::iter::repeat_n(b'q', 64 * 1024).collect();
        create_gz(&gz_path, &content);

        // Drop the gzip trailer (8 bytes of CRC32 + ISIZE) to make it "unreadable to the end".
        let raw = std::fs::read(&gz_path).unwrap();
        std::fs::write(&gz_path, &raw[..raw.len() - 8]).unwrap();

        let provider = GzArchiveProvider;
        assert!(
            provider
                .read_entry(&gz_path, Path::new("data.txt"), None)
                .is_err(),
            "an implementation that decodes to the end should fail (checking the premise of the test)"
        );

        let prefix = provider
            .read_entry_bounded(&gz_path, Path::new("data.txt"), 32, None)
            .expect("decoding only up to the limit does not reach the end, so it should succeed");
        assert_eq!(prefix, &content[..32]);
    }

    #[test]
    fn test_gz_size_and_mtime() {
        use std::time::{Duration, UNIX_EPOCH};
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        let content = b"Hello World";
        let mtime: u32 = 1_700_000_000;
        create_gz_with_mtime(&archive_path, content, mtime);

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path, None).unwrap();
        assert_eq!(entries[0].size, content.len() as u64);
        assert_eq!(
            entries[0].last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(mtime as u64))
        );
    }

    #[test]
    fn test_gz_mtime_zero_gives_none() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        // GzEncoder::new defaults to mtime=0
        create_gz(&archive_path, b"data");

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path, None).unwrap();
        assert_eq!(entries[0].last_modified, None);
    }

    // ── The reader's record (#2088) ─────────────────────────────────────────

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

    /// **If the reader cannot resume during decoding, it comes back as `Io`, not as
    /// `ArchiveError`** (#2088). `GzDecoder` wraps the reader's I/O failure into its own error, so
    /// unless `decode_prefix` looks at the reader's record first, a failure on the environment's
    /// side turns into a different classification.
    #[test]
    fn a_source_failure_while_decoding_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let temp_dir = tempfile::tempdir().unwrap();
        let gz_path = temp_dir.path().join("data.txt.gz");
        create_gz(&gz_path, b"Hello World");
        let bytes = std::fs::read(&gz_path).unwrap();

        let script = Script::new(bytes);
        // More times than MAX_RETRIES (3) — even if it keeps resuming, it gives up in the end.
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");

        let err = match decode_prefix(source, "gz", u64::MAX) {
            Ok(_) => panic!("it decoded even though the reader keeps failing"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "came back with a different classification instead of Io: {err:?}"
        );
    }

    /// **A transient failure during decoding decodes normally once reopened and resumed**
    /// (#2088).
    #[test]
    fn a_transient_source_failure_is_retried_while_decoding() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let temp_dir = tempfile::tempdir().unwrap();
        let gz_path = temp_dir.path().join("data.bin.gz");
        let content = pseudo_random_bytes(64 * 1024);
        create_gz(&gz_path, &content);
        let bytes = std::fs::read(&gz_path).unwrap();

        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");

        let decoded = decode_prefix(source, "gz", u64::MAX)
            .expect("a transient failure should be resumed and decoded");
        assert_eq!(decoded, content);
        assert_eq!(opens.get(), 2, "should be the first open + 1 resume");
    }
}
