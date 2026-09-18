use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io, io_or_recorded,
};
use crate::infrastructure::transfer_utils::check_cancellation;
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use std::collections::HashMap;
use std::io::{self, Read};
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

/// 書庫を開く。読み口は `ArchiveSource`、失敗の記録（[`SourceFailure`]）も呼び出し元へ返す。
fn open_tar<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<(tar::Archive<TarReader<'a>>, SourceFailure), AppError> {
    let ext = ext_of(archive_path)
        .ok_or_else(|| AppError::ArchiveError("Unknown archive extension".to_string().into()))?;
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_tar_with(source, &ext)
}

/// 読み口を受け取る側。拡張子で復号器を選び、`tar::Archive` に載せる。テストは失敗を
/// 差し込んだ読み口（`testing::Script`）をここへ渡す（zip の `open_archive_with` と同形）。
///
/// 復号器へ渡す前に `failure()` の複製ハンドルを取る。走査中の失敗を [`tar_failure_or_io`] で
/// 分類するのに要る（#2120）。
fn open_tar_with<'a, O: SourceOpener + 'a>(
    source: ArchiveSource<'a, O>,
    ext: &str,
) -> Result<(tar::Archive<TarReader<'a>>, SourceFailure), AppError> {
    let failure = source.failure();
    let reader: TarReader<'a> = match ext {
        "tar" => Box::new(source),
        "tar.gz" | "tgz" => Box::new(GzDecoder::new(source)),
        "tar.bz2" | "tbz2" => Box::new(BzDecoder::new(source)),
        "tar.xz" | "txz" => Box::new(XzDecoder::new(source)),
        "tar.zst" => Box::new(zstd::Decoder::new(source).map_err(AppError::Io)?),
        "tar.lz4" | "tlz4" => Box::new(lz4_flex::frame::FrameDecoder::new(source)),
        _ => {
            return Err(AppError::ArchiveError(
                format!("Unsupported extension: {ext}").into(),
            ));
        }
    };
    Ok((tar::Archive::new(reader), failure))
}

/// `tar` / 復号器の失敗を、**読み口の記録を先に見てから** `ArchiveError` へ落とす（#2120）。
///
/// 読み口が再開を使い切ると `tar` と各復号器は元の I/O 失敗を `io::Error` のまま返すが、
/// `to_string()` で `raw_os_error` が落ちるため、NAS の瞬断が「書庫が壊れている」として出る。
/// 本体は形式非依存の [`failure_or_io`]（`zip_failure_or_io` と同じ委譲）。
fn tar_failure_or_io(failure: &SourceFailure, e: io::Error) -> AppError {
    failure_or_io(failure, e, |e| AppError::ArchiveError(e.to_string().into()))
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
//
// `failure` は `open_tar_with` が読み口から取った記録で、走査中の失敗はすべて
// `tar_failure_or_io` を通して分類する（#2120。`exists_in` も #2127 で同じ規則に揃えた）。

/// `list_entries` の実体。
fn list_entries_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    failure: &SourceFailure,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let mut entries = Vec::new();

    for entry in archive
        .entries()
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let path = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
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
    failure: &SourceFailure,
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
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let path = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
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

/// `exists` の実体。読み口の失敗は「無い」に畳まず `Err` で返す（#2127）。
fn exists_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    failure: &SourceFailure,
    entry_path: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<bool, AppError> {
    let path_str = normalize_path(&entry_path.to_string_lossy());
    if path_str.is_empty() {
        return Ok(true);
    }

    let dir_prefix = format!("{}/", path_str);

    for entry in archive
        .entries()
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let entry_path = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
        let name = normalize_path(&entry_path.to_string_lossy());
        if name == path_str || name.starts_with(&dir_prefix) {
            return Ok(true);
        }
    }
    // 見つからずに末尾まで来た場合も、最終本文の読み飛ばし中に立ったトークンを「無い」より先に
    // 見る（他の 3 走査と同じ。#2141）。ここで見ないと止めた確認が `Ok(false)`＝「確かに無い」に
    // なり、それを根拠に後戻りできない側（タグの掃除）が動く。
    check_cancellation(cancel)?;

    Ok(false)
}

/// `read_entry` / `read_entry_bounded` の実体。エントリ内容を先頭 `limit` バイトまで読む。
fn read_entry_in(
    archive: &mut tar::Archive<TarReader<'_>>,
    failure: &SourceFailure,
    entry_path: &Path,
    limit: u64,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u8>, AppError> {
    let path_str = normalize_path(&entry_path.to_string_lossy());

    for entry in archive
        .entries()
        .map_err(|e| tar_failure_or_io(failure, e))?
    {
        check_cancellation(cancel)?;
        let entry = entry.map_err(|e| tar_failure_or_io(failure, e))?;
        let name = {
            let p = entry.path().map_err(|e| tar_failure_or_io(failure, e))?;
            normalize_path(&p.to_string_lossy())
        };
        if name == path_str {
            // 本文の読み取りも復号器が包み直した `io::Error` で来るので、読み口の記録を先に見る。
            return io_or_recorded(failure, read_prefix(entry, limit));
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
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        list_entries_in(&mut archive, &failure, cancel)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        list_directory_in(&mut archive, &failure, internal_path, cancel)
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        // ルートは書庫を開かずに「在る」と答える（`ArchiveProvider::exists` の契約。7z / zip と
        // 同じ順序）。開いてから答えると、読み口の失敗が `Err` になり `archive.tar!/` の解決で
        // 一覧に辿り着けない——理由の分類は列挙の仕事。
        if normalize_path(&entry_path.to_string_lossy()).is_empty() {
            return Ok(true);
        }
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        exists_in(&mut archive, &failure, entry_path, cancel)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        read_entry_in(&mut archive, &failure, entry_path, u64::MAX, cancel)
    }

    /// tar ヘッダーの申告サイズは見ずに、展開するバイト数そのものを `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_tar(archive_path, cancel)?;
        read_entry_in(&mut archive, &failure, entry_path, limit, cancel)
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
            provider
                .exists(archive_path, Path::new("hello.txt"), None)
                .unwrap(),
            "{label}: exists(ファイル)"
        );
        assert!(
            provider
                .exists(archive_path, Path::new("folder"), None)
                .unwrap(),
            "{label}: exists(ディレクトリ)"
        );
        assert!(
            provider
                .exists(archive_path, Path::new("folder/inner.txt"), None)
                .unwrap(),
            "{label}: exists(下位のファイル)"
        );
        assert!(
            !provider
                .exists(archive_path, Path::new("nonexistent"), None)
                .unwrap(),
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
            provider
                .exists(&archive_path, Path::new("a"), None)
                .unwrap(),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b"), None)
                .unwrap(),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("a/b/c.txt"), None)
                .unwrap()
        );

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
    /// 読み口は `CancelAtOffset`（`ArchiveSource` でない）なので、記録は空のものを渡す。
    type Walk =
        fn(&mut tar::Archive<TarReader<'_>>, Option<&AtomicBool>) -> Result<usize, AppError>;
    const WALKS: &[(&str, Walk)] = &[
        ("list_entries", |a, c| {
            list_entries_in(a, &SourceFailure::new(), c).map(|v| v.len())
        }),
        ("list_directory", |a, c| {
            list_directory_in(a, &SourceFailure::new(), Path::new(""), c).map(|v| v.len())
        }),
        ("read_entry", |a, c| {
            read_entry_in(a, &SourceFailure::new(), Path::new("e7.bin"), u64::MAX, c)
                .map(|v| v.len())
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
                list_entries_in(a, &SourceFailure::new(), c).map(|v| v.len())
            }),
            ("list_directory", |a, c| {
                list_directory_in(a, &SourceFailure::new(), Path::new(""), c).map(|v| v.len())
            }),
            // 見つからない名前で末尾まで走らせる。
            ("read_entry", |a, c| {
                read_entry_in(
                    a,
                    &SourceFailure::new(),
                    Path::new("missing.bin"),
                    u64::MAX,
                    c,
                )
                .map(|v| v.len())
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

    /// `exists` は読み口の失敗を畳まないので、止められたら `Err(OperationCancelled)`
    /// （在るエントリを探していても、#2127）。
    #[test]
    fn exists_reports_cancelled_at_the_entry_boundary() {
        let token = AtomicBool::new(false);
        let (mut archive, consumed) = striped_archive(&token, CANCEL_AT);
        let err = exists_in(
            &mut archive,
            &SourceFailure::new(),
            Path::new("e7.bin"),
            Some(&token),
        )
        .expect_err("止められたのに Ok を返した");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "OperationCancelled 以外で戻った: {err}"
        );
        assert_eq!(consumed.get(), CANCEL_AT, "境界を越えて読んだ");
    }

    /// `exists` も、見つからずに末尾まで走った最終本文の途中で立ったトークンを「無い」より先に
    /// 見る（#2141。他の 3 走査は PR#2110 レビュー P2 で揃えていた）。ループ後の check を消す
    /// 変異では `Ok(false)`（＝「確かに無い」）で落ちる。
    #[test]
    fn exists_reports_a_cancel_during_the_last_body() {
        let in_last_body = 7 * STRIPE + 512 + 1;
        let token = AtomicBool::new(false);
        let (mut archive, consumed) = striped_archive(&token, in_last_body);
        let err = exists_in(
            &mut archive,
            &SourceFailure::new(),
            Path::new("missing.bin"),
            Some(&token),
        )
        .expect_err("最終本文の途中で止めたのに Ok で返った");
        assert!(
            matches!(err, AppError::OperationCancelled),
            "OperationCancelled 以外で戻った: {err}"
        );
        assert!(
            consumed.get() >= STRIPE_COUNT * STRIPE,
            "前提が崩れている（最終本文の読み飛ばしまで届いていない: {})",
            consumed.get()
        );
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
        assert!(
            exists_in(
                &mut archive,
                &SourceFailure::new(),
                Path::new("e7.bin"),
                Some(&token)
            )
            .unwrap()
        );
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
        let exists_err = provider
            .exists(&archive_path, target, Some(&cancelled))
            .expect_err("exists: 立ったトークンを渡したのに Ok");
        assert!(
            matches!(exists_err, AppError::OperationCancelled),
            "exists: OperationCancelled 以外で戻った: {exists_err}"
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
        assert!(provider.exists(&archive_path, target, Some(&live)).unwrap());
    }

    // ---- 読み口の記録（#2120） ----

    /// 決定的な擬似乱数列（LCG）。`archive_source::tests::pseudo_random_bytes` と同じ生成式。
    /// 圧縮が効かない本文にして、gz のバイト列が本文と同じ桁になるようにする（`len / 2` の
    /// 位置で落とすには、読み口が複数回 `read` を呼ぶ長さが要る）。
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

    /// `raw_tar` を gz で包んだバイト列（`Script` に載せる用）。
    fn gz_bytes(raw_tar: &[u8]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap()
    }

    /// `Script` を読み口にして `open_tar_with(…, "tar.gz")` で開く。
    fn open_scripted_tar_gz(
        script: crate::infrastructure::local_filesystem::archive_source::testing::Script,
    ) -> (tar::Archive<TarReader<'static>>, SourceFailure) {
        let source = ArchiveSource::with_opener(script, std::time::Duration::ZERO, None)
            .expect("open は成功する");
        open_tar_with(source, "tar.gz").expect("復号器の生成は読み口に触らない")
    }

    /// **走査中に読み口が再開し切れなければ、`ArchiveError` ではなく `Io` として返る**
    /// （#2120）。`tar` と復号器は読み口の I/O 失敗を自分のエラーで返すため、走査が読み口の
    /// 記録を先に見ていないと環境側の失敗（NAS の瞬断）が「書庫が壊れている」に化ける。
    /// `map_err` を `ArchiveError(e.to_string())` に戻す変異で落ちる。
    #[test]
    fn a_source_failure_while_walking_is_reported_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = gz_bytes(&make_raw_tar());
        // 3 走査 × (初回 + MAX_RETRIES) を超えて失敗し続ける——再開しても最後には諦める。
        type FailingWalk =
            fn(&mut tar::Archive<TarReader<'_>>, &SourceFailure) -> Result<usize, AppError>;
        let walks: [(&str, FailingWalk); 3] = [
            ("list_entries", |a, f| {
                list_entries_in(a, f, None).map(|v| v.len())
            }),
            ("list_directory", |a, f| {
                list_directory_in(a, f, Path::new(""), None).map(|v| v.len())
            }),
            ("read_entry", |a, f| {
                read_entry_in(a, f, Path::new("hello.txt"), u64::MAX, None).map(|v| v.len())
            }),
        ];
        for (label, walk) in walks {
            let script = Script::new(bytes.clone());
            for _ in 0..10 {
                script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
            }
            let (mut archive, failure) = open_scripted_tar_gz(script);
            let err = walk(&mut archive, &failure).expect_err(&format!(
                "{label}: 読み口が失敗し続けているのに走査できてしまった"
            ));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
                "{label}: Io ではなく別の分類で戻った: {err:?}"
            );
        }

        // 本文の途中で落ちる形。位置 0 で落とすとヘッダー読みで抜けるので、本文の読み取り
        // （`read_prefix`）が `Io` で `raw_os_error` を残すことはここでしか固定できない。
        // なお `io_or_recorded` を外す変異はここでも捕まらない——今の復号器（flate2 等）は
        // 読み口の `io::Error` を包まずに返し、`read_prefix` はそれを `AppError::Io` に
        // 載せるだけなので、記録の有無で結果が変わらない。掛けてあるのは docs の規則
        // （復号器が包み直す形式が来ても分類が崩れない）どおりにするため。
        let (_content, bytes) = big_tar_gz();
        let script = Script::new(bytes.clone());
        for _ in 0..10 {
            script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let err = read_entry_in(&mut archive, &failure, Path::new("big.bin"), u64::MAX, None)
            .expect_err("read_entry(本文の途中): 読み口が失敗し続けているのに読めてしまった");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "read_entry(本文の途中): Io ではなく別の分類で戻った: {err:?}"
        );
    }

    /// 64 KiB の擬似乱数本文 1 件（`big.bin`）の tar.gz。`(本文, 書庫のバイト列)`。
    fn big_tar_gz() -> (Vec<u8>, Vec<u8>) {
        let content = pseudo_random_bytes(64 * 1024);
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.bin", &content[..])
            .unwrap();
        let bytes = gz_bytes(&builder.into_inner().unwrap());
        (content, bytes)
    }

    /// **走査中の一過性の失敗は、開き直して再開すれば普通に読める**（#2120）。
    /// 再開せずに最初の失敗で抜ける変異、読み口を `ArchiveSource` に載せない変異で落ちる。
    #[test]
    fn a_transient_source_failure_is_retried_while_walking() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let (content, bytes) = big_tar_gz();

        // 一覧: 1 件が見え、開き直しは 1 回。
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let entries = list_entries_in(&mut archive, &failure, None)
            .expect("一過性の失敗は再開して一覧できるべき");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "big.bin");
        assert_eq!(opens.get(), 2, "list_entries: 初回 + 再開 1 回のはず");

        // 本文: 復号結果が一致し、開き直しは 1 回。
        let script = Script::new(bytes.clone());
        script.schedule_read_failure(bytes.len() as u64 / 2, ERROR_UNEXP_NET_ERR.0 as i32);
        let opens = script.opens.clone();
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let read = read_entry_in(&mut archive, &failure, Path::new("big.bin"), u64::MAX, None)
            .expect("一過性の失敗は再開して読めるべき");
        assert_eq!(read, content);
        assert_eq!(opens.get(), 2, "read_entry: 初回 + 再開 1 回のはず");
    }

    /// **`exists` も読み口の失敗を `Ok(false)` に畳まず `Io` として返す**（#2127）。
    /// 畳んで `Ok(false)` を返す回帰で落ちる。
    #[test]
    fn exists_reports_a_source_failure_as_io() {
        use crate::infrastructure::local_filesystem::archive_source::testing::Script;
        use windows::Win32::Foundation::ERROR_UNEXP_NET_ERR;

        let bytes = gz_bytes(&make_raw_tar());
        let script = Script::new(bytes.clone());
        for _ in 0..10 {
            script.schedule_read_failure(0, ERROR_UNEXP_NET_ERR.0 as i32);
        }
        let (mut archive, failure) = open_scripted_tar_gz(script);
        let err = exists_in(&mut archive, &failure, Path::new("hello.txt"), None)
            .expect_err("読み口が失敗し続けているのに exists できてしまった");
        assert!(
            matches!(&err, AppError::Io(e) if e.raw_os_error() == Some(ERROR_UNEXP_NET_ERR.0 as i32)),
            "Io ではなく別の分類で戻った: {err:?}"
        );
    }

    /// **ルートは書庫を開かずに「在る」と答える**（`ArchiveProvider::exists` の契約。PR#2137
    /// レビュー P2）。開けない書庫（存在しないパス）でもルートは `Ok(true)`、子パスは開こうとして
    /// `Err`。ルート判定を `open_tar` の後ろへ戻す変異で落ちる。
    #[test]
    fn the_root_exists_without_opening_the_archive() {
        let provider = TarArchiveProvider;
        let missing = Path::new("C:/nonexistent/archive.tar");
        assert!(
            provider.exists(missing, Path::new(""), None).unwrap(),
            "ルートは開かずに在ると答えるべき"
        );
        assert!(
            provider
                .exists(missing, Path::new("hello.txt"), None)
                .is_err(),
            "子パスは開こうとして失敗するべき"
        );
    }
}
