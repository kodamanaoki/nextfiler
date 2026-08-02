use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::dos_time;
use std::collections::HashSet;
use std::path::Path;
use std::time::SystemTime;

// delharc extra header type identifiers
const EXT_HEADER_FILENAME: u8 = 0x01;
const EXT_HEADER_PATH: u8 = 0x02;

#[derive(Default)]
pub struct LzhArchiveProvider;

/// LZH ヘッダーのファイル名バイト列を文字列にデコードする。
/// まず UTF-8 を試み、失敗した場合は CP932 (Shift-JIS) にフォールバックする。
fn decode_filename(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    let (decoded, _, _) = encoding_rs::SHIFT_JIS.decode(raw);
    decoded.into_owned()
}

/// CP932 先行バイト (0x81–0x9F, 0xE0–0xFC) かどうかを判定する。
fn is_cp932_lead(b: u8) -> bool {
    matches!(b, 0x81..=0x9F | 0xE0..=0xFC)
}

/// CP932 を考慮してパス区切りで各コンポーネントに分割し、デコードして `/` 結合した文字列を返す。
///
/// 区切り文字: `\` (0x5C)、`/` (0x2F)、`\xFF`。
/// CP932 先行バイト (0x81–0x9F, 0xE0–0xFC) の直後の後続バイトは区切り文字と見なさない。
/// `.` / `..` コンポーネントはパストラバーサル防止のため除外する。
fn decode_cp932_path_bytes(data: &[u8]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut i = 0;

    while i < data.len() {
        let b = data[i];
        if is_cp932_lead(b) {
            // 先行バイト: 後続バイトと合わせて 1 文字として扱う（後続バイトを区切りと見なさない）
            current.push(b);
            if i + 1 < data.len() {
                current.push(data[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
        } else if b == b'/' || b == b'\\' || b == 0xFF {
            let component = std::mem::take(&mut current);
            if !component.is_empty()
                && component.as_slice() != b"."
                && component.as_slice() != b".."
            {
                parts.push(decode_filename(&component));
            }
            i += 1;
        } else if b == 0x00 {
            // NUL 終端: 以降を無視
            break;
        } else {
            current.push(b);
            i += 1;
        }
    }

    if !current.is_empty() && current.as_slice() != b"." && current.as_slice() != b".." {
        parts.push(decode_filename(&current));
    }

    parts.join("/")
}

/// CP932 を考慮して単一ファイル名コンポーネントをデコードする。
///
/// `EXT_HEADER_FILENAME` はパスではなくファイル名単体を格納するため、
/// パス区切り文字 (`\`, `/`, `\xFF`) は `_` に置換してコンポーネントの
/// 分割・パストラバーサルを防ぐ。
fn decode_cp932_filename_single(data: &[u8]) -> String {
    let mut sanitized: Vec<u8> = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if is_cp932_lead(b) {
            sanitized.push(b);
            if i + 1 < data.len() {
                sanitized.push(data[i + 1]);
                i += 2;
            } else {
                i += 1;
            }
        } else if b == b'/' || b == b'\\' || b == 0xFF {
            sanitized.push(b'_');
            i += 1;
        } else if b == 0x00 {
            break;
        } else {
            sanitized.push(b);
            i += 1;
        }
    }
    decode_filename(&sanitized)
}

/// ヘッダーからアーカイブ内パスを CP932 を考慮してデコードする。
///
/// Level 0/1: `header.filename` に生バイトのフルパスが格納されている。
/// Level 2/3: extra headers の `EXT_HEADER_PATH` (0x02) にディレクトリ、
///            `EXT_HEADER_FILENAME` (0x01) にファイル名が格納される。
fn decode_lzh_path(header: &delharc::LhaHeader) -> String {
    let mut ext_filename: Option<Vec<u8>> = None;
    let mut ext_path: Option<Vec<u8>> = None;

    for extra in header.iter_extra() {
        match extra {
            [EXT_HEADER_FILENAME, data @ ..] => {
                ext_filename = Some(data.to_vec());
            }
            [EXT_HEADER_PATH, data @ ..] => {
                ext_path = Some(data.to_vec());
            }
            _ => {}
        }
    }

    if let Some(filename_bytes) = ext_filename {
        // Level 2/3: extra header からファイル名を取得
        // NUL 終端まで取得してから単一コンポーネントとしてデコード
        let fname = if let Some(nul) = filename_bytes.iter().position(|&b| b == 0) {
            &filename_bytes[..nul]
        } else {
            &filename_bytes[..]
        };

        let mut path = if let Some(ref dir_bytes) = ext_path {
            decode_cp932_path_bytes(dir_bytes)
        } else {
            String::new()
        };

        if !fname.is_empty() && fname != b"." && fname != b".." {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(&decode_cp932_filename_single(fname));
        }

        path
    } else {
        // Level 0/1: header.filename にフルパスが格納されている
        decode_cp932_path_bytes(&header.filename)
    }
}

/// アーカイブ内パスを正規化する（バックスラッシュをスラッシュに変換し末尾スラッシュを除去）。
fn normalize_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// `TimestampResult` を `Option<SystemTime>` に変換する。
///
/// level 0/1 の MS-DOS 時刻は `Naive`（タイムゾーン情報を持たない現地時刻）として返るため、
/// 現地時刻として解釈する。level 2/3 の Unix 時刻や拡張ヘッダーの Windows FILETIME は
/// `Utc` として返るのでそのまま使う。`to_utc()` は両者を潰して `Naive` も UTC 扱いにして
/// しまうので使わない（#1154）。
fn ts_to_system_time(ts: delharc::TimestampResult) -> Option<SystemTime> {
    match ts {
        delharc::TimestampResult::Naive(naive) => dos_time::dos_local_to_system_time(naive),
        delharc::TimestampResult::Utc(dt) => Some(SystemTime::from(dt)),
        delharc::TimestampResult::None => None,
    }
}

/// LZH アーカイブの全エントリを列挙して返す。
fn read_all_entries(archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
    let mut reader = delharc::parse_file(archive_path).map_err(AppError::Io)?;

    let mut entries = Vec::new();

    loop {
        let path_str = normalize_path(&decode_lzh_path(reader.header()));

        if !path_str.is_empty() {
            let is_dir = reader.header().is_directory();
            let size = reader.header().original_size;
            let compressed_size = reader.header().compressed_size;
            let last_modified = ts_to_system_time(reader.header().parse_last_modified());

            entries.push(ArchiveEntry {
                name: path_str.clone(),
                path: path_str,
                is_dir,
                size,
                compressed_size,
                last_modified,
            });
        }

        if !reader
            .next_file()
            .map_err(|e| AppError::ArchiveError(e.to_string()))?
        {
            break;
        }
    }

    Ok(entries)
}

impl ArchiveProvider for LzhArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["lzh", "lha"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        read_all_entries(archive_path)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let target_dir = normalize_path(&internal_path.to_string_lossy().replace('\\', "/"));
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let all_entries = read_all_entries(archive_path)?;
        let mut seen = HashSet::new();
        let mut entries: Vec<ArchiveEntry> = all_entries
            .into_iter()
            .filter_map(|entry| {
                let full = &entry.path;
                if !target_prefix.is_empty() && !full.starts_with(&target_prefix) {
                    return None;
                }

                let relative = &full[target_prefix.len()..];
                if relative.is_empty() {
                    return None;
                }

                if let Some(slash_pos) = relative.find('/') {
                    let dir_name = &relative[..slash_pos];
                    if dir_name.is_empty() {
                        return None;
                    }
                    Some(ArchiveEntry {
                        name: dir_name.to_string(),
                        path: format!("{}{}", target_prefix, dir_name),
                        is_dir: true,
                        size: 0,
                        compressed_size: 0,
                        last_modified: None,
                    })
                } else {
                    Some(ArchiveEntry {
                        name: relative.to_string(),
                        path: full.clone(),
                        is_dir: entry.is_dir,
                        size: entry.size,
                        compressed_size: entry.compressed_size,
                        last_modified: entry.last_modified,
                    })
                }
            })
            .filter(|e| seen.insert(e.name.clone()))
            .collect();

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let path_str = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));
        if path_str.is_empty() {
            return true;
        }

        let Ok(entries) = read_all_entries(archive_path) else {
            return false;
        };

        if entries.iter().any(|e| e.path == path_str) {
            return true;
        }

        let dir_prefix = format!("{}/", path_str);
        entries.iter().any(|e| e.path.starts_with(&dir_prefix))
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, u64::MAX)
    }

    /// ヘッダーの申告サイズは見ずに、展開するバイト数そのものを `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, limit)
    }
}

/// エントリ内容を先頭 `limit` バイトまで読む。`read_entry` / `read_entry_bounded` の実体。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    let target = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));

    let mut reader = delharc::parse_file(archive_path).map_err(AppError::Io)?;

    loop {
        let path_str = normalize_path(&decode_lzh_path(reader.header()));

        if path_str == target {
            return read_prefix(reader, limit);
        }

        if !reader
            .next_file()
            .map_err(|e| AppError::ArchiveError(e.to_string()))?
        {
            break;
        }
    }

    Err(AppError::ArchiveError(format!("Entry not found: {target}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::archive_entry_test_support::summarize;

    fn fixture_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures/test.lzh");
        path
    }

    // --- `tests/fixtures/test.lzh` の中身（静的にコミット済みなので期待値は固定できる） ---
    //
    // level 0 ヘッダーが 2 件。ディレクトリエントリは持たず、`subdir` は
    // `subdir/inner.txt` のパスから暗黙に導かれる（`test_lzh_implicit_directories`）。
    // 圧縮方式は無圧縮の `-lh0-` なので `compressed_size` は `size` と同値。

    const ROOT_FILE: &str = "hello.txt";
    const ROOT_FILE_CONTENT: &[u8] = b"Hello LZH World\n";
    const SUBDIR: &str = "subdir";
    const INNER_FILE: &str = "inner.txt";
    const INNER_PATH: &str = "subdir/inner.txt";
    const INNER_CONTENT: &[u8] = b"Inner file content\n";

    /// フィクスチャに存在しない名前。否定側の検証に使う。
    const MISSING: &str = "NONEXISTENT_XYZ.TXT";

    fn root_file_size() -> u64 {
        ROOT_FILE_CONTENT.len() as u64
    }

    fn inner_file_size() -> u64 {
        INNER_CONTENT.len() as u64
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ展開する（#1091）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let archive_path = fixture_path();
        let provider = LzhArchiveProvider;
        let entry = provider
            .list_entries(&archive_path)
            .expect("list_entries")
            .into_iter()
            .find(|e| !e.is_dir && e.size > 2)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&archive_path, Path::new(&entry.path))
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new(&entry.path), 2)
            .expect("read_entry_bounded");

        assert_eq!(prefix, whole[..2]);
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new(&entry.path), 1 << 20)
                .expect("read_entry_bounded"),
            whole
        );
    }

    /// LZH level 0/1 の MS-DOS 日時は現地時刻として解釈する（#1154）。
    ///
    /// `tests/fixtures/test.lzh` は MS-DOS 時刻フィールドが `00 00 00 00` で
    /// `parse_last_modified()` が `None` を返すため、そのままでは日時の回帰を検出できない。
    /// ここでは先頭エントリの日時フィールドだけを書き換え、level 0 ヘッダーのチェックサムを
    /// 再計算した一時ファイルを作って検証する。
    ///
    /// CI は単一タイムゾーンでしか回らないため「UTC で何時か」ではなく、表示側と同じ
    /// `DateTime<Local>` へ戻したときに**入力と同じ壁時計**になることを検証する。
    #[test]
    fn list_entries_reads_dos_timestamp_as_local_wall_clock() {
        // MS-DOS 形式の 2026-07-30 18:45:00（秒フィールドは 2 秒単位なので 0）
        const DOS_TIME: u16 = (18 << 11) | (45 << 5);
        const DOS_DATE: u16 = ((2026 - 1980) << 9) | (7 << 5) | 30;

        // level 0 ヘッダー: [0]=ヘッダーサイズ [1]=チェックサム [15..17]=時刻 [17..19]=日付。
        // チェックサムは [2, 2+ヘッダーサイズ) のバイト和の下位 8 bit。
        let mut raw = std::fs::read(fixture_path()).expect("fixture");
        raw[15..17].copy_from_slice(&DOS_TIME.to_le_bytes());
        raw[17..19].copy_from_slice(&DOS_DATE.to_le_bytes());
        let header_size = raw[0] as usize;
        raw[1] = raw[2..2 + header_size]
            .iter()
            .fold(0u8, |acc, b| acc.wrapping_add(*b));

        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("stamped.lzh");
        std::fs::write(&archive_path, &raw).unwrap();

        let entry = LzhArchiveProvider
            .list_entries(&archive_path)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "hello.txt")
            .expect("エントリが見つからない");

        let local: chrono::DateTime<chrono::Local> =
            entry.last_modified.expect("更新日時が無い").into();
        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-07-30 18:45:00"
        );
    }

    // --- decode_cp932_path_bytes のユニットテスト ---

    #[test]
    fn test_decode_cp932_path_bytes_ascii() {
        assert_eq!(decode_cp932_path_bytes(b"hello.txt"), "hello.txt");
    }

    #[test]
    fn test_decode_cp932_path_bytes_backslash_separator() {
        assert_eq!(
            decode_cp932_path_bytes(b"subdir\\hello.txt"),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_cp932_path_bytes_slash_separator() {
        assert_eq!(
            decode_cp932_path_bytes(b"subdir/hello.txt"),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_cp932_path_bytes_0xff_separator() {
        assert_eq!(decode_cp932_path_bytes(b"dir\xFFfile.txt"), "dir/file.txt");
    }

    #[test]
    fn test_decode_cp932_path_bytes_cp932_0x5c_trail() {
        // CP932 の「表」= 0x95 0x5C: 後続バイト 0x5C をパス区切りと誤認してはいけない
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // 表.txt
        let result = decode_cp932_path_bytes(bytes);
        assert_eq!(result, "表.txt");
    }

    #[test]
    fn test_decode_cp932_path_bytes_cp932_dir_with_0x5c() {
        // CP932 の「表\hello.txt」: ディレクトリ「表」とファイル「hello.txt」に分かれる
        // 「表」= 0x95 0x5C, 「\」= 0x5C（パス区切り）
        // ただし先行バイト 0x95 の後の 0x5C は後続バイトなので区切らない
        // 次の 0x5C は単独の ASCII バックスラッシュなので区切り
        let bytes: &[u8] = &[
            0x95, 0x5C, // 表 (CP932)
            0x5C, // \ (ASCII パス区切り)
            b'h', b'e', b'l', b'l', b'o', b'.', b't', b'x', b't',
        ];
        let result = decode_cp932_path_bytes(bytes);
        assert_eq!(result, "表/hello.txt");
    }

    #[test]
    fn test_decode_cp932_path_bytes_percent_literal() {
        // ファイル名に % が含まれる場合: そのまま通過すること（percent decode しない）
        assert_eq!(decode_cp932_path_bytes(b"a%2Fb.txt"), "a%2Fb.txt");
    }

    #[test]
    fn test_decode_cp932_path_bytes_dotdot_stripped() {
        // .. コンポーネントはパストラバーサル防止のため除外
        assert_eq!(decode_cp932_path_bytes(b"../etc/passwd"), "etc/passwd");
    }

    #[test]
    fn test_decode_cp932_path_bytes_dot_stripped() {
        assert_eq!(decode_cp932_path_bytes(b"./hello.txt"), "hello.txt");
    }

    // --- decode_cp932_filename_single のユニットテスト ---

    #[test]
    fn test_decode_cp932_filename_single_plain() {
        assert_eq!(decode_cp932_filename_single(b"hello.txt"), "hello.txt");
    }

    #[test]
    fn test_decode_cp932_filename_single_separator_replaced() {
        // パス区切りを含む場合は _ に置換（パストラバーサル防止）
        assert_eq!(decode_cp932_filename_single(b"a/b.txt"), "a_b.txt");
        assert_eq!(decode_cp932_filename_single(b"a\\b.txt"), "a_b.txt");
        assert_eq!(decode_cp932_filename_single(b"a\xFFb.txt"), "a_b.txt");
    }

    #[test]
    fn test_decode_cp932_filename_single_cp932_0x5c_preserved() {
        // CP932「表」(0x95 0x5C) の後続バイト 0x5C は _ に置換されてはいけない
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // 表.txt
        assert_eq!(decode_cp932_filename_single(bytes), "表.txt");
    }

    // --- LzhArchiveProvider の統合テスト ---

    #[test]
    fn test_supports() {
        let provider = LzhArchiveProvider;
        assert!(provider.supports(Path::new("archive.lzh")));
        assert!(provider.supports(Path::new("archive.lha")));
        assert!(provider.supports(Path::new("ARCHIVE.LZH")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    /// 全エントリをフラットに列挙する。ヘッダーの格納順そのままで、
    /// ディレクトリエントリは含まれない（`test_lzh_implicit_directories` を参照）。
    #[test]
    fn test_lzh_list_entries() {
        let entries = LzhArchiveProvider.list_entries(&fixture_path()).unwrap();

        // list_entries の name はルートからのフルパス（= path と同値）。
        assert_eq!(
            summarize(&entries),
            vec![
                (
                    ROOT_FILE,
                    ROOT_FILE,
                    false,
                    root_file_size(),
                    root_file_size()
                ),
                (
                    INNER_PATH,
                    INNER_PATH,
                    false,
                    inner_file_size(),
                    inner_file_size()
                ),
            ]
        );
    }

    #[test]
    fn test_lzh_list_directory_root() {
        let entries = LzhArchiveProvider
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
    fn test_lzh_list_directory_subdir() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;

        let sub = provider.list_directory(&path, Path::new(SUBDIR)).unwrap();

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

        // LZH は全エントリのパスを前方一致で絞り込むだけなので、存在しないディレクトリは
        // 空になる（ISO のようにエラーにはならない）。照合は大文字小文字を区別する。
        assert!(
            provider
                .list_directory(&path, Path::new("no_such_dir"))
                .unwrap()
                .is_empty()
        );
        assert!(
            provider
                .list_directory(&path, Path::new(&SUBDIR.to_uppercase()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_lzh_exists_root() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        assert!(provider.exists(&path, Path::new("")));
    }

    #[test]
    fn test_lzh_exists_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;

        // ルート直下のファイル・暗黙ディレクトリ・その配下のファイルをそれぞれ明示的に見る。
        for entry_path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&path, Path::new(entry_path)),
                "{entry_path} はフィクスチャに存在する"
            );
        }

        assert!(!provider.exists(&path, Path::new(MISSING)));
        assert!(
            !provider.exists(&path, Path::new(&format!("{SUBDIR}/{MISSING}"))),
            "親ディレクトリが存在しても、その配下に無い名前は存在しない"
        );
        assert!(
            !provider.exists(&path, Path::new(&SUBDIR[..SUBDIR.len() - 1])),
            "パスは前方一致ではなくコンポーネント単位で一致すべき"
        );
    }

    /// LZH はディレクトリエントリを持たないため、子のパスから親ディレクトリを導く。
    /// 「列挙には現れないが、ディレクトリとしては見える」ことがこの契約の中身。
    #[test]
    fn test_lzh_implicit_directories() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;

        let entries = provider.list_entries(&path).unwrap();
        assert!(
            !entries.iter().any(|e| e.is_dir || e.path == SUBDIR),
            "フィクスチャは明示的なディレクトリエントリを持たない: {:?}",
            summarize(&entries)
        );

        let root = provider.list_directory(&path, Path::new("")).unwrap();
        let dirs: Vec<_> = root
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(
            dirs,
            vec![SUBDIR],
            "{INNER_PATH} のパスから {SUBDIR} を導くべき"
        );

        assert!(
            provider.exists(&path, Path::new(SUBDIR)),
            "暗黙ディレクトリも存在するものとして扱うべき"
        );
    }

    /// エントリ内容を最後まで展開する。
    ///
    /// このテストは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
    /// アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
    /// の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#709）。
    #[test]
    fn test_lzh_read_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;

        assert_eq!(
            provider.read_entry(&path, Path::new(ROOT_FILE)).unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider.read_entry(&path, Path::new(INNER_PATH)).unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider.read_entry(&path, Path::new(MISSING)).is_err(),
            "存在しないエントリの読み取りはエラーにすべき"
        );
        assert!(
            provider.read_entry(&path, Path::new(SUBDIR)).is_err(),
            "暗黙ディレクトリはファイルとして読めない"
        );
    }
}
