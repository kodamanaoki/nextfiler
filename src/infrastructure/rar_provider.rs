use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
// `unrar` の `file_time` は MS-DOS の日付/時刻ビット列 (u32)。タイムゾーン情報を持たない
// 現地時刻なので `dos_bits_to_system_time` が現地時刻として解釈する（#1154）。
use crate::infrastructure::dos_time::dos_bits_to_system_time;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;
use unrar::Archive;
use unrar::error::{Code, UnrarError};

#[derive(Default)]
pub struct RarArchiveProvider;

fn normalize_path(name: &str) -> String {
    name.replace('\\', "/").trim_end_matches('/').to_string()
}

// この provider の読み口は `unrar::Archive::new`（パスから直接開く）で、`ArchiveSource` を
// 経由しない。したがって `cancel` は受け取るだけで使わない（#2090）。読み口の失敗の分類は
// `classify` が `UnrarError::code` で行う（#2141）。

/// `unrar` の失敗を、環境側（I/O）か書庫側かで `AppError` に振り分ける（#2141）。
///
/// `UnrarError` は `code` と `when` しか持たず、OS のエラーコードは libunrar が捨てる
/// （`CreateFile` の失敗を `ERAR_EOPEN` に畳み、`\\?\` 前置で開き直してから戻るので、戻った
/// 直後の `GetLastError` も契約ではない）。したがって `Io` にしても `raw_os_error()` は `None` で、
/// 種別は `Other`。それでも `ArchiveError` に潰すよりは正しい——開けない書庫を
/// 「書庫が壊れている」と見せず、呼び出し側（`try_exists` の「分からない」側）にも I/O として届く。
///
/// **`ERead` は I/O に数えない**（PR#2148 レビュー P2）。libunrar の `RarErrorToDll` は
/// `RARX_READ`（`ErrorHandler::ReadError`＝読み取りの失敗）だけでなく `RARX_FATAL` も
/// `ERAR_EREAD` に畳み、後者は書庫側の異常でも立つ——分割ボリュームの次巻が RAR でない
/// （`Archive::CheckArc`）・巻の途中で暗号化状態が変わる（`volume.cpp`）・未知の暗号化
/// バージョン（`UnkEncVerMsg`、開くときに `ERead@Open`）。`code` / `when` からは識別できないので、
/// 曖昧な側は従来どおり `ArchiveError` に残す。走査中の NAS の瞬断が「書庫が壊れている」に
/// 見える点は rar では直らない。
fn classify(e: UnrarError) -> AppError {
    match e.code {
        // libunrar の `RarErrorToDll`: RARX_OPEN → EOpen（`File::Open` の失敗・次巻が開けない）、
        // RARX_WRITE → EWrite、RARX_CREATE → ECreate。EClose も閉じられないファイル側の失敗。
        // どれも書庫側の異常からは立たない。
        Code::EOpen | Code::EClose | Code::EWrite | Code::ECreate => {
            AppError::Io(std::io::Error::other(e.to_string()))
        }
        _ => AppError::ArchiveError(e.to_string().into()),
    }
}

impl ArchiveProvider for RarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["rar"]
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let archive = Archive::new(archive_path)
            .open_for_listing()
            .map_err(classify)?;

        let mut entries = Vec::new();
        for result in archive {
            let header = result.map_err(classify)?;
            let name = normalize_path(&header.filename.to_string_lossy());
            if name.is_empty() {
                continue;
            }
            entries.push(ArchiveEntry {
                name: name.clone(),
                path: name,
                is_dir: header.is_directory(),
                size: header.unpacked_size,
                compressed_size: 0,
                last_modified: dos_bits_to_system_time(header.file_time),
            });
        }
        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let archive = Archive::new(archive_path)
            .open_for_listing()
            .map_err(classify)?;

        let target_dir = normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let mut raw_entries: Vec<(String, bool, u64, Option<SystemTime>)> = Vec::new();
        for result in archive {
            let header = result.map_err(classify)?;
            let path = normalize_path(&header.filename.to_string_lossy());
            if path.is_empty() {
                continue;
            }
            if !target_prefix.is_empty() && !path.starts_with(&target_prefix) {
                continue;
            }
            raw_entries.push((
                path,
                header.is_directory(),
                header.unpacked_size,
                dos_bits_to_system_time(header.file_time),
            ));
        }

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
                            last_modified: None, // 暗黙ディレクトリ: 日時不明
                        })
                    }
                } else {
                    Some(ArchiveEntry {
                        name: relative_path.to_string(),
                        path: full_path,
                        is_dir: is_dir_entry,
                        size,
                        compressed_size: 0,
                        last_modified, // 直下エントリ: ヘッダの日時を使用
                    })
                }
            })
            // 重複排除: 明示的ディレクトリの last_modified で暗黙エントリを補完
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

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        // ルートは書庫を開かずに「在る」と答える（`ArchiveProvider::exists` の契約）。
        let path_str = normalize_path(&entry_path.to_string_lossy());
        if path_str.is_empty() {
            return Ok(true);
        }

        let archive = Archive::new(archive_path)
            .open_for_listing()
            .map_err(classify)?;

        let dir_prefix = format!("{}/", path_str);

        for result in archive {
            let header = result.map_err(classify)?;
            let name = normalize_path(&header.filename.to_string_lossy());
            if name == path_str || name.starts_with(&dir_prefix) {
                return Ok(true);
            }
        }

        Ok(false)
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, None)
    }

    /// **先頭だけの取り出しには対応できない**（#1091）。unrar は展開結果を `Vec<u8>` で一括に
    /// しか返さず、データコールバックから途中中断する手段も公開していない。
    ///
    /// 代わりにヘッダー申告の展開サイズで事前に打ち切る。RAR ではこれが健全な上限になる:
    /// libunrar は `Unpack::UnpWriteData` で申告サイズ（`DestUnpSize`）を超える出力を
    /// クランプするため（`unrar_sys` 同梱の `vendor/unrar/unpack50.cpp`）、**実際に吐かれる
    /// バイト数が申告値を上回ることはない**。zip のように「申告が嘘でも読み切る」形とは違う。
    ///
    /// 上限を超えるエントリはエラーになる（呼び出し側はフォールバックする）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, Some(limit))
    }
}

/// エントリ内容を読む。`limit` が `Some` なら、申告展開サイズが上限を超えるエントリは
/// 読まずにエラーにする。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: Option<u64>,
) -> Result<Vec<u8>, AppError> {
    let path_str = normalize_path(&entry_path.to_string_lossy());

    let mut cursor = Archive::new(archive_path)
        .open_for_processing()
        .map_err(classify)?;

    loop {
        let header = cursor.read_header().map_err(classify)?;

        match header {
            None => break,
            Some(header) => {
                let name = normalize_path(&header.entry().filename.to_string_lossy());
                if name == path_str {
                    let unpacked_size = header.entry().unpacked_size;
                    if let Some(limit) = limit
                        && unpacked_size > limit
                    {
                        // 「上限超過」は型で伝える（#1094）。汎用の `ArchiveError` に混ぜると、
                        // 呼び出し側が超過を破損等と区別できず、用途ごとの文言へ変換できない。
                        log::debug!(
                            "rar entry {path_str} unpacks to {unpacked_size} bytes, over the {limit} byte limit; \
                             the unrar crate cannot yield only the first bytes"
                        );
                        return Err(AppError::ArchiveEntryTooLarge(path_str));
                    }
                    let (data, _) = header.read().map_err(classify)?;
                    return Ok(data);
                }
                cursor = header.skip().map_err(classify)?;
            }
        }
    }

    Err(AppError::ArchiveError(
        format!("Entry not found: {path_str}").into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    /// RAR は「先頭だけ取り出す」ができないので、上限を超えるエントリは**読まずにエラー**に
    /// する（#1091）。呼び出し側はこれを受けて従来経路へフォールバックする。
    ///
    /// 上限内のエントリは従来どおり読める。
    #[test]
    fn bounded_read_rejects_entries_over_the_limit() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider;

        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("hello.txt"), 1 << 20, None)
            .expect("上限内のエントリは読めるべき");
        assert!(!whole.is_empty());

        assert!(
            provider
                .read_entry_bounded(&archive_path, Path::new("hello.txt"), 1, None)
                .is_err(),
            "上限を超えるエントリは展開せずエラーにすべき"
        );
    }

    /// RAR の MS-DOS 日時は現地時刻として解釈する（#1154）。
    ///
    /// ZIP / CAB / LZH と違い、`unrar`（libunrar）の `file_time` は**格納された絶対時刻を
    /// 実行環境の現地時刻へ変換した** MS-DOS ビット列で、ビット列自体がタイムゾーンに依存する
    /// （`tests/fixtures/test.rar` の `hello.txt` は JST で 09:00、UTC で 00:00）。これを現地
    /// 時刻として解釈することで、**どのタイムゾーンでも格納された絶対時刻が復元される**。
    ///
    /// したがって壁時計はタイムゾーンで変わり検証に使えない。**絶対時刻**で検証する
    /// （#1171: 壁時計 `1985-01-01 09:00:00` を決め打ちしていたため CI（UTC）で落ちていた）。
    #[test]
    fn list_entries_restores_the_stored_instant_from_local_dos_time() {
        let entry = RarArchiveProvider
            .list_entries(&fixture_path("test.rar"), None)
            .expect("list_entries")
            .into_iter()
            .find(|e| e.name == "hello.txt")
            .expect("エントリが見つからない");

        let utc: chrono::DateTime<chrono::Utc> =
            entry.last_modified.expect("更新日時が無い").into();
        assert_eq!(
            utc.format("%Y-%m-%d %H:%M:%S").to_string(),
            "1985-01-01 00:00:00"
        );
    }

    #[test]
    fn test_rar_provider_integration() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider;

        // list_entries
        let entries = provider
            .list_entries(&archive_path, None)
            .expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));
        assert!(
            entries
                .iter()
                .any(|e| e.name == "folder/inner.txt" && !e.is_dir)
        );

        // exists
        assert!(
            provider
                .exists(&archive_path, Path::new("hello.txt"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder"), None)
                .unwrap()
        );
        assert!(
            provider
                .exists(&archive_path, Path::new("folder/inner.txt"), None)
                .unwrap()
        );
        assert!(
            !provider
                .exists(&archive_path, Path::new("nonexistent"), None)
                .unwrap()
        );

        // list_directory (root)
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list root");
        assert!(root.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(root.iter().any(|e| e.name == "folder" && e.is_dir));
        assert_eq!(root.len(), 2);

        // list_directory (subfolder)
        let sub = provider
            .list_directory(&archive_path, Path::new("folder"), None)
            .expect("list folder");
        assert!(sub.iter().any(|e| e.name == "inner.txt" && !e.is_dir));
        assert_eq!(sub.len(), 1);

        // read_entry
        //
        // このブロックは `feature = "file-viewer"` で囲まれていたが、`read_entry` はネストした
        // アーカイブの取り出しにも使うため常時コンパイルされる（`ArchiveProvider::read_entry`
        // の doc を参照）。CI は既定 feature で走るので、ゲートしたままでは検証されない（#1230）。
        let content = provider
            .read_entry(&archive_path, Path::new("hello.txt"), None)
            .expect("read hello.txt");
        assert_eq!(content, b"Hello World");

        let inner = provider
            .read_entry(&archive_path, Path::new("folder/inner.txt"), None)
            .expect("read folder/inner.txt");
        assert_eq!(inner, b"Inner");
    }

    #[test]
    fn test_rar_provider_last_modified_in_list_directory() {
        let archive_path = fixture_path("test.rar");
        let provider = RarArchiveProvider;

        let entries = provider
            .list_directory(&archive_path, Path::new(""), None)
            .expect("list_directory failed");

        let dir_entry = entries.iter().find(|e| e.name == "folder").unwrap();
        assert!(
            dir_entry.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file_entry = entries.iter().find(|e| e.name == "hello.txt").unwrap();
        assert!(
            file_entry.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }

    #[test]
    fn test_rar_provider_implicit_directories() {
        let archive_path = fixture_path("implicit_dirs.rar");
        let provider = RarArchiveProvider;

        // exists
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

        // list_directory - root
        let root = provider
            .list_directory(&archive_path, Path::new(""), None)
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        // list_directory - a
        let a = provider
            .list_directory(&archive_path, Path::new("a"), None)
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        // list_directory - a/b
        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"), None)
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    /// **ルートは書庫を開かずに「在る」と答える**（`ArchiveProvider::exists` の契約。PR#2137
    /// レビュー P2）。開けない書庫でもルートは `Ok(true)`、子パスは `Err`。
    /// ルート判定を `open_for_listing` の後ろへ戻す変異で落ちる。
    #[test]
    fn the_root_exists_without_opening_the_archive() {
        let provider = RarArchiveProvider;
        let missing = Path::new("C:/nonexistent/archive.rar");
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

    /// **開けない書庫は `ArchiveError` ではなく `Io` として返る**（#2141）。`unrar` は
    /// `ArchiveSource` を通らないので `SourceFailure` の記録は無く、`UnrarError::code`（`EOpen`）
    /// だけが手掛かり。`classify` を `ArchiveError(e.to_string())` に戻す変異で落ちる。
    /// 4 経路（`open_for_listing` ×3 と `open_for_processing`）をまとめて見る。
    #[test]
    fn opening_a_missing_archive_is_reported_as_io() {
        let provider = RarArchiveProvider;
        let missing = Path::new("C:/nonexistent/archive.rar");
        let child = Path::new("hello.txt");
        let attempts: [(&str, Result<(), AppError>); 4] = [
            (
                "list_entries",
                provider.list_entries(missing, None).map(|_| ()),
            ),
            (
                "list_directory",
                provider
                    .list_directory(missing, Path::new(""), None)
                    .map(|_| ()),
            ),
            ("exists", provider.exists(missing, child, None).map(|_| ())),
            (
                "read_entry",
                provider.read_entry(missing, child, None).map(|_| ()),
            ),
        ];
        for (label, result) in attempts {
            let err = result.expect_err(&format!("{label}: 存在しない書庫で成功した"));
            assert!(
                matches!(&err, AppError::Io(e) if e.raw_os_error().is_none()),
                "{label}: Io 以外で戻った: {err:?}"
            );
        }
    }

    /// 対照: **rar でないファイルは `ArchiveError`のまま**（`BadArchive`）。開く失敗を一律
    /// `Io` にする変異で落ちる。
    #[test]
    fn a_non_rar_file_is_still_an_archive_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let not_rar = dir.path().join("plain.rar");
        std::fs::write(&not_rar, b"this is not a rar archive").expect("write");

        let err = RarArchiveProvider
            .exists(&not_rar, Path::new("hello.txt"), None)
            .expect_err("rar でないファイルで成功した");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "ArchiveError 以外で戻った: {err:?}"
        );
    }

    /// 対照: **走査中に壊れたヘッダーに当たれば `ArchiveError`**（`BadData@Read`）。fixture を
    /// 途中で切ると開くところまでは通り、2 件目のヘッダーで落ちる。走査側の `map_err` を
    /// 一律 `Io` にする変異で落ちる。
    #[test]
    fn a_damaged_header_while_walking_is_an_archive_error() {
        let whole = std::fs::read(fixture_path("test.rar")).expect("fixture");
        let dir = tempfile::tempdir().expect("tempdir");
        let truncated = dir.path().join("truncated.rar");
        std::fs::write(&truncated, &whole[..whole.len() / 2]).expect("write");

        let provider = RarArchiveProvider;
        let err = provider
            .list_entries(&truncated, None)
            .expect_err("切れた書庫の走査が成功した");
        assert!(
            matches!(err, AppError::ArchiveError(_)),
            "ArchiveError 以外で戻った: {err:?}"
        );
        // 前提: 開くところは通っている（開けなければ `Io` で上の assert が別の理由で落ちる）。
        assert!(
            provider
                .exists(&truncated, Path::new("hello.txt"), None)
                .expect("1 件目までは読める"),
            "1 件目の hello.txt は切る前に在る"
        );
    }

    /// `classify` の振り分けを `Code` 全 variant で固定する。`EClose` 等は実ファイルでは
    /// 作れない（読み口を差し替えられない）ので、ここが唯一の観測点。**`ERead` は書庫側
    /// （`RARX_FATAL`）も混じるので `ArchiveError` 側**（PR#2148 レビュー P2）。`ERead` を
    /// `Io` に足す変異で落ちる。
    #[test]
    fn classify_maps_file_side_codes_to_io_and_the_rest_to_archive_error() {
        use unrar::error::When;
        let io_side = [Code::EOpen, Code::EClose, Code::EWrite, Code::ECreate];
        let archive_side = [
            Code::ERead,
            Code::Success,
            Code::EndArchive,
            Code::NoMemory,
            Code::BadData,
            Code::BadArchive,
            Code::UnknownFormat,
            Code::SmallBuf,
            Code::Unknown,
            Code::MissingPassword,
            Code::EReference,
            Code::BadPassword,
        ];
        for code in io_side {
            let err = classify(UnrarError::from(code, When::Read));
            assert!(matches!(err, AppError::Io(_)), "{code:?}: {err:?}");
        }
        for code in archive_side {
            let err = classify(UnrarError::from(code, When::Read));
            assert!(
                matches!(err, AppError::ArchiveError(_)),
                "{code:?}: {err:?}"
            );
        }
    }
}
