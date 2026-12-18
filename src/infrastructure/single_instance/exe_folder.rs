//! One primary instance per executable folder (#3418).
//!
//! The single-instance pipe carries the identifier of an overridden per-user data folder, so a
//! launch on another data folder does not forward and becomes a second primary instance. Its
//! per-user files are its own, but the files next to the executable (`config.toml`, tags, tab
//! sets, the operation log, the Virtual Trash) are not: two primaries of the same executable
//! folder would each save their whole snapshot over the other's. Every primary therefore holds a
//! mutex named after the executable's folder, and a launch that finds it held stops — the owner's
//! decision: the later launch stops and says why, on screen and in the log.
//!
//! Launches on the **same** data folder never get here twice: the second one forwards through the
//! pipe. So a held lock means another data folder (or a standalone launch, when the pipe could
//! not be set up).

use crate::infrastructure::user_sid::current_user_sid;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

/// The outcome of [`claim_exe_folder`].
#[derive(Debug)]
pub enum ExeFolderClaim {
    /// This process is the only primary of its executable folder. Keep the value alive until the
    /// process exits; dropping it lets another launch of the folder start.
    Held(ExeFolderLock),
    /// Another primary of the same executable folder runs (on another per-user data folder).
    Taken,
    /// The lock could not be created. The launch goes on, as it did before #3418: refusing to
    /// start over a failure of this guard would be worse than the race it guards against.
    Unavailable,
}

/// The held mutex; closed on drop.
#[derive(Debug)]
pub struct ExeFolderLock(HANDLE);

impl Drop for ExeFolderLock {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by `CreateMutexW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Claims the executable folder of this process. Call it once this launch knows it will open a
/// window (after the pipe's decision) and before anything writes a file next to the executable.
pub fn claim_exe_folder() -> ExeFolderClaim {
    let Some(sid) = current_user_sid() else {
        log::warn!("Executable folder lock: the user SID cannot be looked up");
        return ExeFolderClaim::Unavailable;
    };
    claim(&lock_name(
        sid,
        &crate::infrastructure::app_paths::exe_folder_id(),
    ))
}

/// `Local\NextFiler.ExeFolder.<SID>.<folder id>`: in this session's namespace, and per user so
/// that another account running in the same session (RunAs) neither blocks nor is blocked.
fn lock_name(sid: &str, folder_id: &str) -> String {
    format!("Local\\NextFiler.ExeFolder.{sid}.{folder_id}")
}

fn claim(name: &str) -> ExeFolderClaim {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // The mutex is never waited on; its existence is the signal. `ERROR_ALREADY_EXISTS` is read
    // right after the call, before anything else can set the thread's last error.
    // SAFETY: `wide` is a NUL-terminated wide string that lives during the call.
    let created = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) };
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    match created {
        Ok(handle) if existed => {
            // SAFETY: our own handle to the existing mutex, closed once.
            let _ = unsafe { CloseHandle(handle) };
            ExeFolderClaim::Taken
        }
        Ok(handle) => ExeFolderClaim::Held(ExeFolderLock(handle)),
        Err(e) => {
            log::warn!("Executable folder lock could not be created: {e}");
            ExeFolderClaim::Unavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_name_is_qualified_by_user_and_folder() {
        assert_eq!(
            lock_name("S-1-5-21-7", "0123456789abcdef"),
            r"Local\NextFiler.ExeFolder.S-1-5-21-7.0123456789abcdef"
        );
    }

    /// The second claim of a held folder is refused, and the folder is free again once the
    /// holder lets go. A claim that ignored `ERROR_ALREADY_EXISTS` would let two primaries of one
    /// executable folder save over each other's `config.toml`.
    #[test]
    fn a_held_folder_refuses_another_claim_until_released() {
        let name = format!(r"Local\NextFiler.ExeFolder.test-{}", std::process::id());
        let first = claim(&name);
        assert!(matches!(first, ExeFolderClaim::Held(_)), "{first:?}");
        assert!(matches!(claim(&name), ExeFolderClaim::Taken));
        drop(first);
        assert!(matches!(claim(&name), ExeFolderClaim::Held(_)));
    }

    /// The identifier of this process's folder is the same each time it is asked, so every launch
    /// of one folder meets at one lock name.
    #[test]
    fn exe_folder_id_is_stable_within_a_process() {
        let here = crate::infrastructure::app_paths::exe_folder_id();
        assert_eq!(here.len(), 16);
        assert_eq!(here, crate::infrastructure::app_paths::exe_folder_id());
    }
}
