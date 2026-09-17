use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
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

/// CFFILE の date/time フィールドは MS-DOS 形式で、タイムゾーン情報を持たない現地時刻。
/// `cab` クレートの `datetime_from_bits` はビット列を `PrimitiveDateTime` に組み直すだけなので、
/// ここで現地時刻として解釈する（#1154）。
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

/// CAB バイナリから生のファイル名バイト列と UTF フラグを直接読み取る。
///
/// cab クレートは `_A_NAME_IS_UTF` フラグを無視して常に `from_utf8_lossy` でデコードするため、
/// OEM コードページ (Shift-JIS) のファイル名が文字化けする。
/// この関数は raw バイトを保持したまま返し、呼び出し側が正しいデコードを行う。
///
/// `f` は開いた直後の読み口（位置 0）。読み終えた位置は先頭へ戻さない——呼び出し側
/// （[`open_cabinet_with`]）が `Cabinet::new` へ渡す前に戻す。
fn read_raw_file_names(f: &mut (impl Read + Seek)) -> Result<Vec<(Vec<u8>, bool)>, AppError> {
    // CFHEADER 署名検証
    let mut sig = [0u8; 4];
    f.read_exact(&mut sig).map_err(AppError::Io)?;
    if &sig != b"MSCF" {
        return Err(AppError::ArchiveError(
            "Not a valid CAB file".to_string().into(),
        ));
    }

    // coffFiles (offset 16): 最初の CFFILE エントリへのオフセット
    f.seek(SeekFrom::Start(16)).map_err(AppError::Io)?;
    let mut buf4 = [0u8; 4];
    f.read_exact(&mut buf4).map_err(AppError::Io)?;
    let coff_files = u32::from_le_bytes(buf4) as u64;

    // cFiles (offset 28): ファイルエントリ総数
    f.seek(SeekFrom::Start(28)).map_err(AppError::Io)?;
    let mut buf2 = [0u8; 2];
    f.read_exact(&mut buf2).map_err(AppError::Io)?;
    let c_files = u16::from_le_bytes(buf2) as usize;

    // CFFILE セクションへシーク
    f.seek(SeekFrom::Start(coff_files)).map_err(AppError::Io)?;

    let mut results = Vec::with_capacity(c_files);
    for _ in 0..c_files {
        // cbFile(4) + uoffFolderStart(4) + iFolder(2) + date(2) + time(2) = 14バイトをスキップ
        let mut skip = [0u8; 14];
        f.read_exact(&mut skip).map_err(AppError::Io)?;

        // attribs (2バイト): ビット 0x80 = ATTR_NAME_IS_UTF
        f.read_exact(&mut buf2).map_err(AppError::Io)?;
        let attribs = u16::from_le_bytes(buf2);
        let is_utf8 = (attribs & 0x80) != 0;

        // szName: null 終端のファイル名バイト列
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

/// ファイル名バイト列をエンコーディングに応じてデコードする。
fn decode_cab_name(bytes: &[u8], is_utf8: bool) -> String {
    if is_utf8 {
        String::from_utf8_lossy(bytes).to_string()
    } else {
        oem_bytes_to_string(bytes)
    }
}

/// OEM コードページ (CP_OEMCP) のバイト列を UTF-8 文字列に変換する。
/// 日本語 Windows では CP932 (Shift-JIS) が OEM コードページとなる。
fn oem_bytes_to_string(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};

    if bytes.is_empty() {
        return String::new();
    }

    const CP_OEMCP: u32 = 1;

    unsafe {
        // 第1呼び出し: 必要なワイド文字バッファサイズを取得
        let wide_len = MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if wide_len <= 0 {
            return String::from_utf8_lossy(bytes).to_string();
        }

        // 第2呼び出し: 実際に変換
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

/// 開いた CAB。生のファイル名（[`read_raw_file_names`]）と `cab` クレートの `Cabinet` を
/// **同じ読み口から** 1 回の open で用意する。
struct OpenedCabinet<R: Read + Seek> {
    cabinet: cab::Cabinet<R>,
    raw_names: Vec<(Vec<u8>, bool)>,
    /// 読み口の失敗の記録。`read_file` / 展開の失敗を [`failure_or_io`] へ通すのに要る。
    failure: SourceFailure,
}

/// `archive_path` を [`ArchiveSource`] 経由で開く（#2088）。NAS 上の一過性ネットワークエラーは
/// `ArchiveSource` が自動的に開き直して再開する。
fn open_cabinet<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<OpenedCabinet<ArchiveSource<'a>>, AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_cabinet_with(source)
}

/// 読み口から生のファイル名を読み、先頭へ戻して `Cabinet` を組み立てる。
///
/// **読み口の記録は先に見る**（#2088）。`cab::Cabinet::new` はヘッダーを読む途中で読み口が
/// 再開を使い切ると、その I/O 失敗を `io::Error` のまま返す。それを文字列に潰して
/// `ArchiveError` へ落とすと、環境側の失敗が「壊れている」に化ける。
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

/// 開いた CAB の全エントリ（`list_entries` の実体）。読み口を差し替えたテストから呼べるよう、
/// 開く処理とは分けてある。
fn entries_from<R: Read + Seek>(opened: &OpenedCabinet<R>) -> Vec<ArchiveEntry> {
    let OpenedCabinet {
        cabinet, raw_names, ..
    } = opened;
    let mut entries = Vec::new();
    let mut name_idx = 0;

    for folder in cabinet.folder_entries() {
        for file_entry in folder.file_entries() {
            // cab クレートの name() は OEM 名を文字化けさせるため、生バイトからデコードする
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

    /// ヘッダーの申告サイズは見ずに、展開するバイト数そのものを `limit` で抑える（#1091）。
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
    read_entry_from(&mut open_cabinet(archive_path, cancel)?, entry_path, limit)
}

/// 開いた CAB からエントリ内容を先頭 `limit` バイトまで読む（[`read_entry_limited`] の実体）。
/// 名前の対応付けと展開を**同じ 1 回の open で**行う（#2088。以前は 3 回開いていた）。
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

    // 正しくデコードした名前から、cab クレートが内部で保持するロッシー変換名を特定する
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
            AppError::ArchiveError(format!("File not found in archive: {}", target_path).into())
        })?;

        // OEM エンコーディングの lossy 変換後に同じ内部名になるファイルが複数存在すると
        // read_file は最初のエントリを返し誤読みが起きるため、重複時はエラーにする
        let duplicate_count = cabinet
            .folder_entries()
            .flat_map(|f| f.file_entries())
            .filter(|fe| fe.name() == name)
            .count();
        if duplicate_count > 1 {
            return Err(AppError::ArchiveError(
                format!(
                    "Cannot read '{}': OEM-encoded names collide after UTF-8 conversion",
                    target_path
                )
                .into(),
            ));
        }

        name
    };

    // **読み口の記録は先に見る**（#2088）。`read_file`（フォルダーデータの位置決め）も
    // 展開の `read` も読み口を読むので、再開を使い切った失敗が「壊れている」に化けないよう
    // `failure_or_io` / `io_or_recorded` を通す。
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

    /// 上限を超えるエントリは先頭 `limit` バイトだけ展開する（#1091）。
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

    /// CAB の MS-DOS 日時は現地時刻として解釈する（#1154）。
    ///
    /// CI は単一タイムゾーンでしか回らないため「UTC で何時か」ではなく、表示側と同じ
    /// `DateTime<Local>` へ戻したときに**入力と同じ壁時計**になることを検証する。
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
            .expect("エントリが見つからない");

        let local: chrono::DateTime<chrono::Local> =
            entry.last_modified.expect("更新日時が無い").into();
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

    // ── 読み口の記録（#2088）────────────────────────────────────────────────

    use crate::infrastructure::local_filesystem::archive_source::testing::Script;
    use std::time::Duration;
    use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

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

    /// `name` 1 本（`content`）を MSZIP で収めた CAB のバイト列。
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
            "Io(59) ではなく別の分類で戻った: {err:?}"
        );
    }

    /// **ヘッダーを読む途中で読み口が再開し切れなければ、「壊れている」ではなく `Io` で返る**
    /// （#2088）。`cab::Cabinet::new` は `io::Error` を返すが、それを文字列に潰す従来の分類だと
    /// 環境側の失敗が `ArchiveError` に化ける。
    #[test]
    fn a_source_failure_while_reading_the_header_is_reported_as_io() {
        let script = Script::new(build_cab("a.txt", b"hello"));
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let err = open_cabinet_with(source)
            .map(|_| ())
            .expect_err("読み口が失敗し続けているのに開けてしまった");
        assert_io_59(&err);
    }

    /// 一過性の失敗は開き直して再開し、一覧は普通に出る。`opens == 2` で `ArchiveSource` を
    /// 通っていることを固定する。
    #[test]
    fn a_transient_source_failure_is_retried_while_listing() {
        let script = Script::new(build_cab("big.bin", &pseudo_random_bytes(64 * 1024)));
        // 一覧はヘッダーと CFFILE しか読まないので、先頭で 1 回落とす。
        script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let opened = open_cabinet_with(source).expect("再開して開ける");
        let entries = entries_from(&opened);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "big.bin");
        assert_eq!(opens.get(), 2, "初回 + 再開 1 回のはず");
    }

    /// **展開中に読み口が再開し切れなければ `Io` で返る**（#2088）。開けた後の失敗は
    /// `read_file` / 展開の `read` から `io::Error` で来るので、そこにも同じ規則が要る。
    #[test]
    fn a_source_failure_while_reading_an_entry_is_reported_as_io() {
        let content = pseudo_random_bytes(64 * 1024);
        let bytes = build_cab("big.bin", &content);
        let script = Script::new(bytes.clone());
        let scheduler = script.scheduler();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");

        let mut opened = open_cabinet_with(source).expect("ヘッダーは読める");
        // 開けた**後**から失敗を予定する——ヘッダー読みでなく展開中に落とす。
        for _ in 0..10 {
            scheduler.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }

        let err = read_entry_from(&mut opened, Path::new("big.bin"), u64::MAX)
            .expect_err("読み口が失敗し続けているのに展開できてしまった");
        assert_io_59(&err);

        // 一過性 1 回なら再開して読み切れる。
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let source =
            ArchiveSource::with_opener(script, Duration::ZERO, None).expect("open は成功する");
        let mut opened = open_cabinet_with(source).expect("ヘッダーは読める");
        let read = read_entry_from(&mut opened, Path::new("big.bin"), u64::MAX)
            .expect("一過性の失敗は再開して展開できるべき");
        assert_eq!(read, content);
        assert_eq!(opens.get(), 2);
    }
}
