//! Attention when a job completes or waits for input (#2669).
//!
//! If the settings (`attention_flash_taskbar` / `attention_restore_minimized` in
//! `[file_operations]`) are on, the taskbar button is flashed when the window is not in front, and
//! a minimized window is restored to its original size. Both are off by default (the current
//! behavior).
//!
//! # There are two triggers
//!
//! - **The window settled** ([`AttentionReason::Settled`]). It is the window's "processing →
//!   settled" transition, and the decision is held by [`finish_action::sync_window`], the ledger of
//!   the finish action (#1460). It is made the window's transition rather than each single job
//!   (`handle_file_op_complete`) so as not to fire between the steps of a built-in command sequence
//!   (#1536) or before a job submitted right after a completion (a move into a new folder, etc.).
//!   It is not made the moment all windows settle (the reservation's decision) because, while
//!   another window is processing, this window's completion would not fire.
//! - **A job waits for the user's response** ([`AttentionReason::WaitingForInput`]). An overwrite
//!   confirmation or an archive password. The only routes by which a job asks the user are the 2
//!   methods of `JobUiDelegate`, and the product implementation is the one `Win32JobUiDelegate`
//!   (called on a worker thread), so it posts from there with [`request_from_worker`].
//!
//! In both cases it is **not fired on the spot, but posted to the window and applied on the UI
//! thread**. The settled point is in the middle of completion handling, and the decision must not
//! be finalized ahead of the rest of it (submitting the following job) — "is it still settled" is
//! checked again at the delivery target. Waiting for input comes from a worker thread, so it is a
//! post anyway.
//!
//! # The OS stops the flashing
//!
//! With `FLASHW_TIMERNOFG`, it keeps flashing until the window comes to the front.
//!
//! [`finish_action::sync_window`]: crate::presentation::windows::finish_action::sync_window

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GA_ROOTOWNER, GetAncestor,
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow,
};

use crate::domain::config::AppConfig;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// The trigger of an attention request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttentionReason {
    /// All of the window's processing (jobs and the built-in command sequence) has ended. "Is it
    /// still settled" is checked again at the delivery target.
    Settled,
    /// A job stopped to wait for the user's response (an overwrite confirmation or an archive
    /// password).
    WaitingForInput,
}

/// The operations to apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttentionActions {
    pub restore: bool,
    pub flash: bool,
}

/// Where the foreground window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreground {
    /// This main window, or its owned window (a dialog, etc.).
    ThisWindow,
    /// Another window of the same process (another main window, or a modeless window not owned by
    /// this window).
    OtherWindowOfThisProcess,
    /// A window of another process, or there is no foreground window.
    Elsewhere,
}

/// Decides what to do from the settings and the window's state.
///
/// - `restore`: it is minimized and the restore setting is on. The way of restoring **does not
///   activate** (the `SW_SHOWNOACTIVATE` in [`apply`]; if it still comes to the front, it is
///   returned to the previous foreground window), so the keyboard focus does not move wherever the
///   foreground is.
/// - `flash`: the flash setting is on and the foreground is not this window (and its owned
///   windows), or **this window is minimized**. Even if a minimized window is treated as the
///   foreground (it was minimized while still the thread's active window), the user cannot see
///   it, so it is announced. A restored window does not come to the front, so it flashes after
///   restoring too — the user's clue to notice becomes the flashing.
pub fn decide(
    flash_enabled: bool,
    restore_enabled: bool,
    iconic: bool,
    foreground: Foreground,
) -> AttentionActions {
    AttentionActions {
        restore: restore_enabled && iconic,
        flash: flash_enabled && (foreground != Foreground::ThisWindow || iconic),
    }
}

/// Whether to apply at the delivery target. A post from a settled transition does not fire if, by
/// the time of delivery, the next job (a move into a new folder, the next step of a sequence) has
/// been submitted and the window is processing again — it is posted once more on that job's
/// completion. Waiting for input fires without checking (the job is in the middle of running, so
/// processing is correct).
pub fn should_apply(reason: AttentionReason, window_busy: bool) -> bool {
    match reason {
        AttentionReason::Settled => !window_busy,
        AttentionReason::WaitingForInput => true,
    }
}

/// Requests attention from a worker thread (waiting for input). It only posts; the settings are
/// read at the delivery target.
pub fn request_from_worker(window: HWND) {
    let _ = post_app_message(
        window,
        AppMessage::RequestAttention(AttentionReason::WaitingForInput),
    );
}

/// Applies attention to the window according to the settings. Call it from the UI thread.
pub fn apply(window: HWND, config: &AppConfig, reason: AttentionReason) {
    let flash_enabled = config.attention_flash_taskbar();
    let restore_enabled = config.attention_restore_minimized();
    if !flash_enabled && !restore_enabled {
        return;
    }
    // SAFETY: read-only Win32 calls. If `window` is destroyed, `IsWindow` returns false.
    let (iconic, fg, foreground) = unsafe {
        // A window hidden in the tray by resident operation (`SW_HIDE`) is out of scope — restoring
        // it would make the tray window appear on screen by itself. A minimized window keeps
        // `WS_VISIBLE`, so it is not dropped here.
        if !IsWindow(Some(window)).as_bool() || !IsWindowVisible(window).as_bool() {
            return;
        }
        let fg = GetForegroundWindow();
        let foreground = if fg.is_invalid() {
            Foreground::Elsewhere
        } else if fg == window || GetAncestor(fg, GA_ROOTOWNER) == window {
            Foreground::ThisWindow
        } else {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == GetCurrentProcessId() {
                Foreground::OtherWindowOfThisProcess
            } else {
                Foreground::Elsewhere
            }
        };
        (IsIconic(window).as_bool(), fg, foreground)
    };
    let actions = decide(flash_enabled, restore_enabled, iconic, foreground);
    log::info!(
        "attention: reason={reason:?} iconic={iconic} foreground={foreground:?} \
         restore={} flash={}",
        actions.restore,
        actions.flash
    );
    // SAFETY: `window` is this UI thread's main window, confirmed with `IsWindow` just before.
    unsafe {
        if actions.restore {
            // `SW_RESTORE` activates the window. It takes the foreground even when the foreground
            // is another process (measured in the real-machine verification of #2669), and since
            // all main windows ride on the same UI thread (#798) it takes it from another main
            // window too — keys the user was typing elsewhere (Del, Enter) would hit this window's
            // selection. `SW_SHOWNOACTIVATE` does not move the foreground, and a window that was
            // maximized before being minimized comes back maximized (both measured).
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            // Even so, if **this window had become the thread's active window while minimized**, it
            // comes to the front the moment it is restored. `restore_parent_and_close`, which
            // closes the progress dialog on completion, activates the owner (the minimized main
            // window), so it happens every time a job completes (measured from the `WM_ACTIVATE`
            // backtrace in #2669). If the foreground has moved, return it to the previous
            // foreground window — this process is the foreground now, so `SetForegroundWindow`
            // goes through. When waiting for input, it is returned even if the confirmation dialog
            // the worker created (its owner is this window) took the foreground in the meantime.
            // Even for a dialog that waits for a response, we choose not to let it hijack the keys
            // the user was typing elsewhere (the clue to notice is the flashing).
            if foreground != Foreground::ThisWindow && !fg.is_invalid() {
                let now = GetForegroundWindow();
                if now == window || GetAncestor(now, GA_ROOTOWNER) == window {
                    let returned = SetForegroundWindow(fg).as_bool();
                    log::info!(
                        "attention: restored window took the foreground; returned={returned}"
                    );
                }
            }
        }
        if actions.flash {
            let info = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd: window,
                dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
                uCount: 0,
                dwTimeout: 0,
            };
            let _ = FlashWindowEx(&info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Foreground::{Elsewhere, OtherWindowOfThisProcess, ThisWindow};
    use super::*;

    fn actions(restore: bool, flash: bool) -> AttentionActions {
        AttentionActions { restore, flash }
    }

    #[test]
    fn nothing_happens_when_both_settings_are_off() {
        assert_eq!(decide(false, false, true, Elsewhere), actions(false, false));
    }

    /// A window minimized while still the thread's active window is treated as the foreground, but
    /// it is not visible, so it is made to flash.
    #[test]
    fn a_minimized_window_is_flashed_even_if_it_is_the_foreground() {
        assert_eq!(decide(true, true, true, ThisWindow), actions(true, true));
    }

    #[test]
    fn a_settled_request_is_dropped_when_the_window_is_busy_again() {
        assert!(should_apply(AttentionReason::Settled, false));
        assert!(
            !should_apply(AttentionReason::Settled, true),
            "fired before the job submitted next / the next step of a sequence"
        );
    }

    #[test]
    fn a_waiting_request_is_applied_while_the_job_runs() {
        assert!(should_apply(AttentionReason::WaitingForInput, true));
        assert!(should_apply(AttentionReason::WaitingForInput, false));
    }

    #[test]
    fn a_foreground_window_is_not_flashed() {
        assert_eq!(
            decide(true, false, false, ThisWindow),
            actions(false, false)
        );
    }

    #[test]
    fn a_background_window_is_flashed() {
        assert_eq!(decide(true, false, false, Elsewhere), actions(false, true));
        assert_eq!(
            decide(true, false, false, OtherWindowOfThisProcess),
            actions(false, true)
        );
    }

    #[test]
    fn a_minimized_window_is_restored_and_flashed() {
        assert_eq!(decide(true, true, true, Elsewhere), actions(true, true));
    }

    /// The way of restoring does not activate (`SW_SHOWNOACTIVATE`), so it may restore even when
    /// the foreground is another window of the same process (the focus does not move). It flashes
    /// too.
    #[test]
    fn a_window_is_restored_even_behind_another_window_of_this_process() {
        assert_eq!(
            decide(true, true, true, OtherWindowOfThisProcess),
            actions(true, true)
        );
    }

    #[test]
    fn restore_alone_does_not_flash() {
        assert_eq!(decide(false, true, true, Elsewhere), actions(true, false));
    }

    #[test]
    fn a_window_that_is_not_minimized_is_not_restored() {
        assert!(!decide(false, true, false, Elsewhere).restore);
    }
}
