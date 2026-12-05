//! Execution of power operations (sleep / hibernate / shutdown) (#1460).
//!
//! - Sleep and hibernate use `SetSuspendState` (powrprof). `bForce` is false — if there is an app
//!   that does not respond, it waits as the OS default does.
//! - Shutdown uses `ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF)`. It fails with
//!   `ERROR_PRIVILEGE_NOT_HELD` unless `SeShutdownPrivilege` has been enabled on the caller's token
//!   first (the privilege is present, **disabled**, even in a standard user's token, so enabling it
//!   does not require elevation). `ExitWindowsEx` returns as soon as it has accepted the request,
//!   and each window receives `WM_QUERYENDSESSION` / `WM_ENDSESSION` (NextFiler saves its settings
//!   on the latter, #2194).
//!
//! # A debug build is a dry run by default
//!
//! Unless the environment variable `NEXTFILER_FINISH_ACTION_LIVE` is set, a debug build writes
//! `finish action: would execute <X>` to the log instead of executing, and returns `Ok`. A release
//! build always executes without reading it.
//!
//! **The default is placed on the dry-run side** because on the development machine several
//! sessions launch and verify debug builds at the same time. If a dry run had to be **requested**
//! through the environment variable, a single forgotten setting would shut down the whole
//! development machine and drag in the work of the other sessions. Only a check that really puts a
//! real machine to sleep asks for it explicitly.

use crate::domain::finish_action::FinishAction;

/// The environment variable that makes a debug build really execute (not read by a release build).
pub const LIVE_ENV: &str = "NEXTFILER_FINISH_ACTION_LIVE";

/// Whether this call is a dry run.
fn dry_run() -> bool {
    cfg!(debug_assertions) && std::env::var_os(LIVE_ENV).is_none()
}

/// Whether the power operation can be chosen on this machine. `None` can always be chosen.
///
/// The decision uses `GetPwrCapabilities`. Sleep needs any of S1 to S3 or Modern Standby (`AoAc`),
/// and hibernate needs both S4 and a hibernation file (on a machine with `powercfg /h off` there is
/// no file even if S4 is set). When the query itself fails, it falls to the choosable side — a
/// failure at execution time is reported with a toast.
pub fn is_available(action: FinishAction) -> bool {
    use windows::Win32::System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES};

    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    // SAFETY: `caps` is a destination that is valid only for the duration of the call.
    if unsafe { GetPwrCapabilities(&mut caps) } == 0 {
        return true;
    }
    match action {
        FinishAction::None | FinishAction::Shutdown => true,
        FinishAction::Sleep => {
            caps.SystemS1 != 0 || caps.SystemS2 != 0 || caps.SystemS3 != 0 || caps.AoAc != 0
        }
        FinishAction::Hibernate => caps.SystemS4 != 0 && caps.HiberFilePresent != 0,
    }
}

/// Executes a power operation. `None` does nothing.
pub fn execute(action: FinishAction) -> windows::core::Result<()> {
    if action == FinishAction::None {
        return Ok(());
    }
    if dry_run() {
        log::info!("finish action: would execute {action:?}");
        return Ok(());
    }
    log::info!("finish action: executing {action:?}");
    match action {
        FinishAction::None => Ok(()),
        FinishAction::Sleep => suspend(false),
        FinishAction::Hibernate => suspend(true),
        FinishAction::Shutdown => shutdown(),
    }
}

fn suspend(hibernate: bool) -> windows::core::Result<()> {
    use windows::Win32::System::Power::SetSuspendState;

    // SAFETY: The arguments are values only.
    if unsafe { SetSuspendState(u8::from(hibernate), 0, 0) } != 0 {
        Ok(())
    } else {
        Err(windows::core::Error::from_thread())
    }
}

fn shutdown() -> windows::core::Result<()> {
    use windows::Win32::System::Shutdown::{
        EWX_POWEROFF, EWX_SHUTDOWN, ExitWindowsEx, SHTDN_REASON_FLAG_PLANNED,
        SHTDN_REASON_MAJOR_APPLICATION,
    };

    enable_shutdown_privilege()?;
    // SAFETY: The arguments are values only.
    unsafe {
        ExitWindowsEx(
            EWX_SHUTDOWN | EWX_POWEROFF,
            SHTDN_REASON_MAJOR_APPLICATION | SHTDN_REASON_FLAG_PLANNED,
        )
    }
}

/// Enables `SeShutdownPrivilege` on this process's own token.
fn enable_shutdown_privilege() -> windows::core::Result<()> {
    use windows::Win32::Foundation::{ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::Owned;

    let mut raw = HANDLE::default();
    // SAFETY: `raw` is a destination. A successful handle is closed by `Owned` right after.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut raw,
        )?
    };
    // SAFETY: A handle returned by a successful `OpenProcessToken`, which we are responsible for
    // closing.
    let token = unsafe { Owned::new(raw) };

    let mut luid = LUID::default();
    // SAFETY: `luid` is a destination.
    unsafe { LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid)? };
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: `privileges` is valid only for the duration of the call.
    unsafe { AdjustTokenPrivileges(*token, false, Some(&privileges), 0, None, None)? };
    // `AdjustTokenPrivileges` returns success even when the privilege is not in the token, and only
    // `GetLastError` becomes `ERROR_NOT_ALL_ASSIGNED`.
    // SAFETY: It only reads the result of the immediately preceding API call.
    if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
        return Err(windows::core::Error::from_hresult(
            ERROR_NOT_ALL_ASSIGNED.to_hresult(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_and_shutdown_are_always_available() {
        assert!(is_available(FinishAction::None));
        assert!(is_available(FinishAction::Shutdown));
    }

    #[test]
    fn executing_none_does_nothing() {
        assert!(execute(FinishAction::None).is_ok());
    }
}
