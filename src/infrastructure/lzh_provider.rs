use crate::application::archive_encoding::ArchiveEncoding;
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::code_page::CodePageDecoder;
use crate::infrastructure::dos_time;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

// delharc extra header type identifiers
const EXT_HEADER_FILENAME: u8 = 0x01;
const EXT_HEADER_PATH: u8 = 0x02;

/// 上書きが無いときに LZH のエントリ名を読むコードページ（#1633）。
///
/// **設定 `zip_filename_encoding`（＝閲覧者の ACP）へ落とさない。** LZH ヘッダーは ZIP の
/// UTF-8 フラグに相当するものを持たず、実在する書庫はほぼ日本語圏の道具で作られた CP932。
/// 閲覧者の環境が 1252 でも既定は CP932 が正しい（[`ArchiveProvider::filename_code_page_default`]
/// の doc を参照）。ほかの文字コードで作られた書庫は書庫ごとの指定（#1502）で読み替える。
pub const LZH_DEFAULT_CODE_PAGE: u32 = 932;

pub struct LzhArchiveProvider {
    /// エントリ名の復号に使うコードページの決定点（#1502 / #1633）。
    ///
    /// **1 つの値ではなく解決器を持つ**。書庫ごとの上書きがあるため、コードページは
    /// 「どの書庫を開いているか」で決まる。アプリで唯一の [`ArchiveEncoding`] を受け取る。
    encoding: Arc<ArchiveEncoding>,
    /// 上書きが無いときの値。本番は [`LZH_DEFAULT_CODE_PAGE`]。
    default_code_page: u32,
}

impl LzhArchiveProvider {
    pub fn new(encoding: Arc<ArchiveEncoding>) -> Self {
        Self {
            encoding,
            default_code_page: LZH_DEFAULT_CODE_PAGE,
        }
    }

    /// 上書きの無い書庫を固定のコードページで読む provider（テスト用の近道）。
    ///
    /// 申告（[`ArchiveProvider::filename_code_page_default`]）も同じ値を返すので、復号と
    /// 「既定」の表示は本番と同じく一致する。
    pub fn with_code_page(code_page: u32) -> Self {
        Self {
            encoding: Arc::new(ArchiveEncoding::default()),
            default_code_page: code_page,
        }
    }

    /// `archive_path` のエントリ名を復号する復号器。
    ///
    /// **呼び出しごとに 1 度だけ作る**（エントリごとではない）。先行バイト範囲の取得も
    /// 上書き表の引き当ても、1 回の列挙で 1 度で足りる。
    ///
    /// 形式の既定は**申告と同じ式**（[`ArchiveProvider::filename_code_page_default`]）から取る。
    /// フィールドを直に読むと、申告だけ書き換えたときに**「既定 (1252)」と表示しながら CP932 で
    /// 読む**状態が作れてしまう（実機の対照ビルドで実際に再現した）。ここを通しておけば、
    /// 表示と復号は構造として割れない。
    fn decoder_for(&self, archive_path: &Path) -> CodePageDecoder {
        CodePageDecoder::new(
            self.encoding
                .code_page_for_format(archive_path, self.filename_code_page_default()),
        )
    }
}

impl Default for LzhArchiveProvider {
    /// 設定なしで構築されるテスト・後方互換用フォールバック。既定は [`LZH_DEFAULT_CODE_PAGE`]。
    fn default() -> Self {
        Self::new(Arc::new(ArchiveEncoding::default()))
    }
}

/// コードページを考慮してパス区切りで各コンポーネントに分割し、デコードして `/` 結合する。
///
/// 区切り文字: `\` (0x5C)、`/` (0x2F)、`\xFF`。
/// **先行バイトの直後の 1 バイトは区切り文字と見なさない**（CP932 の「表」= `0x95 0x5C`)。
/// どのバイトが先行バイトかは `decoder` が持つ——コードページを差し替えたら分割規則も一緒に
/// 動かないと、2 バイト目が `0x5C` / `0x2F` の文字を含む名前でパスが誤分割される（#1633）。
/// `.` / `..` コンポーネントはパストラバーサル防止のため除外する。
fn decode_path_bytes(data: &[u8], decoder: &CodePageDecoder) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut i = 0;

    while i < data.len() {
        let b = data[i];
        if decoder.is_lead_byte(b) {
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
                parts.push(decoder.decode(&component));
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
        parts.push(decoder.decode(&current));
    }

    parts.join("/")
}

/// コードページを考慮して単一ファイル名コンポーネントをデコードする。
///
/// `EXT_HEADER_FILENAME` はパスではなくファイル名単体を格納するため、
/// パス区切り文字 (`\`, `/`, `\xFF`) は `_` に置換してコンポーネントの
/// 分割・パストラバーサルを防ぐ。
fn decode_filename_single(data: &[u8], decoder: &CodePageDecoder) -> String {
    let mut sanitized: Vec<u8> = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if decoder.is_lead_byte(b) {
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
    decoder.decode(&sanitized)
}

/// ヘッダーからアーカイブ内パスを、指定のコードページでデコードする。
///
/// Level 0/1: `header.filename` に生バイトのフルパスが格納されている。
/// Level 2/3: extra headers の `EXT_HEADER_PATH` (0x02) にディレクトリ、
///            `EXT_HEADER_FILENAME` (0x01) にファイル名が格納される。
fn decode_lzh_path(header: &delharc::LhaHeader, decoder: &CodePageDecoder) -> String {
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
            decode_path_bytes(dir_bytes, decoder)
        } else {
            String::new()
        };

        if !fname.is_empty() && fname != b"." && fname != b".." {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(&decode_filename_single(fname, decoder));
        }

        path
    } else {
        // Level 0/1: header.filename にフルパスが格納されている
        decode_path_bytes(&header.filename, decoder)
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
fn read_all_entries(
    archive_path: &Path,
    decoder: &CodePageDecoder,
) -> Result<Vec<ArchiveEntry>, AppError> {
    let mut reader = delharc::parse_file(archive_path).map_err(AppError::Io)?;

    let mut entries = Vec::new();

    loop {
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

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
            .map_err(|e| AppError::ArchiveError(e.to_string().into()))?
        {
            break;
        }
    }

    Ok(entries)
}

// この provider の読み口は `delharc::parse_file`（パスから直接開く）で、`ArchiveSource` を
// 経由しない。したがって `cancel` は受け取るだけで使わない（#2090）。
impl ArchiveProvider for LzhArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["lzh", "lha"]
    }

    /// LZH ヘッダーは ZIP の UTF-8 フラグに相当するものを持たないので、エントリ名の文字コードは
    /// 外から与えるしかない。書庫ごとの指定（#1502）が効く 2 つ目の形式（#1633）。
    fn uses_filename_code_page(&self) -> bool {
        true
    }

    /// 上書きが無いときは [`LZH_DEFAULT_CODE_PAGE`]（設定 `zip_filename_encoding` ではない）。
    fn filename_code_page_default(&self) -> Option<u32> {
        Some(self.default_code_page)
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        read_all_entries(archive_path, &self.decoder_for(archive_path))
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let target_dir = normalize_path(&internal_path.to_string_lossy().replace('\\', "/"));
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let all_entries = read_all_entries(archive_path, &self.decoder_for(archive_path))?;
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

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let path_str = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));
        if path_str.is_empty() {
            return Ok(true);
        }

        let entries = read_all_entries(archive_path, &self.decoder_for(archive_path))?;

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
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(
            archive_path,
            entry_path,
            u64::MAX,
            &self.decoder_for(archive_path),
        )
    }

    /// ヘッダーの申告サイズは見ずに、展開するバイト数そのものを `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(
            archive_path,
            entry_path,
            limit,
            &self.decoder_for(archive_path),
        )
    }
}

/// エントリ内容を先頭 `limit` バイトまで読む。`read_entry` / `read_entry_bounded` の実体。
///
/// 探すのは**列挙に出たのと同じ復号結果**なので、`decoder` は列挙側と同じものを渡す。
/// 別のコードページで引くと、一覧に見えている名前で開けない。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: u64,
    decoder: &CodePageDecoder,
) -> Result<Vec<u8>, AppError> {
    let target = normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));

    let mut reader = delharc::parse_file(archive_path).map_err(AppError::Io)?;

    loop {
        let path_str = normalize_path(&decode_lzh_path(reader.header(), decoder));

        if path_str == target {
            return read_prefix(reader, limit);
        }

        if !reader
            .next_file()
            .map_err(|e| AppError::ArchiveError(e.to_string().into()))?
        {
            break;
        }
    }

    Err(AppError::ArchiveError(
        format!("Entry not found: {target}").into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::archive_entry_test_support::summarize;
    use crate::infrastructure::code_page::CP_UTF8;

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
        let provider = LzhArchiveProvider::default();
        let entry = provider
            .list_entries(&archive_path, None)
            .expect("list_entries")
            .into_iter()
            .find(|e| !e.is_dir && e.size > 2)
            .expect("fixture should contain a file entry");

        let whole = provider
            .read_entry(&archive_path, Path::new(&entry.path), None)
            .expect("read_entry");
        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new(&entry.path), 2, None)
            .expect("read_entry_bounded");

        assert_eq!(prefix, whole[..2]);
        assert_eq!(
            provider
                .read_entry_bounded(&archive_path, Path::new(&entry.path), 1 << 20, None)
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

        let entry = LzhArchiveProvider::default()
            .list_entries(&archive_path, None)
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

    // --- decode_path_bytes のユニットテスト ---

    /// 既定（CP932）の復号器。書庫ごとの指定が無いときに provider が使うのと同じ値。
    fn cp932() -> CodePageDecoder {
        CodePageDecoder::new(LZH_DEFAULT_CODE_PAGE)
    }

    /// CP932 の「表」（`0x95 0x5C`）。**2 バイト目がパス区切りと同じ値**の材料。
    const SJIS_HYOU: &[u8] = &[0x95, 0x5C];

    #[test]
    fn test_decode_path_bytes_ascii() {
        assert_eq!(decode_path_bytes(b"hello.txt", &cp932()), "hello.txt");
    }

    #[test]
    fn test_decode_path_bytes_backslash_separator() {
        assert_eq!(
            decode_path_bytes(b"subdir\\hello.txt", &cp932()),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_slash_separator() {
        assert_eq!(
            decode_path_bytes(b"subdir/hello.txt", &cp932()),
            "subdir/hello.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_0xff_separator() {
        assert_eq!(
            decode_path_bytes(b"dir\xFFfile.txt", &cp932()),
            "dir/file.txt"
        );
    }

    #[test]
    fn test_decode_path_bytes_cp932_0x5c_trail() {
        // CP932 の「表」= 0x95 0x5C: 後続バイト 0x5C をパス区切りと誤認してはいけない
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // 表.txt
        assert_eq!(decode_path_bytes(bytes, &cp932()), "表.txt");
    }

    #[test]
    fn test_decode_path_bytes_cp932_dir_with_0x5c() {
        // CP932 の「表\hello.txt」: ディレクトリ「表」とファイル「hello.txt」に分かれる
        // 「表」= 0x95 0x5C, 「\」= 0x5C（パス区切り）
        // ただし先行バイト 0x95 の後の 0x5C は後続バイトなので区切らない
        // 次の 0x5C は単独の ASCII バックスラッシュなので区切り
        let bytes: &[u8] = &[
            0x95, 0x5C, // 表 (CP932)
            0x5C, // \ (ASCII パス区切り)
            b'h', b'e', b'l', b'l', b'o', b'.', b't', b'x', b't',
        ];
        assert_eq!(decode_path_bytes(bytes, &cp932()), "表/hello.txt");
    }

    /// **分割規則は選ばれたコードページに追随する**（#1633 の非自明点）。
    ///
    /// `0xA8` は CP932 では単独の半角カナ、GBK（936）では先行バイト。同じ `0xA8 0x5C` が
    /// 前者では「`¨` + 区切り」で 2 コンポーネントに割れ、後者では 1 文字になる。
    /// 復号器だけ差し替えて先行バイト範囲を CP932 に固定したままだと、GBK の書庫で
    /// **2 バイト目が `0x5C` の文字を含む名前がパスとして誤分割される**（ZIP が #1283 で
    /// 踏んだのと同じ形）。
    #[test]
    fn test_decode_path_bytes_split_follows_the_code_page() {
        let bytes: &[u8] = &[0xA8, 0x5C, b'a', b'.', b't', b'x', b't'];

        let via_cp932 = decode_path_bytes(bytes, &cp932());
        assert!(
            via_cp932.contains('/'),
            "CP932 では 0xA8 は先行バイトではないので 0x5C が区切りになる: {via_cp932}"
        );

        let via_gbk = decode_path_bytes(bytes, &CodePageDecoder::new(936));
        assert!(
            !via_gbk.contains('/'),
            "GBK では 0xA8 0x5C で 1 文字なので区切ってはいけない: {via_gbk}"
        );
    }

    /// 単一バイトのコードページでは、CP932 の 2 バイト文字も 2 つの文字として読まれ、
    /// 2 バイト目が `0x5C` ならそこで割れる。「表.txt」が別物になるのは正しい挙動で、
    /// 利用者はそれを見て別の候補を選ぶ。
    #[test]
    fn test_decode_path_bytes_single_byte_code_page_splits_at_0x5c() {
        let mut bytes = SJIS_HYOU.to_vec();
        bytes.extend_from_slice(b".txt");

        assert_eq!(decode_path_bytes(&bytes, &cp932()), "表.txt");
        assert_eq!(
            decode_path_bytes(&bytes, &CodePageDecoder::new(1252)),
            "•/.txt",
            "CP1252 では 0x95 が 1 文字・0x5C が区切りになる"
        );
    }

    /// **偶発的に妥当な UTF-8 でも、設定されたコードページで読む**（#1633）。
    ///
    /// 旧実装は「まず UTF-8 として読めたらそれを使う」だったため、CP932 の書庫でも
    /// UTF-8 として妥当なバイト列だけ別の読みになっていた。LZH には ZIP の UTF-8 フラグに
    /// 相当するものが無く、「読めた」は根拠にならない（#1283 が ZIP で出した結論）。
    #[test]
    fn test_decode_path_bytes_prefers_the_code_page_over_valid_utf8() {
        // CP932 の「あ」= 0x82 0xA0。UTF-8 としても妥当な 2 バイト列ではないので、
        // UTF-8 として妥当かつ CP932 でも読めるものを使う: 0xC2 0xA9（UTF-8 なら ©）。
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "前提: raw は偶発的に妥当な UTF-8"
        );

        assert_eq!(
            decode_path_bytes(raw, &cp932()),
            "ﾂｩ.txt",
            "CP932 指定なら 0xC2 0xA9 は半角カナ 2 文字として読む"
        );
        assert_eq!(
            decode_path_bytes(raw, &CodePageDecoder::new(CP_UTF8)),
            "©.txt",
            "UTF-8 を選んだときだけ UTF-8 として読む"
        );
    }

    #[test]
    fn test_decode_path_bytes_percent_literal() {
        // ファイル名に % が含まれる場合: そのまま通過すること（percent decode しない）
        assert_eq!(decode_path_bytes(b"a%2Fb.txt", &cp932()), "a%2Fb.txt");
    }

    #[test]
    fn test_decode_path_bytes_dotdot_stripped() {
        // .. コンポーネントはパストラバーサル防止のため除外
        assert_eq!(decode_path_bytes(b"../etc/passwd", &cp932()), "etc/passwd");
    }

    #[test]
    fn test_decode_path_bytes_dot_stripped() {
        assert_eq!(decode_path_bytes(b"./hello.txt", &cp932()), "hello.txt");
    }

    // --- decode_filename_single のユニットテスト ---

    #[test]
    fn test_decode_filename_single_plain() {
        assert_eq!(decode_filename_single(b"hello.txt", &cp932()), "hello.txt");
    }

    #[test]
    fn test_decode_filename_single_separator_replaced() {
        // パス区切りを含む場合は _ に置換（パストラバーサル防止）
        assert_eq!(decode_filename_single(b"a/b.txt", &cp932()), "a_b.txt");
        assert_eq!(decode_filename_single(b"a\\b.txt", &cp932()), "a_b.txt");
        assert_eq!(decode_filename_single(b"a\xFFb.txt", &cp932()), "a_b.txt");
    }

    #[test]
    fn test_decode_filename_single_cp932_0x5c_preserved() {
        // CP932「表」(0x95 0x5C) の後続バイト 0x5C は _ に置換されてはいけない
        let bytes: &[u8] = &[0x95, 0x5C, 0x2E, 0x74, 0x78, 0x74]; // 表.txt
        assert_eq!(decode_filename_single(bytes, &cp932()), "表.txt");
    }

    /// ファイル名単体の置換規則も選ばれたコードページに追随する（`decode_path_bytes` と同じ穴）。
    ///
    /// **`'_'` を含むかでは測らない。** 置換してしまった `0x5F` が先行バイトの後続として
    /// 別の 1 文字に化けると、結果に `'_'` は現れず「置換していない」と見分けが付かない
    /// （変異検証で実際に緑のまま通った）。置換が起きていないことは**バイト列をそのまま
    /// 復号した結果と一致するか**で見る。
    #[test]
    fn test_decode_filename_single_replacement_follows_the_code_page() {
        let bytes: &[u8] = &[0xA8, 0x5C, b'a'];

        let via_cp932 = decode_filename_single(bytes, &cp932());
        assert_eq!(
            via_cp932,
            format!(
                "{}_a",
                crate::infrastructure::code_page::decode(&[0xA8], 932)
            ),
            "CP932 では 0x5C は単独の区切り＝ _ へ置換"
        );

        let gbk = CodePageDecoder::new(936);
        assert_eq!(
            decode_filename_single(bytes, &gbk),
            gbk.decode(bytes),
            "GBK では 0xA8 0x5C で 1 文字＝置換せずそのまま復号すべき"
        );
    }

    // --- 書庫単位のエンコーディング指定（#1633） ---

    /// MS-DOS / LZH の CRC16（多項式 0xA001）。組み立てたヘッダーに正しい値を入れるためだけの
    /// 実装で、`delharc` が読み飛ばさないようにする。
    fn crc16(data: &[u8]) -> u16 {
        let mut crc: u16 = 0;
        for &byte in data {
            crc ^= byte as u16;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xA001
                } else {
                    crc >> 1
                };
            }
        }
        crc
    }

    /// **生バイトの名前**を 1 件だけ持つ level 0（無圧縮 `-lh0-`）の LZH を組み立てる。
    ///
    /// コミット済みの `test.lzh` は ASCII 名しか持たず、コードページを変えても表示が変わらない
    /// ——名前の復号を provider 越しに見るには、2 バイト文字の名前を持つ書庫がここで要る。
    ///
    /// level 0 ヘッダー: `[0]`=ヘッダーサイズ（`[2]` 以降の長さ） `[1]`=チェックサム
    /// `[2..7]`=圧縮法 `[7..11]`=圧縮後サイズ `[11..15]`=元サイズ `[15..19]`=MS-DOS 日時
    /// `[19]`=属性 `[20]`=レベル `[21]`=名前長 `[22..]`=名前 + データの CRC16。
    fn build_lzh_with_raw_name(raw_name: &[u8], body: &[u8]) -> Vec<u8> {
        let mut header: Vec<u8> = Vec::new();
        header.extend_from_slice(b"-lh0-");
        header.extend_from_slice(&(body.len() as u32).to_le_bytes());
        header.extend_from_slice(&(body.len() as u32).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // 時刻
        header.extend_from_slice(&0u16.to_le_bytes()); // 日付
        header.push(0x20); // 属性
        header.push(0x00); // level 0
        header.push(raw_name.len() as u8);
        header.extend_from_slice(raw_name);
        header.extend_from_slice(&crc16(body).to_le_bytes());

        let mut archive: Vec<u8> = Vec::new();
        archive.push(header.len() as u8);
        archive.push(header.iter().fold(0u8, |acc, b| acc.wrapping_add(*b)));
        archive.extend_from_slice(&header);
        archive.extend_from_slice(body);
        archive.push(0x00); // 終端（ヘッダーサイズ 0）
        archive
    }

    /// 「表.txt」（CP932）の名前を持つ書庫を一時ディレクトリへ書き出す。
    fn sjis_archive(dir: &std::path::Path) -> (std::path::PathBuf, Vec<u8>) {
        let mut raw = SJIS_HYOU.to_vec();
        raw.extend_from_slice(b".txt");
        let path = dir.join("jp.lzh");
        std::fs::write(&path, build_lzh_with_raw_name(&raw, b"body")).expect("write archive");
        (path, raw)
    }

    fn listed_paths(provider: &LzhArchiveProvider, archive: &std::path::Path) -> Vec<String> {
        provider
            .list_entries(archive, None)
            .expect("list_entries")
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    /// **LZH の既定は設定 `zip_filename_encoding` ではなく CP932**（#1633 / 案 A）。
    ///
    /// 閲覧者の環境が CP1252 でも、LZH の名前は CP932 として読む。ここが設定値へ落ちると、
    /// 非日本語環境では従来（Shift_JIS 決め打ち）読めていた書庫が既定で化ける。
    #[test]
    fn the_setting_does_not_override_the_lzh_default() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = sjis_archive(dir.path());

        let provider = LzhArchiveProvider::new(Arc::new(ArchiveEncoding::new(1252)));
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()]
        );
        assert_eq!(
            provider.filename_code_page_default(),
            Some(LZH_DEFAULT_CODE_PAGE)
        );
    }

    /// 書庫ごとの指定が一覧まで届き、解除で既定へ戻る（#1502 の基盤 × LZH）。
    #[test]
    fn a_per_archive_override_changes_the_listed_names() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, raw) = sjis_archive(dir.path());

        let encoding = Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE));
        let provider = LzhArchiveProvider::new(encoding.clone());
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()]
        );

        encoding.set_override(&archive, Some(950));
        let via_big5 = listed_paths(&provider, &archive);
        assert_eq!(
            via_big5,
            vec![decode_path_bytes(&raw, &CodePageDecoder::new(950))]
        );
        assert_ne!(via_big5, vec!["表.txt".to_string()], "指定が効いていない");
        assert!(
            !via_big5[0].contains('/'),
            "Big5 でも 0x95 は先行バイト＝分割してはいけない: {via_big5:?}"
        );

        encoding.set_override(&archive, None);
        assert_eq!(
            listed_paths(&provider, &archive),
            vec!["表.txt".to_string()],
            "解除で LZH の既定へ戻る"
        );
    }

    /// **申告した既定と、実際に復号に使う値は同じ**（#1633）。
    ///
    /// ポップアップの「既定」表示はこの申告を出す。片方だけ別の値を見ると「既定 (932)」と
    /// 出しながら別のコードページで読む状態になり、利用者は何を選び直せばよいか判断できない。
    #[test]
    fn the_declared_default_is_the_one_actually_used() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, raw) = sjis_archive(dir.path());

        for code_page in [932, 950, 1252] {
            let provider = LzhArchiveProvider::with_code_page(code_page);
            assert_eq!(provider.filename_code_page_default(), Some(code_page));
            assert_eq!(
                listed_paths(&provider, &archive),
                vec![decode_path_bytes(&raw, &CodePageDecoder::new(code_page))],
                "CP{code_page} の申告と復号がずれている"
            );
        }
    }

    /// 読み出しは**一覧に出た名前**で引ける（列挙と `read_entry` が同じ復号器を使う）。
    #[test]
    fn read_entry_finds_the_name_as_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = sjis_archive(dir.path());

        let encoding = Arc::new(ArchiveEncoding::new(LZH_DEFAULT_CODE_PAGE));
        let provider = LzhArchiveProvider::new(encoding.clone());
        let listed = listed_paths(&provider, &archive);
        assert_eq!(
            provider
                .read_entry(&archive, Path::new(&listed[0]), None)
                .expect("read_entry"),
            b"body"
        );

        encoding.set_override(&archive, Some(950));
        let listed = listed_paths(&provider, &archive);
        assert_eq!(
            provider
                .read_entry(&archive, Path::new(&listed[0]), None)
                .expect("指定後も一覧の名前で開けるべき"),
            b"body"
        );
    }

    // --- LzhArchiveProvider の統合テスト ---

    /// LZH はファイル名の文字コードを書庫の中に持たないので、書庫ごとの指定が効く（#1633）。
    #[test]
    fn test_lzh_uses_filename_code_page() {
        assert!(LzhArchiveProvider::default().uses_filename_code_page());
    }

    #[test]
    fn test_supports() {
        let provider = LzhArchiveProvider::default();
        assert!(provider.supports(Path::new("archive.lzh")));
        assert!(provider.supports(Path::new("archive.lha")));
        assert!(provider.supports(Path::new("ARCHIVE.LZH")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    /// 全エントリをフラットに列挙する。ヘッダーの格納順そのままで、
    /// ディレクトリエントリは含まれない（`test_lzh_implicit_directories` を参照）。
    #[test]
    fn test_lzh_list_entries() {
        let entries = LzhArchiveProvider::default()
            .list_entries(&fixture_path(), None)
            .unwrap();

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
        let entries = LzhArchiveProvider::default()
            .list_directory(&fixture_path(), Path::new(""), None)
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
        let provider = LzhArchiveProvider::default();

        let sub = provider
            .list_directory(&path, Path::new(SUBDIR), None)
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

        // LZH は全エントリのパスを前方一致で絞り込むだけなので、存在しないディレクトリは
        // 空になる（ISO のようにエラーにはならない）。照合は大文字小文字を区別する。
        assert!(
            provider
                .list_directory(&path, Path::new("no_such_dir"), None)
                .unwrap()
                .is_empty()
        );
        assert!(
            provider
                .list_directory(&path, Path::new(&SUBDIR.to_uppercase()), None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_lzh_exists_root() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();
        assert!(provider.exists(&path, Path::new(""), None).unwrap());
    }

    #[test]
    fn test_lzh_exists_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        // ルート直下のファイル・暗黙ディレクトリ・その配下のファイルをそれぞれ明示的に見る。
        for entry_path in [ROOT_FILE, SUBDIR, INNER_PATH] {
            assert!(
                provider.exists(&path, Path::new(entry_path), None).unwrap(),
                "{entry_path} はフィクスチャに存在する"
            );
        }

        assert!(!provider.exists(&path, Path::new(MISSING), None).unwrap());
        assert!(
            !provider
                .exists(&path, Path::new(&format!("{SUBDIR}/{MISSING}")), None)
                .unwrap(),
            "親ディレクトリが存在しても、その配下に無い名前は存在しない"
        );
        assert!(
            !provider
                .exists(&path, Path::new(&SUBDIR[..SUBDIR.len() - 1]), None)
                .unwrap(),
            "パスは前方一致ではなくコンポーネント単位で一致すべき"
        );
    }

    /// LZH はディレクトリエントリを持たないため、子のパスから親ディレクトリを導く。
    /// 「列挙には現れないが、ディレクトリとしては見える」ことがこの契約の中身。
    #[test]
    fn test_lzh_implicit_directories() {
        let path = fixture_path();
        let provider = LzhArchiveProvider::default();

        let entries = provider.list_entries(&path, None).unwrap();
        assert!(
            !entries.iter().any(|e| e.is_dir || e.path == SUBDIR),
            "フィクスチャは明示的なディレクトリエントリを持たない: {:?}",
            summarize(&entries)
        );

        let root = provider.list_directory(&path, Path::new(""), None).unwrap();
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
            provider.exists(&path, Path::new(SUBDIR), None).unwrap(),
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
        let provider = LzhArchiveProvider::default();

        assert_eq!(
            provider
                .read_entry(&path, Path::new(ROOT_FILE), None)
                .unwrap(),
            ROOT_FILE_CONTENT
        );
        assert_eq!(
            provider
                .read_entry(&path, Path::new(INNER_PATH), None)
                .unwrap(),
            INNER_CONTENT
        );

        assert!(
            provider
                .read_entry(&path, Path::new(MISSING), None)
                .is_err(),
            "存在しないエントリの読み取りはエラーにすべき"
        );
        assert!(
            provider.read_entry(&path, Path::new(SUBDIR), None).is_err(),
            "暗黙ディレクトリはファイルとして読めない"
        );
    }
}
