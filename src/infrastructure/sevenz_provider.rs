use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use sevenz_rust2::{ArchiveReader, Password};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

#[derive(Default)]
pub struct SevenZArchiveProvider;

fn normalize_path(name: &str) -> String {
    name.replace('\\', "/")
}

impl ArchiveProvider for SevenZArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["7z"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let reader = ArchiveReader::open(archive_path, Password::empty())
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let entries = reader
            .archive()
            .files
            .iter()
            .map(|e| {
                let path = normalize_path(e.name());
                let last_modified = if e.has_last_modified_date {
                    Some(SystemTime::from(e.last_modified_date()))
                } else {
                    None
                };
                ArchiveEntry {
                    name: path.clone(),
                    path,
                    is_dir: e.is_directory(),
                    size: e.size(),
                    compressed_size: e.compressed_size,
                    last_modified,
                }
            })
            .collect();

        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let reader = ArchiveReader::open(archive_path, Password::empty())
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let target_dir = normalize_path(&internal_path.to_string_lossy());
        let target_dir = target_dir.trim_end_matches('/').to_string();
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let raw_entries: Vec<(String, bool, u64, u64, Option<SystemTime>)> = reader
            .archive()
            .files
            .iter()
            .filter_map(|e| {
                let path = normalize_path(e.name());
                let path = path.trim_end_matches('/').to_string();
                if path.is_empty() {
                    return None;
                }
                if !target_prefix.is_empty() && !path.starts_with(&target_prefix) {
                    return None;
                }
                let last_modified = if e.has_last_modified_date {
                    Some(SystemTime::from(e.last_modified_date()))
                } else {
                    None
                };
                Some((
                    path,
                    e.is_directory(),
                    e.size(),
                    e.compressed_size,
                    last_modified,
                ))
            })
            .collect();

        let mut entries = raw_entries
            .into_iter()
            .filter_map(
                |(full_path, is_dir_entry, size, compressed_size, last_modified)| {
                    let relative_path = &full_path[target_prefix.len()..];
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
                            path: full_path,
                            is_dir: is_dir_entry,
                            size,
                            compressed_size,
                            last_modified,
                        })
                    }
                },
            )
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

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let reader = match ArchiveReader::open(archive_path, Password::empty()) {
            Ok(r) => r,
            Err(_) => return false,
        };

        let path_str = normalize_path(&entry_path.to_string_lossy());
        let path_str = path_str.trim_end_matches('/').to_string();

        if path_str.is_empty() {
            return true;
        }

        let dir_prefix = format!("{}/", path_str);

        reader.archive().files.iter().any(|e| {
            let name = normalize_path(e.name());
            let name_trimmed = name.trim_end_matches('/');
            name_trimmed == path_str || name.starts_with(&dir_prefix)
        })
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        let mut reader = ArchiveReader::open(archive_path, Password::empty())
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let path_str = normalize_path(&entry_path.to_string_lossy());
        let original_name = find_original_name(&reader, &path_str)?;

        reader
            .read_file(&original_name)
            .map_err(|e| AppError::ArchiveError(e.to_string()))
    }

    /// エントリを 1 件ずつ復号ストリームとして受け取り、対象の先頭 `limit` バイトを取ったら
    /// そこで打ち切る（#1091）。
    ///
    /// `read_file()` は使えない。ヘッダー申告の `size` で `Vec::with_capacity` してから読むため
    /// 嘘のサイズで巨大な確保を起こせるうえ、ソリッドアーカイブでは**先行エントリを 1 件ずつ
    /// 丸ごとメモリへ**展開してから捨てる実装になっている。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, AppError> {
        let mut reader = ArchiveReader::open(archive_path, Password::empty())
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let path_str = normalize_path(&entry_path.to_string_lossy());
        let original_name = find_original_name(&reader, &path_str)?;
        // ソリッド（1 ブロックに複数エントリ）では、ブロックの復号ストリームが全エントリで
        // 共有されるため、対象へ着くまで先行エントリを読み飛ばさないと位置がずれる。
        // 読み飛ばしは `sink` へ捨てるのでメモリには載らない。非ソリッドは 1 ブロック
        // 1 エントリが保証される（クレートが `num_unpack_sub_streams > 1` で判定）ので不要。
        let is_solid = reader.archive().is_solid;

        let mut found: Option<Vec<u8>> = None;
        reader
            .for_each_entries(
                &mut |entry: &sevenz_rust2::ArchiveEntry, entry_reader: &mut dyn Read| {
                    if found.is_some() {
                        // 見つけた後も残りブロックについて呼ばれる（クレート側が打ち切りの
                        // 戻り値をブロック境界で捨てるため）。何も読まずに抜ける。
                        return Ok(false);
                    }
                    if entry.name == original_name {
                        let mut buffer = Vec::new();
                        entry_reader.take(limit).read_to_end(&mut buffer)?;
                        found = Some(buffer);
                        return Ok(false);
                    }
                    if is_solid {
                        std::io::copy(entry_reader, &mut std::io::sink())?;
                    }
                    Ok(true)
                },
            )
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        found.ok_or_else(|| AppError::ArchiveError(format!("Entry not found: {path_str}")))
    }
}

/// 正規化後の `path_str` に一致するエントリの**元の名前**を返す。
///
/// `ArchiveReader` の索引は `entry.name` そのままで引かれるため、正規化形とは別に元の名前が要る。
fn find_original_name(reader: &ArchiveReader<File>, path_str: &str) -> Result<String, AppError> {
    reader
        .archive()
        .files
        .iter()
        .find(|e| normalize_path(e.name()) == path_str)
        .map(|e| e.name().to_string())
        .ok_or_else(|| AppError::ArchiveError(format!("Entry not found: {path_str}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::{ArchiveEntry as SzEntry, ArchiveWriter};
    use std::io::Cursor;

    fn make_test_7z(archive_path: &Path) {
        let mut writer = ArchiveWriter::create(archive_path).expect("create writer");

        writer
            .push_archive_entry(
                SzEntry::new_file("hello.txt"),
                Some(Cursor::new(b"Hello World".to_vec())),
            )
            .expect("push hello.txt");

        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(SzEntry::new_directory("folder"), None)
            .expect("push folder/");

        writer
            .push_archive_entry(
                SzEntry::new_file("folder/inner.txt"),
                Some(Cursor::new(b"Inner".to_vec())),
            )
            .expect("push folder/inner.txt");

        writer.finish().expect("finish");
    }

    /// **ソリッド**アーカイブ（1 ブロックに複数エントリ）でも 2 番目のエントリを正しく
    /// 取り出せる（#1091）。
    ///
    /// ソリッドではブロックの復号ストリームが全エントリで共有されるため、先行エントリを
    /// 読み飛ばさないと 2 番目の読み取り位置がずれ、**エラーにならず違うバイトが返る**。
    /// 非ソリッド（`push_archive_entry` = 1 エントリ 1 ブロック）のテストではこの経路を
    /// 通らないので、`push_archive_entries` で明示的にソリッドを作る。
    #[test]
    fn bounded_read_returns_only_the_prefix_in_solid_archive() {
        use sevenz_rust2::SourceReader;

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("solid.7z");

        let first: Vec<u8> = std::iter::repeat_n(b'a', 4096).collect();
        let second: Vec<u8> = std::iter::repeat_n(b'b', 4096).collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entries(
                vec![
                    SzEntry::new_file("first.bin"),
                    SzEntry::new_file("second.bin"),
                ],
                vec![
                    SourceReader::new(Cursor::new(first.clone())),
                    SourceReader::new(Cursor::new(second.clone())),
                ],
            )
            .expect("push solid entries");
        writer.finish().expect("finish");

        // 前提の確認: 実際にソリッドとして書けていること（そうでないと読み飛ばし経路を通らない）。
        assert!(
            ArchiveReader::open(&archive_path, Password::empty())
                .expect("open")
                .archive()
                .is_solid,
            "テストの前提: ソリッドアーカイブであること"
        );

        let provider = SevenZArchiveProvider;
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("second.bin"), 64)
                .expect("read second.bin"),
            &second[..64]
        );
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new("first.bin"), 1 << 20)
                .expect("read first.bin"),
            first
        );
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ返す。**2 番目以降のエントリ**でも
    /// 正しく取り出せること（`for_each_entries` で先行エントリを読み飛ばす経路）を確認する
    /// （#1091）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("prefix.7z");

        let first: Vec<u8> = std::iter::repeat_n(b'a', 4096).collect();
        let second: Vec<u8> = std::iter::repeat_n(b'b', 4096).collect();
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entry(
                SzEntry::new_file("first.bin"),
                Some(Cursor::new(first.clone())),
            )
            .expect("push first.bin");
        writer
            .push_archive_entry(
                SzEntry::new_file("second.bin"),
                Some(Cursor::new(second.clone())),
            )
            .expect("push second.bin");
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider;

        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new("second.bin"), 64)
            .expect("read second.bin");
        assert_eq!(prefix, &second[..64]);

        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("first.bin"), 1 << 20)
            .expect("read first.bin");
        assert_eq!(whole, first);
    }

    #[test]
    fn test_sevenz_provider_integration() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.7z");
        make_test_7z(&archive_path);

        let provider = SevenZArchiveProvider;

        // list_entries
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));

        // exists
        assert!(provider.exists(&archive_path, Path::new("hello.txt")));
        assert!(provider.exists(&archive_path, Path::new("folder")));
        assert!(provider.exists(&archive_path, Path::new("folder/inner.txt")));
        assert!(!provider.exists(&archive_path, Path::new("nonexistent")));

        // list_directory (root)
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .expect("list root");
        assert!(root.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(root.iter().any(|e| e.name == "folder" && e.is_dir));
        assert_eq!(root.len(), 2);

        // list_directory (subfolder)
        let sub = provider
            .list_directory(&archive_path, Path::new("folder"))
            .expect("list folder");
        assert!(sub.iter().any(|e| e.name == "inner.txt" && !e.is_dir));
        assert_eq!(sub.len(), 1);

        // read_entry
        //
        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let content = provider
            .read_entry(&archive_path, Path::new("hello.txt"))
            .expect("read hello.txt");
        assert_eq!(content, b"Hello World");

        let inner = provider
            .read_entry(&archive_path, Path::new("folder/inner.txt"))
            .expect("read folder/inner.txt");
        assert_eq!(inner, b"Inner");
    }

    #[test]
    fn test_sevenz_provider_implicit_directories() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.7z");

        // Archive without explicit directory entries
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");
        writer
            .push_archive_entry(
                SzEntry::new_file("a/b/c.txt"),
                Some(Cursor::new(b"content".to_vec())),
            )
            .expect("push a/b/c.txt");
        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider;

        // exists
        assert!(
            provider.exists(&archive_path, Path::new("a")),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider.exists(&archive_path, Path::new("a/b")),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider.exists(&archive_path, Path::new("a/b/c.txt")),
            "File 'a/b/c.txt' should exist"
        );

        // list_directory - root
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        // list_directory - a
        let a = provider
            .list_directory(&archive_path, Path::new("a"))
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        // list_directory - a/b
        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"))
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    #[test]
    fn test_sevenz_provider_last_modified_in_list_directory() {
        use sevenz_rust2::NtTime;
        use std::time::{Duration, SystemTime};

        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("dated.7z");
        let mut writer = ArchiveWriter::create(&archive_path).expect("create writer");

        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let nt = NtTime::try_from(mtime).unwrap();

        // ファイルを先に追加 → list_directory が暗黙ディレクトリ (last_modified: None) を生成
        let mut file_entry = SzEntry::new_file("subdir/file.txt");
        file_entry.has_last_modified_date = true;
        file_entry.last_modified_date = nt;
        writer
            .push_archive_entry(file_entry, Some(Cursor::new(b"content".to_vec())))
            .expect("push subdir/file.txt");

        // 明示的ディレクトリをファイルの後に追加 (順序依存バグの再現)
        let mut dir_entry = SzEntry::new_directory("subdir");
        dir_entry.has_last_modified_date = true;
        dir_entry.last_modified_date = nt;
        writer
            .push_archive_entry::<Cursor<Vec<u8>>>(dir_entry, None)
            .expect("push subdir/");

        let mut root_entry = SzEntry::new_file("root.txt");
        root_entry.has_last_modified_date = true;
        root_entry.last_modified_date = nt;
        writer
            .push_archive_entry(root_entry, Some(Cursor::new(b"root".to_vec())))
            .expect("push root.txt");

        writer.finish().expect("finish");

        let provider = SevenZArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new(""))
            .expect("list_directory failed");

        let dir = entries.iter().find(|e| e.name == "subdir").unwrap();
        assert!(
            dir.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file = entries.iter().find(|e| e.name == "root.txt").unwrap();
        assert!(
            file.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }
}
