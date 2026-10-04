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
//!    `%LOCALAPPDATA%\Dropbox\info.json` の `personal` / `business` を読む。
//!
//! ## UI スレッドを止めない
//!
//! UNC の同期ルートは存在確認をせず除外する（`Path::exists()` は SMB で数十秒ブロックしうる）。
//! ローカルパスの存在確認も `SEM_FAILCRITICALERRORS` で包み、未準備ドライブのダイアログを出さない。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::file_system::{FileItem, FileType};
use crate::infrastructure::drives_root_filesystem::with_fail_critical_errors;
use crate::infrastructure::registry::{RegKey, enum_subkeys};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows::core::{PCWSTR, PWSTR};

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

/// このプロセスのユーザー SID（`S-1-5-21-…` 形式）。引けなければ `None`。
///
/// プロセスの間ずっと変わらないので 1 回だけ引く。ごみ箱の自分のぶんの特定
/// （`$Recycle.Bin\<SID>`）、ACE を自分に向けて組むテスト（`create_links_tests`。#2359）、
/// 同期フォルダー登録の自分のぶんの選別（`UserSyncRoots` の値名が SID。#1508）が使う。
pub fn current_user_sid() -> Option<&'static str> {
    static SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SID.get_or_init(query_user_sid).as_deref()
}

/// プロセストークンからユーザー SID を引く。
fn query_user_sid() -> Option<String> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` は疑似ハンドルを返すだけで失敗しない。`token` は有効な
    //         書き込み先で、成功したときだけ中身が入る。
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    // SAFETY: `token` は直上の `OpenProcessToken` が返した `TOKEN_QUERY` 付きの有効なハンドル。
    let sid = unsafe { token_user_sid(token) };
    // SAFETY: 同上。閉じるのはここだけ。
    let _ = unsafe { CloseHandle(token) };
    sid
}

/// `TokenUser` を読み、SID を文字列にする。
///
/// # Safety
/// `token` は `TOKEN_QUERY` を持つ有効なトークンハンドルであること。
unsafe fn token_user_sid(token: HANDLE) -> Option<String> {
    // SAFETY: 呼び出し側の契約により `token` は有効。1 回目は長さを聞くだけ（バッファ不足で
    //         `Err` が返るので握る）、2 回目はその長さぶん確保した領域へ書かせる。`raw` は
    //         成功したときだけ確保され、その場で `LocalFree` する。
    unsafe {
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        // `TOKEN_USER` はポインターを含むので `Vec<u8>` では整列が足りない。`u64` で確保して
        // 整列を型に持たせる（`len` が 0 でも 1 要素は取り、空スライスを参照しない）。
        let mut buf = vec![0u64; (len as usize).div_ceil(std::mem::size_of::<u64>()).max(1)];
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
        .ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut raw = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut raw).ok()?;
        let text = raw.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut std::ffi::c_void)));
        text
    }
}

/// SyncRootManager に登録された、現ユーザーの同期ルートを返す（存在確認はしない）。
fn sync_manager_roots() -> Vec<SyncedFolder> {
    let Some(sid) = current_user_sid() else {
        return Vec::new();
    };
    enum_subkeys(HKEY_LOCAL_MACHINE, SYNC_ROOT_MANAGER_KEY)
        .into_iter()
        .filter_map(|id| {
            let base = format!(r"{SYNC_ROOT_MANAGER_KEY}\{id}");
            // 値名が SID のものだけが自分の登録。無ければ他ユーザーのものなので捨てる。
            let roots = RegKey::open(HKEY_LOCAL_MACHINE, &format!(r"{base}\UserSyncRoots"))?;
            let path = PathBuf::from(roots.read_string(sid)?);
            let display = RegKey::open(HKEY_LOCAL_MACHINE, &base)
                .and_then(|k| k.read_string("DisplayNameResource"))
                .and_then(|raw| resolve_display_name(&raw));
            let name = display.or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|n| !n.is_empty())
            })?;
            Some(SyncedFolder { name, path })
        })
        .collect()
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

/// `%LOCALAPPDATA%\Dropbox\info.json` から Dropbox のルートを読む。無ければ空。
fn dropbox_roots() -> Vec<SyncedFolder> {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return Vec::new();
    };
    let file = Path::new(&base).join("Dropbox").join("info.json");
    std::fs::read_to_string(file)
        .map(|s| parse_dropbox_info(&s))
        .unwrap_or_default()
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

/// ローカル絶対パスで実在するディレクトリか。UNC は確認せず偽（SMB で UI スレッドが止まる）。
fn is_local_existing_dir(p: &Path) -> bool {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\") || !p.is_absolute() {
        return false;
    }
    with_fail_critical_errors(|| p.is_dir())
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

    #[test]
    fn current_user_sid_is_well_formed() {
        let sid = current_user_sid().expect("SID が引ける");
        assert!(sid.starts_with("S-1-5-"), "SID の形でない: {sid}");
    }
}
