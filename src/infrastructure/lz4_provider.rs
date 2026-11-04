use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceOpener, io_or_recorded,
};
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// A provider for standalone .lz4 files.
/// When opened as an archive, it returns one entry: the file before compression (the name without
/// the extension).
#[derive(Default)]
pub struct Lz4ArchiveProvider;

/// Returns the inner file name with the `.lz4` extension removed.
fn inner_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower = file_name.to_lowercase();
    if lower.ends_with(".lz4") {
        file_name[..file_name.len() - 4].to_string()
    } else {
        file_name.to_string()
    }
}

/// Parses the LZ4 frame header directly and returns the extracted size.
/// The size is read only when the C.Size flag (bit 3) of the FLG byte is set.
/// Returns 0 if the size is not embedded in the frame.
fn decompressed_size(archive_path: &Path, cancel: Option<&AtomicBool>) -> u64 {
    use std::io::Read;
    let Ok(mut file) = ArchiveSource::open(archive_path, cancel) else {
        return 0;
    };
    // Magic Number (4 bytes)
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return 0;
    }
    if magic != [0x04, 0x22, 0x4D, 0x18] {
        return 0;
    }
    // FLG byte + BD byte
    let mut flg_bd = [0u8; 2];
    if file.read_exact(&mut flg_bd).is_err() {
        return 0;
    }
    // FLG bit3 = C.Size flag (content size present)
    if flg_bd[0] & 0x08 == 0 {
        return 0;
    }
    let mut size_bytes = [0u8; 8];
    if file.read_exact(&mut size_bytes).is_err() {
        return 0;
    }
    u64::from_le_bytes(size_bytes)
}

impl ArchiveProvider for Lz4ArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["lz4"]
    }

    // .tar.lz4 is handled by TarArchiveProvider, so it is excluded
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = file_name.to_lowercase();
        lower.ends_with(".lz4") && !lower.ends_with(".tar.lz4")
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
    let decoder = lz4_flex::frame::FrameDecoder::new(source);
    io_or_recorded(&failure, read_prefix(decoder, limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::single_file_archive_test_support::{
        SingleFileArchiveCase, assert_single_file_archive_provider,
    };
    use std::io::Write;

    fn create_lz4(path: &Path, content: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = lz4_flex::frame::FrameEncoder::new(file);
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    fn create_lz4_with_content_size(path: &Path, content: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let frame_info = lz4_flex::frame::FrameInfo::new().content_size(Some(content.len() as u64));
        let mut enc = lz4_flex::frame::FrameEncoder::with_frame_info(frame_info, file);
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    /// A stream that exceeds the limit is decoded only up to the first `limit` bytes (#1091).
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt.lz4");
        let content: Vec<u8> = std::iter::repeat_n(b'x', 8192).collect();
        create_lz4(&path, &content);

        let provider = Lz4ArchiveProvider;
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

    #[test]
    fn test_decompressed_size_with_content_size() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4_with_content_size(&archive_path, b"Hello World");
        assert_eq!(decompressed_size(&archive_path, None), 11);
    }

    #[test]
    fn test_decompressed_size_without_content_size() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&archive_path, b"Hello World");
        assert_eq!(decompressed_size(&archive_path, None), 0);
    }

    /// An LZ4 frame may also have no extracted size. The default of `FrameEncoder::new` is no
    /// content size, so the size at listing time is `0` (unknown).
    #[test]
    fn lz4_satisfies_the_single_file_archive_contract() {
        assert_single_file_archive_provider(
            &Lz4ArchiveProvider,
            &SingleFileArchiveCase {
                label: "lz4",
                ext: "lz4",
                expected_extensions: &["lz4"],
                create: create_lz4,
                inner_name,
                reports_size: false,
                reports_compressed_size: true,
            },
        );
    }

    /// A frame with a content size reports the extracted size.
    /// This is checked through `list_entries` rather than [`decompressed_size`] alone, to pin down
    /// that the result of parsing the frame header reaches the entry.
    #[test]
    fn lz4_with_content_size_satisfies_the_single_file_archive_contract() {
        assert_single_file_archive_provider(
            &Lz4ArchiveProvider,
            &SingleFileArchiveCase {
                label: "lz4 (with content size)",
                ext: "lz4",
                expected_extensions: &["lz4"],
                create: create_lz4_with_content_size,
                inner_name,
                reports_size: true,
                reports_compressed_size: true,
            },
        );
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
    /// `ArchiveError`** (#2088). `FrameDecoder` wraps the reader's I/O failure into its own error,
    /// so unless `decode_prefix` looks at the reader's record first, a failure on the
    /// environment's side turns into a different classification.
    #[test]
    fn a_source_failure_while_decoding_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let temp_dir = tempfile::tempdir().unwrap();
        let lz4_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&lz4_path, b"Hello World");
        let bytes = std::fs::read(&lz4_path).unwrap();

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
        let lz4_path = temp_dir.path().join("data.bin.lz4");
        let content = pseudo_random_bytes(64 * 1024);
        create_lz4(&lz4_path, &content);
        let bytes = std::fs::read(&lz4_path).unwrap();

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
