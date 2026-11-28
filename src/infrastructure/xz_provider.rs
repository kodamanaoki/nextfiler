use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceOpener, io_or_recorded,
};
use std::io::{Read as _, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// A provider for standalone .xz files.
/// When opened as an archive, it returns one entry: the file before compression (the name without
/// the extension).
#[derive(Default)]
pub struct XzArchiveProvider;

/// Returns the total extracted size of all streams of an XZ file.
/// XZ is a format in which concatenating multiple streams is valid, so all streams are scanned
/// backward from the end and summed.
/// Returns 0 if it cannot be parsed.
fn decompressed_size(archive_path: &Path, cancel: Option<&AtomicBool>) -> u64 {
    decompressed_size_inner(archive_path, cancel).unwrap_or(0)
}

fn decompressed_size_inner(archive_path: &Path, cancel: Option<&AtomicBool>) -> Option<u64> {
    let mut file = ArchiveSource::open(archive_path, cancel).ok()?;
    let file_size = file.seek(SeekFrom::End(0)).ok()?;

    let mut total = 0u64;
    let mut pos = file_size;

    while pos >= 12 {
        // Skip the Stream Padding (0-3 bytes of \x00)
        while pos > 0 {
            file.seek(SeekFrom::Start(pos - 1)).ok()?;
            let mut b = [0u8; 1];
            file.read_exact(&mut b).ok()?;
            if b[0] != 0x00 {
                break;
            }
            pos -= 1;
        }

        if pos < 12 {
            break;
        }

        // XZ stream footer (12 bytes)
        // Layout: CRC32(4) + BackwardSize(4) + StreamFlags(2) + Magic "YZ"(2)
        file.seek(SeekFrom::Start(pos - 12)).ok()?;
        let mut footer = [0u8; 12];
        file.read_exact(&mut footer).ok()?;
        if footer[10] != 0x59 || footer[11] != 0x5A {
            break; // Magic bytes mismatch: not an XZ stream
        }

        // BackwardSize: the stored value is (actual / 4) - 1, so work it back
        let stored = u32::from_le_bytes([footer[4], footer[5], footer[6], footer[7]]);
        let backward_size = (stored as u64 + 1) * 4;
        if backward_size + 12 > pos {
            break;
        }

        // Seek to the start of the index
        let index_start = pos - 12 - backward_size;
        file.seek(SeekFrom::Start(index_start)).ok()?;

        // Index Indicator: 0x00
        let mut indicator = [0u8; 1];
        file.read_exact(&mut indicator).ok()?;
        if indicator[0] != 0x00 {
            break;
        }

        // Number of Records (VLI)
        let num_records = read_vli(&mut file)?;

        // Read Unpadded Size and Uncompressed Size from each record
        let mut block_padded_total = 0u64;
        let mut stream_uncompressed = 0u64;
        for _ in 0..num_records {
            let unpadded_size = read_vli(&mut file)?;
            let uncompressed_size = read_vli(&mut file)?;
            // Blocks are padded to a 4-byte boundary
            block_padded_total += (unpadded_size + 3) & !3;
            stream_uncompressed += uncompressed_size;
        }
        total += stream_uncompressed;

        // Size of the whole stream = Stream Header(12) + Blocks + Index + Stream Footer(12)
        let stream_size = 12 + block_padded_total + backward_size + 12;
        if stream_size > pos {
            break;
        }
        pos -= stream_size;
    }

    Some(total)
}

/// Reads an XZ VLI (Variable-Length Integer).
/// If bit 7 of a byte is 1, more bytes follow; if 0, it is the last byte (LEB128 style).
fn read_vli(reader: &mut impl std::io::Read) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let mut buf = [0u8; 1];
        reader.read_exact(&mut buf).ok()?;
        let b = buf[0];
        result |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        if shift >= 63 {
            return None;
        }
    }
}

/// Returns the inner file name with the `.xz` extension removed.
fn inner_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower = file_name.to_lowercase();
    if lower.ends_with(".xz") {
        file_name[..file_name.len() - 3].to_string()
    } else {
        file_name.to_string()
    }
}

impl ArchiveProvider for XzArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["xz"]
    }

    // .tar.xz is handled by TarArchiveProvider, so it is excluded
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = file_name.to_lowercase();
        lower.ends_with(".xz") && !lower.ends_with(".tar.xz")
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let name = inner_name(archive_path);
        let size = decompressed_size(archive_path, cancel);
        let compressed_size = std::fs::metadata(archive_path)
            .map(|m| m.len())
            .unwrap_or(0);
        let last_modified = std::fs::metadata(archive_path)
            .ok()
            .and_then(|m| m.modified().ok());
        Ok(vec![ArchiveEntry {
            name: name.clone(),
            path: name,
            is_dir: false,
            size,
            compressed_size,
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

    /// The size at listing time is always `0` (unknown), so the number of bytes actually extracted
    /// is bounded (#1091).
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
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    decode_prefix(source, limit)
}

/// Looks at the reader's record before the decoder's failure (#2088).
fn decode_prefix<'a, O: SourceOpener + 'a>(
    source: ArchiveSource<'a, O>,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    let failure = source.failure();
    // new_multi_decoder: also extracts concatenated XZ streams correctly
    let decoder = liblzma::read::XzDecoder::new_multi_decoder(source);
    io_or_recorded(&failure, read_prefix(decoder, limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::single_file_archive_test_support::{
        SingleFileArchiveCase, assert_single_file_archive_provider,
    };
    use std::io::Write;

    fn create_xz(path: &Path, content: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = liblzma::write::XzEncoder::new(file, 6);
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    /// Creates a file made by concatenating two XZ streams.
    fn create_xz_concatenated(path: &Path, content1: &[u8], content2: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = liblzma::write::XzEncoder::new(file, 6);
        enc.write_all(content1).unwrap();
        let file = enc.finish().unwrap();
        let mut enc2 = liblzma::write::XzEncoder::new(file, 6);
        enc2.write_all(content2).unwrap();
        enc2.finish().unwrap();
    }

    /// A stream that exceeds the limit is decoded only up to the first `limit` bytes (#1091).
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt.xz");
        let content: Vec<u8> = std::iter::repeat_n(b'x', 8192).collect();
        create_xz(&path, &content);

        let provider = XzArchiveProvider;
        assert_eq!(
            provider
                .read_entry_bounded(&path, Path::new("data.txt"), 64, None)
                .unwrap(),
            &content[..64]
        );
        assert_eq!(
            provider
                .read_entry_bounded(&path, Path::new("data.txt"), 1 << 20, None)
                .unwrap(),
            content
        );
    }

    /// `.xz` reports the extracted size from the index and the compressed size from the fs.
    #[test]
    fn xz_satisfies_the_single_file_archive_contract() {
        assert_single_file_archive_provider(
            &XzArchiveProvider,
            &SingleFileArchiveCase {
                label: "xz",
                ext: "xz",
                expected_extensions: &["xz"],
                create: create_xz,
                inner_name,
                reports_size: true,
                reports_compressed_size: true,
            },
        );
    }

    #[test]
    fn test_xz_decompressed_size_concatenated() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz_concatenated(&archive_path, b"Hello", b" World");

        // Confirm that the whole extracted size of the concatenated streams is summed correctly
        assert_eq!(decompressed_size(&archive_path, None), 11);
    }

    #[test]
    fn test_xz_read_entry_concatenated() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz_concatenated(&archive_path, b"Hello", b" World");

        let provider = XzArchiveProvider;
        let content = provider
            .read_entry(&archive_path, Path::new("data.txt"), None)
            .unwrap();
        assert_eq!(content, b"Hello World");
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
    /// `ArchiveError`** (#2088). `XzDecoder` wraps the reader's I/O failure into its own error, so
    /// unless `decode_prefix` looks at the reader's record first, a failure on the environment's
    /// side turns into a different classification.
    #[test]
    fn a_source_failure_while_decoding_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let temp_dir = tempfile::tempdir().unwrap();
        let xz_path = temp_dir.path().join("data.txt.xz");
        create_xz(&xz_path, b"Hello World");
        let bytes = std::fs::read(&xz_path).unwrap();

        let script = Script::new(bytes);
        // More times than MAX_RETRIES (3) — even if it keeps resuming, it gives up in the end.
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");

        let err = match decode_prefix(source, u64::MAX) {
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
        let xz_path = temp_dir.path().join("data.bin.xz");
        let content = pseudo_random_bytes(64 * 1024);
        create_xz(&xz_path, &content);
        let bytes = std::fs::read(&xz_path).unwrap();

        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open succeeds");

        let decoded = decode_prefix(source, u64::MAX)
            .expect("a transient failure should be resumed and decoded");
        assert_eq!(decoded, content);
        assert_eq!(opens.get(), 2, "should be the first open + 1 resume");
    }
}
