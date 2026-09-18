use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceOpener, io_or_recorded,
};
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// 単体 .gz / .bz2 ファイル用プロバイダー。
/// アーカイブとして開くと、圧縮前のファイル（拡張子を除いた名前）1エントリを返す。
#[derive(Default)]
pub struct GzArchiveProvider;

/// `.gz` / `.bz2` 拡張子を除いた内部ファイル名を返す。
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

    // .tar.gz / .tar.bz2 は TarArchiveProvider が担当するため除外する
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
                // gzip ヘッダー: bytes 4-7 = MTIME (little-endian u32, Unix timestamp)
                let mut buf = [0u8; 8];
                file.read_exact(&mut buf).map_err(AppError::Io)?;
                let mtime = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
                // gzip トレーラー末尾 4 バイト = ISIZE (元ファイルサイズ mod 2^32)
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
                // bz2 はフォーマット上サイズ情報を持たないため size=0、
                // last_modified は xz/zst/lz4 と同様に fs メタデータから取得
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

    /// 列挙時のサイズは当てにならない（`.bz2` は `0`、`.gz` の ISIZE は 2^32 の剰余）ため、
    /// 展開するバイト数そのものを `limit` で抑える（#1091）。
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
    let ext = archive_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    decode_prefix(source, &ext, limit)
}

/// `ext` に応じた復号器を通して先頭 `limit` バイトを読む。**読み口の記録は先に見る**（#2088）。
/// 復号中に `ArchiveSource` が再開を使い切ると、`read_prefix` は復号器が包み直した失敗を
/// 返すが、読み口が自分の失敗を記録していれば出所は環境側で、原因をそのまま返す。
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
            return Err(AppError::ArchiveError(
                format!("Unsupported extension: {ext}").into(),
            ));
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

    /// 契約ハーネス用の gzip タイムスタンプ。`0`（= 日時なし）だと
    /// 「last_modified を取得できる」という共通契約を確かめられないため、明示的に埋める。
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

    /// `.gz` は展開後サイズ（ISIZE）を持つが、圧縮後サイズは申告しない。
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

    /// `.bz2` はフォーマット上サイズ情報を持たないため、展開後・圧縮後とも `0`。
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

    /// `read_entry_bounded()` がストリームの末尾まで復号していないことを、**読み取りの境界**で
    /// 検証する（#1091）。
    ///
    /// gzip の末尾を削った（CRC32 + ISIZE を欠いた）ファイルを作る。最後まで読む実装は
    /// トレーラーに達して失敗するので、先頭だけ取る実装との違いがバイト数ではなく成否として
    /// 現れる。単体圧縮は列挙サイズが当てにならないため、この経路の防御は上限のみが頼り。
    #[test]
    fn bounded_read_stops_before_the_end_of_the_stream() {
        let dir = tempfile::tempdir().unwrap();
        let gz_path = dir.path().join("data.txt.gz");
        let content: Vec<u8> = std::iter::repeat_n(b'q', 64 * 1024).collect();
        create_gz(&gz_path, &content);

        // gzip トレーラー（CRC32 + ISIZE の 8 バイト）を落として「最後まで読めない」状態にする。
        let raw = std::fs::read(&gz_path).unwrap();
        std::fs::write(&gz_path, &raw[..raw.len() - 8]).unwrap();

        let provider = GzArchiveProvider;
        assert!(
            provider
                .read_entry(&gz_path, Path::new("data.txt"), None)
                .is_err(),
            "末尾まで復号する実装は失敗するはず（テストの前提の確認）"
        );

        let prefix = provider
            .read_entry_bounded(&gz_path, Path::new("data.txt"), 32, None)
            .expect("上限まで復号するだけなら末尾に達しないので成功するはず");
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
        // GzEncoder::new はデフォルトで mtime=0
        create_gz(&archive_path, b"data");

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path, None).unwrap();
        assert_eq!(entries[0].last_modified, None);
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
    /// （#2088）。`GzDecoder` は読み口の I/O 失敗を自分のエラーへ包むため、`decode_prefix` が
    /// 読み口の記録を先に見ていないと環境側の失敗が別の分類に化ける。
    #[test]
    fn a_source_failure_while_decoding_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let temp_dir = tempfile::tempdir().unwrap();
        let gz_path = temp_dir.path().join("data.txt.gz");
        create_gz(&gz_path, b"Hello World");
        let bytes = std::fs::read(&gz_path).unwrap();

        let script = Script::new(bytes);
        // MAX_RETRIES (3) を超える回数——再開し続けても最後には諦める。
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open は成功する");

        let err = match decode_prefix(source, "gz", u64::MAX) {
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
        let gz_path = temp_dir.path().join("data.bin.gz");
        let content = pseudo_random_bytes(64 * 1024);
        create_gz(&gz_path, &content);
        let bytes = std::fs::read(&gz_path).unwrap();

        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open は成功する");

        let decoded =
            decode_prefix(source, "gz", u64::MAX).expect("一過性の失敗は再開して復号できるべき");
        assert_eq!(decoded, content);
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }
}
