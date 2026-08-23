use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use hadris_iso::directory::{DirDateTime, DirectoryRef};
use hadris_iso::read::{DirEntry, IsoImage};
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::time::SystemTime;

#[derive(Default)]
pub struct IsoArchiveProvider;

/// ISO 9660 ファイル名のバージョン番号サフィックス（`;1` など）を除去する。
/// `;` 以降が全て ASCII 数字の場合のみ除去し、Rock Ridge 名に含まれる
/// セミコロン（`foo;bar.txt` など）は保持する。
fn strip_version(name: &str) -> &str {
    if let Some(idx) = name.rfind(';')
        && name[idx + 1..].chars().all(|c| c.is_ascii_digit())
    {
        return &name[..idx];
    }
    name
}

/// `DirDateTime`（ISO 9660 の 7 バイト日時形式）を `SystemTime` に変換する。
/// DirDateTime は repr(C) で year/month/day/hour/min/sec/tz_offset の順に格納される。
fn dir_datetime_to_system_time(dt: &DirDateTime) -> Option<SystemTime> {
    // SAFETY: DirDateTime は #[repr(C)] + bytemuck::Pod で、7バイト固定レイアウト。
    let bytes = unsafe { std::slice::from_raw_parts(dt as *const DirDateTime as *const u8, 7) };
    let year = 1900i32 + bytes[0] as i32;
    // bytes[6] は 15 分単位の GMT オフセット（符号付き i8）
    let gmt_offset = bytes[6] as i8;
    naive_to_system_time_with_offset(
        year,
        bytes[1] as u32,
        bytes[2] as u32,
        bytes[3] as u32,
        bytes[4] as u32,
        bytes[5] as u32,
        gmt_offset,
    )
}

/// 日時フィールドと GMT オフセット（15 分単位の符号付き i8）から `SystemTime` を構築する。
fn naive_to_system_time_with_offset(
    year: i32,
    month: u32,
    day: u32,
    h: u32,
    m: u32,
    s: u32,
    gmt_offset: i8,
) -> Option<SystemTime> {
    use chrono::{FixedOffset, TimeZone};
    let offset_secs = gmt_offset as i32 * 15 * 60;
    let tz = FixedOffset::east_opt(offset_secs)?;
    let dt = tz.with_ymd_and_hms(year, month, day, h, m, s).single()?;
    Some(SystemTime::from(dt.with_timezone(&chrono::Utc)))
}

/// エントリの表示名を返す。
/// RRIP 代替名（NM entry）がある場合はそのまま返す。セミコロンを含む名前も有効なため
/// strip_version を適用しない。ISO 9660 生名の場合のみバージョン番号サフィックスを除去する。
fn entry_display_name(entry: &DirEntry) -> String {
    if let Some(ref rrip) = entry.rrip
        && let Some(ref nm) = rrip.alternate_name
    {
        return nm.clone();
    }
    let raw = String::from_utf8_lossy(entry.record.name()).into_owned();
    strip_version(&raw).to_string()
}

/// エントリの最終更新日時を返す。RRIP の TF タイムスタンプがあればそれを優先する。
fn entry_last_modified(entry: &DirEntry) -> Option<SystemTime> {
    if let Some(ref rrip) = entry.rrip
        && let Some(ref ts) = rrip.timestamps
        && let Some(ref mtime) = ts.modify
        && let Some(t) = naive_to_system_time_with_offset(
            mtime.year as i32,
            mtime.month as u32,
            mtime.day as u32,
            mtime.hour as u32,
            mtime.minute as u32,
            mtime.second as u32,
            mtime.gmt_offset,
        )
    {
        return Some(t);
    }
    dir_datetime_to_system_time(&entry.header().date_time)
}

/// ディレクトリを再帰的にたどり、全エントリをフラットに収集する。
fn collect_entries_recursive(
    entries: &mut Vec<ArchiveEntry>,
    image: &IsoImage<File>,
    dir_ref: DirectoryRef,
    parent_path: &str,
) {
    let dir = image.open_dir(dir_ref);
    for item in dir.entries() {
        let Ok(item) = item else { continue };
        if item.is_special() {
            continue;
        }
        let name = entry_display_name(&item);
        let path = if parent_path.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", parent_path, name)
        };

        if item.is_directory() {
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: true,
                size: 0,
                compressed_size: 0,
                last_modified: None,
            });
            if let Ok(sub_ref) = item.as_dir_ref(image) {
                collect_entries_recursive(entries, image, sub_ref, &path);
            }
        } else {
            let size = item.total_size();
            let last_modified = entry_last_modified(&item);
            entries.push(ArchiveEntry {
                name: path.clone(),
                path: path.clone(),
                is_dir: false,
                size,
                compressed_size: size,
                last_modified,
            });
        }
    }
}

/// 内部パス文字列（`/` 区切り）を正規化してコンポーネントのスライスを返す。
/// 空文字列はルートを意味し、空の Vec を返す。
fn path_components(internal_path: &str) -> Vec<&str> {
    let trimmed = internal_path.trim_matches('/');
    if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    }
}

/// 指定パスのディレクトリを開く。空パスはルートを指す。
/// 見つからない場合は `None` を返す。
fn open_dir_at<'a>(
    image: &'a IsoImage<File>,
    internal_path: &str,
) -> Option<hadris_iso::read::IsoDir<'a, File>> {
    let components = path_components(internal_path);
    if components.is_empty() {
        return Some(image.root_dir().iter(image));
    }

    // ルートから各コンポーネントをたどる
    let mut current_ref = image.root_dir().dir_ref();
    for component in &components {
        let dir = image.open_dir(current_ref);
        let mut found = false;
        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            if item.is_directory() {
                let name = entry_display_name(&item);
                if name.eq_ignore_ascii_case(component) {
                    current_ref = item.as_dir_ref(image).ok()?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return None;
        }
    }
    Some(image.open_dir(current_ref))
}

impl ArchiveProvider for IsoArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["iso"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let image =
            IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string().into()))?;
        let root_ref = image.root_dir().dir_ref();
        let mut entries = Vec::new();
        collect_entries_recursive(&mut entries, &image, root_ref, "");
        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let path_str = internal_path.to_string_lossy().replace('\\', "/");
        let path_str = path_str.trim_matches('/').to_string();

        let file = File::open(archive_path).map_err(AppError::Io)?;
        let image =
            IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string().into()))?;

        let dir = open_dir_at(&image, &path_str).ok_or_else(|| {
            AppError::ArchiveError(format!("Directory not found: {path_str}").into())
        })?;

        let parent_prefix = if path_str.is_empty() {
            String::new()
        } else {
            format!("{}/", path_str)
        };

        let mut seen = HashSet::new();
        let mut entries = Vec::new();

        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            let name = entry_display_name(&item);
            if !seen.insert(name.clone()) {
                continue;
            }
            if item.is_directory() {
                entries.push(ArchiveEntry {
                    name: name.clone(),
                    path: format!("{}{}", parent_prefix, name),
                    is_dir: true,
                    size: 0,
                    compressed_size: 0,
                    last_modified: None,
                });
            } else {
                let size = item.total_size();
                let last_modified = entry_last_modified(&item);
                entries.push(ArchiveEntry {
                    name: name.clone(),
                    path: format!("{}{}", parent_prefix, name),
                    is_dir: false,
                    size,
                    compressed_size: size,
                    last_modified,
                });
            }
        }

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let path_str = entry_path.to_string_lossy().replace('\\', "/");
        let path_str = path_str.trim_matches('/').to_string();

        if path_str.is_empty() {
            return true;
        }

        let Ok(file) = File::open(archive_path) else {
            return false;
        };
        let Ok(image) = IsoImage::open(file) else {
            return false;
        };

        // 最後のコンポーネントをターゲットとして、親ディレクトリのエントリを走査する
        let components = path_components(&path_str);
        let (parent_path, target_name) = if components.len() == 1 {
            ("", components[0])
        } else {
            let idx = path_str.rfind('/').unwrap();
            (&path_str[..idx], components[components.len() - 1])
        };

        let Some(dir) = open_dir_at(&image, parent_path) else {
            return false;
        };

        for item in dir.entries() {
            let Ok(item) = item else { continue };
            if item.is_special() {
                continue;
            }
            let name = entry_display_name(&item);
            if name.eq_ignore_ascii_case(target_name) {
                return true;
            }
        }

        false
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, None)
    }

    /// ISO は非圧縮なので展開比による増幅は無いが、`read_file()` はディレクトリレコードの
    /// 申告サイズぶんのバッファを**読む前に確保する**（`vec![0u8; total_size()]`）。嘘の
    /// `data_len` で巨大な確保を起こせるため、`limit` を超える分は確保も読み取りもしない
    /// （#1091）。extent を辿って必要なぶんだけ範囲読みする。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, Some(limit))
    }
}

/// エントリ内容を読む。`limit` が `Some` なら先頭 `limit` バイトまで。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: Option<u64>,
) -> Result<Vec<u8>, AppError> {
    let path_str = entry_path.to_string_lossy().replace('\\', "/");
    let path_str = path_str.trim_matches('/').to_string();

    let file = File::open(archive_path).map_err(AppError::Io)?;
    let image = IsoImage::open(file).map_err(|e| AppError::ArchiveError(e.to_string().into()))?;

    let components = path_components(&path_str);
    let (parent_path, target_name) = if components.len() == 1 {
        ("".to_string(), components[0].to_string())
    } else {
        let idx = path_str.rfind('/').unwrap();
        (
            path_str[..idx].to_string(),
            components[components.len() - 1].to_string(),
        )
    };

    let dir = open_dir_at(&image, &parent_path)
        .ok_or_else(|| AppError::ArchiveError(format!("Entry not found: {path_str}").into()))?;

    for item in dir.entries() {
        let Ok(item) = item else { continue };
        if item.is_special() || item.is_directory() {
            continue;
        }
        let name = entry_display_name(&item);
        if name.eq_ignore_ascii_case(&target_name) {
            return match limit {
                None => image
                    .read_file(&item)
                    .map_err(|e| AppError::ArchiveError(e.to_string().into())),
                Some(limit) => read_entry_prefix(&image, &item, limit),
            };
        }
    }

    Err(AppError::ArchiveError(
        format!("Entry not found: {path_str}").into(),
    ))
}

/// ISO 9660 の論理セクタ長（バイト）。`hadris_iso` がファイルデータの位置計算に使う値と同じ。
const ISO_SECTOR_SIZE: u64 = 2048;

/// `hadris_iso` の I/O エラーを `std::io::Error` へ戻す。
///
/// `read_bytes_at` は `hadris-iso` 1.x では `std::io::Error` をそのまま返していたが、
/// 2.x は移植可能な `ErrorKind` へ潰した独自のエラー型を返す（`Error::erase`。no_std でも
/// 使えるようにするため元のエラーは保持しない）。ここで対応する `std::io::ErrorKind` へ
/// 戻し、文言は `Display` から拾う——**この経路のエラー面を `AppError::Io` のまま保つ**
/// ため。[`read_entry_limited`] 側の `read_file` が `AppError::ArchiveError` なのは、
/// そちらが元から書庫の解析エラーも混ざる経路だからで、揃える対象ではない。
fn iso_io_error(error: hadris_iso::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::from(error.kind()), error.to_string())
}

/// エントリの先頭 `limit` バイトまでを extent を辿って読む。
///
/// 確保するのは `min(申告サイズ, limit)` ぶんだけなので、`data_len` が嘘でも過大な確保に
/// ならない（多重 extent のファイルにも対応する）。
fn read_entry_prefix(
    image: &IsoImage<File>,
    entry: &DirEntry,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    let wanted = entry.total_size().min(limit);
    let wanted = usize::try_from(wanted)
        .map_err(|_| AppError::ArchiveError("iso entry prefix does not fit in memory".into()))?;

    let mut buffer = vec![0u8; wanted];
    let mut offset = 0usize;
    for extent in entry.extents() {
        if offset >= buffer.len() {
            break;
        }
        let take = (extent.length as usize).min(buffer.len() - offset);
        image
            .read_bytes_at(
                extent.sector.0 as u64 * ISO_SECTOR_SIZE,
                &mut buffer[offset..offset + take],
            )
            .map_err(|e| AppError::Io(iso_io_error(e)))?;
        offset += take;
    }
    // 申告より実 extent が短ければ読めた分だけ返す。
    buffer.truncate(offset);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::archive_entry_test_support::summarize;

    fn fixture_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures/test.iso");
        path
    }

    // --- `tests/fixtures/test.iso` の中身（静的にコミット済みなので期待値は固定できる） ---
    //
    // Rock Ridge の代替名は持たないため表示名は ISO 9660 生名側を通り、大文字のまま
    // バージョン番号サフィックス（`HELLO.TXT;1` の `;1`）だけが落ちる。
    // ISO はディレクトリを明示的なレコードとして持つので `SUBDIR` 自身もエントリになる。
    // 非圧縮フォーマットなので `compressed_size` は `size` と同値。

    const ROOT_FILE: &str = "HELLO.TXT";
    const ROOT_FILE_CONTENT: &[u8] = b"Hello, ISO 9660!\n";
    const SUBDIR: &str = "SUBDIR";
    const INNER_FILE: &str = "INNER.TXT";
    const INNER_PATH: &str = "SUBDIR/INNER.TXT";
    const INNER_CONTENT: &[u8] = b"Inner file content.\n";

    /// フィクスチャに存在しない名前。否定側の検証に使う。
    const MISSING: &str = "NONEXISTENT_XYZ.TXT";

    fn root_file_size() -> u64 {
        ROOT_FILE_CONTENT.len() as u64
    }

    fn inner_file_size() -> u64 {
        INNER_CONTENT.len() as u64
    }

    #[test]
    fn test_supports() {
        let provider = IsoArchiveProvider;
        assert!(provider.supports(Path::new("image.iso")));
        assert!(provider.supports(Path::new("IMAGE.ISO")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    /// 全エントリをフラットに列挙する。並び替えはせずイメージのレコード順にたどり、
    /// ディレクトリは自身を push してから中へ再帰する。このフィクスチャではルートの
    /// レコードが `SUBDIR` → `HELLO.TXT` の順なので、間に `SUBDIR` の中身が挟まる。
    #[test]
    fn test_iso_list_entries() {
        let entries = IsoArchiveProvider.list_entries(&fixture_path()).unwrap();

        // list_entries の name はルートからのフルパス（= path と同値）。
        assert_eq!(
            summarize(&entries),
            vec![
                (SUBDIR, SUBDIR, true, 0, 0),
                (
                    INNER_PATH,
                    INNER_PATH,
                    false,
                    inner_file_size(),
                    inner_file_size()
                ),
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_iso_list_directory_root() {
        let entries = IsoArchiveProvider
            .list_directory(&fixture_path(), Path::new(""))
            .unwrap();

        // ルート直下はディレクトリが先、その中で名前順。
        assert_eq!(
            summarize(&entries),
            vec![
                (SUBDIR, SUBDIR, true, 0, 0),
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_iso_list_directory_subdir() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        let sub = provider
            .list_directory(&iso_path, Path::new(SUBDIR))
            .unwrap();

        // list_directory の name は直下のエントリ名だけ、path はルートからのフルパス。
        assert_eq!(
            summarize(&sub),
            vec![(
                INNER_FILE,
                INNER_PATH,
                false,
                inner_file_size(),
                inner_file_size()
            )]
        );

        // ディレクトリの照合は大文字小文字を区別しない（ISO 9660 の生名は大文字だが、
        // 利用者が入力する内部パスの表記は揃わないため）。
        let lowercase = provider
            .list_directory(&iso_path, Path::new(&SUBDIR.to_lowercase()))
            .unwrap();
        assert_eq!(
            lowercase
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            vec![INNER_FILE]
        );

        assert!(
            provider
                .list_directory(&iso_path, Path::new("NO_SUCH_DIR"))
                .is_err(),
            "存在しないディレクトリの列挙はエラーにすべき"
        );
    }

    #[test]
    fn test_iso_exists_root() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        assert!(provider.exists(&iso_path, Path::new("")));
    }

    #[test]
    fn test_iso_exists_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        // ルート直下のファイル・ディレクトリ・その配下のファイルをそれぞれ明示的に見る。
        for path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&iso_path, Path::new(path)),
                "{path} はフィクスチャに存在する"
            );
        }

        assert!(!provider.exists(&iso_path, Path::new(MISSING)));
        assert!(
            !provider.exists(&iso_path, Path::new(&format!("{SUBDIR}/{MISSING}"))),
            "親ディレクトリが存在しても、その配下に無い名前は存在しない"
        );
        assert!(
            !provider.exists(&iso_path, Path::new(&format!("{MISSING}/{INNER_FILE}"))),
            "親ディレクトリを解決できない場合も存在しない"
        );
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ返す（#1091）。
    ///
    /// `read_file()` は申告サイズぶんのバッファを読む前に確保するため、bounded 経路は
    /// extent を辿って必要なぶんだけ読む。全量読みの先頭と一致することを確認する。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;
        let entries = provider.list_entries(&iso_path).unwrap();
        let file_entry = entries
            .iter()
            .find(|e| !e.is_dir && e.size > 4)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&iso_path, Path::new(&file_entry.path))
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 4)
            .expect("read_entry_bounded");

        assert_eq!(prefix.len(), 4);
        assert_eq!(prefix, whole[..4]);

        // 上限がエントリ全体より大きければ切り詰めない。
        let all = provider
            .read_entry_bounded(&iso_path, Path::new(&file_entry.path), 1 << 20)
            .expect("read_entry_bounded");
        assert_eq!(all, whole);
    }

    /// エントリ内容を最後まで読む。
    ///
    /// このテストは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
    /// アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
    /// の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#709）。
    #[test]
    fn test_iso_read_entry() {
        let iso_path = fixture_path();
        let provider = IsoArchiveProvider;

        assert_eq!(
            provider
                .read_entry(&iso_path, Path::new(ROOT_FILE))
                .unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(&iso_path, Path::new(INNER_PATH))
                .unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider.read_entry(&iso_path, Path::new(MISSING)).is_err(),
            "存在しないエントリの読み取りはエラーにすべき"
        );
        assert!(
            provider.read_entry(&iso_path, Path::new(SUBDIR)).is_err(),
            "ディレクトリはファイルとして読めない"
        );
    }
}
