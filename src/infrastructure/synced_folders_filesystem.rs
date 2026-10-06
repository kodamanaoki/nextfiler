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
//! 3. **Google Drive for desktop のミラーフォルダー**（補助、#2467）: ミラーモードの My Drive と
//!    「マイパソコン」で同期するフォルダーは Cloud Files に乗らず、レジストリ
//!    （`HKCU\Software\Google\DriveFS`）にもパスが無い。唯一の置き場所は
//!    `%LOCALAPPDATA%\Google\DriveFS\root_preference_sqlite.db` の `roots` テーブル
//!    （`title` / `last_seen_absolute_path`）なので、OS 同梱の `winsqlite3.dll` で読み取り専用に開く
//!    （WAL モードで DriveFS が開いたままでも直接読めることを実測済み）。ストリーミングの仮想
//!    ドライブ（`G:`）は「ドライブ」側に出るので対象外。アンインストール後に DB と実フォルダーが
//!    残っても出さないよう、本体 `GoogleDriveFS.exe` の存在を先に確かめる。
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

/// OS 同梱の `winsqlite3.dll`（Windows 10 以降）を読むだけの薄いラッパー（#2467）。
/// 依存クレートと C のビルドを増やさないため、使う関数だけを raw-dylib で直接宣言する。
mod winsqlite {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::path::Path;

    pub(super) const SQLITE_OPEN_READONLY: c_int = 0x1;
    #[cfg(test)]
    pub(super) const SQLITE_OPEN_READWRITE: c_int = 0x2;
    #[cfg(test)]
    pub(super) const SQLITE_OPEN_CREATE: c_int = 0x4;
    const SQLITE_OK: c_int = 0;
    const SQLITE_ROW: c_int = 100;
    const SQLITE_DONE: c_int = 101;

    #[link(name = "winsqlite3", kind = "raw-dylib")]
    unsafe extern "system" {
        fn sqlite3_open_v2(
            filename: *const c_char,
            pp_db: *mut *mut c_void,
            flags: c_int,
            z_vfs: *const c_char,
        ) -> c_int;
        fn sqlite3_close(db: *mut c_void) -> c_int;
        fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
        fn sqlite3_prepare_v2(
            db: *mut c_void,
            z_sql: *const c_char,
            n_byte: c_int,
            pp_stmt: *mut *mut c_void,
            pz_tail: *mut *const c_char,
        ) -> c_int;
        fn sqlite3_step(stmt: *mut c_void) -> c_int;
        fn sqlite3_column_text(stmt: *mut c_void, i: c_int) -> *const u8;
        fn sqlite3_column_bytes(stmt: *mut c_void, i: c_int) -> c_int;
        fn sqlite3_finalize(stmt: *mut c_void) -> c_int;
    }

    /// 開いた接続。破棄で閉じる（開くのに失敗しても確保されたハンドルは閉じる必要がある）。
    pub(super) struct Db(*mut c_void);

    impl Drop for Db {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` は `sqlite3_open_v2` が返したハンドルで、ここで一度だけ閉じる。
                unsafe { sqlite3_close(self.0) };
            }
        }
    }

    /// 準備済みの文。破棄で後始末する。
    struct Stmt(*mut c_void);

    impl Drop for Stmt {
        fn drop(&mut self) {
            // SAFETY: `self.0` は `sqlite3_prepare_v2` が返した文（NULL も許される）で、一度だけ解放する。
            unsafe { sqlite3_finalize(self.0) };
        }
    }

    impl Db {
        /// `flags` で開く。`busy_ms` は他接続の書き込み中に待つ上限。
        pub(super) fn open(path: &Path, flags: c_int, busy_ms: c_int) -> Option<Self> {
            let name = CString::new(path.to_str()?).ok()?;
            let mut raw = std::ptr::null_mut();
            // SAFETY: `name` は NUL 終端の UTF-8。`raw` は書き込み先として有効。
            let rc = unsafe { sqlite3_open_v2(name.as_ptr(), &mut raw, flags, std::ptr::null()) };
            let db = Db(raw);
            if rc != SQLITE_OK || raw.is_null() {
                return None;
            }
            // SAFETY: `db.0` は開けた有効なハンドル。
            unsafe { sqlite3_busy_timeout(db.0, busy_ms) };
            Some(db)
        }

        fn prepare(&self, sql: &str) -> Option<Stmt> {
            let sql = CString::new(sql).ok()?;
            let mut raw = std::ptr::null_mut();
            // SAFETY: `self.0` は有効な接続、`sql` は NUL 終端（`n_byte = -1`）。
            let rc = unsafe {
                sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut raw, std::ptr::null_mut())
            };
            let stmt = Stmt(raw);
            (rc == SQLITE_OK && !raw.is_null()).then_some(stmt)
        }

        /// `sql` を実行し、各行の先頭 `cols` 列を文字列で返す（NULL は空文字列）。
        /// 途中のどこかで失敗したら `None`（部分的な結果は返さない）。
        pub(super) fn query_text_rows(&self, sql: &str, cols: usize) -> Option<Vec<Vec<String>>> {
            let stmt = self.prepare(sql)?;
            let mut rows = Vec::new();
            loop {
                // SAFETY: `stmt.0` は準備済みの有効な文。
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => {
                        let row = (0..cols as c_int)
                            .map(|i| {
                                // SAFETY: 行が得られた直後。`column_text` の指す領域は次の step まで有効で、
                                // 長さは直後の `column_bytes` が返す（text を先に呼ぶのが規約）。
                                unsafe {
                                    let p = sqlite3_column_text(stmt.0, i);
                                    if p.is_null() {
                                        return String::new();
                                    }
                                    let n = sqlite3_column_bytes(stmt.0, i).max(0) as usize;
                                    String::from_utf8_lossy(std::slice::from_raw_parts(p, n))
                                        .into_owned()
                                }
                            })
                            .collect();
                        rows.push(row);
                    }
                    SQLITE_DONE => return Some(rows),
                    _ => return None,
                }
            }
        }

        /// 結果を捨てて文を 1 つ実行する（テストで DB を組み立てる用）。
        #[cfg(test)]
        pub(super) fn exec(&self, sql: &str) -> bool {
            let Some(stmt) = self.prepare(sql) else {
                return false;
            };
            loop {
                // SAFETY: `stmt.0` は準備済みの有効な文。
                match unsafe { sqlite3_step(stmt.0) } {
                    SQLITE_ROW => {}
                    SQLITE_DONE => return true,
                    _ => return false,
                }
            }
        }
    }
}

/// Google Drive for desktop の DB の `roots` から読む SQL（列は `title`, `last_seen_absolute_path`）。
const GOOGLE_DRIVE_ROOTS_SQL: &str = "SELECT title, last_seen_absolute_path FROM roots";

/// UI スレッドで呼ばれるので、DriveFS の書き込み中に待つのはこの程度まで。
const GOOGLE_DRIVE_BUSY_MS: i32 = 200;

/// `roots` の行 `(title, last_seen_absolute_path)` を [`SyncedFolder`] にする（純関数）。
///
/// - パスの `\\?\` 接頭辞は外す（`\\?\UNC\srv\x` は `\\srv\x`。ネットワーク越しは後段で除外される）。
/// - 空のパスは捨てる。表示名は `Google Drive - <title>`、title が空ならフォルダー名。
pub(crate) fn google_drive_folders_from_rows(rows: Vec<(String, String)>) -> Vec<SyncedFolder> {
    rows.into_iter()
        .filter_map(|(title, raw)| {
            let raw = raw.trim();
            let path = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{rest}")
            } else {
                raw.strip_prefix(r"\\?\").unwrap_or(raw).to_string()
            };
            if path.is_empty() {
                return None;
            }
            let path = PathBuf::from(path);
            let title = title.trim();
            let label = if title.is_empty() {
                path.file_name()?.to_string_lossy().into_owned()
            } else {
                title.to_string()
            };
            // ブランド名なので i18n しない（`OneDrive - Personal` と同じ形）。
            Some(SyncedFolder {
                name: format!("Google Drive - {label}"),
                path,
            })
        })
        .collect()
}

/// Google Drive for desktop の本体があるか。本体は `<root>\Google\Drive File Stream\<版>\GoogleDriveFS.exe`
/// に置かれる（実測）ので、版フォルダーを 1 階層だけ見る。
fn google_drive_installed(program_files: &[PathBuf]) -> bool {
    program_files.iter().any(|root| {
        std::fs::read_dir(root.join("Google").join("Drive File Stream"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.path().join("GoogleDriveFS.exe").is_file())
    })
}

/// SQLite の DB から `roots` の行を読む。開けない・壊れている・表が無い等はすべて空。
fn read_google_drive_rows(db: &Path) -> Vec<(String, String)> {
    winsqlite::Db::open(db, winsqlite::SQLITE_OPEN_READONLY, GOOGLE_DRIVE_BUSY_MS)
        .and_then(|db| db.query_text_rows(GOOGLE_DRIVE_ROOTS_SQL, 2))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|mut r| {
            let path = r.pop()?;
            let title = r.pop()?;
            Some((title, path))
        })
        .collect()
}

/// Google Drive for desktop のミラーフォルダーを返す（存在確認はしない）。未導入なら空。
fn google_drive_roots() -> Vec<SyncedFolder> {
    let program_files: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .collect();
    if !google_drive_installed(&program_files) {
        return Vec::new();
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return Vec::new();
    };
    let db = local
        .join("Google")
        .join("DriveFS")
        .join("root_preference_sqlite.db");
    google_drive_folders_from_rows(read_google_drive_rows(&db))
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
    let mut secondary = dropbox_roots();
    secondary.extend(google_drive_roots());
    merge_synced_folders(sync_manager_roots(), secondary)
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

    fn row(title: &str, path: &str) -> (String, String) {
        (title.to_string(), path.to_string())
    }

    /// 実測（2026-10-06）の `roots` の形に加え、Files が報告する `\\?\` 付きの形も受ける。
    #[test]
    fn google_drive_rows_strip_extended_prefix_and_name() {
        let got = google_drive_folders_from_rows(vec![
            row("マイドライブ", r"C:\Users\a\マイドライブ"),
            row("Work", r"\\?\D:\Work"),
            row("Share", r"\\?\UNC\srv\share\x"),
            row("", r"C:\tmp\backup"),
            row("Empty", ""),
            row("", r"\\?\"),
        ]);
        assert_eq!(
            got,
            vec![
                folder("Google Drive - マイドライブ", r"C:\Users\a\マイドライブ"),
                folder("Google Drive - Work", r"D:\Work"),
                folder("Google Drive - Share", r"\\srv\share\x"),
                folder("Google Drive - backup", r"C:\tmp\backup"),
            ]
        );
    }

    /// DriveFS が DB を WAL モードで開いたまま（実測の状況）でも、読み取り専用で直接読める。
    #[test]
    fn read_google_drive_rows_reads_wal_db_while_writer_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("root_preference_sqlite.db");
        let writer = winsqlite::Db::open(
            &db,
            winsqlite::SQLITE_OPEN_READWRITE | winsqlite::SQLITE_OPEN_CREATE,
            1000,
        )
        .unwrap();
        for sql in [
            "PRAGMA journal_mode=WAL",
            "CREATE TABLE roots (root_id INTEGER PRIMARY KEY, title TEXT NOT NULL, \
             last_seen_absolute_path TEXT NOT NULL)",
            "INSERT INTO roots (title, last_seen_absolute_path) VALUES \
             ('マイドライブ', 'C:\\Users\\a\\マイドライブ'), ('t', '\\\\?\\D:\\t')",
        ] {
            assert!(writer.exec(sql), "{sql}");
        }
        assert!(
            dir.path().join("root_preference_sqlite.db-wal").exists(),
            "WAL になっていない"
        );
        assert_eq!(
            read_google_drive_rows(&db),
            vec![
                row("マイドライブ", r"C:\Users\a\マイドライブ"),
                row("t", r"\\?\D:\t")
            ]
        );
        drop(writer);
    }

    #[test]
    fn read_google_drive_rows_tolerates_missing_or_garbage() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_google_drive_rows(&dir.path().join("none.db")).is_empty());
        let garbage = dir.path().join("garbage.db");
        std::fs::write(&garbage, b"not a sqlite database at all, just bytes").unwrap();
        assert!(read_google_drive_rows(&garbage).is_empty());
        // 表の無い（形の違う）DB も空。
        let other = dir.path().join("other.db");
        let w = winsqlite::Db::open(
            &other,
            winsqlite::SQLITE_OPEN_READWRITE | winsqlite::SQLITE_OPEN_CREATE,
            1000,
        )
        .unwrap();
        assert!(w.exec("CREATE TABLE x (a TEXT)"));
        drop(w);
        assert!(read_google_drive_rows(&other).is_empty());
    }

    /// 本体は版フォルダーの下。フォルダーだけ残っている（アンインストール後）なら未導入。
    #[test]
    fn google_drive_installed_requires_versioned_exe() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("Google").join("Drive File Stream");
        let ver = base.join("131.0.2.0");
        std::fs::create_dir_all(&ver).unwrap();
        std::fs::write(base.join("GoogleDriveFS.exe"), b"").unwrap();
        let roots = [root.path().to_path_buf()];
        assert!(
            !google_drive_installed(&roots),
            "版フォルダー外の exe は数えない"
        );
        std::fs::write(ver.join("GoogleDriveFS.exe"), b"").unwrap();
        assert!(google_drive_installed(&roots));
        assert!(!google_drive_installed(&[]));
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
