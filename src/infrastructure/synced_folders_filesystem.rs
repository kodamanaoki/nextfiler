//! 「クラウド同期フォルダー」セクション（`sync://`）の中身を供給する読み取り専用の疑似 FS（#1508）。
//!
//! OneDrive・iCloud Drive・Dropbox 等、同期クライアントが実フォルダーとして置く同期ルートを
//! 検出して項目として列挙する。実 FS を持たない合成ビューで、ツリーのセクション子構築と同一ソース
//! （[`synced_folders`]）から列挙する。各項目の `FileItem.path` は**ローカルの実パス**なので、
//! 配下のブラウズは既存のローカル FS へそのまま乗る（専用 FS は要らない）。
//!
//! ## 検出源
//!
//! 1. **SyncRootManager**（主）: Cloud Files API の同期ルートは
//!    `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager\<id>` に登録される。
//!    OneDrive・iCloud for Windows 等がここに載る。`<id>\UserSyncRoots` の**値名が SID**で、
//!    現ユーザーの SID の値だけが自分の同期ルートのパス（他ユーザー分は捨てる）。
//! 2. **Dropbox の `info.json`**（補助）: Dropbox は Cloud Files に乗らない版があるため、
//!    `info.json` の `personal` / `business` を読む。保存先は公式に `%LOCALAPPDATA%\Dropbox\` と
//!    `%APPDATA%\Dropbox\` の 2 通りあるので両方を読む（同じパスは併合で 1 件になる）。
//!
//! ## UI スレッドを止めない
//!
//! ネットワーク越し（UNC・マップされたネットワークドライブ）の同期ルートは存在確認をせず除外する
//! （`Path::exists()` は SMB で数十秒ブロックしうる）。判定は `is_network_path`（I/O なし）。
//! ローカルパスの存在確認も `SEM_FAILCRITICALERRORS` で包み、未準備ドライブのダイアログを出さない。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::file_system::{FileItem, FileType};
use crate::infrastructure::drives_root_filesystem::with_fail_critical_errors;
use crate::infrastructure::network_path::is_network_path;
use crate::infrastructure::registry::{RegKey, enum_subkeys};
use crate::infrastructure::user_sid::current_user_sid;
use std::path::{Path, PathBuf};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows::core::PCWSTR;

/// `sync://` 疑似パス本体。
pub const SYNCED_ROOT_PATH: &str = "sync://";

/// 同期ルートの登録が並ぶレジストリキー（マシン全体。ユーザーの区別は `UserSyncRoots` の値名）。
const SYNC_ROOT_MANAGER_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";

/// 検出した同期フォルダー 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedFolder {
    /// 表示名（`OneDrive - Personal`、`iCloud Drive`、`Dropbox` 等）。
    pub name: String,
    /// ローカルの実パス。
    pub path: PathBuf,
}

/// 値名（SID）で `UserSyncRoots` の値を引く読み取り口。無ければ `None`。
type UserRootReader = Box<dyn Fn(&str) -> Option<String>>;

/// SyncRootManager の登録 1 件ぶん（レジストリの読み取り口と生の表示名リソース）。
pub(crate) struct SyncRootEntry {
    /// `UserSyncRoots` の値を値名（SID）で引く。
    pub read_user_root: UserRootReader,
    /// `DisplayNameResource` の生の値。
    pub display_name_resource: Option<String>,
}

/// 登録の列から、`sid` 自身の同期ルートだけを選んで [`SyncedFolder`] にする（純関数）。
///
/// - 自分の SID の値が無い登録（他ユーザー分だけ）は捨てる。
/// - 表示名は `resolve(DisplayNameResource)`、`None`・空ならフォルダー名。どちらも無ければ捨てる。
pub(crate) fn select_user_sync_roots(
    sid: &str,
    entries: Vec<SyncRootEntry>,
    resolve: impl Fn(&str) -> Option<String>,
) -> Vec<SyncedFolder> {
    entries
        .into_iter()
        .filter_map(|entry| {
            let path = PathBuf::from((entry.read_user_root)(sid)?);
            let display = entry
                .display_name_resource
                .and_then(|raw| resolve(&raw))
                .filter(|n| !n.is_empty());
            let name = display.or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|n| !n.is_empty())
            })?;
            Some(SyncedFolder { name, path })
        })
        .collect()
}

/// SyncRootManager に登録された、現ユーザーの同期ルートを返す（存在確認はしない）。
fn sync_manager_roots() -> Vec<SyncedFolder> {
    let Some(sid) = current_user_sid() else {
        return Vec::new();
    };
    let entries = enum_subkeys(HKEY_LOCAL_MACHINE, SYNC_ROOT_MANAGER_KEY)
        .into_iter()
        .filter_map(|id| {
            let base = format!(r"{SYNC_ROOT_MANAGER_KEY}\{id}");
            // `UserSyncRoots` が無い登録は同期ルートを持たない。
            let roots = RegKey::open(HKEY_LOCAL_MACHINE, &format!(r"{base}\UserSyncRoots"))?;
            let display_name_resource = RegKey::open(HKEY_LOCAL_MACHINE, &base)
                .and_then(|k| k.read_string("DisplayNameResource"));
            Some(SyncRootEntry {
                read_user_root: Box::new(move |name| roots.read_string(name)),
                display_name_resource,
            })
        })
        .collect();
    select_user_sync_roots(sid, entries, resolve_display_name)
}

/// `DisplayNameResource` を表示名へ解決する。`@dll,-id` 形式は `SHLoadIndirectString` で引き、
/// 失敗・空は `None`（呼び出し側でフォルダー名へ送る）。
fn resolve_display_name(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if !raw.starts_with('@') {
        return Some(raw.to_string());
    }
    let src: Vec<u16> = raw.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = [0u16; 512];
    // SAFETY: `src` は NUL 終端の有効な UTF-16。`buf` は有効な書き込み先でこの呼び出しの間だけ借りる。
    unsafe { SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut buf, None) }.ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Dropbox の `info.json` を解釈する。`personal` / `business` の `path`（非空の文字列）だけを拾う。
/// 壊れた JSON・型違い・空 path は黙って無視する（外部ファイルなので panic しない）。
pub(crate) fn parse_dropbox_info(json: &str) -> Vec<SyncedFolder> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    // ブランド名なので i18n しない。
    [("personal", "Dropbox"), ("business", "Dropbox Business")]
        .into_iter()
        .filter_map(|(key, name)| {
            let path = root.get(key)?.get("path")?.as_str()?.trim();
            (!path.is_empty()).then(|| SyncedFolder {
                name: name.to_string(),
                path: PathBuf::from(path),
            })
        })
        .collect()
}

/// Dropbox の `info.json` の置き場所の候補（読む順）。Dropbox 公式の記述では Windows の保存先は
/// `%LOCALAPPDATA%\Dropbox\info.json` と `%APPDATA%\Dropbox\info.json` の 2 通りで、
/// 片方だけ読むともう片方に置く環境で同期フォルダーを取りこぼす。
fn dropbox_info_candidates(local_app_data: Option<&Path>, app_data: Option<&Path>) -> Vec<PathBuf> {
    [local_app_data, app_data]
        .into_iter()
        .flatten()
        .map(|base| base.join("Dropbox").join("info.json"))
        .collect()
}

/// Dropbox の `info.json`（両保存先）から Dropbox のルートを読む。無ければ空。
/// 両方にあって同じパスを指す場合は [`merge_synced_folders`] が 1 件にまとめる。
fn dropbox_roots() -> Vec<SyncedFolder> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
    dropbox_info_candidates(local.as_deref(), roaming.as_deref())
        .into_iter()
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .flat_map(|s| parse_dropbox_info(&s))
        .collect()
}

/// 重複判定用のキー（末尾区切りを除き、大小無視）。
fn path_key(p: &Path) -> String {
    p.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase()
}

/// 2 つの検出源を併合する。同じパス（末尾区切り・大小無視）は 1 件にし `primary` を優先。
/// 結果は表示名（大小無視）、同名はパスで安定に並べる。
pub(crate) fn merge_synced_folders(
    primary: Vec<SyncedFolder>,
    secondary: Vec<SyncedFolder>,
) -> Vec<SyncedFolder> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<SyncedFolder> = primary
        .into_iter()
        .chain(secondary)
        .filter(|f| seen.insert(path_key(&f.path)))
        .collect();
    out.sort_by_key(|f| (f.name.to_lowercase(), path_key(&f.path)));
    out
}

/// 存在確認へ進んでよい形か（純関数）。相対パスとネットワーク越しは偽。
fn is_eligible_local_path(p: &Path, is_network: impl Fn(&Path) -> bool) -> bool {
    p.is_absolute() && !is_network(p)
}

/// ローカル絶対パスで実在するディレクトリか。ネットワーク越し（UNC・ネットワークドライブ）は
/// 確認せず偽（SMB で UI スレッドが止まる）。
fn is_local_existing_dir(p: &Path) -> bool {
    is_eligible_local_path(p, is_network_path) && with_fail_critical_errors(|| p.is_dir())
}

/// 検出した同期フォルダーを表示名順で返す。無ければ空。実在するローカルディレクトリだけ。
pub fn synced_folders() -> Vec<SyncedFolder> {
    merge_synced_folders(sync_manager_roots(), dropbox_roots())
        .into_iter()
        .filter(|f| is_local_existing_dir(&f.path))
        .collect()
}

/// 「同期フォルダー」セクション（`sync://`）直下の項目を構築する（#1508）。
pub fn build_synced_children() -> Vec<FileItem> {
    synced_folders()
        .into_iter()
        .map(|f| FileItem::new(f.name, f.path, FileType::Directory, 0, None, 0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, path: &str) -> SyncedFolder {
        SyncedFolder {
            name: name.to_string(),
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn parse_dropbox_info_reads_personal_and_business() {
        let json = r#"{"personal":{"path":"C:\\Users\\a\\Dropbox"},"business":{"path":"D:\\Biz"}}"#;
        assert_eq!(
            parse_dropbox_info(json),
            vec![
                folder("Dropbox", r"C:\Users\a\Dropbox"),
                folder("Dropbox Business", r"D:\Biz"),
            ]
        );
    }

    #[test]
    fn parse_dropbox_info_tolerates_missing_or_empty() {
        for json in [
            "",
            "{",
            r#"{"personal":{"path":""}}"#,
            r#"{"personal":{"path":3}}"#,
            "[]",
        ] {
            assert!(parse_dropbox_info(json).is_empty(), "入力: {json:?}");
        }
    }

    /// 公式の 2 つの保存先をどちらも候補に入れる（APPDATA 側だけの環境で取りこぼさない）。
    #[test]
    fn dropbox_info_candidates_cover_local_and_roaming_app_data() {
        let local = Path::new(r"C:\Users\a\AppData\Local");
        let roaming = Path::new(r"C:\Users\a\AppData\Roaming");
        assert_eq!(
            dropbox_info_candidates(Some(local), Some(roaming)),
            vec![
                PathBuf::from(r"C:\Users\a\AppData\Local\Dropbox\info.json"),
                PathBuf::from(r"C:\Users\a\AppData\Roaming\Dropbox\info.json"),
            ]
        );
        assert_eq!(
            dropbox_info_candidates(None, Some(roaming)),
            vec![PathBuf::from(
                r"C:\Users\a\AppData\Roaming\Dropbox\info.json"
            )]
        );
        assert!(dropbox_info_candidates(None, None).is_empty());
    }

    #[test]
    fn merge_dedupes_case_insensitively_preferring_primary() {
        let merged = merge_synced_folders(
            vec![folder("Primary", r"C:\Users\a\Dropbox")],
            vec![folder("Dropbox", r"c:\users\A\Dropbox\")],
        );
        assert_eq!(merged, vec![folder("Primary", r"C:\Users\a\Dropbox")]);
    }

    #[test]
    fn merge_sorts_by_display_name() {
        let merged = merge_synced_folders(
            vec![folder("onedrive", r"C:\o"), folder("Box", r"C:\b")],
            vec![folder("Dropbox", r"C:\d")],
        );
        let names: Vec<&str> = merged.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Box", "Dropbox", "onedrive"]);
    }

    /// 実レジストリの列挙が不変条件を満たすこと。件数は環境依存なので主張しない。
    #[test]
    fn enumerated_synced_folders_are_well_formed() {
        for f in synced_folders() {
            assert!(!f.name.is_empty(), "名前が空");
            assert!(f.path.is_absolute(), "絶対パスでない: {}", f.path.display());
            assert!(
                !f.path.to_string_lossy().starts_with(r"\\"),
                "UNC は除外される: {}",
                f.path.display()
            );
            assert!(f.path.is_dir(), "ディレクトリでない: {}", f.path.display());
        }
    }

    const ME: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";

    /// `UserSyncRoots` が `(値名=SID, パス)` を 1 つだけ持つ登録。
    fn entry(user_root: (&'static str, &'static str), display: Option<&str>) -> SyncRootEntry {
        SyncRootEntry {
            read_user_root: Box::new(move |name| {
                (user_root.0 == name).then(|| user_root.1.to_string())
            }),
            display_name_resource: display.map(str::to_string),
        }
    }

    fn identity(raw: &str) -> Option<String> {
        Some(raw.to_string())
    }

    #[test]
    fn select_drops_other_users_roots() {
        let got = select_user_sync_roots(
            ME,
            vec![
                entry((OTHER, r"C:\Users\b\OneDrive"), Some("Theirs")),
                entry((ME, r"C:\Users\a\OneDrive"), Some("Mine")),
            ],
            identity,
        );
        assert_eq!(got, vec![folder("Mine", r"C:\Users\a\OneDrive")]);
    }

    #[test]
    fn select_falls_back_to_folder_name() {
        let root = r"C:\Users\a\iCloudDrive";
        // resolve の結果（`None` は解決失敗、`Some("")` は空）と DisplayNameResource の組。
        let cases = [
            (None, Some("")),
            (Some(""), Some("")),
            (Some("@x.dll,-1"), None),
            (Some("@x.dll,-1"), Some("")),
        ];
        for (display, resolved) in cases {
            let resolve = |_: &str| resolved.map(str::to_string);
            let got = select_user_sync_roots(ME, vec![entry((ME, root), display)], resolve);
            assert_eq!(
                got,
                vec![folder("iCloudDrive", root)],
                "display: {display:?}"
            );
        }
    }

    #[test]
    fn select_drops_entry_without_any_name() {
        let got = select_user_sync_roots(ME, vec![entry((ME, r"C:\"), None)], identity);
        assert!(got.is_empty());
    }

    #[test]
    fn eligible_path_rejects_relative_and_network() {
        let never = |_: &Path| false;
        assert!(is_eligible_local_path(
            Path::new(r"C:\Users\a\OneDrive"),
            never
        ));
        assert!(!is_eligible_local_path(Path::new(r"OneDrive\x"), never));
        assert!(!is_eligible_local_path(
            Path::new(r"\\srv\share\x"),
            is_network_path
        ));
        assert!(!is_eligible_local_path(Path::new(r"Z:\Sync"), |_| true));
    }
}
