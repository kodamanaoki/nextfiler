//! Asks the Restart Manager "who is holding the file" when a deletion or overwrite fails (#1348).
//!
//! The Restart Manager answers only per **file**. Even if a folder is passed, it cannot return "the
//! processes that have this folder as their current directory" (because RM itself does not hold
//! that). What is handled here is always an individual file path, and the caller (the job layer)
//! chooses which path to query. Even when the query fails, an empty list is always returned — if
//! this list is empty, the wording shown to the user simply goes back to the usual generic wording
//! such as "might be in use", and the feature does not break, so there is no need to propagate the
//! error outward here.

use crate::domain::file_system::LockHolder;
use crate::infrastructure::network_path::is_network_path;
use crate::infrastructure::win32_path;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_MORE_DATA, ERROR_SHARING_VIOLATION,
};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};
use windows::core::PCWSTR;

/// The number of retries before giving up when the required size keeps changing within one
/// `RmGetList` call.
///
/// Normally it ends in 2 calls: "query with 0 entries to get the required count -> allocate that
/// many and fetch". `ERROR_MORE_DATA` continuing on the third call and later happens only in an
/// abnormal case such as another process registering with the RM session at that very moment, and
/// there is no reason to persist forever here.
const MAX_RM_GET_LIST_ATTEMPTS: usize = 3;

/// The list of processes holding `path`. Empty if it cannot be queried or the query failed.
///
/// # Why network paths are not queried
///
/// The Restart Manager is a mechanism for enumerating local running processes, and it does not
/// answer who has a file open on the network share side (that is the server's business and outside
/// the jurisdiction of this machine's RM). Even so, if the path is passed to `RmRegisterResources`,
/// it can block waiting for a response depending on the reachability of the share — we would step
/// again on the same mine as `Path::exists()` stopping for tens of seconds on SMB
/// (`project_ui_thread_stall.md`), this time via the Restart Manager. It is rejected first by
/// [`is_lookup_target`], and **no existence-check I/O is done at all**.
pub fn locking_processes(path: &Path) -> Vec<LockHolder> {
    if !is_lookup_target(path) {
        return Vec::new();
    }
    match locking_processes_uncached(path) {
        Ok(holders) => holders,
        Err(reason) => {
            log::debug!("The query to the Restart Manager failed ({path:?}): {reason}");
            Vec::new()
        }
    }
}

fn locking_processes_uncached(path: &Path) -> Result<Vec<LockHolder>, String> {
    let session = RmSession::start()?;
    session.register(path)?;
    let infos = session.get_list()?;

    let mut seen = std::collections::HashSet::new();
    let mut holders = Vec::new();
    for info in infos {
        let pid = info.Process.dwProcessId;
        if !seen.insert(pid) {
            continue;
        }
        let name = app_name_of(&info);
        holders.push(LockHolder { pid, name });
    }
    Ok(holders)
}

/// Turns `RM_PROCESS_INFO.strAppName` into a `String` up to the NUL terminator.
fn app_name_of(info: &RM_PROCESS_INFO) -> String {
    let nul_at = info
        .strAppName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.strAppName.len());
    String::from_utf16_lossy(&info.strAppName[..nul_at])
}

/// An RAII guard to make sure `RmStartSession` and `RmEndSession` are always called as a pair.
///
/// If an early return happens with the session still open, the session stays on the RM side. So
/// that `Drop` calls `RmEndSession` wherever the call route fails and returns, the cleanup is made
/// independent of the caller's branches.
struct RmSession {
    handle: u32,
}

impl RmSession {
    fn start() -> Result<Self, String> {
        let mut handle: u32 = 0;
        // The receptacle for the session key. `CCH_RM_SESSION_KEY` is a character count that does
        // not include the terminating NUL, so add `+1` (a convention in the `RmStartSession`
        // documentation).
        let mut session_key = vec![0u16; (CCH_RM_SESSION_KEY + 1) as usize];
        // SAFETY: `session_key` is the destination that `RmStartSession` writes to, and the
        //         requested length has been allocated.
        let result = unsafe {
            RmStartSession(
                &mut handle,
                None,
                windows::core::PWSTR(session_key.as_mut_ptr()),
            )
        };
        if result.is_err() {
            return Err(format!("RmStartSession: {result:?}"));
        }
        Ok(Self { handle })
    }

    fn register(&self, path: &Path) -> Result<(), String> {
        // An abnormal name (trailing period / space) passed in the ordinary form is rounded to the
        // neighboring `dot` in the RM's internal name resolution and returns with zero holders (the
        // M3 measurement). Go through the entry that points at the item itself.
        let wide = win32_path::existing_item_wide(path);
        let filenames = [PCWSTR(wide.as_ptr())];
        // SAFETY: `filenames` has one entry, and the element points at a live NUL-terminated
        // buffer.
        let result = unsafe { RmRegisterResources(self.handle, Some(&filenames), None, None) };
        if result.is_err() {
            return Err(format!("RmRegisterResources: {result:?}"));
        }
        Ok(())
    }

    fn get_list(&self) -> Result<Vec<RM_PROCESS_INFO>, String> {
        // First call with 0 entries and get the required count (`needed`).
        let mut needed: u32 = 0;
        let mut fetched: u32 = 0;
        let mut reboot_reasons: u32 = 0;
        // SAFETY: `rgaffectedapps` is not passed (`None`), so `pnprocinfo` is passed as 0.
        let mut result = unsafe {
            RmGetList(
                self.handle,
                &mut needed,
                &mut fetched,
                None,
                &mut reboot_reasons,
            )
        };

        let mut attempts = 1;
        let mut buf: Vec<RM_PROCESS_INFO> = Vec::new();
        while result == ERROR_MORE_DATA && attempts < MAX_RM_GET_LIST_ATTEMPTS {
            buf = vec![RM_PROCESS_INFO::default(); needed as usize];
            fetched = needed;
            // SAFETY: `buf` has been allocated for exactly `fetched` (= the `needed` just obtained)
            // entries.
            result = unsafe {
                RmGetList(
                    self.handle,
                    &mut needed,
                    &mut fetched,
                    Some(buf.as_mut_ptr()),
                    &mut reboot_reasons,
                )
            };
            attempts += 1;
        }

        if result.is_err() {
            return Err(format!("RmGetList: {result:?}"));
        }
        buf.truncate(fetched as usize);
        Ok(buf)
    }
}

impl Drop for RmSession {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is the handle returned by `RmStartSession` and is not closed twice
        //         (this guard is created only once per session).
        unsafe {
            let _ = RmEndSession(self.handle);
        }
    }
}

/// Whether `path` may be queried to the Restart Manager.
///
/// UNC paths (`\\server\share\...` and the extended form `\\?\UNC\...`) and mapped network drives
/// are excluded. For the reason, see the documentation of [`locking_processes`]. The decision is
/// delegated as it is to the network path check ([`is_network_path`]) — UNC is decided by the shape
/// of the string alone, and a drive letter by `GetDriveTypeW` (mount information only, measured at
/// 0.02 ms), and neither **checks whether `path` exists**.
pub fn is_lookup_target(path: &Path) -> bool {
    !is_network_path(path)
}

/// From the list of `(path, Win32/HRESULT code)` where a deletion or overwrite failed, queries the
/// Restart Manager only for those whose code means "in use", and returns `(path, list of lock
/// holders)`.
///
/// An empty result (queried, but nobody was holding it) is dropped — putting a path with no
/// information to tell the user into the list as it is would only add rows with a blank cause
/// column.
pub fn holders_for_failures(failures: &[(PathBuf, u32)]) -> Vec<(PathBuf, Vec<LockHolder>)> {
    /// A bulk deletion or overwrite can reach thousands of entries, but a query to the Restart
    /// Manager is a fairly heavy call that involves enumerating processes. What can be shown to the
    /// user is a few entries that fit in a phrase (the display side folds further with
    /// [`crate::domain::file_system::format_lock_holders`]), so querying only this many from the
    /// head is enough.
    const MAX_QUERIES: usize = 10;

    let mut seen_paths = std::collections::HashSet::new();
    let mut results = Vec::new();
    for (path, code) in failures {
        if seen_paths.len() >= MAX_QUERIES {
            break;
        }
        if !is_in_use_code(*code) {
            continue;
        }
        if !seen_paths.insert(path.clone()) {
            continue;
        }
        let holders = locking_processes(path);
        if holders.is_empty() {
            continue;
        }
        results.push((path.clone(), holders));
    }
    results
}

/// Whether the code of a deletion or overwrite failure means "in use by another process".
///
/// Accepts both the raw Win32 codes (32 / 33 / 5) and the form wrapped with `HRESULT_FROM_WIN32`
/// (`0x8007_0020` / `0x8007_0021` / `0x8007_0005`) — because the code appears differently on the
/// local route and on the shell's `IFileOperation` route (the same circumstance as
/// `win32_error_codes.rs`). In addition, the `COPYENGINE_E_*` codes from `IFileOperation` (the
/// source and destination of a sharing violation or access denied) are treated as having the same
/// meaning.
///
/// This is a broad decision that **adds the access-denied family** to [`is_sharing_code`] (the
/// narrow sharing violation) — [`holders_for_failures`] is a listing aimed at the list of deletion
/// failures, and querying the Restart Manager including access denied does no harm in itself (if
/// there are zero holders it simply does not appear in the list). On the other hand, the side that
/// pairs it with wording that asserts the cause ([`crate::domain::error::AppError::FileInUse`])
/// must use [`is_sharing_code`] — access denied is often caused by a holder, as when trying to
/// delete a running exe, but can also come from an ACL, so the caller needs to pair it with wording
/// that does not assert the cause.
pub fn is_in_use_code(code: u32) -> bool {
    is_sharing_code(code) || is_access_denied_code(code)
}

/// Whether it is a code of the access-denied family (a breakdown of `is_in_use_code`).
fn is_access_denied_code(code: u32) -> bool {
    use crate::infrastructure::local_filesystem::win32_error_codes::{
        COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
    };
    const HRESULT_ACCESS_DENIED: u32 = 0x8007_0005;

    code == ERROR_ACCESS_DENIED.0
        || code == HRESULT_ACCESS_DENIED
        || code == COPYENGINE_E_ACCESS_DENIED_SRC
        || code == COPYENGINE_E_ACCESS_DENIED_DEST
}

/// Whether the code of a deletion, rename or write failure means a **sharing violation** (another
/// process has it open exclusively).
///
/// Unlike `is_in_use_code`, the access-denied family is not included — access denied can also be
/// caused by an ACL, so it cannot be asserted that "a holder was found = that is the cause". The
/// side that pairs it with wording that **names and asserts the cause**, like
/// [`AppError::FileInUse`], must use this (#1348 self-review M2).
///
/// [`AppError::FileInUse`]: crate::domain::error::AppError::FileInUse
pub fn is_sharing_code(code: u32) -> bool {
    use crate::infrastructure::local_filesystem::win32_error_codes::{
        COPYENGINE_E_SHARING_VIOLATION_DEST, COPYENGINE_E_SHARING_VIOLATION_SRC,
    };
    const HRESULT_SHARING_VIOLATION: u32 = 0x8007_0020;
    const HRESULT_LOCK_VIOLATION: u32 = 0x8007_0021;

    code == ERROR_SHARING_VIOLATION.0
        || code == ERROR_LOCK_VIOLATION.0
        || code == HRESULT_SHARING_VIOLATION
        || code == HRESULT_LOCK_VIOLATION
        || code == COPYENGINE_E_SHARING_VIOLATION_SRC
        || code == COPYENGINE_E_SHARING_VIOLATION_DEST
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use tempfile::TempDir;

    /// This process can find, as the holder, a file that this process itself has locked
    /// exclusively. The only way to reliably create a lock holder without launching a real process.
    #[test]
    fn finds_this_process_holding_a_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("locked.txt");
        std::fs::write(&path, b"x").unwrap();

        // Keep open a handle with share_mode(0) that allows no sharing of reading, writing or
        // deletion.
        let _file = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        let holders = locking_processes(&path);
        assert!(
            holders.iter().any(|h| h.pid == std::process::id()),
            "this process should be among the holders: {holders:?}"
        );
    }

    /// The holder can be looked up even for a file with an abnormal name (a trailing period).
    /// Passed in the ordinary form, the RM rounds `dot.` to `dot` and returns empty — and then the
    /// deletion and rename of an abnormal name (`delete_without_shell` / `rename_without_shell`)
    /// could no longer name the holder.
    #[test]
    fn finds_the_holder_of_a_trailing_dot_name() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("dot.");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(win32_path::exact_path(&path))
            .unwrap();

        let holders = locking_processes(&path);
        // An abnormal name cannot be deleted by the cleanup of `TempDir` (ordinary form), so delete
        // it here in the exact form.
        drop(file);
        let _ = std::fs::remove_file(win32_path::exact_path(&path));
        assert!(
            holders.iter().any(|h| h.pid == std::process::id()),
            "this process should be among the holders: {holders:?}"
        );
    }

    #[test]
    fn unlocked_file_has_no_holders() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("free.txt");
        std::fs::write(&path, b"x").unwrap();

        assert_eq!(locking_processes(&path), Vec::new());
    }

    #[test]
    fn network_paths_are_not_looked_up() {
        assert!(!is_lookup_target(Path::new(r"\\server\share\a.txt")));
        assert!(!is_lookup_target(Path::new(r"\\?\UNC\server\share\a.txt")));

        let dir = TempDir::new().unwrap();
        assert!(is_lookup_target(&dir.path().join("x.txt")));
    }

    #[test]
    fn is_in_use_code_table() {
        for code in [
            0x0000_0020_u32, // ERROR_SHARING_VIOLATION
            0x0000_0021,     // ERROR_LOCK_VIOLATION
            0x0000_0005,     // ERROR_ACCESS_DENIED
            0x8007_0020,
            0x8007_0021,
            0x8007_0005,
            0x8027_0027, // COPYENGINE_E_SHARING_VIOLATION_SRC
            0x8027_0028, // COPYENGINE_E_SHARING_VIOLATION_DEST
            0x8027_0021, // COPYENGINE_E_ACCESS_DENIED_SRC
            0x8027_0022, // COPYENGINE_E_ACCESS_DENIED_DEST
        ] {
            assert!(
                is_in_use_code(code),
                "0x{code:08X} should be an in-use code"
            );
        }

        for code in [
            0x8007_0003_u32, // ERROR_PATH_NOT_FOUND (HRESULT)
            0x8000_4005,     // E_FAIL
            0x8027_0000,     // COPYENGINE_E_USER_CANCELLED
            0x8007_04C7,     // canceled
        ] {
            assert!(
                !is_in_use_code(code),
                "0x{code:08X} should not be an in-use code"
            );
        }
    }

    /// `is_sharing_code` makes only the sharing-violation family true, and **the access-denied
    /// family is false** (#1348 self-review M2) — in contrast to `is_in_use_code`, which makes both
    /// true.
    #[test]
    fn is_sharing_code_table() {
        for code in [
            0x0000_0020_u32, // ERROR_SHARING_VIOLATION
            0x0000_0021,     // ERROR_LOCK_VIOLATION
            0x8007_0020,
            0x8007_0021,
            0x8027_0027, // COPYENGINE_E_SHARING_VIOLATION_SRC
            0x8027_0028, // COPYENGINE_E_SHARING_VIOLATION_DEST
        ] {
            assert!(
                is_sharing_code(code),
                "0x{code:08X} should be a sharing violation code"
            );
        }

        for code in [
            0x0000_0005_u32, // ERROR_ACCESS_DENIED
            0x8007_0005,
            0x8027_0021, // COPYENGINE_E_ACCESS_DENIED_SRC
            0x8027_0022, // COPYENGINE_E_ACCESS_DENIED_DEST
            0x8007_0003, // ERROR_PATH_NOT_FOUND (HRESULT)
            0x8000_4005, // E_FAIL
        ] {
            assert!(
                !is_sharing_code(code),
                "0x{code:08X} should not be a sharing violation code (access denied does not assert the cause)"
            );
        }
    }

    #[test]
    fn holders_for_failures_skips_paths_whose_code_is_not_in_use() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("locked.txt");
        std::fs::write(&path, b"x").unwrap();
        let _file = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        // Even for a locked file, it is not queried unless the code means in use.
        let failures = vec![(path.clone(), 0x8007_0003_u32)];
        assert_eq!(holders_for_failures(&failures), Vec::new());
    }

    #[test]
    fn holders_for_failures_reports_locked_files_with_in_use_codes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("locked.txt");
        std::fs::write(&path, b"x").unwrap();
        let _file = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        let failures = vec![(path.clone(), 0x8027_0028_u32)];
        let results = holders_for_failures(&failures);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, path);
        assert!(results[0].1.iter().any(|h| h.pid == std::process::id()));
    }
}
