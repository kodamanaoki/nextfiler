use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::ArchiveSource;
use crate::infrastructure::transfer_utils::check_cancellation;
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};
use xz2::read::XzDecoder;

/// `open_tar` が返す書庫の読み口。復号器の種類は拡張子で決まるので箱に入れる。
type TarReader<'a> = Box<dyn Read + 'a>;

#[derive(Default)]
pub struct TarArchiveProvider;

fn normalize_path(name: &str) -> String {
    name.replace('\\', "/").trim_end_matches('/').to_string()
}

fn ext_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_lowercase();
    for ext in ["tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.lz4"] {
        if name.ends_with(&format!(".{ext}")) {
            return Some(ext.to_string());
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
}

fn open_tar<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<tar::Archive<TarReader<'a>>, AppError> {
    let ext = ext_of(archive_path)
        .ok_or_else(|| AppError::ArchiveError("Unknown archive extension".to_string().into()))?;
    let file = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    let reader: TarReader<'a> = match ext.as_str() {
        "tar" => Box::new(file),
        "tar.gz" | "tgz" => Box::new(GzDecoder::new(file)),
        "tar.bz2" | "tbz2" => Box::new(BzDecoder::new(file)),
        "tar.xz" | "txz" => Box::new(XzDecoder::new(file)),
        "tar.zst" => Box::new(zstd::Decoder::new(file).map_err(AppError::Io)?),
        "tar.lz4" | "tlz4" => Box::new(lz4_flex::frame::FrameDecoder::new(file)),
        _ => {
            return Err(AppError::ArchiveError(
                format!("Unsupported extension: {ext}").into(),
            ));
        }
    };
    Ok(tar::Archive::new(reader))
}

// 以下の `*_in` は `open_tar` が返した書庫のエントリを順に回す実体で、**エントリ境界ごとに
// `cancel` を見る**（#2109）。tar は逐次形式で、次のエントリへ進むには前のエントリの本文を
// 読み飛ばす（＝外側の復号器を通す）ので、一覧だけでもストリーム全体を読み切る。読み口
// （`ArchiveSource`）に渡したトークンは一過性エラーからの再開待ちにしか効かず、読み口が
// 失敗しない限りキャンセルは届かない——NAS 上の数 GB の tar は、ここで見ないと一覧が
// 終わるまで止められない。
//
// 開く処理と分けてあるのは、読み口を差し替えたテストから呼ぶため（cab の `entries_from` と
// 同じ形）。粒度はエントリ 1 件で、巨大な 1 件の本文を読み飛ばしている途中では止まらない。

/// `list_entries` の実体。
fn list_entries_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let mut entries = Vec::new();

    for entry in archive
        .entries()
        .map_err(|e| AppError::ArchiveError(e.to_string().into()))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
        let path = entry
            .path()
            .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
        let name = normalize_path(&path.to_string_lossy());
        if name.is_empty() {
            continue;
        }
        let is_dir = entry.header().entry_type().is_dir();
        let size = entry.header().size().unwrap_or(0);
        let last_modified = entry
            .header()
            .mtime()
            .ok()
            .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));

        entries.push(ArchiveEntry {
            name: name.clone(),
            path: name,
            is_dir,
            size,
            compressed_size: 0, // tar は全体圧縮のためエントリ単位の圧縮サイズなし
            last_modified,
        });
    }
    // 最終エントリの本文を読み飛ばしている間に立ったトークンは、次の `next()` が `None` を
    // 返すのでループ本体では見られない。ここで見ないと取り消した一覧が `Ok` で成功扱いになる
    // （合流点は `Err` しか畳まない。PR#2110 レビュー P2）。
    check_cancellation(cancel)?;

    Ok(entries)
}

/// `list_directory` の実体。
fn list_directory_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    internal_path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let target_dir = normalize_path(&internal_path.to_string_lossy());
    let target_prefix = if target_dir.is_empty() {
        String::new()
    } else {
        format!("{}/", target_dir)
    };

    let mut raw_entries: Vec<(String, bool, u64, Option<SystemTime>)> = Vec::new();
    for entry in archive
        .entries()
        .map_err(|e| AppError::ArchiveError(e.to_string().into()))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
        let path = entry
            .path()
            .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
        let name = normalize_path(&path.to_string_lossy());
        if name.is_empty() {
            continue;
        }
        if !target_prefix.is_empty() && !name.starts_with(&target_prefix) {
            continue;
        }
        let is_dir = entry.header().entry_type().is_dir();
        let size = entry.header().size().unwrap_or(0);
        let last_modified = entry
            .header()
            .mtime()
            .ok()
            .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        raw_entries.push((name, is_dir, size, last_modified));
    }
    // `list_entries_in` と同じ——最終本文の読み飛ばし中に立ったトークンを後処理の前に見る。
    check_cancellation(cancel)?;

    let mut entries = raw_entries
        .into_iter()
        .filter_map(|(full_path, is_dir_entry, size, last_modified)| {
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
                    compressed_size: 0,
                    last_modified,
                })
            }
        })
        .fold(
            (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
            |(mut seen, mut acc), entry| {
                if let Some(&pos) = seen.get(&entry.name) {
                    // 暗黙ディレクトリが先に登録された場合、明示エントリの日時で補完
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

/// `exists` の実体。止められたら「無い」と答える（`bool` に失敗の型が無いため）。
fn exists_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    entry_path: &Path,
    cancel: Option<&AtomicBool>,
) -> bool {
    let path_str = normalize_path(&entry_path.to_string_lossy());
    if path_str.is_empty() {
        return true;
    }

    let dir_prefix = format!("{}/", path_str);

    let Ok(entries_iter) = archive.entries() else {
        return false;
    };
    for entry in entries_iter {
        if check_cancellation(cancel).is_err() {
            return false;
        }
        let Ok(entry) = entry else { continue };
        let Ok(entry_path) = entry.path() else {
            continue;
        };
        let name = normalize_path(&entry_path.to_string_lossy());
        if name == path_str || name.starts_with(&dir_prefix) {
            return true;
        }
    }

    false
}

/// `read_entry` / `read_entry_bounded` の実体。エントリ内容を先頭 `limit` バイトまで読む。
fn read_entry_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    entry_path: &Path,
    limit: u64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let path_str = normalize_path(&entry_path.to_string_lossy());

    for entry in archive
        .entries()
        .map_err(|e| AppError::ArchiveError(e.to_string().into()))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
        let name = {
            let p = entry
                .path()
                .map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
            normalize_path(&p.to_string_lossy())
        };
        if name == path_str {
            return read_prefix(entry, limit);
        }
    }
    // 見つからずに末尾まで来た場合も、最終本文の読み飛ばし中に立ったトークンを「無い」より先に
    // 見る（止めたのに "Entry not found" が出ないように）。
    check_cancellation(cancel)?;

    Err(AppError::ArchiveError(
        format!("Entry not found: {path_str}").into(),
    ))
}

impl ArchiveProvider for TarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &[
            "tar", "tar.gz", "tgz", "tar.bz2", "tbz2", "tar.xz", "txz", "tar.zst", "tar.lz4",
            "tlz4",
        ]
    }

    // デフォルト実装は path.extension() で単一拡張子しか見ないため複合拡張子用にオーバーライド
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let file_name = file_name.to_lowercase();
        self.supported_extensions()
            .iter()
            .any(|ext| file_name.ends_with(&format!(".{ext}")))
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let mut archive = open_tar(archive_path, cancel)?;
        list_entries_in(&mut archive, cancel)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let mut archive = open_tar(archive_path, cancel)?;
        list_directory_in(&mut archive, internal_path, cancel)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path, cancel: Option<&AtomicBool>) -> bool {
        let mut archive = match open_tar(archive_path, cancel) {
            Ok(a) => a,
            Err(_) => return false,
        };
        exists_in(&mut archive, entry_path, cancel)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let mut archive = open_tar(archive_path, cancel)?;
        read_entry_in(&mut archive, entry_path, u64::MAX, cancel)
    }

    /// tar ヘッダーの申告サイズは見ずに、展開するバイト数そのものを `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let mut archive = open_tar(archive_path, cancel)?;
        read_entry_in(&mut archive, entry_path, limit, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs::File;
    use std::io::Write;
    use std::rc::Rc;
    use std::sync::atomic::Ordering;

    const TEST_MTIME: u64 = 1_700_000_000;

    fn make_raw_tar() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        let data = b"Hello World";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(TEST_MTIME);
        header.set_cksum();
        builder
            .append_data(&mut header, "hello.txt", &data[..])
            .unwrap();

        let mut dir_header = tar::Header::new_gnu();
        dir_header.set_entry_type(tar::EntryType::Directory);
        dir_header.set_size(0);
        dir_header.set_mode(0o755);
        dir_header.set_cksum();
        builder
            .append_data(&mut dir_header, "folder/", std::io::empty())
            .unwrap();

        let inner_data = b"Inner";
        let mut inner_header = tar::Header::new_gnu();
        inner_header.set_size(inner_data.len() as u64);
        inner_header.set_mode(0o644);
        inner_header.set_mtime(TEST_MTIME);
        inner_header.set_cksum();
        builder
            .append_data(&mut inner_header, "folder/inner.txt", &inner_data[..])
            .unwrap();

        builder.into_inner().unwrap()
    }

    fn make_raw_tar_implicit_dirs() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        let data = b"content";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "a/b/c.txt", &data[..])
            .unwrap();

        builder.into_inner().unwrap()
    }

    fn create_tar_gz(path: &Path, raw_tar: &[u8]) {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = GzEncoder::new(file, Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_bz2(path: &Path, raw_tar: &[u8]) {
        use bzip2::Compression;
        use bzip2::write::BzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = BzEncoder::new(file, Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_xz(path: &Path, raw_tar: &[u8]) {
        use xz2::write::XzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = XzEncoder::new(file, 6);
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_zst(path: &Path, raw_tar: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = zstd::Encoder::new(file, 0).unwrap();
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_lz4(path: &Path, raw_tar: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = lz4_flex::frame::FrameEncoder::new(file);
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn write_plain_tar(path: &Path, raw_tar: &[u8]) {
        std::fs::write(path, raw_tar).unwrap();
    }

    /// tar のバイト列をコンテナ形式へ包んで書き出す関数。
    type ContainerWriter = fn(&Path, &[u8]);

    /// `open_tar` が受け付けるコンテナ形式の一覧（拡張子 × エンコーダ）。
    ///
    /// tar 本体の走査ロジックは形式によらず共通で、違うのは外側の伸長器だけ。したがって
    /// どの形式でも同じ木構造が見えることが契約であり、`assert_tar_container` の検証内容も
    /// 形式によらず同一でよい。`open_tar` の分岐を増やしたらここへ 1 行足す。
    const CONTAINER_FORMATS: &[(&str, ContainerWriter)] = &[
        ("test.tar", write_plain_tar),
        ("test.tar.gz", create_tar_gz),
        ("test.tgz", create_tar_gz),
        ("test.tar.bz2", create_tar_bz2),
        ("test.tbz2", create_tar_bz2),
        ("test.tar.xz", create_tar_xz),
        ("test.txz", create_tar_xz),
        ("test.tar.zst", create_tar_zst),
        ("test.tar.lz4", create_tar_lz4),
        ("test.tlz4", create_tar_lz4),
    ];

    /// 1 つのコンテナ形式について、`make_raw_tar()` の木構造が一通り見えることを検証する。
    ///
    /// `label` はファイル名（＝形式）。どの形式で落ちたかが分かるよう全 assert に添える。
    fn assert_tar_container(archive_path: &Path, label: &str) {
        use std::time::{Duration, UNIX_EPOCH};
        let provider = TarArchiveProvider;
        let expected_mtime = UNIX_EPOCH + Duration::from_secs(TEST_MTIME);

        assert!(
            provider.supports(archive_path),
            "{label}: この拡張子を担当すべき"
        );

        // list_entries: フルパスでのフラットな列挙
        let entries = provider
            .list_entries(archive_path, None)
            .unwrap_or_else(|e| panic!("{label}: list_entries が失敗した: {e}"));
        assert!(
            entries.iter().any(|e| e.name == "hello.txt" && !e.is_dir),
            "{label}: ルート直下のファイルが列挙されるべき"
        );
        assert!(
            entries.iter().any(|e| e.name == "folder" && e.is_dir),
            "{label}: 明示的なディレクトリエントリが列挙されるべき"
        );
        assert!(
            entries
                .iter()
                .any(|e| e.name == "folder/inner.txt" && !e.is_dir),
            "{label}: 下位のファイルはフルパスで列挙されるべき"
        );

        // exists
        assert!(
            provider.exists(archive_path, Path::new("hello.txt"), None),
            "{label}: exists(ファイル)"
        );
        assert!(
            provider.exists(archive_path, Path::new("folder"), None),
            "{label}: exists(ディレクトリ)"
        );
        assert!(
            provider.exists(archive_path, Path::new("folder/inner.txt"), None),
            "{label}: exists(下位のファイル)"
        );
        assert!(
            !provider.exists(archive_path, Path::new("nonexistent"), None),
            "{label}: 存在しない名前に true を返してはいけない"
        );

        // list_directory(ルート): 直下だけを名前で返す
        let root = provider
            .list_directory(archive_path, Path::new(""), None)
            .unwrap_or_else(|e| panic!("{label}: list_directory(ルート) が失敗した: {e}"));
        assert_eq!(root.len(), 2, "{label}: ルート直下は 2 エントリ");
        let hello = root
            .iter()
            .find(|e| e.name == "hello.txt")
            .unwrap_or_else(|| panic!("{label}: ルート直下に hello.txt が無い"));
        assert!(!hello.is_dir, "{label}: hello.txt はファイル");
        assert_eq!(
            hello.last_modified,
            Some(expected_mtime),
            "{label}: tar ヘッダーの mtime が届くべき"
        );
        assert!(
            root.iter().any(|e| e.name == "folder" && e.is_dir),
            "{label}: ルート直下に folder があるべき"
        );

        // list_directory(下位ディレクトリ)
        let sub = provider
            .list_directory(archive_path, Path::new("folder"), None)
            .unwrap_or_else(|e| panic!("{label}: list_directory(folder) が失敗した: {e}"));
        assert_eq!(sub.len(), 1, "{label}: folder 直下は 1 エントリ");
        let inner = sub
            .iter()
            .find(|e| e.name == "inner.txt")
            .unwrap_or_else(|| panic!("{label}: folder 直下に inner.txt が無い"));
        assert!(!inner.is_dir, "{label}: inner.txt はファイル");
        assert_eq!(
            inner.last_modified,
            Some(expected_mtime),
            "{label}: 下位ファイルにも mtime が届くべき"
        );

        // read_entry
        assert_eq!(
            provider
                .read_entry(archive_path, Path::new("hello.txt"), None)
                .unwrap_or_else(|e| panic!("{label}: read_entry(hello.txt) が失敗した: {e}")),
            b"Hello World",
            "{label}: ルート直下のファイルの内容"
        );
        assert_eq!(
            provider
                .read_entry(archive_path, Path::new("folder/inner.txt"), None)
                .unwrap_or_else(|e| panic!(
                    "{label}: read_entry(folder/inner.txt) が失敗した: {e}"
                )),
            b"Inner",
            "{label}: 下位のファイルの内容"
        );
        assert!(
            provider
                .read_entry(archive_path, Path::new("nonexistent"), None)
                .is_err(),
            "{label}: 存在しないエントリの読み取りはエラーにすべき"
        );
    }

    /// 全コンテナ形式が同じ木構造を見せる（#709）。
    ///
    /// 以前は形式ごとに個別のテストがあり、`*_extension` 系は `supports` とファイル 1 件の
    /// 存在しか見ていなかった。表駆動へ寄せたことで検証の深さが全形式で揃う。
    #[test]
    fn all_container_formats_expose_the_same_tree() {
        let temp_dir = tempfile::tempdir().unwrap();
        let raw_tar = make_raw_tar();

        for (file_name, write) in CONTAINER_FORMATS {
            let archive_path = temp_dir.path().join(file_name);
            write(&archive_path, &raw_tar);
            assert_tar_container(&archive_path, file_name);
        }
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ返す（#1091）。
    ///
    /// tar は非圧縮の連結だが、外側の gz/xz/zst 等の展開は上限で止まる。ここではエントリの
    /// 切り出しが上限どおりであることを確認する（境界そのものの検証は
    /// `gz_provider` / `zip_provider` の「末尾を壊した入力」テストが担う）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("prefix.tar.gz");

        let payload: Vec<u8> = std::iter::repeat_n(b'k', 8192).collect();
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.bin", &payload[..])
            .unwrap();
        create_tar_gz(&archive_path, &builder.into_inner().unwrap());

        let provider = TarArchiveProvider;
        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new("big.bin"), 100, None)
            .expect("Failed to read entry");
        assert_eq!(prefix, &payload[..100]);

        // 上限がエントリ全体より大きければ切り詰めない。
        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("big.bin"), 1 << 20, None)
            .expect("Failed to read entry");
        assert_eq!(whole, payload);
    }

    #[test]
    fn test_implicit_directories() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar_implicit_dirs());

        let provider = TarArchiveProvider;

        assert!(
            provider.exists(&archive_path, Path::new("a"), None),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider.exists(&archive_path, Path::new("a/b"), None),
            "Implicit dir 'a/b' should exist"
        );
        assert!(provider.exists(&archive_path, Path::new("a/b/c.txt"), None));

        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        let a = provider
            .list_directory(&archive_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    #[test]
    fn test_supports_compound_extensions() {
        let provider = TarArchiveProvider;

        assert!(provider.supports(Path::new("file.tar.gz")));
        assert!(provider.supports(Path::new("file.tgz")));
        assert!(provider.supports(Path::new("file.tar.bz2")));
        assert!(provider.supports(Path::new("file.tbz2")));
        assert!(provider.supports(Path::new("file.tar.xz")));
        assert!(provider.supports(Path::new("file.txz")));
        assert!(provider.supports(Path::new("file.tar.zst")));
        assert!(provider.supports(Path::new("file.tar.lz4")));
        assert!(provider.supports(Path::new("file.tlz4")));

        // Case-insensitive
        assert!(provider.supports(Path::new("file.TAR.GZ")));
        assert!(provider.supports(Path::new("file.TGZ")));
        assert!(provider.supports(Path::new("file.TAR.BZ2")));

        // Non-matching
        assert!(!provider.supports(Path::new("file.zip")));
        assert!(!provider.supports(Path::new("file.gz"))); // 単純な.gzはtar系ではない
        assert!(provider.supports(Path::new("file.tar")));
        assert!(!provider.supports(Path::new("file.txt")));
    }

    #[test]
    fn test_list_directory_implicit_dir_last_modified_is_none() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar_implicit_dirs());

        let provider = TarArchiveProvider;
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        // 暗黙ディレクトリはヘッダーを持たないため last_modified は None
        let dir_entry = root.iter().find(|e| e.name == "a" && e.is_dir).unwrap();
        assert_eq!(dir_entry.last_modified, None);
    }

    #[test]
    fn test_explicit_dir_after_file_gets_mtime() {
        use std::time::{Duration, UNIX_EPOCH};

        // file が dir エントリより先に来る tar を手動で構築
        let mut builder = tar::Builder::new(Vec::new());

        // 1. folder/inner.txt を先に追加
        let inner_data = b"Inner";
        let mut inner_header = tar::Header::new_gnu();
        inner_header.set_size(inner_data.len() as u64);
        inner_header.set_mode(0o644);
        inner_header.set_mtime(TEST_MTIME);
        inner_header.set_cksum();
        builder
            .append_data(&mut inner_header, "folder/inner.txt", &inner_data[..])
            .unwrap();

        // 2. 明示的な folder/ エントリを後から追加
        let mut dir_header = tar::Header::new_gnu();
        dir_header.set_entry_type(tar::EntryType::Directory);
        dir_header.set_size(0);
        dir_header.set_mode(0o755);
        dir_header.set_mtime(TEST_MTIME);
        dir_header.set_cksum();
        builder
            .append_data(&mut dir_header, "folder/", std::io::empty())
            .unwrap();

        let raw_tar = builder.into_inner().unwrap();
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.gz");
        create_tar_gz(&archive_path, &raw_tar);

        let provider = TarArchiveProvider;
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        let dir_entry = root
            .iter()
            .find(|e| e.name == "folder" && e.is_dir)
            .unwrap();
        assert_eq!(
            dir_entry.last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(TEST_MTIME)),
            "明示的ディレクトリエントリの日時が後から補完されるべき"
        );
    }

    // ---- エントリ境界のキャンセル（#2109） ----

    /// 1 エントリの本文の大きさ。512 の倍数にして末尾のパディングを無くし、バイト消費を
    /// ストライドの等式で書けるようにする。
    const STRIPE_BODY: u64 = 4096;
    /// 1 エントリが占めるバイト数（ヘッダー 512 + 本文）。
    const STRIPE: u64 = 512 + STRIPE_BODY;
    const STRIPE_COUNT: u64 = 8;

    /// `e0.bin`〜`e7.bin` の 8 件、各本文 4096 B の tar。GNU ヘッダー＋短名なので long-name の
    /// 付随エントリは出ず、k 件目のヘッダーは `k * STRIPE` に置かれる。
    fn make_striped_tar() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for k in 0..STRIPE_COUNT {
            let body: Vec<u8> = std::iter::repeat_n(k as u8, STRIPE_BODY as usize).collect();
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("e{k}.bin"), &body[..])
                .unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// 累計読み取りバイトが `at` 以上になった `read` の直後にトークンを立てる読み口。
    /// 累計は `consumed` で外から読める（tar が本文を読み飛ばした量＝どこまで進んだか）。
    struct CancelAtOffset<'t> {
        inner: std::io::Cursor<Vec<u8>>,
        token: &'t AtomicBool,
        at: u64,
        consumed: Rc<Cell<u64>>,
    }

    impl Read for CancelAtOffset<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.consumed.set(self.consumed.get() + n as u64);
            if self.consumed.get() >= self.at {
                self.token.store(true, Ordering::Relaxed);
            }
            Ok(n)
        }
    }

    /// `at` でトークンが立つ書庫と、その累計読み取り量の観測口。
    fn striped_archive<'t>(
        token: &'t AtomicBool,
        at: u64,
    ) -> (tar::Archive<TarReader<'t>>, Rc<Cell<u64>>) {
        let consumed = Rc::new(Cell::new(0u64));
        let reader = CancelAtOffset {
            inner: std::io::Cursor::new(make_striped_tar()),
            token,
            at,
            consumed: consumed.clone(),
        };
        (tar::Archive::new(Box::new(reader)), consumed)
    }

    /// 走査を伴う `Result` 型の 3 操作。`exists` は `bool` なので別に見る。
    type Walk =
        fn(&mut tar::Archive<TarReader<'_>>, Option<&AtomicBool>) -> Result<usize, AppError>;
    const WALKS: &[(&str, Walk)] = &[
        ("list_entries", |a, c| {
            list_entries_in(a, c).map(|v| v.len())
        }),
        ("list_directory", |a, c| {
            list_directory_in(a, Path::new(""), c).map(|v| v.len())
        }),
        ("read_entry", |a, c| {
            read_entry_in(a, Path::new("e7.bin"), u64::MAX, c).map(|v| v.len())
        }),
    ];

    /// e3 のヘッダーを読み切った時点（＝トークンが立つ位置）。ここで止まれば e3 の本文は
    /// 読まれず、e4 のヘッダーへも進まない。
    const CANCEL_AT: u64 = 3 * STRIPE + 512;

    /// 走査はトークンが立った次のエントリ境界で `OperationCancelled` になり、それ以上は
    /// 読まない（#2109）。境界のチェックを消す変異では `Ok` で末尾まで読んで落ちる。
    #[test]
    fn listing_stops_at_the_entry_boundary_when_cancelled() {
        for (label, walk) in WALKS {
            let token = AtomicBool::new(false);
            let (mut archive, consumed) = striped_archive(&token, CANCEL_AT);
            let err = walk(&mut archive, Some(&token))
                .expect_err(&format!("{label}: 止められたのに Ok で返った"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: OperationCancelled 以外で戻った: {err}"
            );
            assert_eq!(
                consumed.get(),
                CANCEL_AT,
                "{label}: 境界を越えて読んだ（e3 の本文か e4 のヘッダーへ進んだ）"
            );
        }
    }

    /// 最終エントリの本文を読み飛ばしている間に立ったトークンも `OperationCancelled` になる
    /// （PR#2110 レビュー P2）。その後の `next()` は `None` を返してループ本体の check を通らない
    /// ので、走査後の check を消す変異では `Ok`（`read_entry` は "Entry not found"）で落ちる。
    #[test]
    fn a_cancel_during_the_last_body_is_still_reported() {
        // e7 のヘッダーを読み切った直後の read（＝e7 の本文の読み飛ばし）でトークンが立つ。
        let in_last_body = 7 * STRIPE + 512 + 1;
        let walks: [(&str, Walk); 3] = [
            ("list_entries", |a, c| {
                list_entries_in(a, c).map(|v| v.len())
            }),
            ("list_directory", |a, c| {
                list_directory_in(a, Path::new(""), c).map(|v| v.len())
            }),
            // 見つからない名前で末尾まで走らせる。
            ("read_entry", |a, c| {
                read_entry_in(a, Path::new("missing.bin"), u64::MAX, c).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let token = AtomicBool::new(false);
            let (mut archive, consumed) = striped_archive(&token, in_last_body);
            let err = walk(&mut archive, Some(&token))
                .expect_err(&format!("{label}: 最終本文の途中で止めたのに Ok で返った"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: OperationCancelled 以外で戻った: {err}"
            );
            assert!(
                consumed.get() >= STRIPE_COUNT * STRIPE,
                "{label}: 前提が崩れている（最終本文の読み飛ばしまで届いていない: {})",
                consumed.get()
            );
        }
    }

    /// `exists` は失敗の型が無いので、止められたら `false`（在るエントリを探していても）。
    #[test]
    fn exists_returns_false_at_the_entry_boundary_when_cancelled() {
        let token = AtomicBool::new(false);
        let (mut archive, consumed) = striped_archive(&token, CANCEL_AT);
        assert!(
            !exists_in(&mut archive, Path::new("e7.bin"), Some(&token)),
            "止められたのに true を返した"
        );
        assert_eq!(consumed.get(), CANCEL_AT, "境界を越えて読んだ");
    }

    /// 対照: トークンが立たなければ読み口は末尾まで流れ、3 操作とも普通に答える
    /// （`CancelAtOffset` 自身が読みを壊していないことの固定）。
    #[test]
    fn listing_reads_to_the_end_when_not_cancelled() {
        // 8 件の本文まで全部。終端の零ブロックをいくつ読んで打ち切るかは tar クレートの
        // 都合（0.4.46 は 1 つ）なので下限で見る。
        let all_bodies = STRIPE_COUNT * STRIPE;
        for (label, walk) in WALKS {
            let token = AtomicBool::new(false);
            let (mut archive, consumed) = striped_archive(&token, u64::MAX);
            let n = walk(&mut archive, Some(&token))
                .unwrap_or_else(|e| panic!("{label}: 止めていないのに失敗した: {e}"));
            let expected = if *label == "read_entry" {
                STRIPE_BODY as usize
            } else {
                STRIPE_COUNT as usize
            };
            assert_eq!(n, expected, "{label}: 件数／バイト数");
            assert!(
                !token.load(Ordering::Relaxed),
                "{label}: トークンが立っている"
            );
            if *label != "read_entry" {
                assert!(
                    consumed.get() >= all_bodies,
                    "{label}: 末尾まで読んでいない ({} < {all_bodies})",
                    consumed.get()
                );
            }
        }

        let token = AtomicBool::new(false);
        let (mut archive, _) = striped_archive(&token, u64::MAX);
        assert!(exists_in(&mut archive, Path::new("e7.bin"), Some(&token)));
    }

    /// trait の 5 メソッドは受け取った `cancel` を走査へ渡す（セルフレビュー medium）。
    /// 上の 3 本は `*_in` を直接呼ぶので、trait 側で `cancel` を落とす変異はここでしか捕まらない。
    /// 立ったトークンでも `ArchiveSource::open` は開ける（トークンは再開待ちにしか効かない）ので、
    /// 最初のエントリ境界の check で落ちるのが期待。
    #[test]
    fn trait_methods_hand_the_token_to_the_walk() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("striped.tar.gz");
        create_tar_gz(&archive_path, &make_striped_tar());
        let provider = TarArchiveProvider;
        let cancelled = AtomicBool::new(true);
        let target = Path::new("e7.bin");

        let results: [(&str, Result<usize, AppError>); 4] = [
            (
                "list_entries",
                provider
                    .list_entries(&archive_path, Some(&cancelled))
                    .map(|v| v.len()),
            ),
            (
                "list_directory",
                provider
                    .list_directory(&archive_path, Path::new(""), Some(&cancelled))
                    .map(|v| v.len()),
            ),
            (
                "read_entry",
                provider
                    .read_entry(&archive_path, target, Some(&cancelled))
                    .map(|v| v.len()),
            ),
            (
                "read_entry_bounded",
                provider
                    .read_entry_bounded(&archive_path, target, 16, Some(&cancelled))
                    .map(|v| v.len()),
            ),
        ];
        for (label, result) in results {
            let err = result.expect_err(&format!("{label}: 立ったトークンを渡したのに Ok"));
            assert!(
                matches!(err, AppError::OperationCancelled),
                "{label}: OperationCancelled 以外で戻った: {err}"
            );
        }
        assert!(
            !provider.exists(&archive_path, target, Some(&cancelled)),
            "exists: 立ったトークンを渡したのに true"
        );

        // 対照: 立っていなければ同じ書庫が普通に読める。
        let live = AtomicBool::new(false);
        assert_eq!(
            provider
                .list_directory(&archive_path, Path::new(""), Some(&live))
                .unwrap()
                .len(),
            STRIPE_COUNT as usize
        );
        assert!(provider.exists(&archive_path, target, Some(&live)));
    }
}
