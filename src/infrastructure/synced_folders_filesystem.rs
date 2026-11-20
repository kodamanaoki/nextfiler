//! A read-only pseudo file system that supplies the contents of the "Cloud sync folders" section
//! (`sync://`) (#1508).
//!
//! It detects the sync roots that a sync client places as real folders (OneDrive, iCloud Drive,
//! Dropbox, etc.) and lists them as items. It is a synthetic view with no real file system, and
//! lists from the same source ([`synced_folders`]) as the tree's section-child construction. The
//! `FileItem.path` of each item is a **local real path**, so browsing below it rides directly on
//! the existing local file system (no file system of its own is needed).
//!
//! ## Detection sources
//!
//! 1. **SyncRootManager** (primary): The sync roots of the Cloud Files API are registered under
//!    `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager\<id>`. OneDrive,
//!    iCloud for Windows, etc. are listed here. The **value name of `<id>\UserSyncRoots` is the
//!    SID**, and only the value for the current user's SID is the path of their own sync root
//!    (those for other users are discarded).
//!    Nutstore (`坚果云`) needs no dedicated detector either (#2472, measured with 7.2.12). On
//!    sign-in it registers the whole cloud as `Nutstore-mirror-root!<SID>!<account>` (display name
//!    `Nutstore`, default `%USERPROFILE%\Nutstore\1`), and each folder "synced locally" one by one
//!    as `Nutstore-<name>-<identifier>!<SID>!<account>` (display name `Nutstore-<name>`, the path
//!    of the sync destination). (The measurement is a single example where the cloud-side name and
//!    the sync-destination name are both `ABC`, so which of the two `<name>` refers to is not
//!    settled. The detection does not parse this name.) On sign-out it unregisters everything, and
//!    the folder of the whole cloud disappears too. A locally synced folder remains as an ordinary
//!    folder but is not shown because it has no registration. Only the registration of the whole
//!    cloud comes back on re-sign-in. If the app is closed while still signed in, both the
//!    registrations and the folders remain (measured), so they keep being shown (the same as the
//!    other Cloud Files kinds). A locally synced folder is replaced by a shortcut (`.lnk`) on the
//!    side of the whole cloud, so within the measured range where the sync destination was placed
//!    outside the whole cloud, the contents of the two entries do not overlap.
//!    SeaDrive (Seafile's virtual drive; 2.0 and later) is also listed here, so it needs no
//!    dedicated detector either (#2473, measured with 3.0.26). The registration is per account as
//!    `seadrive!<server URL>!<account>` (the key name contains `/`), `DisplayNameResource` is the
//!    raw `SeaDrive`, not a resource reference, and the path is the per-account folder under
//!    `seadriveRoot` (`HKCU\Software\SeaDrive\Seafile Drive Client\Settings`; the parent common to
//!    all accounts). The registration is recreated at every launch, remains after exit (it keeps
//!    being listed, as with OneDrive), and disappears on account deletion (the automatic deletion
//!    on token expiry takes the same route) and on uninstall. There is no logout in 3.x, and the
//!    account's "Delete" corresponds to signing out (the registration does not come back even if
//!    the app is closed after the deletion). `seadriveRoot` and the folders remain after
//!    uninstall, so they are not used as a detection source. The display name is `SeaDrive`
//!    regardless of the account, so with several accounts the names collide, and the per-account
//!    folder name is appended like `SeaDrive (admin)` by "Telling same names apart" below (several
//!    accounts are not measured).
//!
//! 2. **Dropbox's `info.json`** (auxiliary): Some versions of Dropbox do not ride on Cloud Files,
//!    so `personal` / `business` of `info.json` are read. There are officially two places it is
//!    stored, `%LOCALAPPDATA%\Dropbox\` and `%APPDATA%\Dropbox\`, so both are read (the same path
//!    becomes one entry by merging).
//! 3. **The mirror folders of Google Drive for desktop** (auxiliary, #2467): The folders synced
//!    with My Drive in mirror mode and with `マイパソコン` ("My Computer") do not ride on Cloud
//!    Files, and the registry (`HKCU\Software\Google\DriveFS`) has no path either. The only place
//!    is the `roots` table (`title` / `last_seen_absolute_path`) of
//!    `%LOCALAPPDATA%\Google\DriveFS\root_preference_sqlite.db`, so it is opened read-only with the
//!    OS-bundled `winsqlite3.dll` (confirmed by measurement that it can be read directly even
//!    while DriveFS keeps it open in WAL mode). The streaming virtual drive (`G:`) appears on the
//!    "Drives" side. DriveFS does not register the streaming My Drive in `roots` (the root
//!    disappears when switching from mirror to streaming), and a folder under the virtual drive
//!    cannot be added to `マイパソコン` (`ファイル システムがサポートされていない`, "the file system
//!    is not supported"), so no condition to exclude streaming is needed (measured on 2026-10-10
//!    with DriveFS 132, #2546; whether an older version places a root on `G:` is not measured).
//!    A root of media that DriveFS picked up as a removable device and that the user "ignored"
//!    (`無視`) (`media.ignored = 1`; measured to be pCloud's `P:\`) is excluded.
//!    So as not to show them when the DB and the real folders remain after uninstall, the existence
//!    of the main executable `GoogleDriveFS.exe` is checked first.
//! 4. **Box Drive** (auxiliary, #2468): The legacy build of Box Drive does not ride on Cloud Files,
//!    and its sync root (default `%USERPROFILE%\Box`) is a junction to Box's virtual volume
//!    (measured, 2.54). The switch to the Cloud Files version is a staged rollout, and enterprises
//!    stay on the legacy one by default. The path is read from `sync_directory_path` of
//!    `HKCU\Software\Box\Box\preferences`, and it is not shown when `user_is_currently_logged_in`
//!    is 0. The existence of the main executable `Box.exe` is also checked first. The Cloud Files
//!    version is also listed in SyncRootManager, but the same path becomes one entry by merging.
//!    The virtual volume claims DriveType 4 (DRIVE_REMOTE), but the junction is on C:, so it passes
//!    `is_network_path` and the later existence check touches the volume. In measurement it
//!    responds in about 0.1ms while running, and when Box Drive is closed the junction itself
//!    disappears and the existence check becomes false immediately (no junction pointing at a
//!    stopped volume remains). How long it takes when the process is alive but unresponsive is not
//!    measured.
//! 5. **pCloud** (auxiliary, #2470): The pCloud Drive main is a virtual drive (`SyncDrive` of
//!    `HKCU\SOFTWARE\pCloud`, measured `P:\`) and appears on the "Drives" side, so it is out of
//!    scope. What is picked up are the pairs of the "Sync" feature (local folder ⇔ pCloud folder);
//!    the local side exists only in `syncfolder.localpath` of `%LOCALAPPDATA%\pCloud\data.db`
//!    (SQLite, WAL), and is not listed in SyncRootManager either (measured). pCloud holds the DB
//!    with an exclusive lock all the time it is running, so it is reopened and read with
//!    `immutable=1`. The pairs remain in the DB even after sign-out, so the sign-in state (`Logged`
//!    while running, the presence of `auth` in the DB after exit) is checked, and they are not
//!    shown while signed out. The existence of the main `AppPath` is also checked first.
//! 6. **MEGA Desktop App (formerly MEGAsync)** (auxiliary, #2761): It is not listed in
//!    SyncRootManager (measured with 6.7.0). For each sync / backup it registers a delegate folder
//!    in Explorer's navigation pane (the default value `MEGA` of
//!    `HKCU\…\Explorer\Desktop\NameSpace\{sync ID}`, the default value of
//!    `HKCU\Software\Classes\CLSID\{sync ID}` is the name of the sync, `DefaultIcon` is the main
//!    `MEGAsync.exe`, and `TargetFolderPath` of `Instance\InitPropertyBag` is the local path).
//!    A sync and a backup cannot be told apart by the shape of the registration, so both are shown.
//!    The registration disappears on deletion but remains on pause, exit and sign-out (measured),
//!    so while signed out they are told apart and not shown by the absence of the session cache
//!    (`megaclient_statecache16_status_*.db`) in the data folder. The existence of the main
//!    executable is also checked. If the display in the navigation pane is turned off in the
//!    settings, the registration disappears with it and nothing can be shown. The encrypted sync
//!    settings (`megaclient_syncconfig_*`) and the obfuscated `MEGAsync.cfg` are not read.
//!
//! ## Telling same names apart (#2553)
//!
//! When several rows have the same display name (case-insensitive), they cannot be told apart in
//! the tree or in the list. Telling them apart is the client's responsibility, and Explorer also
//! lines up the same names, but here, only within a group of the same name, the shortest path piece
//! that tells them apart is appended as ` (…)` ([`disambiguate_duplicate_names`]). The trailing
//! element common to every member of the group is dropped (`C:\a\Photos` / `D:\b\Photos` of
//! `pCloud - Photos` become `(a)` / `(b)`). The names of rows that do not collide are not changed.
//! The display name is not used for identity (the tree uses `VirtualPath`, and the list reload
//! restores with the path first), so the expand / selection state does not get lost even if the
//! name changes.
//!
//! ## Do not stall the UI thread
//!
//! A sync root over a network (UNC, a mapped network drive) is excluded without an existence check
//! (`Path::exists()` can block for tens of seconds on SMB). The decision is `is_network_path` (no
//! I/O). The existence check of a local path is also wrapped in `SEM_FAILCRITICALERRORS` so that no
//! dialog for an unready drive is shown.
//!
//! Read-only (`as_writable` / `as_compressible` are `None`).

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

/// The pseudo path of `sync://` itself.
pub const SYNCED_ROOT_PATH: &str = "sync://";

/// The registry key under which the sync root registrations are listed (machine-wide; users are
/// told apart by the value name of `UserSyncRoots`).
const SYNC_ROOT_MANAGER_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";

/// One detected synced folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedFolder {
    /// The display name (`OneDrive - Personal`, `iCloud Drive`, `Dropbox`, etc.).
    pub name: String,
    /// The local real path.
    pub path: PathBuf,
}

/// The reader that looks up a value of `UserSyncRoots` by value name (SID). `None` if absent.
type UserRootReader = Box<dyn Fn(&str) -> Option<String>>;

/// One registration of SyncRootManager (the registry reader and the raw display name resource).
pub(crate) struct SyncRootEntry {
    /// Looks up a value of `UserSyncRoots` by value name (SID).
    pub read_user_root: UserRootReader,
    /// The raw value of `DisplayNameResource`.
    pub display_name_resource: Option<String>,
}

/// From a sequence of registrations, selects only the sync roots of `sid` itself and makes them
/// [`SyncedFolder`]s (a pure function).
///
/// - A registration without a value for one's own SID (only for other users) is discarded.
/// - The display name is `resolve(DisplayNameResource)`, or the folder name if that is `None` or
///   empty. If neither exists, it is discarded.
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

/// Returns the current user's sync roots registered in SyncRootManager (no existence check).
fn sync_manager_roots() -> Vec<SyncedFolder> {
    let Some(sid) = current_user_sid() else {
        return Vec::new();
    };
    select_user_sync_roots(sid, sync_manager_entries(), resolve_display_name)
}

/// The paths alone of the current user's SyncRootManager roots (no existence check, #3064).
///
/// The icon lookup needs only the paths, and it runs on the UI thread too (tab and preview icons),
/// so the display names are not resolved: `SHLoadIndirectString` may load a resource of every
/// registered client.
pub(crate) fn sync_manager_root_paths() -> Vec<PathBuf> {
    let Some(sid) = current_user_sid() else {
        return Vec::new();
    };
    sync_manager_entries()
        .into_iter()
        .filter_map(|entry| (entry.read_user_root)(sid).map(PathBuf::from))
        .collect()
}

/// Every SyncRootManager registration that has `UserSyncRoots`.
fn sync_manager_entries() -> Vec<SyncRootEntry> {
    enum_subkeys(HKEY_LOCAL_MACHINE, SYNC_ROOT_MANAGER_KEY)
        .into_iter()
        .filter_map(|id| {
            let base = format!(r"{SYNC_ROOT_MANAGER_KEY}\{id}");
            // A registration without `UserSyncRoots` has no sync root.
            let roots = RegKey::open(HKEY_LOCAL_MACHINE, &format!(r"{base}\UserSyncRoots"))?;
            let display_name_resource = RegKey::open(HKEY_LOCAL_MACHINE, &base)
                .and_then(|k| k.read_string("DisplayNameResource"));
            Some(SyncRootEntry {
                read_user_root: Box::new(move |name| roots.read_string(name)),
                display_name_resource,
            })
        })
        .collect()
}

/// Resolves `DisplayNameResource` to a display name. The `@dll,-id` form is looked up with
/// `SHLoadIndirectString`, and a failure or an empty result is `None` (the caller falls back to the
/// folder name).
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
    // SAFETY: `src` is valid NUL-terminated UTF-16. `buf` is a valid write target, borrowed only
    // for this call.
    unsafe { SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut buf, None) }.ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Interprets Dropbox's `info.json`. It picks up only the `path` (a non-empty string) of
/// `personal` / `business`. Broken JSON, a wrong type and an empty path are silently ignored (it is
/// an external file, so it does not panic).
pub(crate) fn parse_dropbox_info(json: &str) -> Vec<SyncedFolder> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    // These are brand names, so they are not i18n'd.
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

/// The candidate locations of Dropbox's `info.json` (in reading order). According to Dropbox's
/// official description, the storage place on Windows is one of two,
/// `%LOCALAPPDATA%\Dropbox\info.json` and `%APPDATA%\Dropbox\info.json`, and reading only one
/// misses the synced folder in an environment that puts it in the other.
fn dropbox_info_candidates(local_app_data: Option<&Path>, app_data: Option<&Path>) -> Vec<PathBuf> {
    [local_app_data, app_data]
        .into_iter()
        .flatten()
        .map(|base| base.join("Dropbox").join("info.json"))
        .collect()
}

/// Reads the Dropbox roots from Dropbox's `info.json` (both storage places). Empty if absent.
/// When both exist and point at the same path, [`merge_synced_folders`] merges them into one.
fn dropbox_roots() -> Vec<SyncedFolder> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
    dropbox_info_candidates(local.as_deref(), roaming.as_deref())
        .into_iter()
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .flat_map(|s| parse_dropbox_info(&s))
        .collect()
}

/// A thin wrapper that only reads the OS-bundled `winsqlite3.dll` (Windows 10 and later) (#2467).
/// To avoid adding a dependency crate and a C build, only the functions in use are resolved at run
/// time. It is not a static import (raw-dylib) so that, in an environment where the DLL cannot be
/// loaded, the whole app does not fail to start because of one auxiliary detection source. If it
/// cannot be loaded, the whole detection source degrades to empty.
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

    /// Makes an absolute path that starts with a drive letter into a `file:///C:/…?immutable=1` URI
    /// (a pure function). The separator becomes `/`, and bytes (UTF-8) other than alphanumerics and
    /// `-._~/:` become `%XX` (writing `#` `?` `%` as they are would be interpreted as URI
    /// delimiters and open a different file). A UNC or relative path is `None`.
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

    /// The table of resolved functions.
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

    /// Loads only System32's `winsqlite3.dll` (a DLL of the same name in the app's directory is not
    /// picked up), and is `Some` only when all the functions could be resolved. The DLL is not
    /// released until the process exits.
    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: A constant DLL name is loaded from System32 only.
            let module =
                unsafe { LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                    .ok()?;
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    // SAFETY: `module` is loaded and never released. The name is a NUL-terminated
                    // constant.
                    let f =
                        unsafe { GetProcAddress(module, PCSTR(concat!($name, "\0").as_ptr())) }?;
                    // SAFETY: A conversion to the signature exactly as in the C declaration of the
                    // public SQLite API (the calling convention is the same as C on x64 / ARM64).
                    // A transmute between function pointers of the same size.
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

    /// An open connection. It is closed on drop (even if opening fails, the allocated handle has to
    /// be closed).
    pub(super) struct Db {
        api: &'static Api,
        raw: *mut c_void,
    }

    impl Drop for Db {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                // SAFETY: `self.raw` is the handle returned by `sqlite3_open_v2`, and it is closed
                // only once, here.
                unsafe { (self.api.close)(self.raw) };
            }
        }
    }

    /// A prepared statement. It is cleaned up on drop.
    struct Stmt {
        api: &'static Api,
        raw: *mut c_void,
    }

    impl Drop for Stmt {
        fn drop(&mut self) {
            // SAFETY: `self.raw` is the statement returned by `sqlite3_prepare_v2` (NULL is also
            // allowed), and it is released only once.
            unsafe { (self.api.finalize)(self.raw) };
        }
    }

    impl Db {
        /// Opens with `flags`. `busy_ms` is the upper limit of waiting while another connection is
        /// writing. `None` if the DLL cannot be loaded.
        pub(super) fn open(path: &Path, flags: c_int, busy_ms: c_int) -> Option<Self> {
            Self::open_name(&CString::new(path.to_str()?).ok()?, flags, busy_ms)
        }

        /// Opens read-only without looking at the lock or the WAL (`immutable=1`). It is the last
        /// resort for reading a DB that another process holds with an exclusive lock, and recent
        /// changes that exist only in the WAL are not visible.
        pub(super) fn open_immutable(path: &Path) -> Option<Self> {
            let uri = CString::new(immutable_uri(path)?).ok()?;
            Self::open_name(&uri, SQLITE_OPEN_READONLY | SQLITE_OPEN_URI, 0)
        }

        fn open_name(name: &CStr, flags: c_int, busy_ms: c_int) -> Option<Self> {
            let api = api()?;
            let mut raw = std::ptr::null_mut();
            // SAFETY: `name` is NUL-terminated UTF-8. `raw` is valid as a write target.
            let rc = unsafe { (api.open_v2)(name.as_ptr(), &mut raw, flags, std::ptr::null()) };
            let db = Db { api, raw };
            if rc != SQLITE_OK || raw.is_null() {
                return None;
            }
            // SAFETY: `db.raw` is a valid handle that was opened.
            unsafe { (api.busy_timeout)(db.raw, busy_ms) };
            Some(db)
        }

        fn prepare(&self, sql: &str) -> Option<Stmt> {
            let sql = CString::new(sql).ok()?;
            let mut raw = std::ptr::null_mut();
            // SAFETY: `self.raw` is a valid connection, and `sql` is NUL-terminated (`n_byte =
            // -1`).
            let rc = unsafe {
                (self.api.prepare_v2)(self.raw, sql.as_ptr(), -1, &mut raw, std::ptr::null_mut())
            };
            let stmt = Stmt { api: self.api, raw };
            (rc == SQLITE_OK && !raw.is_null()).then_some(stmt)
        }

        /// Runs `sql` and returns the first `cols` columns of each row as strings (NULL is an empty
        /// string). If it fails anywhere along the way, `None` (a partial result is not returned).
        pub(super) fn query_text_rows(&self, sql: &str, cols: usize) -> Option<Vec<Vec<String>>> {
            let stmt = self.prepare(sql)?;
            let mut rows = Vec::new();
            loop {
                // SAFETY: `stmt.raw` is a valid prepared statement.
                match unsafe { (self.api.step)(stmt.raw) } {
                    SQLITE_ROW => {
                        let row = (0..cols as c_int)
                            .map(|i| {
                                // SAFETY: Right after a row was obtained. The region `column_text`
                                // points to is valid until the next step, and the length is
                                // returned by the `column_bytes` that follows (the convention is to
                                // call text first).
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

        /// Runs one statement, discarding the result (for building a DB in tests).
        #[cfg(test)]
        pub(super) fn exec(&self, sql: &str) -> bool {
            let Some(stmt) = self.prepare(sql) else {
                return false;
            };
            loop {
                // SAFETY: `stmt.raw` is a valid prepared statement.
                match unsafe { (self.api.step)(stmt.raw) } {
                    SQLITE_ROW => {}
                    SQLITE_DONE => return true,
                    _ => return false,
                }
            }
        }
    }
}

/// The SQL that reads from `roots` in the DB of Google Drive for desktop (the columns are `title`,
/// `last_seen_absolute_path`). A root at a location that DriveFS picked up as a removable device
/// and that the user "ignored" (`media.ignored = 1`; measured to be pCloud's `P:\`) is not a sync
/// destination, so it is excluded. A root with no corresponding row in `media` is kept. A DB
/// without the column (a different shape) becomes empty, the same as when there is no table (if it
/// were reread with SQL that drops the exclusion condition, an ignored media would appear even on a
/// BUSY during a write).
///
/// It does not filter by `media.fs_type` (#2546). The value is a copy of the file system name the
/// OS returns (NTFS = 4, FAT / FAT32 / exFAT = 2, DriveFS = 10), and the streaming virtual drive
/// `G:` is 10 only right after launch, and during the same launch the OS side's FAT32 is read and
/// overwrites it to 2 (measured, 2026-10-10). Filtering with `<> 10` would make the result wobble
/// depending on whether it is right after launch, and DriveFS does not place a root on that virtual
/// drive (module doc), so there is nothing to exclude anyway.
const GOOGLE_DRIVE_ROOTS_SQL: &str = "SELECT r.title, r.last_seen_absolute_path FROM roots r \
     LEFT JOIN media m ON m.media_id = r.media_id \
     WHERE COALESCE(m.ignored, 0) = 0";

/// It is called on the UI thread, so waiting during a DriveFS write goes only up to this much.
const GOOGLE_DRIVE_BUSY_MS: i32 = 200;

/// Strips the surrounding whitespace and the `\\?\` prefix from a path read from an external
/// setting (`\\?\UNC\srv\x` becomes `\\srv\x`; a path over a network is excluded later).
fn strip_extended_prefix(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        raw.strip_prefix(r"\\?\").unwrap_or(raw).to_string()
    }
}

/// Makes the `roots` rows `(title, last_seen_absolute_path)` into [`SyncedFolder`]s (a pure
/// function).
///
/// - The `\\?\` prefix of the path is stripped (`\\?\UNC\srv\x` becomes `\\srv\x`; a path over a
///   network is excluded later).
/// - An empty path is discarded. The display name is `Google Drive - <title>`, or the folder name
///   if the title is empty.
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
            // This is a brand name, so it is not i18n'd (the same form as `OneDrive - Personal`).
            Some(SyncedFolder {
                name: format!("Google Drive - {label}"),
                path,
            })
        })
        .collect()
}

/// Whether the main part of Google Drive for desktop is present. The main executable is placed at
/// `<root>\Google\Drive File Stream\<version>\GoogleDriveFS.exe` (measured), so only one level of
/// version folders is looked at.
fn google_drive_installed(program_files: &[PathBuf]) -> bool {
    program_files.iter().any(|root| {
        std::fs::read_dir(root.join("Google").join("Drive File Stream"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.path().join("GoogleDriveFS.exe").is_file())
    })
}

/// Reads the `roots` rows from the SQLite DB. Cannot open, broken, no table, etc. are all empty.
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

/// Returns the mirror folders of Google Drive for desktop (no existence check). Empty if it is not
/// installed.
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

/// Box Drive's settings (per user). It has `sync_directory_path` / `user_is_currently_logged_in`
/// (measured).
const BOX_PREFERENCES_KEY: &str = r"Software\Box\Box\preferences";
/// Box Drive's installation information (machine-wide). It has `InstallPath` (measured).
const BOX_INSTALL_KEY: &str = r"SOFTWARE\Box\Box";

/// Makes a synced folder from Box Drive's setting values (a pure function).
///
/// - `None` if the main executable is missing (only the settings remained after uninstall), if
///   explicitly signed out (`logged_in == Some(0)`), or if the path is absent or empty. When the
///   sign-in state value itself is absent, it is shown (whether the value exists can change by
///   version).
/// - The `\\?\` prefix of the path is stripped. The display name is a brand name, so it is not
///   i18n'd.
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

/// Whether the main part of Box Drive is present. `InstallPath\Box.exe`, or if absent,
/// `<Program Files>\Box\Box\Box.exe`.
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

/// Returns Box Drive's sync root (no existence check). Empty if not installed or not signed in.
///
/// The path is read from the registry, not from `sync_root_folder.txt`. The txt is single-byte
/// characters with neither a BOM nor a newline, so the character encoding of a non-ASCII path
/// cannot be determined (REG_SZ is UTF-16).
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

/// pCloud Drive's settings (per user). It has `AppPath` / `Logged` / `SyncDrive` (measured, all
/// REG_SZ).
const PCLOUD_KEY: &str = r"SOFTWARE\pCloud";

/// The SQL that reads the local side of the sync pairs from pCloud's DB (the measured `syncfolder`
/// table; it outputs `synctype` 1 to 3, one-way and two-way, without telling them apart).
const PCLOUD_SYNC_SQL: &str = "SELECT localpath FROM syncfolder";

/// The SQL that looks only at the presence of the authentication saved while signed in (the value
/// itself is not read). In measurement, if the app is closed while still signed in, `auth` remains
/// in `setting`, and it disappears on sign-out.
const PCLOUD_AUTH_SQL: &str = "SELECT 1 FROM setting WHERE id = 'auth' AND value <> ''";

/// Whether pCloud is signed in (or was closed while still signed in) (a pure function).
///
/// `Logged` (REG_SZ) has meaning only while running (measured: signed in `"True"`, signed out
/// `"False"`), and after exit it is an empty string whichever state it exited from. In that case it
/// is decided by whether the authentication remains in the DB (`has_auth` is called only when
/// needed). The DB is not looked at while running because a read through the exclusive lock does
/// not see the WAL. The sync pairs remain in the DB even after sign-out, so without this decision
/// they would keep being shown.
pub(crate) fn pcloud_signed_in(logged: Option<&str>, has_auth: impl FnOnce() -> bool) -> bool {
    match logged.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("true") => true,
        Some(v) if v.eq_ignore_ascii_case("false") => false,
        _ => has_auth(),
    }
}

/// Makes synced folders from the local side of pCloud's sync pairs (a pure function).
///
/// The `\\?\` prefix of the path is stripped and an empty one is discarded. The display name is
/// `pCloud - <folder name>` (a brand name, so it is not i18n'd). If there is no folder name, such
/// as directly under a drive, it is the path itself.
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

/// Runs `sql` on pCloud's DB and returns the first `cols` columns of each row. `None` if it cannot
/// be opened, is broken, has no table, etc.
///
/// pCloud holds the DB with an exclusive lock while running (also while signed out), and even a
/// read-only open gives `database is locked` (measured). Waiting does not clear it, so it gives up
/// without waiting and reopens with `immutable=1`, which ignores the lock. That does not read the
/// WAL, so a pair is not visible between its being added and pCloud's checkpoint (it is always
/// checkpointed on exit). Also, because no lock is taken, reading while pCloud is writing back to
/// the main file in a checkpoint can, that time, see a broken DB and give empty (it recovers on the
/// next listing; mixed values are dropped by the later existence check).
fn query_pcloud_db(db: &Path, sql: &str, cols: usize) -> Option<Vec<Vec<String>>> {
    let query = |db: winsqlite::Db| db.query_text_rows(sql, cols);
    winsqlite::Db::open(db, winsqlite::SQLITE_OPEN_READONLY, 0)
        .and_then(query)
        .or_else(|| winsqlite::Db::open_immutable(db).and_then(query))
}

/// Reads the local side of the sync pairs from pCloud's DB. Empty if it cannot be read.
fn read_pcloud_rows(db: &Path) -> Vec<String> {
    query_pcloud_db(db, PCLOUD_SYNC_SQL, 1)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|mut r| r.pop())
        .collect()
}

/// Whether the authentication is saved in pCloud's DB. False if it cannot be read.
fn pcloud_db_has_auth(db: &Path) -> bool {
    query_pcloud_db(db, PCLOUD_AUTH_SQL, 1).is_some_and(|rows| !rows.is_empty())
}

/// Returns pCloud's synced folders (no existence check). Empty if not installed or signed out.
///
/// `SyncDrive` (measured `P:\`) is a virtual drive and appears on the "Drives" side, so it is not
/// used. If the main `AppPath` is absent (only the settings and the DB remained after uninstall),
/// they are not shown.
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

/// The registrations of Explorer's navigation pane (per user). The subkey name is the CLSID.
const NAV_PANE_NAMESPACE_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";
/// The NameSpace default value that MEGA uses as the mark of its registration (MEGA itself also
/// looks for its own registration by this value).
const MEGA_NAMESPACE_TAG: &str = "MEGA";
/// The file name of MEGA's main executable (still the old name even in the renamed MEGA Desktop
/// App; measured 6.7.0).
const MEGA_EXE_NAME: &str = "MEGAsync.exe";

/// The raw values of one MEGA navigation pane registration.
#[derive(Debug, Clone, Default)]
pub(crate) struct MegaPaneEntry {
    /// The default value of `NameSpace\{CLSID}` (`MEGA` for MEGA).
    pub ns_default: Option<String>,
    /// The default value of `CLSID\{CLSID}` (MEGA writes the name of the sync).
    pub sync_name: Option<String>,
    /// The default value of `CLSID\{CLSID}\DefaultIcon` (MEGA writes the path of the main
    /// executable).
    pub icon: Option<String>,
    /// `TargetFolderPath` of `CLSID\{CLSID}\Instance\InitPropertyBag`.
    pub target: Option<String>,
}

/// Makes synced folders from MEGA's navigation pane registrations (a pure function).
///
/// - Only a registration whose NameSpace default value is `MEGA`, whose icon points at
///   `MEGAsync.exe`, and whose file exists (`exe_exists`) is picked up. Other apps' delegate
///   folders, and leftovers after the main executable is gone, are not shown.
/// - The `\\?\` prefix of the path is stripped and an empty one is discarded.
/// - The display name is `MEGA` if the sync's name is `MEGA` (case-insensitive), otherwise
///   `MEGA - <name>` (a brand name, so it is not i18n'd). If there is no name, the folder name; if
///   there is not even that, the path itself.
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

/// Extracts the file path from the value of `DefaultIcon` (including a form with quotes and an icon
/// number such as `"C:\…\a.exe",0`) (a pure function). Measured 6.7.0 is a plain path, but the
/// notation can change by version.
fn icon_file_path(raw: &str) -> PathBuf {
    let s = raw.trim();
    let s = match s.rsplit_once(',') {
        Some((head, index)) if index.trim().trim_start_matches('-').parse::<u32>().is_ok() => head,
        _ => s,
    };
    PathBuf::from(s.trim().trim_matches('"'))
}

/// Whether MEGA is signed in (or was closed while still signed in) (a pure function). `names` are
/// the file names in the data folder (`%LOCALAPPDATA%\Mega Limited\MEGAsync`).
///
/// In measurement (6.7.0), the session cache `megaclient_statecache16_status_<session>.db` exists
/// while signed in and after exit while still signed in, and disappears on sign-out (it comes back
/// under a different session name when signing in again). `megaclient_statecache16_prefs.db`
/// remains in every state. So, if `status_` exists it is true; if it is absent but `prefs` exists
/// it is false; if neither exists (not yet launched, or a format change prevents telling), it falls
/// to true. `16` is the number of the DB format, so it is not fixed (the position is fixed by
/// looking at the separator right after the number).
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

/// Returns MEGA's synced folders (no existence check). Empty if not installed or signed out.
///
/// For each sync / backup, MEGA creates a navigation pane registration whose CLSID is the sync ID,
/// and removes it when the sync is deleted (if the display in the pane is turned off in the
/// settings, there is no registration and nothing can be shown). It is not removed on pause, exit
/// or sign-out, so while signed out they are dropped with [`mega_signed_in`].
fn mega_roots() -> Vec<SyncedFolder> {
    let read = |sub: &str, name: &str| {
        RegKey::open(HKEY_CURRENT_USER, sub).and_then(|k| k.read_string(name))
    };
    // NameSpace also lists other apps' registrations, so the CLSID side is opened only for a
    // registration whose mark is `MEGA`. `DefaultIcon` / `TargetFolderPath` can be REG_EXPAND_SZ,
    // so they are expanded before being passed on.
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

/// The key for duplicate detection (without the trailing separator, case-insensitive).
fn path_key(p: &Path) -> String {
    p.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase()
}

/// Merges two detection sources. The same path (trailing separator and case ignored) becomes one
/// entry, with `primary` taking priority. The result is ordered stably by display name
/// (case-insensitive), and by path for the same name.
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

/// The elements of a path (the prefix `C:` and ordinary names; the root separator is excluded).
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

/// Finds the suffixes to append to a same-name group (2 or more entries). The trailing elements
/// common to every member of the group are dropped (one element is kept per row), and the smallest
/// k is used for which the remaining last k elements differ from each other within the group and
/// satisfy `accept` (whether the appended name collides with the name of a row outside the group).
/// If it still cannot be decided, the full path is used (differences that disappear when split into
/// elements — such as the presence of `.` — also remain).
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

/// Appends the shortest path piece that tells them apart, as ` (…)`, only to rows with the same
/// display name (case-insensitive) (#2553). Rows that do not collide are not changed. A length
/// whose appended name collides with another row's original name (a synced folder named
/// `pCloud - Photos (a)`, for instance) or with a name appended in another group processed earlier
/// is not used, and it is extended further (groups are processed in name order, so the result does
/// not depend on the input order). The result is reordered by display name (case-insensitive) and
/// then by path.
pub(crate) fn disambiguate_duplicate_names(mut folders: Vec<SyncedFolder>) -> Vec<SyncedFolder> {
    let mut groups: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (i, f) in folders.iter().enumerate() {
        groups.entry(f.name.to_lowercase()).or_default().push(i);
    }
    // The names in use (case-insensitive). All the original names and the names already appended
    // are accumulated.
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

/// Whether it is in a form that may proceed to the existence check (a pure function). A relative
/// path and a path over a network are false.
fn is_eligible_local_path(p: &Path, is_network: impl Fn(&Path) -> bool) -> bool {
    p.is_absolute() && !is_network(p)
}

/// Whether it is a directory that exists at a local absolute path. A path over a network (UNC,
/// network drive) is false without checking (the UI thread would stall on SMB).
fn is_local_existing_dir(p: &Path) -> bool {
    is_eligible_local_path(p, is_network_path) && with_fail_critical_errors(|| p.is_dir())
}

/// Returns the detected synced folders in display-name order. Empty if there are none. Only local
/// directories that exist. Telling same names apart is done after existence is confirmed (so that
/// the one remaining entry does not get a suffix because of a counterpart that does not exist).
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

/// Builds the items directly under the "Synced folders" section (`sync://`) (#1508).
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
            assert!(parse_dropbox_info(json).is_empty(), "input: {json:?}");
        }
    }

    /// Both of the two official storage places are included as candidates (an environment with only
    /// the APPDATA side is not missed).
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

    /// Rows that do not collide change neither name nor order (the display of OneDrive, Box, etc.
    /// stays as before).
    #[test]
    fn disambiguate_leaves_unique_names_untouched() {
        let input = vec![
            folder("Box", r"C:\Users\a\Box"),
            folder("Dropbox", r"C:\Users\a\Dropbox"),
            folder("OneDrive - Personal", r"C:\Users\a\OneDrive"),
        ];
        assert_eq!(disambiguate_duplicate_names(input.clone()), input);
    }

    /// SeaDrive with several accounts: the display name is the fixed `SeaDrive`, and the tail is
    /// the per-account folder.
    #[test]
    fn disambiguate_uses_last_component_for_seadrive_accounts() {
        let out = disambiguate_duplicate_names(vec![
            folder("SeaDrive", r"C:\Users\a\seadrive_root\admin"),
            folder("SeaDrive", r"C:\Users\a\seadrive_root\alice"),
        ]);
        assert_eq!(names(&out), ["SeaDrive (admin)", "SeaDrive (alice)"]);
    }

    /// The tail common to every member of the group (here `Photos`) cannot be used to tell them
    /// apart, so it is dropped and they are told apart by its parent.
    #[test]
    fn disambiguate_skips_common_tail() {
        let out = disambiguate_duplicate_names(vec![
            folder("pCloud - Photos", r"C:\a\Photos"),
            folder("pCloud - Photos", r"D:\b\Photos"),
        ]);
        assert_eq!(names(&out), ["pCloud - Photos (a)", "pCloud - Photos (b)"]);
        // If there is nothing but the tail, they are told apart by the drive.
        let out = disambiguate_duplicate_names(vec![folder("X", r"C:\x"), folder("X", r"D:\x")]);
        assert_eq!(names(&out), ["X (C:)", "X (D:)"]);
    }

    /// With 3 entries whose last 1 element and last 2 elements partly overlap, it is extended to a
    /// length at which everyone can be told apart.
    #[test]
    fn disambiguate_extends_until_distinct_for_three() {
        let out = disambiguate_duplicate_names(vec![
            folder("S", r"C:\u\x\a"),
            folder("S", r"C:\v\x\a"),
            folder("S", r"C:\w\y\b"),
        ]);
        assert_eq!(names(&out), [r"S (u\x\a)", r"S (v\x\a)", r"S (w\y\b)"]);
    }

    /// Same-name detection and telling apart are case-insensitive (matching the sort key).
    #[test]
    fn disambiguate_groups_case_insensitively() {
        let out = disambiguate_duplicate_names(vec![
            folder("seadrive", r"C:\r\Admin"),
            folder("SeaDrive", r"C:\r\admin2"),
        ]);
        assert_eq!(names(&out), ["seadrive (Admin)", "SeaDrive (admin2)"]);
        // Tails that differ only in case do not tell them apart, so it goes back one more level.
        let out =
            disambiguate_duplicate_names(vec![folder("S", r"C:\p\Acc"), folder("S", r"D:\q\acc")]);
        assert_eq!(names(&out), ["S (p)", "S (q)"]);
    }

    /// A length whose appended name collides with another row's original name is not used, and it
    /// is extended to a length that does not collide (lining up while colliding would bring back
    /// the symptom of #2553).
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

    /// Names appended in separate same-name groups must not collide with each other either (an
    /// example pointed out in the PR review). The `pCloud - Photos` group could choose `(a) (b)` /
    /// `(x)`, and the `pCloud - Photos (a)` group `(b)` / `(c)`, as the shortest, but then
    /// `pCloud - Photos (a) (b)` would become 2 rows.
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
                "duplicate display names: {:?}",
                names(&out)
            );
        }
        // The result is the same regardless of the input order.
        let mut reversed = input;
        reversed.reverse();
        assert_eq!(disambiguate_duplicate_names(reversed), out);
    }

    /// A pair that becomes the same when split into elements (a `.` in the middle disappears from
    /// the elements) is told apart by the full path.
    #[test]
    fn disambiguate_falls_back_to_full_path() {
        let out =
            disambiguate_duplicate_names(vec![folder("S", r"C:\a\.\b"), folder("S", r"C:\a\b")]);
        assert_eq!(names(&out), [r"S (C:\a\.\b)", r"S (C:\a\b)"]);
    }

    /// Even after appending, they line up in the order of display name (case-insensitive) and then
    /// path (the tree attaches them in this order without sorting by name).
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

    /// The enumeration of the real registry must satisfy the invariants. The count is
    /// environment-dependent, so it is not asserted.
    #[test]
    fn enumerated_synced_folders_are_well_formed() {
        let all = synced_folders();
        let mut seen = std::collections::HashSet::new();
        for f in &all {
            assert!(
                seen.insert(f.name.to_lowercase()),
                "duplicate display name: {}",
                f.name
            );
        }
        for f in all {
            assert!(!f.name.is_empty(), "name is empty");
            assert!(
                f.path.is_absolute(),
                "not an absolute path: {}",
                f.path.display()
            );
            assert!(
                !f.path.to_string_lossy().starts_with(r"\\"),
                "UNC is excluded: {}",
                f.path.display()
            );
            assert!(f.path.is_dir(), "not a directory: {}", f.path.display());
        }
    }

    const ME: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";

    /// A registration whose `UserSyncRoots` has only one `(value name = SID, path)`.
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
        // Pairs of the result of resolve (`None` is a resolution failure, `Some("")` is empty) and
        // DisplayNameResource.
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

    /// A `DisplayNameResource` that does not start with `@` is the display name itself, not a
    /// resource reference (SeaDrive writes `SeaDrive` raw; measured in #2473). Surrounding
    /// whitespace is dropped, and whitespace only gives `None` (the caller's
    /// `select_user_sync_roots` sends it to the folder name; that is guarded by
    /// `select_falls_back_to_folder_name`).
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

    /// In addition to the measured (2026-10-06) shape of `roots`, the form with `\\?\` that Files
    /// reports is also accepted.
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

    /// Even while DriveFS keeps the DB open in WAL mode (the measured situation), it can be read
    /// directly in read-only mode.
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
            // Only the columns in use, taken from the measured (2026-10-06) DriveFS schema.
            "CREATE TABLE media (media_id TEXT PRIMARY KEY, last_mount_point TEXT NOT NULL, \
             fs_type INTEGER NOT NULL, ignored BOOL NOT NULL)",
            "CREATE TABLE roots (root_id INTEGER PRIMARY KEY, media_id TEXT NOT NULL, \
             title TEXT NOT NULL, last_seen_absolute_path TEXT NOT NULL)",
            // The measured (2026-10-10) shape. The streaming virtual drive `G:` adds a media row at
            // every launch, and fs_type is a mix of the 10 right after launch and the 2 that the
            // OS's FAT32 overwrote afterwards. In measurement no root is listed on either, but the
            // root of `stream-new` is placed as an assertion that "the SQL does not look at
            // fs_type" (it fails if `<> 10` is put back; #2546). `usb` is an exFAT USB backed up
            // with `マイパソコン` (fs_type 2, ignored 0), and it fails if restricted to 4. `ignored`: In
            // measurement (2026-10-09), pCloud's `P:\` was registered with fs_type 2 and ignored 1.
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
            "it is not in WAL mode"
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
            "while the writer is open"
        );
        // It can be read even after DriveFS exits (with `-wal` / `-shm` cleaned up).
        drop(writer);
        assert!(!dir.path().join("root_preference_sqlite.db-wal").exists());
        assert_eq!(read_google_drive_rows(&db), expected, "after writer closed");
    }

    /// A DB whose `media` has no `ignored` column (a different shape) becomes empty, without being
    /// reread with the exclusion condition dropped. If it were reread, the root of an ignored media
    /// would appear even on a BUSY during a write that returns the same failure (`None`).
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
        // A DB without the table (a different shape) is also empty.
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

    /// The main executable is under a version folder. If only the folder remains (after
    /// uninstall), it is not installed.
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
            "an exe outside the version folder is not counted"
        );
        std::fs::write(ver.join("GoogleDriveFS.exe"), b"").unwrap();
        assert!(google_drive_installed(&roots));
        assert!(!google_drive_installed(&[]));
    }

    /// The measured shape (Box Drive 2.54, signed in).
    #[test]
    fn box_drive_folder_reads_path_when_installed_and_logged_in() {
        assert_eq!(
            box_drive_folder(Some(r"C:\Users\a\Box".into()), Some(1), true),
            Some(folder("Box", r"C:\Users\a\Box"))
        );
        assert_eq!(
            box_drive_folder(Some(r" D:\Box ".into()), None, true),
            Some(folder("Box", r"D:\Box")),
            "shown even on a version without the sign-in state value"
        );
    }

    /// Not shown when only the settings remained after uninstall, when signed out, or when there is
    /// no path.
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
            "UNC goes back to UNC, not a relative path (the form the network check rejects)"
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

    /// When it switches to the Cloud Files version and is also listed in SyncRootManager, it is not
    /// shown twice.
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

    /// The measured (2026-10-09) `Logged`: while running, signed in is `"True"` and signed out is
    /// `"False"`, and the DB is not looked at (a read through the exclusive lock does not see the
    /// WAL).
    #[test]
    fn pcloud_signed_in_trusts_logged_while_running() {
        let must_not_read = || panic!("the DB was read while running");
        assert!(pcloud_signed_in(Some("True"), must_not_read));
        assert!(!pcloud_signed_in(Some("False"), must_not_read));
        assert!(!pcloud_signed_in(Some(" false "), must_not_read));
    }

    /// After exit, `Logged` is `""` whether it exited while signed in or after signing out
    /// (measured). In that case it is decided by whether the authentication remains in the DB. A
    /// version without the value is treated the same way.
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

    /// Writing `#` `?` `%` as they are makes them URI delimiters and opens a different file (or
    /// fails to open).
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

    /// The shape while pCloud is running (measured): even when the writer keeps holding the DB with
    /// an exclusive lock and WAL, it can be read without waiting. The location includes special
    /// characters, to also confirm that the URI construction actually opens the same file (`?`
    /// cannot be used in a Windows file name, so its encoding is checked only by the pure function
    /// test).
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
                // The measured (2026-10-09) pCloud schema (foreign keys excluded).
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
        assert_eq!(read_pcloud_rows(&db), expected, "when there is no writer");

        let writer = winsqlite::Db::open(&db, flags, 1000).unwrap();
        assert!(writer.exec("PRAGMA locking_mode=EXCLUSIVE"));
        assert!(writer.exec("UPDATE syncfolder SET flags = 1"));
        let normal = winsqlite::Db::open(&db, winsqlite::SQLITE_OPEN_READONLY, 0)
            .and_then(|d| d.query_text_rows(PCLOUD_SYNC_SQL, 1));
        assert_eq!(
            normal, None,
            "the exclusive lock is not in effect (the premise broke)"
        );

        // The upper limit is a value that can catch a regression that reuses the existing wait
        // (`GOOGLE_DRIVE_BUSY_MS` = 200ms). An implementation that does not wait returns in a few
        // ms.
        let started = std::time::Instant::now();
        assert_eq!(read_pcloud_rows(&db), expected, "under the exclusive lock");
        assert!(pcloud_db_has_auth(&db), "under the exclusive lock");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(150),
            "it is waiting for the lock: {:?}",
            started.elapsed()
        );
    }

    /// A DB whose `auth` vanished on sign-out (measured; `userid` etc. remain), an empty `auth`,
    /// and a DB without the table are false.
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

    /// The measured shape (MEGA Desktop App 6.7.0, the default sync `MEGA`).
    fn mega_entry(name: Option<&str>, target: &str) -> MegaPaneEntry {
        MegaPaneEntry {
            ns_default: Some("MEGA".into()),
            sync_name: name.map(Into::into),
            icon: Some(MEGA_EXE.into()),
            target: Some(target.into()),
        }
    }

    /// Picks up the registration of every sync pair, making the default `MEGA` into `MEGA` and the
    /// others into `MEGA - <name>`.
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

    /// Other apps' delegate folders, leftovers after the main executable is gone, and broken
    /// registrations are not shown.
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
            "not shown if the main executable is absent (a leftover after uninstall)"
        );
        let mut seen = Vec::new();
        mega_folders(vec![ok()], |p| {
            seen.push(p.to_path_buf());
            true
        });
        assert_eq!(
            seen,
            vec![PathBuf::from(MEGA_EXE)],
            "what is checked is the main executable of the icon"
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
            "directly under a drive it is the path itself"
        );
        assert_eq!(
            mega_folders(vec![mega_entry(Some("mega"), r"D:\m")], |_| true),
            vec![folder("MEGA", r"D:\m")],
            "the default-name check is case-insensitive"
        );
    }

    /// The main executable is found even when `DefaultIcon` is written with quotes and an icon
    /// number (the notation can change by version).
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

    /// The measured (6.7.0) shape while signed in and when closed while still signed in.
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
            "independent of the format number and case"
        );
    }

    /// The measured shape after sign-out (both while running and after exit). The sync state DB
    /// remains but there is no `status_`.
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
            "a WAL alone is not counted"
        );
        assert!(
            !mega_signed_in(&[
                "megaclient_statecache16_prefs.db",
                "megaclient_statecache16_ab_status_cd.db",
                "megaclient_statecache16_x_prefs.db",
            ]),
            "`_status_` / `_prefs` inside a session name are not counted (position fixed after the number)"
        );
    }

    /// It is not hidden when the data folder is absent, cannot be read, or cannot be told because
    /// the format changed.
    #[test]
    fn mega_signed_in_when_undecidable() {
        assert!(mega_signed_in::<&str>(&[]));
        assert!(mega_signed_in(&["MEGAsync.cfg", "megasync.lock"]));
    }
}
