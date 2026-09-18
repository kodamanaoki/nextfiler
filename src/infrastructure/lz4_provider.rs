use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceOpener, io_or_recorded,
};
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// 単体 .lz4 ファイル用プロバイダー。
/// アーカイブとして開くと、圧縮前のファイル（拡張子を除いた名前）1エントリを返す。
#[derive(Default)]
pub struct Lz4ArchiveProvider;

/// `.lz4` 拡張子を除いた内部ファイル名を返す。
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

/// LZ4 フレームヘッダーを直接解析して展開後サイズを返す。
/// FLG バイトの C.Size フラグ（bit3）が立っている場合のみサイズを読み取る。
/// フレームにサイズが埋め込まれていない場合は 0 を返す。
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
    // FLG bit3 = C.Size flag（content size present）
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

    // .tar.lz4 は TarArchiveProvider が担当するため除外する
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

    /// 列挙時のサイズは常に `0`（未知）のため、展開するバイト数そのものを抑える（#1091）。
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

/// エントリ内容を先頭 `limit` バイトまで読む。`read_entry` / `read_entry_bounded` の実体。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: u64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let expected = inner_name(archive_path);
    let path_str = entry_path.to_string_lossy();
    if path_str != expected {
        return Err(AppError::ArchiveError(
            format!("Entry not found: {path_str}").into(),
        ));
    }
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    decode_prefix(source, limit)
}

/// 復号器の失敗より読み口の記録を先に見る（#2088）。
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

    /// 上限を超えるストリームは先頭 `limit` バイトだけ復号する（#1091）。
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

    /// LZ4 フレームは展開後サイズを持たないこともある。`FrameEncoder::new` の既定は
    /// content size なしなので、列挙時のサイズは `0`（未知）になる。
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

    /// content size 付きフレームでは展開後サイズを申告する。
    /// [`decompressed_size`] 単体ではなく `list_entries` 越しに確かめ、フレームヘッダーの
    /// 解析結果がエントリまで届くことを押さえる。
    #[test]
    fn lz4_with_content_size_satisfies_the_single_file_archive_contract() {
        assert_single_file_archive_provider(
            &Lz4ArchiveProvider,
            &SingleFileArchiveCase {
                label: "lz4 (content size あり)",
                ext: "lz4",
                expected_extensions: &["lz4"],
                create: create_lz4_with_content_size,
                inner_name,
                reports_size: true,
                reports_compressed_size: true,
            },
        );
    }

    // ── 読み口の記録（#2088）────────────────────────────────────────────────

    /// 決定的な擬似乱数列（LCG）。`archive_source::tests::pseudo_random_bytes` と同じ生成式。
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

    /// **復号中に読み口が再開し切れなければ、`ArchiveError` ではなく `Io` として返る**
    /// （#2088）。`FrameDecoder` は読み口の I/O 失敗を自分のエラーへ包むため、`decode_prefix`
    /// が読み口の記録を先に見ていないと環境側の失敗が別の分類に化ける。
    #[test]
    fn a_source_failure_while_decoding_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let temp_dir = tempfile::tempdir().unwrap();
        let lz4_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&lz4_path, b"Hello World");
        let bytes = std::fs::read(&lz4_path).unwrap();

        let script = Script::new(bytes);
        // MAX_RETRIES (3) を超える回数——再開し続けても最後には諦める。
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open は成功する");

        let err = match decode_prefix(source, u64::MAX) {
            Ok(_) => panic!("読み口が失敗し続けているのに復号できてしまった"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "Io ではなく別の分類で戻った: {err:?}"
        );
    }

    /// **復号中の一過性の失敗は、開き直して再開すれば普通に復号できる**（#2088）。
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
            .expect("open は成功する");

        let decoded =
            decode_prefix(source, u64::MAX).expect("一過性の失敗は再開して復号できるべき");
        assert_eq!(decoded, content);
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }
}
