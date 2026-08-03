use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::zip_utils;
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use zip::read::ZipArchive;

/// UTF-8 を表す Windows コードページ番号 (`CP_UTF8`)。
/// `ZipArchiveProvider` のデフォルト値および設定未指定時のフォールバックに使用する。
const CP_UTF8: u32 = 65001;

pub struct ZipArchiveProvider {
    /// UTF-8 フラグ未設定エントリ名の復号に使うコードページ番号。
    code_page: u32,
}

impl ZipArchiveProvider {
    pub fn new(code_page: u32) -> Self {
        Self { code_page }
    }

    /// エントリ内容を先頭 `limit` バイトまで読む。`read_entry` / `read_entry_bounded` の実体。
    fn read_entry_limited(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());

        // ZipArchive::by_name() は CP437 復号後の名前で検索されるため、Shift-JIS 等の
        // エントリには到達できない。デコード後の名前と一致するインデックスを探す。
        let mut found_index: Option<usize> = None;
        for i in 0..archive.len() {
            if let Ok(file) = archive.by_index(i) {
                let name =
                    zip_utils::decode_entry_name(file.name_raw(), file.name(), self.code_page);
                if name == path_str {
                    found_index = Some(i);
                    break;
                }
            }
        }

        let index = found_index
            .ok_or_else(|| AppError::ArchiveError(format!("entry not found: {}", path_str)))?;
        let file = archive
            .by_index(index)
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        read_prefix(file, limit)
    }
}

impl Default for ZipArchiveProvider {
    /// 設定なしで構築されるテスト・後方互換用フォールバック。
    /// UTF-8 を仮定するため、ASCII / UTF-8 ファイル名のみで構成された ZIP は問題なく扱える。
    fn default() -> Self {
        Self::new(CP_UTF8)
    }
}

impl ArchiveProvider for ZipArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;
        let mut entries = Vec::new();

        for i in 0..archive.len() {
            let file = archive
                .by_index(i)
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            // UTF-8 フラグの有無に応じて、フラグありなら zip クレートの復号結果を採用、
            // なしなら設定済みコードページで再復号する (詳細は decode_entry_name の doc 参照)。
            let name = zip_utils::decode_entry_name(file.name_raw(), file.name(), self.code_page);

            // Ignore macOS metadata
            if zip_utils::is_macosx_metadata(&name) {
                continue;
            }

            let is_dir = file.is_dir();
            let size = file.size();
            let compressed_size = file.compressed_size();

            entries.push(ArchiveEntry {
                name: name.clone(), // ここでのnameはフルパス
                path: name,
                is_dir,
                size,
                compressed_size,
                last_modified: file
                    .last_modified()
                    .and_then(zip_utils::zip_datetime_to_system_time),
            });
        }

        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;

        // 1. パス正規化と検索プレフィックスの生成
        let target_dir = zip_utils::normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else if target_dir.ends_with('/') {
            target_dir
        } else {
            format!("{}/", target_dir)
        };

        // 2. 疎なメタデータの収集 (ZipArchive の借用制約を回避するため一度インデックスと基本情報を収集)
        // ZipArchive::by_index() は &mut self を要求するため、イテレータチェーン内で直接
        // ArchiveEntry を構築し続けるとライフタイム管理が複雑になる。
        let mut raw_entries = Vec::new();
        for i in 0..archive.len() {
            if let Ok(file) = archive.by_index(i) {
                let name =
                    zip_utils::decode_entry_name(file.name_raw(), file.name(), self.code_page);
                if !zip_utils::is_macosx_metadata(&name) && name.starts_with(&target_prefix) {
                    let last_modified = file
                        .last_modified()
                        .and_then(zip_utils::zip_datetime_to_system_time);
                    raw_entries.push((
                        name,
                        file.is_dir(),
                        file.size(),
                        file.compressed_size(),
                        last_modified,
                    ));
                }
            }
        }

        // 3. パイプライン処理: フィルタリング、相対パス解決、重複排除、エントリ構築
        let mut entries = raw_entries
            .into_iter()
            .filter_map(
                |(full_name, is_dir_entry, size, compressed_size, last_modified)| {
                    let relative_path = &full_name[target_prefix.len()..];
                    if relative_path.is_empty() {
                        return None;
                    }

                    // 最初の子要素の名前を取り出す (a/b.txt -> a)
                    if let Some(idx) = relative_path.find('/') {
                        let entry_name = &relative_path[0..idx];
                        if entry_name.is_empty() {
                            None
                        } else {
                            // idx + 1 == relative_path.len() のとき末尾が '/' だけなので明示的ディレクトリエントリ
                            // それ以外はパス途中から補完したディレクトリのため日時不明
                            let entry_last_modified = if idx + 1 == relative_path.len() {
                                last_modified
                            } else {
                                None
                            };
                            Some(ArchiveEntry {
                                name: entry_name.to_string(),
                                path: format!("{}{}", target_prefix, entry_name),
                                is_dir: true,
                                size: 0,
                                compressed_size: 0,
                                last_modified: entry_last_modified,
                            })
                        }
                    } else {
                        // 直下のファイルまたは明示的なディレクトリ
                        Some(ArchiveEntry {
                            name: relative_path.to_string(),
                            path: full_name,
                            is_dir: is_dir_entry,
                            size,
                            compressed_size,
                            last_modified,
                        })
                    }
                },
            )
            // 4. 重複排除 (同一名のエントリを統合; 明示的エントリの last_modified を優先)
            .fold(
                (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
                |(mut seen, mut acc), entry| {
                    if let Some(&pos) = seen.get(&entry.name) {
                        if acc[pos].last_modified.is_none() && entry.last_modified.is_some() {
                            acc[pos].last_modified = entry.last_modified;
                        }
                    } else {
                        seen.insert(entry.name.clone(), acc.len());
                        acc.push(entry);
                    }
                    (seen, acc)
                },
            )
            .1;

        // 5. ソート: ディレクトリ優先、その後名前順
        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let file = match File::open(archive_path) {
            Ok(f) => f,
            Err(_) => return false,
        };
        let mut archive = match ZipArchive::new(file) {
            Ok(a) => a,
            Err(_) => return false,
        };

        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());
        if path_str.is_empty() {
            return true;
        }

        let dir_path = if path_str.ends_with('/') {
            path_str.clone()
        } else {
            format!("{}/", path_str)
        };

        // ZipArchive::by_name() は zip クレートが CP437 で復号した名前に対する検索のため、
        // Shift-JIS 等の非 UTF-8 エントリには到達できない。
        // 全エントリを走査してデコード後の名前で完全一致 / ディレクトリ一致 / 暗黙的ディレクトリ
        // のいずれかに該当するか確認する。
        for i in 0..archive.len() {
            if let Ok(file) = archive.by_index(i) {
                let name =
                    zip_utils::decode_entry_name(file.name_raw(), file.name(), self.code_page);
                if name == path_str || name == dir_path || name.starts_with(&dir_path) {
                    return true;
                }
            }
        }

        false
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, u64::MAX)
    }

    /// ヘッダーの申告サイズは見ずに、実際に展開するバイト数を `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, AppError> {
        self.read_entry_limited(archive_path, entry_path, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_zip_provider_integration() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("test.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        // Use Stored (no compression) for simplicity and speed
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file
        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"Hello World").unwrap();

        // Add directory
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/inner.txt", options).unwrap();
        zip.write_all(b"Inner").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // list_entries
        let entries = provider
            .list_entries(&zip_path)
            .expect("Failed to list entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/"));

        // exists
        assert!(provider.exists(&zip_path, Path::new("hello.txt")));
        assert!(provider.exists(&zip_path, Path::new("folder")));
        assert!(provider.exists(&zip_path, Path::new("folder/inner.txt")));
        assert!(!provider.exists(&zip_path, Path::new("nonexistent")));

        // list_directory
        let root_dir_entries = provider
            .list_directory(&zip_path, Path::new(""))
            .expect("Failed to list root directory");
        assert!(root_dir_entries.iter().any(|e| e.name == "hello.txt"));
        assert!(root_dir_entries.iter().any(|e| e.name == "folder"));
        assert_eq!(root_dir_entries.len(), 2);

        let sub_dir_entries = provider
            .list_directory(&zip_path, Path::new("folder"))
            .expect("Failed to list sub directory");
        assert!(sub_dir_entries.iter().any(|e| e.name == "inner.txt"));
        assert_eq!(sub_dir_entries.len(), 1);

        // read_entry
        //
        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let content = provider
            .read_entry(&zip_path, Path::new("hello.txt"))
            .expect("Failed to read entry");
        assert_eq!(content, b"Hello World");

        let inner_content = provider
            .read_entry(&zip_path, Path::new("folder/inner.txt"))
            .expect("Failed to read inner entry");
        assert_eq!(inner_content, b"Inner");
    }

    /// `read_entry_bounded()` がエントリの末尾まで読んでいないことを、**読み取りの境界**で
    /// 検証する（#1091）。
    ///
    /// バイト数の比較だけでは「全量展開してから切り詰めた」実装と区別できない。そこで
    /// エントリデータの末尾 1 バイトを壊した ZIP を作る。`zip` クレートは EOF に達した時点で
    /// CRC を照合するので、**最後まで読む実装は必ず失敗する**。上限で手前で止まる実装だけが
    /// 成功し、しかも正しい先頭バイトを返す。
    #[test]
    fn bounded_read_stops_before_the_end_of_the_entry() {
        use std::io::Write;
        use zip::write::FileOptions;

        const MARKER: &[u8] = b"NEXTFILER-BOUNDED-READ-MARKER";
        let mut content = MARKER.to_vec();
        content.extend(std::iter::repeat_n(b'z', 4096));

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("corrupt-tail.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        // Stored（無圧縮）にすると、エントリデータがファイル内にそのまま現れるので位置を特定できる。
        zip.start_file(
            "big.bin",
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(&content).unwrap();
        zip.finish().unwrap();

        // データ領域の末尾 1 バイトを反転させる（中央ディレクトリには名前しか無いので誤爆しない）。
        let mut raw = std::fs::read(&zip_path).unwrap();
        let data_start = raw
            .windows(MARKER.len())
            .position(|w| w == MARKER)
            .expect("stored entry data should appear verbatim");
        let last = data_start + content.len() - 1;
        raw[last] ^= 0xff;
        std::fs::write(&zip_path, &raw).unwrap();

        let provider = ZipArchiveProvider::default();

        assert!(
            provider
                .read_entry(&zip_path, Path::new("big.bin"))
                .is_err(),
            "末尾まで読む実装は CRC 照合で失敗するはず（テストの前提の確認）"
        );

        let prefix = provider
            .read_entry_bounded(&zip_path, Path::new("big.bin"), MARKER.len() as u64)
            .expect("上限まで読むだけなら壊れた末尾に触れないので成功するはず");
        assert_eq!(prefix, MARKER);
    }

    /// 上限がエントリ全体より大きい場合は、単に全部返す（切り詰めない）。
    #[test]
    fn bounded_read_returns_whole_entry_when_under_the_limit() {
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("small.zip");
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("hello.txt", FileOptions::<()>::default())
            .unwrap();
        zip.write_all(b"Hello World").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();
        let bytes = provider
            .read_entry_bounded(&zip_path, Path::new("hello.txt"), 1024)
            .expect("Failed to read entry");
        assert_eq!(bytes, b"Hello World");
    }

    /// ZIP の MS-DOS 日時は現地時刻として解釈する（#1154）。
    ///
    /// CI は単一タイムゾーンでしか回らないため「UTC で何時か」ではなく、表示側と同じ
    /// `DateTime<Local>` へ戻したときに**入力と同じ壁時計**になることを検証する。
    #[test]
    fn list_reads_dos_timestamp_as_local_wall_clock() {
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("stamped.zip");
        let file = File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options = FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(zip::DateTime::from_date_and_time(2026, 7, 30, 18, 45, 0).unwrap());
        zip.start_file("folder/stamped.txt", options).unwrap();
        zip.write_all(b"stamped").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();

        let listed = provider
            .list_entries(&zip_path)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "folder/stamped.txt")
            .expect("エントリが見つからない");
        assert_eq!(
            local_wall_clock(listed.last_modified),
            "2026-07-30 18:45:00"
        );

        // list_directory は別経路で last_modified を組み立てるので、そちらも確認する
        let in_dir = provider
            .list_directory(&zip_path, Path::new("folder"))
            .expect("list_directory")
            .into_iter()
            .find(|e| e.name == "stamped.txt")
            .expect("エントリが見つからない");
        assert_eq!(
            local_wall_clock(in_dir.last_modified),
            "2026-07-30 18:45:00"
        );
    }

    /// `SystemTime` を表示側と同じ現地時刻の壁時計文字列へ戻す。
    fn local_wall_clock(t: Option<std::time::SystemTime>) -> String {
        let dt: chrono::DateTime<chrono::Local> = t.expect("更新日時が無い").into();
        dt.format("%Y-%m-%d %H:%M:%S").to_string()
    }

    #[test]
    fn test_zip_provider_implicit_directories() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file WITHOUT explicit directory entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("implicit.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file with path "a/b/c.txt" without adding "a/" or "a/b/"
        zip.start_file("a/b/c.txt", options).unwrap();
        zip.write_all(b"content").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // exists
        assert!(
            provider.exists(&zip_path, Path::new("a")),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider.exists(&zip_path, Path::new("a/b")),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider.exists(&zip_path, Path::new("a/b/c.txt")),
            "File 'a/b/c.txt' should exist"
        );

        // list_directory - root
        let root_entries = provider.list_directory(&zip_path, Path::new("")).unwrap();
        assert_eq!(root_entries.len(), 1);
        assert_eq!(root_entries[0].name, "a");
        assert!(root_entries[0].is_dir);

        // list_directory - a
        let a_entries = provider.list_directory(&zip_path, Path::new("a")).unwrap();
        assert_eq!(a_entries.len(), 1);
        assert_eq!(a_entries[0].name, "b");
        assert!(a_entries[0].is_dir);

        // list_directory - a/b
        let ab_entries = provider
            .list_directory(&zip_path, Path::new("a/b"))
            .unwrap();
        assert_eq!(ab_entries.len(), 1);
        assert_eq!(ab_entries[0].name, "c.txt");
        assert!(!ab_entries[0].is_dir);
    }

    #[test]
    fn test_zip_provider_macosx_filtering() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file with __MACOSX entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("macosx.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Regular entries
        zip.start_file("readme.txt", options).unwrap();
        zip.write_all(b"hello").unwrap();
        zip.add_directory("data/", options).unwrap();
        zip.start_file("data/config.json", options).unwrap();
        zip.write_all(b"{}").unwrap();

        // __MACOSX entries
        zip.add_directory("__MACOSX/", options).unwrap();
        zip.start_file("__MACOSX/._readme.txt", options).unwrap();
        zip.write_all(b"metadata").unwrap();
        zip.add_directory("__MACOSX/data/", options).unwrap();
        zip.start_file("__MACOSX/data/._config.json", options)
            .unwrap();
        zip.write_all(b"metadata").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider::default();

        // 1. list_entries should not contain __MACOSX
        let all_entries = provider.list_entries(&zip_path).unwrap();
        for entry in &all_entries {
            assert!(
                !entry.path.starts_with("__MACOSX/") && entry.path != "__MACOSX",
                "list_entries should filter out __MACOSX: {}",
                entry.path
            );
        }
        assert!(all_entries.iter().any(|e| e.path == "readme.txt"));
        assert!(all_entries.iter().any(|e| e.path == "data/"));

        // 2. list_directory (root) should not contain __MACOSX
        let root_entries = provider.list_directory(&zip_path, Path::new("")).unwrap();
        for entry in &root_entries {
            assert!(
                entry.name != "__MACOSX",
                "list_directory (root) should filter out __MACOSX"
            );
        }
        assert_eq!(root_entries.len(), 2); // readme.txt, data
        assert!(root_entries.iter().any(|e| e.name == "readme.txt"));
        assert!(root_entries.iter().any(|e| e.name == "data"));
    }

    /// 標準的な CRC-32 (ISO 3309 / ITU-T V.42 / 多項式 0xEDB88320) を計算する。
    /// テストで生のバイナリ ZIP を組み立てるために使用する。
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFFFFFF;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                let mask = 0u32.wrapping_sub(crc & 1);
                crc = (crc >> 1) ^ (0xEDB88320 & mask);
            }
        }
        !crc
    }

    /// UTF-8 フラグ (汎用ビット 11) を立てずに、Stored 圧縮で ZIP バイナリを組み立てる。
    /// `zip` クレートの書き込み API は UTF-8 フラグを自動で立ててしまうため、
    /// 非 UTF-8 ファイル名の検証には生のバイナリを構築する必要がある。
    fn build_legacy_zip(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        // (lfh_offset, crc, size, name)
        let mut cd_records: Vec<(u32, u32, u32, &[u8])> = Vec::new();

        for &(name, content) in entries {
            let lfh_offset = data.len() as u32;
            let crc = crc32(content);
            let size = content.len() as u32;

            // Local File Header
            data.extend_from_slice(&0x04034b50u32.to_le_bytes()); // signature
            data.extend_from_slice(&0x0014u16.to_le_bytes()); // version needed (2.0)
            data.extend_from_slice(&0x0000u16.to_le_bytes()); // gp bit flag (UTF-8 OFF)
            data.extend_from_slice(&0x0000u16.to_le_bytes()); // compression Stored
            data.extend_from_slice(&0x0000u16.to_le_bytes()); // mod time
            data.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date (1980-01-01)
            data.extend_from_slice(&crc.to_le_bytes());
            data.extend_from_slice(&size.to_le_bytes()); // compressed size
            data.extend_from_slice(&size.to_le_bytes()); // uncompressed size
            data.extend_from_slice(&(name.len() as u16).to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes()); // extra length
            data.extend_from_slice(name);
            data.extend_from_slice(content);

            cd_records.push((lfh_offset, crc, size, name));
        }

        let cd_offset = data.len() as u32;

        for &(lfh_offset, crc, size, name) in &cd_records {
            // Central Directory File Header
            data.extend_from_slice(&0x02014b50u32.to_le_bytes()); // signature
            data.extend_from_slice(&0x0014u16.to_le_bytes()); // version made by
            data.extend_from_slice(&0x0014u16.to_le_bytes()); // version needed
            data.extend_from_slice(&0x0000u16.to_le_bytes()); // gp bit flag (UTF-8 OFF)
            data.extend_from_slice(&0x0000u16.to_le_bytes()); // compression Stored
            data.extend_from_slice(&0x0000u16.to_le_bytes()); // mod time
            data.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
            data.extend_from_slice(&crc.to_le_bytes());
            data.extend_from_slice(&size.to_le_bytes());
            data.extend_from_slice(&size.to_le_bytes());
            data.extend_from_slice(&(name.len() as u16).to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes()); // extra length
            data.extend_from_slice(&0u16.to_le_bytes()); // comment length
            data.extend_from_slice(&0u16.to_le_bytes()); // disk number
            data.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            data.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            data.extend_from_slice(&lfh_offset.to_le_bytes());
            data.extend_from_slice(name);
        }

        let cd_size = data.len() as u32 - cd_offset;
        let n_records = cd_records.len() as u16;

        // End of Central Directory Record
        data.extend_from_slice(&0x06054b50u32.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes()); // this disk
        data.extend_from_slice(&0u16.to_le_bytes()); // disk where CD starts
        data.extend_from_slice(&n_records.to_le_bytes()); // CD records on this disk
        data.extend_from_slice(&n_records.to_le_bytes()); // total CD records
        data.extend_from_slice(&cd_size.to_le_bytes());
        data.extend_from_slice(&cd_offset.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes()); // comment length

        data
    }

    #[test]
    fn test_zip_provider_utf8_flag_japanese_filename() {
        // zip クレートは非 ASCII ファイル名で UTF-8 フラグを自動で立てる。
        // この場合は name_raw() が UTF-8 バイト列を返すため、ロケールに関わらず正しく復号できる。
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("utf8.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        zip.start_file("日本語.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();

        let entries = provider.list_entries(&zip_path).unwrap();
        assert!(
            entries.iter().any(|e| e.name == "日本語.txt"),
            "UTF-8 フラグ付きの日本語ファイル名が復号されること: got {:?}",
            entries.iter().map(|e| &e.name).collect::<Vec<_>>()
        );

        let root = provider.list_directory(&zip_path, Path::new("")).unwrap();
        assert!(root.iter().any(|e| e.name == "日本語.txt"));

        assert!(provider.exists(&zip_path, Path::new("日本語.txt")));
    }

    #[test]
    fn test_zip_provider_cp932_encoded_filename() {
        // UTF-8 フラグなしで CP932 (Shift-JIS) でエンコードされた "日本語.txt" の固定バイト列を
        // 含む ZIP を組み立て、CP932 設定の ZipArchiveProvider が UTF-8 文字列に復号することを
        // 確認する (実行環境のロケールに依存しない)。
        use std::fs;

        // 日(0x93 0xFA) 本(0x96 0x7B) 語(0x8C 0xEA) .txt
        let cp932_name: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        #[allow(invalid_from_utf8)]
        let cp932_is_invalid_utf8 = std::str::from_utf8(cp932_name).is_err();
        assert!(
            cp932_is_invalid_utf8,
            "前提: CP932 バイト列は UTF-8 として無効"
        );

        let content: &[u8] = b"hello";
        let zip_bytes = build_legacy_zip(&[(cp932_name, content)]);

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp932.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();

        let provider = ZipArchiveProvider::new(932);

        // list_entries
        let entries = provider
            .list_entries(&zip_path)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "日本語.txt");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].size, content.len() as u64);

        // list_directory (root)
        let root = provider
            .list_directory(&zip_path, Path::new(""))
            .expect("list_directory failed");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "日本語.txt");

        // exists / read_entry も復号後の名前で動作する
        assert!(provider.exists(&zip_path, Path::new("日本語.txt")));
        assert!(!provider.exists(&zip_path, Path::new("nonexistent.txt")));

        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let read = provider
            .read_entry(&zip_path, Path::new("日本語.txt"))
            .expect("read_entry failed");
        assert_eq!(read, content);
    }

    #[test]
    fn test_zip_provider_cp437_box_drawing_filename() {
        // UTF-8 フラグなしで CP437 でエンコードされた罫線文字 0xB3 = '│' を含むファイル名の
        // 旧来の DOS-era ZIP を CP437 設定の Provider が復号できることを確認する。
        use std::fs;

        // 罫線文字 '│' (CP437 0xB3) + ".txt"
        let cp437_name: &[u8] = b"\xb3.txt";
        #[allow(invalid_from_utf8)]
        let cp437_is_invalid_utf8 = std::str::from_utf8(cp437_name).is_err();
        assert!(
            cp437_is_invalid_utf8,
            "前提: CP437 0xB3 は UTF-8 として無効"
        );

        let zip_bytes = build_legacy_zip(&[(cp437_name, b"hi")]);

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("cp437.zip");
        fs::write(&zip_path, &zip_bytes).unwrap();

        let provider = ZipArchiveProvider::new(437);

        let entries = provider
            .list_entries(&zip_path)
            .expect("list_entries failed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "│.txt");

        assert!(provider.exists(&zip_path, Path::new("│.txt")));
    }

    #[test]
    fn test_zip_provider_last_modified_in_list_directory() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("dated.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        zip.add_directory("subdir/", options).unwrap();
        zip.start_file("subdir/file.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.start_file("root.txt", options).unwrap();
        zip.write_all(b"root").unwrap();

        zip.finish().unwrap();

        let provider = ZipArchiveProvider::default();
        let entries = provider
            .list_directory(&zip_path, Path::new(""))
            .expect("list_directory failed");

        let dir_entry = entries.iter().find(|e| e.name == "subdir").unwrap();
        assert!(
            dir_entry.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file_entry = entries.iter().find(|e| e.name == "root.txt").unwrap();
        assert!(
            file_entry.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }
}
