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
//!    Nutstore（坚果云）も専用の検出器は要らない（#2472、7.2.12 で実測）。サインインすると
//!    クラウド全体を `Nutstore-mirror-root!<SID>!<アカウント>`（表示名 `Nutstore`、既定
//!    `%USERPROFILE%\Nutstore\1`）で、「ローカルに同期」したフォルダーを 1 つずつ
//!    `Nutstore-<名前>-<識別子>!<SID>!<アカウント>`（表示名 `Nutstore-<名前>`、同期先のパス）で
//!    登録する（実測はクラウド側と同期先の名前がどちらも `ABC` の 1 例だけで、`<名前>` がどちらを指すかは
//!    未確定。検出はこの名前を解析しない）。サインアウトすると全部を登録解除し、クラウド全体のフォルダーも
//!    消える。ローカルに同期したフォルダーは普通のフォルダーとして残るが登録が無いので出ない。再サインインで
//!    戻るのはクラウド全体の登録だけ。サインインしたまま終了すると登録もフォルダーも残る（実測）ので
//!    出し続ける（他の Cloud Files 系と同じ）。ローカルに同期したフォルダーはクラウド全体の側で
//!    ショートカット（`.lnk`）に置き換わるので、同期先をクラウド全体の外に置いた実測の範囲では 2 件の中身は
//!    重ならない。
//!    SeaDrive（Seafile の仮想ドライブ。2.0 以降）もここに載るので専用の検出器は要らない（#2473、
//!    3.0.26 で実測）。登録はアカウントごとに `seadrive!<サーバー URL>!<アカウント>`（キー名に `/` を含む）で、
//!    `DisplayNameResource` はリソース参照でなく生の `SeaDrive`、パスは `seadriveRoot`
//!    （`HKCU\Software\SeaDrive\Seafile Drive Client\Settings`。全アカウント共通の親）配下の
//!    アカウント別フォルダー。登録は起動のたびに作り直され、終了しても残り（OneDrive と同じく一覧に
//!    出続ける）、アカウント削除（トークン失効時の自動削除も同じ経路）とアンインストールで消える。
//!    3.x にログアウトは無く、アカウントの「Delete」がサインアウトに当たる（削除後に終了しても登録は
//!    戻らない）。`seadriveRoot` とフォルダーはアンインストール後も残るので、検出源には使わない。
//!    表示名はアカウントによらず `SeaDrive` なので、複数アカウントでは同名になり、
//!    下の「同名の区別」で `SeaDrive (admin)` のようにアカウント別フォルダー名が添えられる（複数アカウントは
//!    未実測）。
//!
//! 2. **Dropbox の `info.json`**（補助）: Dropbox は Cloud Files に乗らない版があるため、
//!    `info.json` の `personal` / `business` を読む。保存先は公式に `%LOCALAPPDATA%\Dropbox\` と
//!    `%APPDATA%\Dropbox\` の 2 通りあるので両方を読む（同じパスは併合で 1 件になる）。
//! 3. **Google Drive for desktop のミラーフォルダー**（補助、#2467）: ミラーモードの My Drive と
//!    「マイパソコン」で同期するフォルダーは Cloud Files に乗らず、レジストリ
//!    （`HKCU\Software\Google\DriveFS`）にもパスが無い。唯一の置き場所は
//!    `%LOCALAPPDATA%\Google\DriveFS\root_preference_sqlite.db` の `roots` テーブル
//!    （`title` / `last_seen_absolute_path`）なので、OS 同梱の `winsqlite3.dll` で読み取り専用に開く
//!    （WAL モードで DriveFS が開いたままでも直接読めることを実測済み）。ストリーミングの仮想
//!    ドライブ（`G:`）は「ドライブ」側に出る。DriveFS はストリーミングの My Drive を `roots` に
//!    登録せず（ミラーからストリーミングへ切り替えると root が消える）、仮想ドライブ配下のフォルダーは
//!    「マイパソコン」へ追加できない（「ファイル システムがサポートされていない」）ので、ストリーミングを
//!    除く条件は要らない（2026-10-10 に DriveFS 132 で実測、#2546。旧版が `G:` に root を置くかは未実測）。
//!    DriveFS がリムーバブル装置として拾い利用者が「無視」したメディア（`media.ignored = 1`。実測で
//!    pCloud の `P:\`）の root は対象外。
//!    アンインストール後に DB と実フォルダーが
//!    残っても出さないよう、本体 `GoogleDriveFS.exe` の存在を先に確かめる。
//! 4. **Box Drive**（補助、#2468）: 旧来の作りの Box Drive は Cloud Files に乗らず、同期ルート
//!    （既定 `%USERPROFILE%\Box`）は Box の仮想ボリュームへのジャンクションになっている（実測、2.54）。
//!    Cloud Files 版への切り替えは段階的展開で、法人は既定で旧来のまま。パスは
//!    `HKCU\Software\Box\Box\preferences` の `sync_directory_path` から読み、`user_is_currently_logged_in`
//!    が 0 なら出さない。本体 `Box.exe` の存在も先に確かめる。Cloud Files 版なら SyncRootManager にも
//!    載るが、同じパスは併合で 1 件になる。
//!    仮想ボリュームは DriveType 4（DRIVE_REMOTE）を名乗るが、ジャンクションは C: 上にあるので
//!    `is_network_path` を通り、後段の存在確認がボリュームに触る。実測では、稼働中は 0.1ms 前後で応答し、
//!    Box Drive を終了するとジャンクションごと外れて存在確認は即座に偽になる（止まったボリュームを指す
//!    ジャンクションは残らない）。プロセスが生きたまま応答しない場合の所要時間は未実測。
//! 5. **pCloud**（補助、#2470）: pCloud Drive 本体は仮想ドライブ（`HKCU\SOFTWARE\pCloud` の
//!    `SyncDrive`、実測 `P:\`）で「ドライブ」側に出るので対象外。拾うのは「同期」機能の組
//!    （ローカルフォルダー ⇔ pCloud のフォルダー）で、ローカル側は `%LOCALAPPDATA%\pCloud\data.db`
//!    （SQLite・WAL）の `syncfolder.localpath` にしか無く、SyncRootManager にも載らない（実測）。
//!    pCloud は稼働中ずっと DB を排他ロックで握るので `immutable=1` で開き直して読む。サインアウト
//!    しても組は DB に残るので、サインイン状態（稼働中は `Logged`、終了後は DB の `auth` の有無）を
//!    見て、サインアウト中なら出さない。本体 `AppPath` の存在も先に確かめる。
//! 6. **MEGA Desktop App（旧 MEGAsync）**（補助、#2761）: SyncRootManager に載らない（6.7.0 で実測）。
//!    同期・バックアップ 1 件ごとに、エクスプローラーのナビゲーションペインへ委譲フォルダーを登録する
//!    （`HKCU\…\Explorer\Desktop\NameSpace\{同期 ID}` の既定値 `MEGA`、
//!    `HKCU\Software\Classes\CLSID\{同期 ID}` の既定値が同期の名前、`DefaultIcon` が本体
//!    `MEGAsync.exe`、`Instance\InitPropertyBag` の `TargetFolderPath` がローカルのパス）。
//!    同期とバックアップは登録の形で見分けられないので両方出す。登録は削除で消えるが、一時停止・終了・
//!    サインアウトでは残る（実測）ので、サインアウト中はデータフォルダーにセッションのキャッシュ
//!    （`megaclient_statecache16_status_*.db`）が無いことで見分けて出さない。本体の存在も確かめる。
//!    設定でナビゲーションペインへの表示を切ると登録ごと消え、出せない。暗号化された同期設定
//!    （`megaclient_syncconfig_*`）と難読化された `MEGAsync.cfg` は読まない。
//!
//! ## 同名の区別（#2553）
//!
//! 表示名が同じ行（大小無視）が複数あると、ツリーでも一覧でも見分けがつかない。区別はクライアントの
//! 責務で Explorer も同名を並べるが、ここでは同名グループの中だけ、区別がつく最短のパス片を ` (…)` で
//! 添える（[`disambiguate_duplicate_names`]）。グループ全員に共通する末尾の要素は外す
//! （`pCloud - Photos` の `C:\a\Photos` / `D:\b\Photos` は `(a)` / `(b)`）。衝突しない行の名前は変えない。
//! 表示名は同一性に使われない（ツリーは `VirtualPath`、一覧の再読込はパス優先で復元する）ので、
//! 名前が変わっても展開・選択の状態は飛ばない。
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
use crate::infrastructure::shell_new::expand_env;
use crate::infrastructure::user_sid::current_user_sid;
use std::path::{Path, PathBuf};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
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
/// 依存クレートと C のビルドを増やさないため、使う関数だけを実行時に解決する。静的インポート
/// （raw-dylib）にしないのは、DLL が読めない環境で補助の検出源 1 つのためにアプリ全体が起動
/// できなくなるのを避けるため。読めなければ検出源ごと空に縮退する。
mod winsqlite {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::path::Path;
    use std::sync::OnceLock;
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{PCSTR, w};

    pub(super) const SQLITE_OPEN_READONLY: c_int = 0x1;
    const SQLITE_OPEN_URI: c_int = 0x40;
    #[cfg(test)]
    pub(super) const SQLITE_OPEN_READWRITE: c_int = 0x2;
    #[cfg(test)]
    pub(super) const SQLITE_OPEN_CREATE: c_int = 0x4;
    const SQLITE_OK: c_int = 0;
    const SQLITE_ROW: c_int = 100;
    const SQLITE_DONE: c_int = 101;

    type OpenV2 =
        unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
    type Close = unsafe extern "system" fn(*mut c_void) -> c_int;
    type BusyTimeout = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
    type PrepareV2 = unsafe extern "system" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *mut *mut c_void,
        *mut *const c_char,
    ) -> c_int;
    type Step = unsafe extern "system" fn(*mut c_void) -> c_int;
    type ColumnText = unsafe extern "system" fn(*mut c_void, c_int) -> *const u8;
    type ColumnBytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
    type Finalize = unsafe extern "system" fn(*mut c_void) -> c_int;

    /// ドライブ文字で始まる絶対パスを `file:///C:/…?immutable=1` の URI にする（純関数）。
    /// 区切りは `/` にし、英数字と `-._~/:` 以外のバイト（UTF-8）は `%XX` にする（`#` `?` `%` を
    /// 素で書くと URI の区切りとして解釈され別のファイルを開く）。UNC・相対パスは `None`。
    pub(super) fn immutable_uri(path: &Path) -> Option<String> {
        let s = path.to_str()?;
        let b = s.as_bytes();
        if !(b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
        {
            return None;
        }
        let mut uri = String::from("file:///");
        for &c in b {
            match c {
                b'\\' => uri.push('/'),
                c if c.is_ascii_alphanumeric() || b"-._~/:".contains(&c) => uri.push(c as char),
                c => uri.push_str(&format!("%{c:02X}")),
            }
        }
        uri.push_str("?immutable=1");
        Some(uri)
    }

    /// 解決済みの関数表。
    struct Api {
        open_v2: OpenV2,
        close: Close,
        busy_timeout: BusyTimeout,
        prepare_v2: PrepareV2,
        step: Step,
        column_text: ColumnText,
        column_bytes: ColumnBytes,
        finalize: Finalize,
    }

    /// System32 の `winsqlite3.dll` だけを読み（アプリのディレクトリの同名 DLL は拾わない）、
    /// 関数をすべて解決できたときだけ `Some`。DLL はプロセス終了まで解放しない。
    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: 定数の DLL 名を System32 に限って読む。
            let module =
                unsafe { LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                    .ok()?;
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    // SAFETY: `module` は読み込み済みで解放しない。名前は NUL 終端の定数。
                    let f = unsafe { GetProcAddress(module, PCSTR(concat!($name, "\0").as_ptr())) }?;
                    // SAFETY: SQLite の公開 API の C 宣言どおりのシグネチャへの変換（呼び出し規約は
                    // x64 / ARM64 では C と同一）。同じサイズの関数ポインタ間の transmute。
                    unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f) }
                }};
            }
            Some(Api {
                open_v2: sym!("sqlite3_open_v2", OpenV2),
                close: sym!("sqlite3_close", Close),
                busy_timeout: sym!("sqlite3_busy_timeout", BusyTimeout),
                prepare_v2: sym!("sqlite3_prepare_v2", PrepareV2),
                step: sym!("sqlite3_step", Step),
                column_text: sym!("sqlite3_column_text", ColumnText),
                column_bytes: sym!("sqlite3_column_bytes", ColumnBytes),
                finalize: sym!("sqlite3_finalize", Finalize),
            })
        })
        .as_ref()
    }

    /// 開いた接続。破棄で閉じる（開くのに失敗しても確保されたハンドルは閉じる必要がある）。
    pub(super) struct Db {
        api: &'static Api,
        raw: *mut c_void,
    }

    impl Drop for Db {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                // SAFETY: `self.raw` は `sqlite3_open_v2` が返したハンドルで、ここで一度だけ閉じる。
                unsafe { (self.api.close)(self.raw) };
            }
        }
    }

    /// 準備済みの文。破棄で後始末する。
    struct Stmt {
        api: &'static Api,
        raw: *mut c_void,
    }

    impl Drop for Stmt {
        fn drop(&mut self) {
            // SAFETY: `self.raw` は `sqlite3_prepare_v2` が返した文（NULL も許される）で、一度だけ解放する。
            unsafe { (self.api.finalize)(self.raw) };
        }
    }

    impl Db {
        /// `flags` で開く。`busy_ms` は他接続の書き込み中に待つ上限。DLL が読めなければ `None`。
        pub(super) fn open(path: &Path, flags: c_int, busy_ms: c_int) -> Option<Self> {
            Self::open_name(&CString::new(path.to_str()?).ok()?, flags, busy_ms)
        }

        /// ロックも WAL も見ずに読み取り専用で開く（`immutable=1`）。他プロセスが排他ロックで
        /// 握っている DB を読むための最後の手段で、WAL にしか無い最近の変更は見えない。
        pub(super) fn open_immutable(path: &Path) -> Option<Self> {
            let uri = CString::new(immutable_uri(path)?).ok()?;
            Self::open_name(&uri, SQLITE_OPEN_READONLY | SQLITE_OPEN_URI, 0)
        }

        fn open_name(name: &CStr, flags: c_int, busy_ms: c_int) -> Option<Self> {
            let api = api()?;
            let mut raw = std::ptr::null_mut();
            // SAFETY: `name` は NUL 終端の UTF-8。`raw` は書き込み先として有効。
            let rc = unsafe { (api.open_v2)(name.as_ptr(), &mut raw, flags, std::ptr::null()) };
            let db = Db { api, raw };
            if rc != SQLITE_OK || raw.is_null() {
                return None;
            }
            // SAFETY: `db.raw` は開けた有効なハンドル。
            unsafe { (api.busy_timeout)(db.raw, busy_ms) };
            Some(db)
        }

        fn prepare(&self, sql: &str) -> Option<Stmt> {
            let sql = CString::new(sql).ok()?;
            let mut raw = std::ptr::null_mut();
            // SAFETY: `self.raw` は有効な接続、`sql` は NUL 終端（`n_byte = -1`）。
            let rc = unsafe {
                (self.api.prepare_v2)(self.raw, sql.as_ptr(), -1, &mut raw, std::ptr::null_mut())
            };
            let stmt = Stmt { api: self.api, raw };
            (rc == SQLITE_OK && !raw.is_null()).then_some(stmt)
        }

        /// `sql` を実行し、各行の先頭 `cols` 列を文字列で返す（NULL は空文字列）。
        /// 途中のどこかで失敗したら `None`（部分的な結果は返さない）。
        pub(super) fn query_text_rows(&self, sql: &str, cols: usize) -> Option<Vec<Vec<String>>> {
            let stmt = self.prepare(sql)?;
            let mut rows = Vec::new();
            loop {
                // SAFETY: `stmt.raw` は準備済みの有効な文。
                match unsafe { (self.api.step)(stmt.raw) } {
                    SQLITE_ROW => {
                        let row = (0..cols as c_int)
                            .map(|i| {
                                // SAFETY: 行が得られた直後。`column_text` の指す領域は次の step まで有効で、
                                // 長さは直後の `column_bytes` が返す（text を先に呼ぶのが規約）。
                                unsafe {
                                    let p = (self.api.column_text)(stmt.raw, i);
                                    if p.is_null() {
                                        return String::new();
                                    }
                                    let n = (self.api.column_bytes)(stmt.raw, i).max(0) as usize;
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
                // SAFETY: `stmt.raw` は準備済みの有効な文。
                match unsafe { (self.api.step)(stmt.raw) } {
                    SQLITE_ROW => {}
                    SQLITE_DONE => return true,
                    _ => return false,
                }
            }
        }
    }
}

/// Google Drive for desktop の DB の `roots` から読む SQL（列は `title`, `last_seen_absolute_path`）。
/// DriveFS がリムーバブル装置として拾って利用者が「無視」した置き場所（`media.ignored = 1`。実測で
/// pCloud の `P:\`）の root は同期先ではないので除く。`media` に対応行が無い root は残す。
/// 列の無い（形の違う）DB は表が無いときと同じく空になる（除外条件を落とした SQL へ読み直すと、
/// 書き込み中の BUSY でも無視したメディアが出てしまう）。
///
/// `media.fs_type` では絞らない（#2546）。値は OS が返すファイルシステム名の写し（NTFS = 4、
/// FAT / FAT32 / exFAT = 2、DriveFS = 10）で、ストリーミングの仮想ドライブ `G:` は起動直後だけ 10 に
/// なり、同じ起動中に OS 側の FAT32 が読まれて 2 へ上書きされる（実測、2026-10-10）。`<> 10` で
/// 絞ると結果が起動直後かどうかで揺れるうえ、DriveFS はその仮想ドライブに root を置かない
/// （モジュール doc）ので除く対象も無い。
const GOOGLE_DRIVE_ROOTS_SQL: &str = "SELECT r.title, r.last_seen_absolute_path FROM roots r \
     LEFT JOIN media m ON m.media_id = r.media_id \
     WHERE COALESCE(m.ignored, 0) = 0";

/// UI スレッドで呼ばれるので、DriveFS の書き込み中に待つのはこの程度まで。
const GOOGLE_DRIVE_BUSY_MS: i32 = 200;

/// 外部の設定から読んだパスの前後の空白と `\\?\` 接頭辞を外す（`\\?\UNC\srv\x` は `\\srv\x`。
/// ネットワーク越しは後段で除外される）。
fn strip_extended_prefix(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        raw.strip_prefix(r"\\?\").unwrap_or(raw).to_string()
    }
}

/// `roots` の行 `(title, last_seen_absolute_path)` を [`SyncedFolder`] にする（純関数）。
///
/// - パスの `\\?\` 接頭辞は外す（`\\?\UNC\srv\x` は `\\srv\x`。ネットワーク越しは後段で除外される）。
/// - 空のパスは捨てる。表示名は `Google Drive - <title>`、title が空ならフォルダー名。
pub(crate) fn google_drive_folders_from_rows(rows: Vec<(String, String)>) -> Vec<SyncedFolder> {
    rows.into_iter()
        .filter_map(|(title, raw)| {
            let path = strip_extended_prefix(&raw);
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

/// Box Drive の設定（ユーザー単位）。`sync_directory_path` / `user_is_currently_logged_in` を持つ（実測）。
const BOX_PREFERENCES_KEY: &str = r"Software\Box\Box\preferences";
/// Box Drive の導入情報（マシン全体）。`InstallPath` を持つ（実測）。
const BOX_INSTALL_KEY: &str = r"SOFTWARE\Box\Box";

/// Box Drive の設定値から同期フォルダーを作る（純関数）。
///
/// - 本体が無い（アンインストール後に設定だけ残った）、明示的にサインアウト中（`logged_in == Some(0)`）、
///   パスが無い・空なら `None`。サインイン状態の値自体が無いときは出す（値の有無は版で変わりうる）。
/// - パスの `\\?\` 接頭辞は外す。表示名はブランド名なので i18n しない。
pub(crate) fn box_drive_folder(
    sync_dir: Option<String>,
    logged_in: Option<u32>,
    installed: bool,
) -> Option<SyncedFolder> {
    if !installed || logged_in == Some(0) {
        return None;
    }
    let path = strip_extended_prefix(&sync_dir?);
    (!path.is_empty()).then(|| SyncedFolder {
        name: "Box".to_string(),
        path: PathBuf::from(path),
    })
}

/// Box Drive の本体があるか。`InstallPath\Box.exe`、無ければ `<Program Files>\Box\Box\Box.exe`。
fn box_drive_installed(install_path: Option<&Path>, program_files: &[PathBuf]) -> bool {
    install_path
        .map(|p| p.join("Box.exe"))
        .into_iter()
        .chain(
            program_files
                .iter()
                .map(|root| root.join("Box").join("Box").join("Box.exe")),
        )
        .any(|exe| exe.is_file())
}

/// Box Drive の同期ルートを返す（存在確認はしない）。未導入・未サインインなら空。
///
/// パスは `sync_root_folder.txt` ではなくレジストリから読む。txt は BOM も改行も無い 1 バイト文字で、
/// 非 ASCII のパスの文字コードが決まらない（REG_SZ は UTF-16）。
fn box_drive_roots() -> Vec<SyncedFolder> {
    let install_path = RegKey::open(HKEY_LOCAL_MACHINE, BOX_INSTALL_KEY)
        .and_then(|k| k.read_string("InstallPath"))
        .map(PathBuf::from);
    let program_files: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .collect();
    let installed = box_drive_installed(install_path.as_deref(), &program_files);
    let prefs = RegKey::open(HKEY_CURRENT_USER, BOX_PREFERENCES_KEY);
    let sync_dir = prefs
        .as_ref()
        .and_then(|k| k.read_string("sync_directory_path"));
    let logged_in = prefs
        .as_ref()
        .and_then(|k| k.read_dword("user_is_currently_logged_in"));
    box_drive_folder(sync_dir, logged_in, installed)
        .into_iter()
        .collect()
}

/// pCloud Drive の設定（ユーザー単位）。`AppPath` / `Logged` / `SyncDrive` を持つ（実測、いずれも REG_SZ）。
const PCLOUD_KEY: &str = r"SOFTWARE\pCloud";

/// pCloud の DB から同期の組のローカル側を読む SQL（実測の `syncfolder` 表。`synctype` 1〜3 の
/// 片方向・双方向を区別せずに出す）。
const PCLOUD_SYNC_SQL: &str = "SELECT localpath FROM syncfolder";

/// サインイン中に保存される認証の有無だけを見る SQL（値そのものは読まない）。実測で、サインイン
/// したまま終了すると `setting` に `auth` が残り、サインアウトすると消える。
const PCLOUD_AUTH_SQL: &str = "SELECT 1 FROM setting WHERE id = 'auth' AND value <> ''";

/// pCloud がサインイン中（または、サインインしたまま終了した）か（純関数）。
///
/// `Logged`（REG_SZ）は稼働中だけ意味を持ち（実測: サインイン `"True"`・サインアウト `"False"`）、
/// 終了すると、どちらから終了しても空文字になる。そのときは DB に認証が残っているかで決める
/// （`has_auth` は必要なときだけ呼ぶ）。稼働中に DB を見ないのは、排他ロック越しの読み取りが
/// WAL を見ないため。サインアウトしても同期の組は DB に残るので、この判定が無いと出続ける。
pub(crate) fn pcloud_signed_in(logged: Option<&str>, has_auth: impl FnOnce() -> bool) -> bool {
    match logged.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("true") => true,
        Some(v) if v.eq_ignore_ascii_case("false") => false,
        _ => has_auth(),
    }
}

/// pCloud の同期の組のローカル側から同期フォルダーを作る（純関数）。
///
/// パスの `\\?\` 接頭辞は外し、空は捨てる。表示名は `pCloud - <フォルダー名>`（ブランド名なので
/// i18n しない）。ドライブ直下などフォルダー名が無ければパスそのもの。
pub(crate) fn pcloud_folders(local_paths: Vec<String>) -> Vec<SyncedFolder> {
    local_paths
        .into_iter()
        .filter_map(|raw| {
            let path = strip_extended_prefix(&raw);
            if path.is_empty() {
                return None;
            }
            let path = PathBuf::from(path);
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            Some(SyncedFolder {
                name: format!("pCloud - {label}"),
                path,
            })
        })
        .collect()
}

/// pCloud の DB で `sql` を実行し、各行の先頭 `cols` 列を返す。開けない・壊れている・表が無い等は `None`。
///
/// pCloud は稼働中（サインアウト中も）DB を排他ロックで握り、読み取り専用でも `database is locked`
/// になる（実測）。待っても解けないので待たずに諦め、ロックを無視する `immutable=1` で開き直す。
/// こちらは WAL を読まないため、組を足してから pCloud がチェックポイントするまでの間はその組が
/// 見えない（終了時には必ずチェックポイントされる）。また、ロックを取らないので pCloud が
/// チェックポイントで本体へ書き戻している最中に読むと、その回は壊れた DB として空になりうる
/// （次の列挙で戻る。混ざった値は後段の存在確認で落ちる）。
fn query_pcloud_db(db: &Path, sql: &str, cols: usize) -> Option<Vec<Vec<String>>> {
    let query = |db: winsqlite::Db| db.query_text_rows(sql, cols);
    winsqlite::Db::open(db, winsqlite::SQLITE_OPEN_READONLY, 0)
        .and_then(query)
        .or_else(|| winsqlite::Db::open_immutable(db).and_then(query))
}

/// pCloud の DB から同期の組のローカル側を読む。読めなければ空。
fn read_pcloud_rows(db: &Path) -> Vec<String> {
    query_pcloud_db(db, PCLOUD_SYNC_SQL, 1)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|mut r| r.pop())
        .collect()
}

/// pCloud の DB に認証が保存されているか。読めなければ偽。
fn pcloud_db_has_auth(db: &Path) -> bool {
    query_pcloud_db(db, PCLOUD_AUTH_SQL, 1).is_some_and(|rows| !rows.is_empty())
}

/// pCloud の同期フォルダーを返す（存在確認はしない）。未導入・サインアウト中なら空。
///
/// `SyncDrive`（実測 `P:\`）は仮想ドライブで「ドライブ」側に出るので使わない。本体 `AppPath` が
/// 無ければ（アンインストール後に設定と DB だけ残った）出さない。
fn pcloud_roots() -> Vec<SyncedFolder> {
    let key = RegKey::open(HKEY_CURRENT_USER, PCLOUD_KEY);
    let installed = key
        .as_ref()
        .and_then(|k| k.read_string("AppPath"))
        .is_some_and(|p| Path::new(p.trim()).is_file());
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return Vec::new();
    };
    let db = local.join("pCloud").join("data.db");
    let logged = key.as_ref().and_then(|k| k.read_string("Logged"));
    if !installed || !pcloud_signed_in(logged.as_deref(), || pcloud_db_has_auth(&db)) {
        return Vec::new();
    }
    pcloud_folders(read_pcloud_rows(&db))
}

/// エクスプローラーのナビゲーションペインの登録（ユーザー単位）。サブキー名が CLSID。
const NAV_PANE_NAMESPACE_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";
/// MEGA が登録の目印に使う NameSpace の既定値（MEGA 自身もこの値で自分の登録を探す）。
const MEGA_NAMESPACE_TAG: &str = "MEGA";
/// MEGA の本体のファイル名（新名称の MEGA Desktop App でも旧名のまま。実測 6.7.0）。
const MEGA_EXE_NAME: &str = "MEGAsync.exe";

/// MEGA のナビゲーションペイン登録 1 件ぶんの生の値。
#[derive(Debug, Clone, Default)]
pub(crate) struct MegaPaneEntry {
    /// `NameSpace\{CLSID}` の既定値（MEGA なら `MEGA`）。
    pub ns_default: Option<String>,
    /// `CLSID\{CLSID}` の既定値（MEGA は同期の名前を書く）。
    pub sync_name: Option<String>,
    /// `CLSID\{CLSID}\DefaultIcon` の既定値（MEGA は本体のパスを書く）。
    pub icon: Option<String>,
    /// `CLSID\{CLSID}\Instance\InitPropertyBag` の `TargetFolderPath`。
    pub target: Option<String>,
}

/// MEGA のナビゲーションペイン登録から同期フォルダーを作る（純関数）。
///
/// - NameSpace の既定値が `MEGA` で、アイコンが `MEGAsync.exe` を指し、そのファイルが在る
///   （`exe_exists`）登録だけを拾う。他アプリの委譲フォルダーや、本体が消えた後の残骸は出さない。
/// - パスの `\\?\` 接頭辞は外し、空は捨てる。
/// - 表示名は同期の名前が `MEGA`（大小無視）なら `MEGA`、他は `MEGA - <名前>`（ブランド名なので
///   i18n しない）。名前が無ければフォルダー名、それも無ければパスそのもの。
pub(crate) fn mega_folders(
    entries: Vec<MegaPaneEntry>,
    mut exe_exists: impl FnMut(&Path) -> bool,
) -> Vec<SyncedFolder> {
    entries
        .into_iter()
        .filter_map(|e| {
            if e.ns_default.as_deref() != Some(MEGA_NAMESPACE_TAG) {
                return None;
            }
            let icon = icon_file_path(&e.icon?);
            let is_mega_exe = icon
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(MEGA_EXE_NAME));
            if !is_mega_exe || !exe_exists(&icon) {
                return None;
            }
            let path = strip_extended_prefix(&e.target?);
            if path.is_empty() {
                return None;
            }
            let path = PathBuf::from(path);
            let label = e.sync_name.unwrap_or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned())
            });
            let name = if label.eq_ignore_ascii_case(MEGA_NAMESPACE_TAG) {
                MEGA_NAMESPACE_TAG.to_string()
            } else {
                format!("{MEGA_NAMESPACE_TAG} - {label}")
            };
            Some(SyncedFolder { name, path })
        })
        .collect()
}

/// `DefaultIcon` の値（`"C:\…\a.exe",0` のような引用符・アイコン番号付きの形も）からファイルの
/// パスを取り出す（純関数）。実測 6.7.0 は素のパスだが、書き方は版で変わりうる。
fn icon_file_path(raw: &str) -> PathBuf {
    let s = raw.trim();
    let s = match s.rsplit_once(',') {
        Some((head, index)) if index.trim().trim_start_matches('-').parse::<u32>().is_ok() => head,
        _ => s,
    };
    PathBuf::from(s.trim().trim_matches('"'))
}

/// MEGA がサインイン中（または、サインインしたまま終了した）か（純関数）。`names` はデータフォルダー
/// （`%LOCALAPPDATA%\Mega Limited\MEGAsync`）のファイル名。
///
/// 実測（6.7.0）で、セッションのキャッシュ `megaclient_statecache16_status_<セッション>.db` は
/// サインイン中と、サインインしたまま終了した後にあり、サインアウトで消える（サインインし直すと別の
/// セッション名で戻る）。`megaclient_statecache16_prefs.db` はどの状態でも残る。そこで、`status_` が
/// あれば真、無くて `prefs` があれば偽、どちらも無ければ（未起動・形式の変更で見分けられない）真に
/// 倒す。`16` は DB の形式の番号なので固定しない（番号の直後の区切りで位置を固定して見る）。
pub(crate) fn mega_signed_in<S: AsRef<str>>(names: &[S]) -> bool {
    let cache = |n: &str| {
        let n = n.to_ascii_lowercase();
        let rest = n
            .strip_prefix("megaclient_statecache")?
            .strip_suffix(".db")?
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .strip_prefix('_')?;
        Some((rest.starts_with("status_"), rest == "prefs"))
    };
    let flags: Vec<(bool, bool)> = names.iter().filter_map(|n| cache(n.as_ref())).collect();
    flags.iter().any(|&(status, _)| status) || !flags.iter().any(|&(_, prefs)| prefs)
}

/// MEGA の同期フォルダーを返す（存在確認はしない）。未導入・サインアウト中なら空。
///
/// MEGA は同期・バックアップ 1 件ごとに、同期 ID を CLSID とするナビゲーションペインの登録を作り、
/// 同期の削除で消す（ペインへの表示を設定で切っていると登録が無く、出せない）。一時停止・終了・
/// サインアウトでは消えないので、サインアウト中は [`mega_signed_in`] で落とす。
fn mega_roots() -> Vec<SyncedFolder> {
    let read = |sub: &str, name: &str| {
        RegKey::open(HKEY_CURRENT_USER, sub).and_then(|k| k.read_string(name))
    };
    // NameSpace には他アプリの登録も並ぶので、目印が `MEGA` の登録だけ CLSID 側を開く。
    // `DefaultIcon` / `TargetFolderPath` は REG_EXPAND_SZ でありうるので展開してから渡す。
    let entries: Vec<MegaPaneEntry> = enum_subkeys(HKEY_CURRENT_USER, NAV_PANE_NAMESPACE_KEY)
        .into_iter()
        .filter_map(|clsid| {
            let ns_default = read(&format!(r"{NAV_PANE_NAMESPACE_KEY}\{clsid}"), "")
                .filter(|v| v == MEGA_NAMESPACE_TAG)?;
            let class = format!(r"Software\Classes\CLSID\{clsid}");
            Some(MegaPaneEntry {
                ns_default: Some(ns_default),
                sync_name: read(&class, ""),
                icon: read(&format!(r"{class}\DefaultIcon"), "").map(|v| expand_env(&v)),
                target: read(
                    &format!(r"{class}\Instance\InitPropertyBag"),
                    "TargetFolderPath",
                )
                .map(|v| expand_env(&v)),
            })
        })
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let data_names: Vec<String> = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Mega Limited").join("MEGAsync"))
        .and_then(|d| std::fs::read_dir(d).ok())
        .map(|it| {
            it.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    if !mega_signed_in(&data_names) {
        return Vec::new();
    }
    mega_folders(entries, Path::is_file)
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

/// パスの要素（接頭辞 `C:` と通常の名前。ルート区切りは除く）。
fn path_parts(p: &Path) -> Vec<String> {
    use std::path::Component;
    p.components()
        .filter_map(|c| match c {
            Component::Prefix(x) => Some(x.as_os_str().to_string_lossy().into_owned()),
            Component::Normal(x) => Some(x.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// 同名グループ（2 件以上）に添える接尾辞を求める。グループ全員に共通する末尾の要素を外し
/// （各行に 1 要素は残す）、残りの末尾 k 要素がグループ内で互いに異なり、かつ `accept`
/// （添えた名前がグループ外の行の名前とぶつからないか）を満たす最小の k を使う。
/// それでも決まらなければフルパス（要素へ分けると消える違い——`.` の有無など——も残る）。
fn distinguishing_suffixes(paths: &[&Path], accept: impl Fn(&[String]) -> bool) -> Vec<String> {
    let parts: Vec<Vec<String>> = paths.iter().map(|p| path_parts(p)).collect();
    let min_len = parts.iter().map(Vec::len).min().unwrap_or(0);
    let lower = |s: &String| s.to_lowercase();
    let mut common = 0;
    while common + 1 < min_len {
        let tail = |v: &Vec<String>| lower(&v[v.len() - 1 - common]);
        if parts.iter().all(|v| tail(v) == tail(&parts[0])) {
            common += 1;
        } else {
            break;
        }
    }
    let rest: Vec<&[String]> = parts.iter().map(|v| &v[..v.len() - common]).collect();
    let max_len = rest.iter().map(|v| v.len()).max().unwrap_or(0);
    for k in 1..=max_len {
        let labels: Vec<String> = rest
            .iter()
            .map(|v| v[v.len().saturating_sub(k)..].join("\\"))
            .collect();
        let mut seen = std::collections::HashSet::new();
        if labels.iter().all(|l| seen.insert(l.to_lowercase())) && accept(&labels) {
            return labels;
        }
    }
    paths.iter().map(|p| p.display().to_string()).collect()
}

/// 表示名が同じ行（大小無視）にだけ、区別がつく最短のパス片を ` (…)` で添える（#2553）。
/// 衝突しない行は変えない。添えた名前が別の行の元の名前（`pCloud - Photos (a)` という同期フォルダー
/// など）や、先に処理した別グループで添えた名前とぶつかる長さは使わず、さらに伸ばす（グループは
/// 名前順に処理するので結果は入力順によらない）。結果は表示名（大小無視）→パスの順に並べ直す。
pub(crate) fn disambiguate_duplicate_names(mut folders: Vec<SyncedFolder>) -> Vec<SyncedFolder> {
    let mut groups: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (i, f) in folders.iter().enumerate() {
        groups.entry(f.name.to_lowercase()).or_default().push(i);
    }
    // 使用中の名前（大小無視）。元の名前すべてと、添え終えた名前を積む。
    let mut taken: std::collections::HashSet<String> = groups.keys().cloned().collect();
    for (base, idx) in groups.into_iter().filter(|(_, g)| g.len() > 1) {
        let paths: Vec<&Path> = idx.iter().map(|&i| folders[i].path.as_path()).collect();
        let suffixes = distinguishing_suffixes(&paths, |labels| {
            labels
                .iter()
                .all(|l| !taken.contains(&format!("{base} ({})", l.to_lowercase())))
        });
        for (&i, suffix) in idx.iter().zip(suffixes) {
            folders[i].name = format!("{} ({suffix})", folders[i].name);
            taken.insert(folders[i].name.to_lowercase());
        }
    }
    folders.sort_by_key(|f| (f.name.to_lowercase(), path_key(&f.path)));
    folders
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
/// 同名の区別は実在を確かめた後に行う（実在しない片割れのせいで残る 1 件に接尾辞が付かないよう）。
pub fn synced_folders() -> Vec<SyncedFolder> {
    let mut secondary = dropbox_roots();
    secondary.extend(google_drive_roots());
    secondary.extend(box_drive_roots());
    secondary.extend(pcloud_roots());
    secondary.extend(mega_roots());
    let existing = merge_synced_folders(sync_manager_roots(), secondary)
        .into_iter()
        .filter(|f| is_local_existing_dir(&f.path))
        .collect();
    disambiguate_duplicate_names(existing)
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

    fn names(v: &[SyncedFolder]) -> Vec<&str> {
        v.iter().map(|f| f.name.as_str()).collect()
    }

    /// 衝突しない行は名前も並びも変えない（OneDrive・Box 等の表示は従来どおり）。
    #[test]
    fn disambiguate_leaves_unique_names_untouched() {
        let input = vec![
            folder("Box", r"C:\Users\a\Box"),
            folder("Dropbox", r"C:\Users\a\Dropbox"),
            folder("OneDrive - Personal", r"C:\Users\a\OneDrive"),
        ];
        assert_eq!(disambiguate_duplicate_names(input.clone()), input);
    }

    /// SeaDrive の複数アカウント：表示名は固定の `SeaDrive`、末尾がアカウント別フォルダー。
    #[test]
    fn disambiguate_uses_last_component_for_seadrive_accounts() {
        let out = disambiguate_duplicate_names(vec![
            folder("SeaDrive", r"C:\Users\a\seadrive_root\admin"),
            folder("SeaDrive", r"C:\Users\a\seadrive_root\alice"),
        ]);
        assert_eq!(names(&out), ["SeaDrive (admin)", "SeaDrive (alice)"]);
    }

    /// グループ全員に共通する末尾（ここでは `Photos`）は区別に使えないので外し、その親で区別する。
    #[test]
    fn disambiguate_skips_common_tail() {
        let out = disambiguate_duplicate_names(vec![
            folder("pCloud - Photos", r"C:\a\Photos"),
            folder("pCloud - Photos", r"D:\b\Photos"),
        ]);
        assert_eq!(names(&out), ["pCloud - Photos (a)", "pCloud - Photos (b)"]);
        // 末尾以外が無ければドライブで区別する。
        let out = disambiguate_duplicate_names(vec![folder("X", r"C:\x"), folder("X", r"D:\x")]);
        assert_eq!(names(&out), ["X (C:)", "X (D:)"]);
    }

    /// 3 件で末尾 1 要素・2 要素が一部重なるときは、全員が区別できる長さまで伸ばす。
    #[test]
    fn disambiguate_extends_until_distinct_for_three() {
        let out = disambiguate_duplicate_names(vec![
            folder("S", r"C:\u\x\a"),
            folder("S", r"C:\v\x\a"),
            folder("S", r"C:\w\y\b"),
        ]);
        assert_eq!(names(&out), [r"S (u\x\a)", r"S (v\x\a)", r"S (w\y\b)"]);
    }

    /// 同名の判定と区別は大小無視（並べ替えキーと揃える）。
    #[test]
    fn disambiguate_groups_case_insensitively() {
        let out = disambiguate_duplicate_names(vec![
            folder("seadrive", r"C:\r\Admin"),
            folder("SeaDrive", r"C:\r\admin2"),
        ]);
        assert_eq!(names(&out), ["seadrive (Admin)", "SeaDrive (admin2)"]);
        // 大小だけ違う末尾は区別にならないので、もう 1 段遡る。
        let out =
            disambiguate_duplicate_names(vec![folder("S", r"C:\p\Acc"), folder("S", r"D:\q\acc")]);
        assert_eq!(names(&out), ["S (p)", "S (q)"]);
    }

    /// 添えた名前が別の行の元の名前とぶつかる長さは使わず、ぶつからない長さまで伸ばす
    /// （ぶつかったまま並ぶと #2553 の症状が戻る）。
    #[test]
    fn disambiguate_avoids_colliding_with_other_original_names() {
        let out = disambiguate_duplicate_names(vec![
            folder("pCloud - Photos", r"C:\a\Photos"),
            folder("pCloud - Photos", r"D:\b\Photos"),
            folder("pCloud - Photos (a)", r"E:\Photos (a)"),
        ]);
        assert_eq!(
            names(&out),
            [
                "pCloud - Photos (a)",
                r"pCloud - Photos (C:\a)",
                r"pCloud - Photos (D:\b)",
            ]
        );
        assert_eq!(out[0].path, PathBuf::from(r"E:\Photos (a)"));
    }

    /// 別々の同名グループで添えた名前同士もぶつけない（PR レビュー指摘の例）。
    /// `pCloud - Photos` 群は `(a) (b)` / `(x)`、`pCloud - Photos (a)` 群は `(b)` / `(c)` を
    /// 最短として選びうるが、それだと `pCloud - Photos (a) (b)` が 2 行になる。
    #[test]
    fn disambiguate_avoids_collisions_between_generated_names() {
        let input = vec![
            folder("pCloud - Photos", r"C:\a) (b\Photos"),
            folder("pCloud - Photos", r"D:\x\Photos"),
            folder("pCloud - Photos (a)", r"E:\b\Photos (a)"),
            folder("pCloud - Photos (a)", r"F:\c\Photos (a)"),
        ];
        let out = disambiguate_duplicate_names(input.clone());
        let mut seen = std::collections::HashSet::new();
        for f in &out {
            assert!(
                seen.insert(f.name.to_lowercase()),
                "表示名が重複: {:?}",
                names(&out)
            );
        }
        // 入力順によらず同じ結果になる。
        let mut reversed = input;
        reversed.reverse();
        assert_eq!(disambiguate_duplicate_names(reversed), out);
    }

    /// 要素へ分けると同じになる（途中の `.` は要素から消える）組はフルパスで区別する。
    #[test]
    fn disambiguate_falls_back_to_full_path() {
        let out =
            disambiguate_duplicate_names(vec![folder("S", r"C:\a\.\b"), folder("S", r"C:\a\b")]);
        assert_eq!(names(&out), [r"S (C:\a\.\b)", r"S (C:\a\b)"]);
    }

    /// 添えた後も表示名（大小無視）→パスの順に並ぶ（ツリーは名前ソートせずこの順で取り付ける）。
    #[test]
    fn disambiguate_keeps_display_name_order() {
        let out = disambiguate_duplicate_names(vec![
            folder("S", r"C:\z\beta"),
            folder("S", r"C:\a\alpha"),
            folder("S (b)", r"C:\other"),
            folder("T", r"C:\t"),
        ]);
        assert_eq!(names(&out), ["S (alpha)", "S (b)", "S (beta)", "T"]);
    }

    /// 実レジストリの列挙が不変条件を満たすこと。件数は環境依存なので主張しない。
    #[test]
    fn enumerated_synced_folders_are_well_formed() {
        let all = synced_folders();
        let mut seen = std::collections::HashSet::new();
        for f in &all {
            assert!(
                seen.insert(f.name.to_lowercase()),
                "表示名が重複: {}",
                f.name
            );
        }
        for f in all {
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

    /// `@` で始まらない `DisplayNameResource` はリソース参照でなく表示名そのもの（SeaDrive は
    /// `SeaDrive` を生で書く。#2473 で実測）。前後の空白は落とし、空白だけなら `None`（呼び出し側の
    /// `select_user_sync_roots` がフォルダー名へ送る。そちらは `select_falls_back_to_folder_name` が守る）。
    #[test]
    fn resolve_display_name_passes_plain_text_through() {
        assert_eq!(
            resolve_display_name("SeaDrive"),
            Some("SeaDrive".to_string())
        );
        assert_eq!(
            resolve_display_name("  SeaDrive \t"),
            Some("SeaDrive".to_string())
        );
        assert_eq!(resolve_display_name(""), None);
        assert_eq!(resolve_display_name("   "), None);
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
            // 実測（2026-10-06）の DriveFS のスキーマから使う列だけを抜いたもの。
            "CREATE TABLE media (media_id TEXT PRIMARY KEY, last_mount_point TEXT NOT NULL, \
             fs_type INTEGER NOT NULL, ignored BOOL NOT NULL)",
            "CREATE TABLE roots (root_id INTEGER PRIMARY KEY, media_id TEXT NOT NULL, \
             title TEXT NOT NULL, last_seen_absolute_path TEXT NOT NULL)",
            // 実測（2026-10-10）の形。ストリーミングの仮想ドライブ `G:` は起動ごとに media 行が増え、
            // fs_type は起動直後の 10 と、その後 OS の FAT32 で上書きされた 2 が混在する。実測では
            // どちらにも root は載らないが、`stream-new` の root は「SQL が fs_type を見ない」ことの
            // 表明として置く（`<> 10` を戻すと落ちる。#2546）。`usb` は「マイパソコン」でバックアップ
            // する exFAT の USB（fs_type 2・ignored 0）で、4 に限定すると落ちる。
            // `ignored`: 実測（2026-10-09）で pCloud の `P:\` が fs_type 2・ignored 1 で登録されていた。
            "INSERT INTO media VALUES ('local', 'C:\\', 4, 0), ('stream-old', 'G:\\', 2, 0), \
             ('stream-new', 'G:\\', 10, 0), ('usb', 'E:\\', 2, 0), ('ignored', 'P:\\', 2, 1)",
            "INSERT INTO roots (media_id, title, last_seen_absolute_path) VALUES \
             ('local', 'マイドライブ', 'C:\\Users\\a\\マイドライブ'), \
             ('stream-new', 'マイドライブ', 'G:\\マイドライブ'), \
             ('usb', 'Photos', 'E:\\Photos'), \
             ('ignored', 'pCloud Drive', 'P:\\'), \
             ('unknown', 't', '\\\\?\\D:\\t')",
        ] {
            assert!(writer.exec(sql), "{sql}");
        }
        assert!(
            dir.path().join("root_preference_sqlite.db-wal").exists(),
            "WAL になっていない"
        );
        let expected = vec![
            row("マイドライブ", r"C:\Users\a\マイドライブ"),
            row("マイドライブ", r"G:\マイドライブ"),
            row("Photos", r"E:\Photos"),
            row("t", r"\\?\D:\t"),
        ];
        assert_eq!(
            read_google_drive_rows(&db),
            expected,
            "書き手が開いている間"
        );
        // DriveFS の終了後（`-wal` / `-shm` が片付いた状態）でも読める。
        drop(writer);
        assert!(!dir.path().join("root_preference_sqlite.db-wal").exists());
        assert_eq!(read_google_drive_rows(&db), expected, "書き手が閉じた後");
    }

    /// `media` に `ignored` 列が無い（形の違う）DB は、除外条件を落として読み直さず空にする。
    /// 読み直すと、同じ失敗（`None`）を返す書き込み中の BUSY でも無視したメディアの root が出てしまう。
    #[test]
    fn read_google_drive_rows_without_ignored_column_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("root_preference_sqlite.db");
        let w = winsqlite::Db::open(
            &db,
            winsqlite::SQLITE_OPEN_READWRITE | winsqlite::SQLITE_OPEN_CREATE,
            1000,
        )
        .unwrap();
        for sql in [
            "CREATE TABLE media (media_id TEXT PRIMARY KEY, last_mount_point TEXT NOT NULL, \
             fs_type INTEGER NOT NULL)",
            "CREATE TABLE roots (root_id INTEGER PRIMARY KEY, media_id TEXT NOT NULL, \
             title TEXT NOT NULL, last_seen_absolute_path TEXT NOT NULL)",
            "INSERT INTO media VALUES ('local', 'C:\\', 4), ('stream', 'G:\\', 2)",
            "INSERT INTO roots (media_id, title, last_seen_absolute_path) VALUES \
             ('local', 'マイドライブ', 'C:\\Users\\a\\マイドライブ')",
        ] {
            assert!(w.exec(sql), "{sql}");
        }
        drop(w);
        assert!(read_google_drive_rows(&db).is_empty());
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

    /// 実測の形（Box Drive 2.54・サインイン中）。
    #[test]
    fn box_drive_folder_reads_path_when_installed_and_logged_in() {
        assert_eq!(
            box_drive_folder(Some(r"C:\Users\a\Box".into()), Some(1), true),
            Some(folder("Box", r"C:\Users\a\Box"))
        );
        assert_eq!(
            box_drive_folder(Some(r" D:\Box ".into()), None, true),
            Some(folder("Box", r"D:\Box")),
            "サインイン状態の値が無い版でも出す"
        );
    }

    /// アンインストール後に設定だけ残った・サインアウト中・パスが無いときは出さない。
    #[test]
    fn box_drive_folder_skips_uninstalled_or_logged_out() {
        let p = || Some(r"C:\Users\a\Box".to_string());
        assert_eq!(box_drive_folder(p(), Some(1), false), None);
        assert_eq!(box_drive_folder(p(), Some(0), true), None);
        assert_eq!(box_drive_folder(None, Some(1), true), None);
        assert_eq!(box_drive_folder(Some("  ".into()), Some(1), true), None);
    }

    #[test]
    fn box_drive_folder_strips_extended_prefix() {
        assert_eq!(
            box_drive_folder(Some(r"\\?\C:\Users\a\Box".into()), Some(1), true),
            Some(folder("Box", r"C:\Users\a\Box"))
        );
        assert_eq!(
            box_drive_folder(Some(r"\\?\UNC\srv\share\Box".into()), Some(1), true),
            Some(folder("Box", r"\\srv\share\Box")),
            "UNC は相対パスでなく UNC に戻す（ネットワーク判定で落ちる形）"
        );
    }

    #[test]
    fn box_drive_installed_checks_install_path_then_program_files() {
        let install = tempfile::tempdir().unwrap();
        let pf = tempfile::tempdir().unwrap();
        let pfs = [pf.path().to_path_buf()];
        assert!(!box_drive_installed(Some(install.path()), &pfs));
        assert!(!box_drive_installed(None, &[]));

        std::fs::write(install.path().join("Box.exe"), b"").unwrap();
        assert!(box_drive_installed(Some(install.path()), &[]));

        let dir = pf.path().join("Box").join("Box");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Box.exe"), b"").unwrap();
        assert!(box_drive_installed(None, &pfs));
    }

    /// Cloud Files 版へ切り替わって SyncRootManager にも載ったとき、二重に出さない。
    #[test]
    fn merge_dedupes_box_against_sync_root_manager() {
        let merged = merge_synced_folders(
            vec![folder("Box (SyncRootManager)", r"C:\Users\a\Box")],
            box_drive_folder(Some(r"c:\users\A\Box".into()), Some(1), true)
                .into_iter()
                .collect(),
        );
        assert_eq!(
            merged,
            vec![folder("Box (SyncRootManager)", r"C:\Users\a\Box")]
        );
    }

    fn paths(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// 実測（2026-10-09）の `Logged`: 稼働中はサインイン `"True"`・サインアウト `"False"` で、
    /// DB は見ない（排他ロック越しの読み取りは WAL を見ないため）。
    #[test]
    fn pcloud_signed_in_trusts_logged_while_running() {
        let must_not_read = || panic!("稼働中に DB を読んだ");
        assert!(pcloud_signed_in(Some("True"), must_not_read));
        assert!(!pcloud_signed_in(Some("False"), must_not_read));
        assert!(!pcloud_signed_in(Some(" false "), must_not_read));
    }

    /// 終了後は、サインイン中から終了してもサインアウト後に終了しても `Logged` は `""`（実測）。
    /// そのときは DB に残る認証の有無で決める。値が無い版も同じ扱い。
    #[test]
    fn pcloud_signed_in_falls_back_to_db_auth_after_exit() {
        for logged in [Some(""), None] {
            assert!(pcloud_signed_in(logged, || true), "{logged:?}");
            assert!(!pcloud_signed_in(logged, || false), "{logged:?}");
        }
    }

    #[test]
    fn pcloud_folders_names_each_pair() {
        assert_eq!(
            pcloud_folders(paths(&[r"C:\tmp\pcloudsynctest", r"D:\Photos"])),
            vec![
                folder("pCloud - pcloudsynctest", r"C:\tmp\pcloudsynctest"),
                folder("pCloud - Photos", r"D:\Photos"),
            ]
        );
    }

    #[test]
    fn pcloud_folders_strips_prefix_and_names_drive_root() {
        assert_eq!(
            pcloud_folders(paths(&[r"\\?\C:\Users\a\Sync", "", "  ", r"E:\"])),
            vec![
                folder("pCloud - Sync", r"C:\Users\a\Sync"),
                folder(r"pCloud - E:\", r"E:\"),
            ]
        );
    }

    /// `#` `?` `%` を素で書くと URI の区切りになり、別のファイルを開く（または開けない）。
    #[test]
    fn immutable_uri_escapes_special_characters() {
        assert_eq!(
            winsqlite::immutable_uri(Path::new(r"C:\Users\a\AppData\Local\pCloud\data.db"))
                .as_deref(),
            Some("file:///C:/Users/a/AppData/Local/pCloud/data.db?immutable=1")
        );
        assert_eq!(
            winsqlite::immutable_uri(Path::new(r"D:\a b\#1?%\日本.db")).as_deref(),
            Some("file:///D:/a%20b/%231%3F%25/%E6%97%A5%E6%9C%AC.db?immutable=1")
        );
        assert_eq!(
            winsqlite::immutable_uri(Path::new(r"\\srv\share\x.db")),
            None
        );
        assert_eq!(winsqlite::immutable_uri(Path::new(r"data.db")), None);
    }

    /// pCloud の稼働中の形（実測）: 書き手が排他ロック・WAL で DB を握ったままでも、待たずに読める。
    /// 置き場所に特殊文字を含めて、URI の組み立てが実際に同じファイルを開くことも確かめる
    /// （`?` は Windows のファイル名に使えないので、その符号化は純関数のテストだけで見る）。
    #[test]
    fn read_pcloud_rows_reads_through_exclusive_lock() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a b#%日本");
        std::fs::create_dir(&sub).unwrap();
        let db = sub.join("data.db");
        let flags = winsqlite::SQLITE_OPEN_READWRITE | winsqlite::SQLITE_OPEN_CREATE;
        {
            let w = winsqlite::Db::open(&db, flags, 1000).unwrap();
            for sql in [
                "PRAGMA journal_mode=WAL",
                // 実測（2026-10-09）の pCloud のスキーマ（外部キーは除く）。
                "CREATE TABLE syncfolder (id INTEGER PRIMARY KEY, folderid INTEGER, \
                 localpath VARCHAR(4096), synctype INTEGER, flags INTEGER, inode INTEGER, \
                 deviceid INTEGER)",
                "INSERT INTO syncfolder (localpath, synctype) VALUES \
                 ('C:\\tmp\\pcloudsynctest', 3), ('\\\\?\\D:\\Photos', 1)",
                "CREATE TABLE setting (id VARCHAR(16) PRIMARY KEY, value TEXT)",
                "INSERT INTO setting VALUES ('userid', '1'), ('auth', 'x')",
            ] {
                assert!(w.exec(sql), "{sql}");
            }
        }
        let expected = paths(&[r"C:\tmp\pcloudsynctest", r"\\?\D:\Photos"]);
        assert_eq!(read_pcloud_rows(&db), expected, "書き手が居ないとき");

        let writer = winsqlite::Db::open(&db, flags, 1000).unwrap();
        assert!(writer.exec("PRAGMA locking_mode=EXCLUSIVE"));
        assert!(writer.exec("UPDATE syncfolder SET flags = 1"));
        let normal = winsqlite::Db::open(&db, winsqlite::SQLITE_OPEN_READONLY, 0)
            .and_then(|d| d.query_text_rows(PCLOUD_SYNC_SQL, 1));
        assert_eq!(normal, None, "排他ロックが効いていない（前提が崩れた）");

        // 上限は既存の待ち（`GOOGLE_DRIVE_BUSY_MS` = 200ms）を流用する退行を捕まえられる値にする。
        // 待たない実装では数 ms で戻る。
        let started = std::time::Instant::now();
        assert_eq!(read_pcloud_rows(&db), expected, "排他ロック中");
        assert!(pcloud_db_has_auth(&db), "排他ロック中");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(150),
            "ロックを待っている: {:?}",
            started.elapsed()
        );
    }

    /// サインアウトで `auth` が消えた DB（実測。`userid` などは残る）、空の `auth`、表の無い DB は偽。
    #[test]
    fn pcloud_db_has_auth_requires_non_empty_auth() {
        let dir = tempfile::tempdir().unwrap();
        let flags = winsqlite::SQLITE_OPEN_READWRITE | winsqlite::SQLITE_OPEN_CREATE;
        let make = |name: &str, rows: &str| {
            let db = dir.path().join(name);
            let w = winsqlite::Db::open(&db, flags, 1000).unwrap();
            assert!(w.exec("CREATE TABLE setting (id VARCHAR(16) PRIMARY KEY, value TEXT)"));
            if !rows.is_empty() {
                assert!(w.exec(&format!("INSERT INTO setting VALUES {rows}")));
            }
            db
        };
        assert!(pcloud_db_has_auth(&make(
            "in.db",
            "('userid', '1'), ('auth', 'x')"
        )));
        assert!(!pcloud_db_has_auth(&make(
            "out.db",
            "('userid', '1'), ('username', 'u')"
        )));
        assert!(!pcloud_db_has_auth(&make("empty.db", "('auth', '')")));
        assert!(!pcloud_db_has_auth(&make("none.db", "")));
        assert!(!pcloud_db_has_auth(&dir.path().join("missing.db")));
    }

    #[test]
    fn read_pcloud_rows_tolerates_missing_or_garbage() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_pcloud_rows(&dir.path().join("none.db")).is_empty());
        let garbage = dir.path().join("garbage.db");
        std::fs::write(&garbage, b"not a sqlite database at all, just bytes").unwrap();
        assert!(read_pcloud_rows(&garbage).is_empty());
        let other = dir.path().join("other.db");
        let w = winsqlite::Db::open(
            &other,
            winsqlite::SQLITE_OPEN_READWRITE | winsqlite::SQLITE_OPEN_CREATE,
            1000,
        )
        .unwrap();
        assert!(w.exec("CREATE TABLE x (a TEXT)"));
        drop(w);
        assert!(read_pcloud_rows(&other).is_empty());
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

    const MEGA_EXE: &str = r"C:\Users\a\AppData\Local\MEGAsync\MEGAsync.exe";

    /// 実測の形（MEGA Desktop App 6.7.0・既定の同期 `MEGA`）。
    fn mega_entry(name: Option<&str>, target: &str) -> MegaPaneEntry {
        MegaPaneEntry {
            ns_default: Some("MEGA".into()),
            sync_name: name.map(Into::into),
            icon: Some(MEGA_EXE.into()),
            target: Some(target.into()),
        }
    }

    /// 同期 1 組ごとの登録を全部拾い、既定の `MEGA` は `MEGA`、他は `MEGA - <名前>` にする。
    #[test]
    fn mega_folders_reads_each_sync_entry() {
        let got = mega_folders(
            vec![
                mega_entry(Some("MEGA"), r"C:\Users\a\Documents\MEGA"),
                mega_entry(Some("Photos"), r"D:\Photos"),
            ],
            |_| true,
        );
        assert_eq!(
            got,
            vec![
                folder("MEGA", r"C:\Users\a\Documents\MEGA"),
                folder("MEGA - Photos", r"D:\Photos"),
            ]
        );
    }

    /// 他アプリの委譲フォルダー・本体が消えた残骸・壊れた登録は出さない。
    #[test]
    fn mega_folders_skips_foreign_or_broken_entries() {
        let ok = || mega_entry(Some("MEGA"), r"C:\Users\a\Documents\MEGA");
        let cases = [
            MegaPaneEntry {
                ns_default: Some("OneDrive - Personal".into()),
                ..ok()
            },
            MegaPaneEntry {
                ns_default: None,
                ..ok()
            },
            MegaPaneEntry {
                icon: Some(r"C:\Program Files\Other\Other.exe".into()),
                ..ok()
            },
            MegaPaneEntry { icon: None, ..ok() },
            MegaPaneEntry {
                target: None,
                ..ok()
            },
            MegaPaneEntry {
                target: Some(r"\\?\".into()),
                ..ok()
            },
        ];
        for e in cases {
            assert_eq!(mega_folders(vec![e.clone()], |_| true), vec![], "{e:?}");
        }
        assert_eq!(
            mega_folders(vec![ok()], |_| false),
            vec![],
            "本体が無ければ（アンインストール後の残骸）出さない"
        );
        let mut seen = Vec::new();
        mega_folders(vec![ok()], |p| {
            seen.push(p.to_path_buf());
            true
        });
        assert_eq!(
            seen,
            vec![PathBuf::from(MEGA_EXE)],
            "確かめるのはアイコンの本体"
        );
    }

    #[test]
    fn mega_folders_strips_extended_prefix_and_falls_back_to_folder_name() {
        assert_eq!(
            mega_folders(vec![mega_entry(None, r"\\?\D:\Work\Docs")], |_| true),
            vec![folder("MEGA - Docs", r"D:\Work\Docs")]
        );
        assert_eq!(
            mega_folders(vec![mega_entry(None, r"E:\")], |_| true),
            vec![folder(r"MEGA - E:\", r"E:\")],
            "ドライブ直下はパスそのもの"
        );
        assert_eq!(
            mega_folders(vec![mega_entry(Some("mega"), r"D:\m")], |_| true),
            vec![folder("MEGA", r"D:\m")],
            "既定名の判定は大小無視"
        );
    }

    /// `DefaultIcon` が引用符・アイコン番号付きで書かれても本体を見つける（版で書き方が変わりうる）。
    #[test]
    fn mega_folders_accepts_quoted_icon_with_index() {
        for icon in [
            format!("\"{MEGA_EXE}\",0"),
            format!("{MEGA_EXE},-101"),
            format!(" \"{MEGA_EXE}\" "),
        ] {
            let mut seen = Vec::new();
            let got = mega_folders(
                vec![MegaPaneEntry {
                    icon: Some(icon.clone()),
                    ..mega_entry(Some("MEGA"), r"C:\Users\a\Documents\MEGA")
                }],
                |p| {
                    seen.push(p.to_path_buf());
                    true
                },
            );
            assert_eq!(got.len(), 1, "{icon}");
            assert_eq!(seen, vec![PathBuf::from(MEGA_EXE)], "{icon}");
        }
    }

    /// 実測（6.7.0）のサインイン中・サインインしたまま終了の形。
    #[test]
    fn mega_signed_in_when_session_status_cache_exists() {
        let names = [
            "megaclient_statecache16_prefs.db",
            "megaclient_statecache16_MG5fM2p4.db",
            "megaclient_statecache16_status_MG5fM2p4.db",
            "megaclient_statecache16_transfers_MG5fM2p4.db",
            "megaclient_statecache16_TAMbAAAA.db",
        ];
        assert!(mega_signed_in(&names));
        assert!(
            mega_signed_in(&[
                "megaclient_statecache17_prefs.db",
                "MEGACLIENT_STATECACHE17_STATUS_x.DB"
            ]),
            "形式の番号と大小によらない"
        );
    }

    /// 実測のサインアウト後（稼働中・終了後とも）の形。同期の状態の DB は残るが `status_` は無い。
    #[test]
    fn mega_signed_out_when_only_prefs_remain() {
        let names = [
            "megaclient_statecache16_prefs.db",
            "megaclient_statecache16_prefs.db-wal",
            "megaclient_statecache16_TAMbAAAA.db",
            "megaclient_syncconfig_iIPSrOR0.1",
            "MEGAsync.cfg",
        ];
        assert!(!mega_signed_in(&names));
        assert!(
            !mega_signed_in(&[
                "megaclient_statecache16_prefs.db",
                "megaclient_statecache16_status_x.db-wal"
            ]),
            "WAL だけでは数えない"
        );
        assert!(
            !mega_signed_in(&[
                "megaclient_statecache16_prefs.db",
                "megaclient_statecache16_ab_status_cd.db",
                "megaclient_statecache16_x_prefs.db",
            ]),
            "セッション名の中の `_status_` / `_prefs` は数えない（位置は番号の直後で固定）"
        );
    }

    /// データフォルダーが無い・読めない・形式が変わって見分けられないときは隠さない。
    #[test]
    fn mega_signed_in_when_undecidable() {
        assert!(mega_signed_in::<&str>(&[]));
        assert!(mega_signed_in(&["MEGAsync.cfg", "megasync.lock"]));
    }
}
