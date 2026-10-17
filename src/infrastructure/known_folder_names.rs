//! 既知フォルダー（ダウンロード・ドキュメント等）の実パス → ローカライズ表示名の表（#2320）。
//!
//! Explorer は `C:\Users\<u>\Downloads` を `desktop.ini` の `LocalizedResourceName` に従って
//! 「ダウンロード」と出す。#2299 で `shell:Downloads` 等が `Physical` へ正規化されてから、
//! タブ名は実パスの `file_name()`（`Downloads`）になっていた。ここはその名前を供給する。
//!
//! # 表は 1 回だけ作り、引くときは I/O しない
//!
//! タブ名は遷移・タブ挿入・`sync_tabs` のたびに UI スレッドで組まれる。そのたびにシェル API を
//! 投げると、NAS 上のフォルダーでは `desktop.ini` 読みで数十秒止まりうる（`SHGetFileInfoW` は
//! コールドで秒単位）。そこで既知フォルダーの実パスと表示名を**プロセスで 1 回だけ**引いて
//! 表にし、タブ名を組むときは文字列の照合だけで答える。
//!
//! - ネットワーク越しの既知フォルダー（NAS へのリダイレクト）は表へ入れない（英名のまま）。
//!   判定は I/O なしの [`network_path::is_network_path`](super::network_path::is_network_path)。
//! - 表示言語の切替はサインアウトが前提なので表は作り直さない。実行中に既知フォルダーの
//!   場所を移した場合は、再起動まで旧い場所に名前が付いたままになる。初回に解決できなかった
//!   既知フォルダー（メディアを抜いたドライブ上など）も、再起動まで英名のまま。
//!
//! # 表示専用
//!
//! ここが返す名前はタブ名などの**表示**にだけ使う。リネーム・比較・同期など名前を同一性に
//! 使う経路は実パス（`file_name()`）を見ること。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// `path` が既知フォルダーそのものなら、そのローカライズ表示名を返す。配下は対象外。
pub fn localized_name(path: &Path) -> Option<String> {
    static TABLE: OnceLock<Vec<(PathBuf, String)>> = OnceLock::new();
    lookup(TABLE.get_or_init(build_table), path).map(str::to_string)
}

/// 表の対象。ユーザーフォルダーのうち Explorer がローカライズ名で出すもの。
fn known_folder_ids() -> [&'static windows::core::GUID; 11] {
    use windows::Win32::UI::Shell::{
        FOLDERID_Contacts, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
        FOLDERID_Favorites, FOLDERID_Links, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_SavedGames,
        FOLDERID_SavedSearches, FOLDERID_Videos,
    };
    [
        &FOLDERID_Desktop,
        &FOLDERID_Documents,
        &FOLDERID_Downloads,
        &FOLDERID_Music,
        &FOLDERID_Pictures,
        &FOLDERID_Videos,
        &FOLDERID_Favorites,
        &FOLDERID_Links,
        &FOLDERID_Contacts,
        &FOLDERID_SavedGames,
        &FOLDERID_SavedSearches,
    ]
}

fn build_table() -> Vec<(PathBuf, String)> {
    // 初回はふつう UI スレッド（STA 初期化済み → `S_FALSE` で釣り合う）。テストなど未初期化の
    // スレッドから来ても、シェル API を投げる間だけ初期化しておく。
    let _com = super::com_scope::ComScope::new();
    // ネットワーク除外ではリムーバブル・メディア無しのドライブ（既知フォルダーを SD カードへ
    // 移した構成）は外れない。そこでの「ディスクを挿入してください」や長い待ちを即エラーにする。
    super::drives_root_filesystem::with_fail_critical_errors(|| {
        build_table_with(
            known_folder_ids().into_iter().filter_map(known_folder_path),
            super::network_path::is_network_path,
            |path| super::drives_root_filesystem::shell_display_name(&path.to_string_lossy()),
        )
    })
}

/// 既知フォルダーのパスを引くときのフラグ。**存在確認をさせない**（PR#2427 レビュー P2）。
///
/// 既定（`KF_FLAG_DEFAULT`）はパスの存在を確かめるため、切断中・到達不能な NAS へリダイレクト
/// された既知フォルダーでは、ネットワーク除外（[`build_table_with`]）に届く前のこの取得自体が
/// ネットワークのタイムアウトを待つ。`SEM_FAILCRITICALERRORS` はこの確認を省かない。現在の
/// パスだけを引き、存在しないローカルのフォルダーは後段の表示名の取得失敗で落とす。
const KNOWN_FOLDER_FLAGS: windows::Win32::UI::Shell::KNOWN_FOLDER_FLAG =
    windows::Win32::UI::Shell::KF_FLAG_DONT_VERIFY;

/// 既知フォルダーの実パス（存在は確かめない）。解決できなければ `None`。
///
/// 表の構築のほか、`/downloads` などの内蔵エイリアス（#1461）の解決にも使う。
pub fn known_folder_path(rfid: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::SHGetKnownFolderPath;
    // SAFETY: `rfid` は有効な KNOWNFOLDERID。成功時の PWSTR は CoTaskMemAlloc 確保で、
    //         文字列へ写した後に解放する。
    let path = unsafe {
        let pwstr = SHGetKnownFolderPath(rfid, KNOWN_FOLDER_FLAGS, None).ok()?;
        let path = pwstr.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    };
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// 表を組む規則。実機の解決（パス・ネットワーク判定・表示名）を引数で受け、規則だけをテストできる
/// ようにしてある。
/// - ネットワーク越しのパスは**表示名を引く前に**外す（引くこと自体が NAS へ触る）。
/// - 表示名を引けない行、フォルダー名と同じ行（英語環境など。載せても答えは変わらない）は載せない。
fn build_table_with(
    paths: impl IntoIterator<Item = PathBuf>,
    is_network: impl Fn(&Path) -> bool,
    display_name: impl Fn(&Path) -> Option<String>,
) -> Vec<(PathBuf, String)> {
    paths
        .into_iter()
        .filter(|path| !is_network(path))
        .filter_map(|path| {
            let name = display_name(&path)?;
            let same_as_folder = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == name);
            (!same_as_folder).then_some((path, name))
        })
        .collect()
}

/// 表から `path` に完全一致する行の名前を引く。大文字小文字と末尾の区切りは無視する。
fn lookup<'a>(table: &'a [(PathBuf, String)], path: &Path) -> Option<&'a str> {
    let path = trim_trailing_separators(path);
    table
        .iter()
        .find(|(known, _)| super::path_identity::same_path(trim_trailing_separators(known), path))
        .map(|(_, name)| name.as_str())
}

/// `C:\Users\u\Downloads\` → `C:\Users\u\Downloads`。**照合専用**で、`C:\` は `C:` になる
/// （ドライブルートは既知フォルダーにならないので照合の答えは変わらない）。区切りだけの
/// パスは空にせずそのまま返す。
fn trim_trailing_separators(path: &Path) -> &Path {
    // `String` を経由せず `OsStr` のまま切る（未対サロゲートを潰さない、#1563）。
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\\' | b'/') {
        end -= 1;
    }
    if end == 0 || end == bytes.len() {
        return path;
    }
    // SAFETY: 切る位置は ASCII の区切りの直前で、`as_encoded_bytes` の妥当な境界。
    Path::new(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&bytes[..end]) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<(PathBuf, String)> {
        vec![
            (
                PathBuf::from(r"C:\Users\u\Downloads"),
                "ダウンロード".to_string(),
            ),
            (
                PathBuf::from(r"C:\Users\u\OneDrive\Documents"),
                "ドキュメント".to_string(),
            ),
        ]
    }

    /// 実パスの表記ゆれ（大文字小文字・末尾の区切り）でも同じ既知フォルダーとして引ける。
    #[test]
    fn lookup_matches_case_insensitively_and_ignores_trailing_separator() {
        let table = table();
        for path in [
            r"C:\Users\u\Downloads",
            r"c:\users\U\DOWNLOADS",
            r"C:\Users\u\Downloads\",
        ] {
            assert_eq!(
                lookup(&table, Path::new(path)),
                Some("ダウンロード"),
                "{path}"
            );
        }
        assert_eq!(
            lookup(&table, Path::new(r"C:\Users\u\OneDrive\Documents")),
            Some("ドキュメント")
        );
    }

    /// 名前が付くのは既知フォルダーそのものだけ。配下や名前の前方一致には付けない。
    #[test]
    fn lookup_does_not_match_descendant_or_sibling() {
        let table = table();
        for path in [
            r"C:\Users\u\Downloads\sub",
            r"C:\Users\u\Downloads2",
            r"C:\Users\u",
            r"C:\",
        ] {
            assert_eq!(lookup(&table, Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn lookup_none_for_empty_table() {
        assert_eq!(lookup(&[], Path::new(r"C:\Users\u\Downloads")), None);
    }

    /// ネットワーク越しの既知フォルダーは、**表示名を引く前に**外す（引くこと自体が NAS へ触り
    /// UI スレッドを止めうる）。
    #[test]
    fn build_table_skips_network_paths_without_querying_display_name() {
        let table = build_table_with(
            [
                PathBuf::from(r"\\nas\share\Downloads"),
                PathBuf::from(r"C:\Users\u\Pictures"),
            ],
            |path| path.to_string_lossy().starts_with(r"\\"),
            |path| {
                assert!(
                    !path.to_string_lossy().starts_with(r"\\"),
                    "ネットワーク越しのパスの表示名を引いた: {}",
                    path.display()
                );
                Some("ピクチャ".to_string())
            },
        );
        assert_eq!(
            table,
            vec![(
                PathBuf::from(r"C:\Users\u\Pictures"),
                "ピクチャ".to_string()
            )]
        );
    }

    /// パスの取得は存在確認を省く（PR#2427 レビュー P2）。確認させると、NAS へリダイレクト
    /// された既知フォルダーでネットワーク除外より前に待たされる。表の規則のテストは解決済みの
    /// パスを渡すので、この前段はフラグで固定するしかない。
    #[test]
    fn known_folder_path_does_not_verify_existence() {
        use windows::Win32::UI::Shell::KF_FLAG_DONT_VERIFY;
        assert_eq!(
            KNOWN_FOLDER_FLAGS.0 & KF_FLAG_DONT_VERIFY.0,
            KF_FLAG_DONT_VERIFY.0
        );
    }

    /// 表示名を引けない行、フォルダー名と同じ行（英語環境）は載せない。
    #[test]
    fn build_table_skips_unresolved_and_same_as_folder_names() {
        let table = build_table_with(
            [
                PathBuf::from(r"C:\Users\u\Downloads"),
                PathBuf::from(r"D:\Music"),
                PathBuf::from(r"C:\Users\u\Videos"),
            ],
            |_| false,
            |path| match path.file_name()?.to_str()? {
                "Downloads" => Some("Downloads".to_string()),
                "Music" => None,
                _ => Some("ビデオ".to_string()),
            },
        );
        assert_eq!(
            table,
            vec![(PathBuf::from(r"C:\Users\u\Videos"), "ビデオ".to_string())]
        );
    }

    /// 照合専用の末尾切り。区切りだけのパスは空にしない。`C:\` は `C:` になる（照合専用）。
    #[test]
    fn trim_keeps_non_trailing_paths_intact() {
        assert_eq!(trim_trailing_separators(Path::new(r"C:\")), Path::new("C:"));
        assert_eq!(
            trim_trailing_separators(Path::new(r"C:\a\")),
            Path::new(r"C:\a")
        );
        assert_eq!(
            trim_trailing_separators(Path::new(r"C:\a")),
            Path::new(r"C:\a")
        );
        assert_eq!(trim_trailing_separators(Path::new(r"\")), Path::new(r"\"));
    }
}
