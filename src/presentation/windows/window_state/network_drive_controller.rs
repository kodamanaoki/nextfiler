//! Assigning and disconnecting network drives (OS network connections) (#1378).
//!
//! Like the `subst` mount ([`DriveMountController`]) it is a "drive letter operation", but its
//! target is the OS's network connection (`net use`). It is a different thing from the app's
//! saved connections (`smb.json`, the connection management of #1329), and this does not touch the
//! saved connections.
//!
//! The entry points converge on one each.
//!
//! - Assigning: command → [`NetworkDriveController::map_from_current`] →
//!   `ModalDialogKind::MapNetworkDrive` → [`NetworkDriveController::open_map_dialog`]
//!   (the OS standard dialog; choosing the letter, reconnecting and alternate credentials are
//!   handled by the OS).
//! - Disconnecting: command → [`NetworkDriveController::disconnect_current_drive`] →
//!   `AppMessage::DisconnectNetworkDriveRequested` → [`NetworkDriveController::disconnect`].
//!
//! # The flow of disconnecting
//!
//! 1. Note the connection (`drive_connection`). If it is not a network drive, it ends with a
//!    warning.
//! 2. Raise the same "ejecting" mark as ejecting (#1495) on that letter, and re-establish the
//!    watching of all windows. `WatchState::allows` excludes what is under that letter, so the
//!    watching of the tree, the file list and other windows is all released (if not released, it
//!    would be `ERROR_OPEN_FILES` through NextFiler's own handles and lead to the force-disconnect
//!    confirmation).
//! 3. Wait a little on a background thread and then disconnect (the `Drop` of a watcher thread does
//!    not wait for it to end; the same reason as `EjectController`). Disconnecting can be made to
//!    wait by files in use, so it is not called on the UI thread.
//! 4. Return the result with `NetworkDriveDisconnectFinished`. On success, the tabs that had that
//!    letter open are re-pointed to the same place on the UNC side in all windows (the mark comes
//!    off in the resync after the letter disappears). On failure, remove the mark and restore the
//!    watching. A refusal due to open files proceeds to the force-disconnect confirmation, and if
//!    accepted, the request is made again with `force = true`.

use super::drive_mount_controller::{Level, Outcome};
use super::{DriveMountController, EjectController, LayoutController, WindowState};
use crate::application::removable_drives;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::network_drive::{self, DisconnectError, DriveConnection};
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::error_notification::ErrorPresenter;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_registry;
use std::path::PathBuf;
use std::time::Duration;
use windows::Win32::Foundation::HWND;

/// The interval to wait for the watch handles to close (the same reason as `SETTLE` in
/// `EjectController`).
const SETTLE: Duration = Duration::from_millis(300);

pub struct NetworkDriveController;

impl NetworkDriveController {
    /// Posts a request to open the assign dialog (the command's entry point).
    ///
    /// If the active pane's current path is a UNC path, that share becomes the initial value of the
    /// input field. The dialog is a modal loop, so it is posted rather than opened here (where
    /// `&mut WindowState` is held).
    pub fn map_from_current(state: &mut WindowState, window: HWND) {
        let prefill = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| match pane.get_current_path() {
                VirtualPath::Physical(p) => network_drive::share_root_of(p),
                _ => None,
            });
        crate::presentation::command_handler::network::NetworkHandler::post_modal(
            window,
            ModalDialogKind::MapNetworkDrive { prefill },
        );
    }

    /// Opens the OS standard assign dialog and reports the result (the delivery target of
    /// `ModalDialogKind::MapNetworkDrive`).
    ///
    /// The borrow has 3 sections (the same form as `open_smb_connect`): before opening (only
    /// checking that the window is alive) → during the modal (zero borrow) → after closing
    /// (re-take it for the toast and the resync).
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    pub unsafe fn open_map_dialog(window: HWND, prefill: Option<&str>) {
        use super::popup_host;

        // Section 1.
        if unsafe { popup_host::state_of(window) }.is_none() {
            return;
        }
        // Section 2.
        let result = network_drive::map_with_dialog(window, prefill);
        // Section 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        match result {
            Ok(Some(letter)) => {
                let label = format!("{}:", letter.to_ascii_uppercase());
                // Look up the assigned target again from the OS. If it cannot be obtained, it is
                // (the initial value put in the dialog, or) empty.
                let remote = match network_drive::drive_connection(letter) {
                    DriveConnection::Connected(name) | DriveConnection::Unavailable(name) => name,
                    DriveConnection::NotNetwork => prefill.unwrap_or_default().to_string(),
                };
                log::info!("network drive mapped: {label} -> {remote}");
                // If the share name cannot be obtained, use the letter-only wording instead of
                // inserting an empty share name.
                let message = if remote.is_empty() {
                    crate::fl!(
                        "toast-map-network-drive-done-letter",
                        drive = label.as_str()
                    )
                } else {
                    crate::fl!(
                        "toast-map-network-drive-done",
                        drive = label.as_str(),
                        path = remote.as_str()
                    )
                };
                Self::toast(state, ToastOptions::success(message));
                DriveMountController::drives_changed_everywhere(state, window);
            }
            // Canceled. Return the focus to where it was before opening the dialog.
            Ok(None) => LayoutController::restore_active_pane_focus(state),
            Err(error) => {
                log::warn!("network drive mapping failed: {error}");
                Self::toast(
                    state,
                    ToastOptions::error(crate::fl!(
                        "toast-map-network-drive-failed",
                        reason = ErrorPresenter::localize(&error)
                    )),
                );
                // Even on failure, how things look may have changed (partially connected, etc.).
                DriveMountController::drives_changed_everywhere(state, window);
            }
        }
    }

    /// Requests disconnecting the drive that holds the active pane's current path (the command's
    /// entry point).
    ///
    /// If the drive letter cannot be obtained, a warning toast. If it can, **posts**
    /// `DisconnectNetworkDriveRequested` — the right-clicks of the drive bar and the tree converge
    /// on the same message.
    pub fn disconnect_current_drive(state: &mut WindowState, hwnd: HWND) {
        let letter = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| match pane.get_current_path() {
                VirtualPath::Physical(p) => removable_drives::drive_letter_of_path(p),
                _ => None,
            });
        match letter {
            Some(letter) => {
                post_app_message(
                    hwnd,
                    AppMessage::DisconnectNetworkDriveRequested {
                        letter,
                        force: false,
                        expected: None,
                    },
                );
            }
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-disconnect-no-drive")),
            ),
        }
    }

    /// Cuts the network connection of `letter:`. **The only junction of disconnecting.**
    ///
    /// If it is not a network drive, it ends with a warning. If a disconnect of the same letter is
    /// in progress, it reports so and ends. Before disconnecting, it releases all windows' watching
    /// from that letter (item 2 at the top of the module). Running jobs are not stopped — the items
    /// the job is about to open by a `letter:` path fail, and are reported as the job's failure.
    ///
    /// `expected` is the connection target the user confirmed (`Some` only after going through the
    /// force-disconnect confirmation). If the current connection target differs from it, it does
    /// not disconnect. At every entry point, right before disconnecting in the background, it is
    /// checked again against the connection target noted here ([`network_drive::disconnect`]) — so
    /// that a different share is not disconnected even if it was re-assigned during the wait.
    pub fn disconnect(
        state: &mut WindowState,
        hwnd: HWND,
        letter: char,
        force: bool,
        expected: Option<&str>,
    ) {
        let letter = letter.to_ascii_uppercase();
        let label = format!("{letter}:");
        let remote = match network_drive::drive_connection(letter) {
            DriveConnection::Connected(remote) | DriveConnection::Unavailable(remote) => remote,
            DriveConnection::NotNetwork => {
                Self::toast(
                    state,
                    ToastOptions::warning(crate::fl!(
                        "toast-disconnect-not-network",
                        drive = label.as_str()
                    )),
                );
                return;
            }
        };
        if let Some(expected) = expected
            && !network_drive::same_remote(expected, &remote)
        {
            log::warn!("disconnect of {label} skipped: remote changed ({expected} -> {remote})");
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!(
                    "toast-disconnect-network-drive-changed",
                    drive = label.as_str()
                )),
            );
            return;
        }

        // Raise the same "letter not to be watched" mark as ejecting (this also rejects a double
        // request). A network drive is not judged removable, so the mark is put on this one letter
        // only.
        let Some(letters) = removable_drives::begin_ejecting(letter) else {
            Self::toast(
                state,
                ToastOptions::info(crate::fl!(
                    "toast-disconnect-network-drive-busy",
                    drive = label.as_str()
                )),
            );
            return;
        };

        log::info!("disconnect of {label} ({remote}) requested (force: {force})");

        // Re-establish all windows' watching, and release NextFiler's own handles from this letter.
        // It does not wait for the tabs to be re-pointed — the tree's watching is not
        // re-established unless drives increase or decrease, and the file list's watching remains
        // until the listing of the re-point destination finishes, so re-pointing gives no guarantee
        // that the handles are closed at the time of disconnecting.
        EjectController::reapply_everywhere(state, hwnd, false);

        // HWND is not `Send`, so it is carried as an integer (the same as
        // `EjectController::start`). Its only uses are re-resolving the destination at completion
        // (`alive_or_primary`) and `PostMessage`.
        let origin = hwnd.0 as isize;
        let finished_remote = remote.clone();
        let spawned = std::thread::Builder::new()
            .name("nf-net-disconnect".to_string())
            .spawn(move || {
                // The `Drop` of a watcher thread does not wait for it to end, so the handles close
                // late.
                std::thread::sleep(SETTLE);
                let result = network_drive::disconnect(letter, force, &finished_remote);
                let preferred = HWND(origin as *mut _);
                if let Some(target) = window_registry::alive_or_primary(preferred) {
                    post_app_message(
                        target,
                        AppMessage::NetworkDriveDisconnectFinished {
                            letter,
                            remote: finished_remote,
                            force,
                            result,
                        },
                    );
                }
            })
            .is_ok();
        if !spawned {
            removable_drives::end_ejecting(&letters);
            EjectController::reapply_everywhere(state, hwnd, true);
            Self::toast(
                state,
                ToastOptions::error(crate::fl!(
                    "toast-disconnect-network-drive-failed",
                    drive = label.as_str(),
                    code = "-"
                )),
            );
            DriveMountController::drives_changed_everywhere(state, hwnd);
        }
    }

    /// Receives the result of disconnecting and tells the user
    /// (`AppMessage::NetworkDriveDisconnectFinished`).
    ///
    /// On success, the tabs that had that letter open are re-pointed to the same place on the UNC
    /// side in all windows (this doubles as the resync of the drive display; the "ejecting" mark
    /// comes off in the resync after the letter disappears). On failure, the mark is removed, all
    /// windows' watching is restored, and the drive display is resynced. A refusal due to open
    /// files (when not `force`) proceeds to the force-disconnect confirmation instead of a toast.
    pub fn on_disconnect_finished(
        state: &mut WindowState,
        hwnd: HWND,
        letter: char,
        remote: String,
        force: bool,
        result: Result<(), DisconnectError>,
    ) {
        let label = format!("{letter}:");
        match &result {
            Ok(()) => {
                log::info!("disconnected {label} ({remote})");
                // Re-point after the disconnect (so the tabs are not moved on failure).
                let target = PathBuf::from(&remote);
                for other in window_registry::all() {
                    if other != hwnd {
                        post_app_message(
                            other,
                            AppMessage::DriveUnmounted {
                                letter,
                                target: target.clone(),
                            },
                        );
                    }
                }
                DriveMountController::on_unmounted(state, hwnd, letter, target);
            }
            Err(error) => {
                log::warn!("disconnect of {label} ({remote}) failed: {error:?}");
                // Changes made while the watching was removed did not arrive, so they are taken in
                // again together with re-establishing it.
                removable_drives::end_ejecting(&[letter]);
                EjectController::reapply_everywhere(state, hwnd, true);
                DriveMountController::drives_changed_everywhere(state, hwnd);
            }
        }
        match disconnect_step(&result, force) {
            DisconnectStep::Toast(outcome) => {
                let code = match &result {
                    Err(DisconnectError::Other(code)) => code.to_string(),
                    Err(DisconnectError::OpenFiles) => "2401".to_string(),
                    Err(DisconnectError::InUse) => "2404".to_string(),
                    Err(DisconnectError::NotConnected) => "2250".to_string(),
                    Err(DisconnectError::RemoteChanged) => String::new(),
                    Ok(()) => String::new(),
                };
                let message = disconnect_message(outcome.message_key(), &label, &remote, &code);
                Self::toast(state, outcome.level.options(message));
            }
            DisconnectStep::ConfirmForce => {
                // The confirmation is opened by posting (`&mut WindowState` is held here).
                post_app_message(
                    hwnd,
                    AppMessage::ShowModalDialog(ModalDialogKind::ConfirmForceDisconnect {
                        letter,
                        remote,
                    }),
                );
            }
        }
    }

    /// Shows the force-disconnect confirmation and, if accepted, requests the disconnect again with
    /// `force = true` (the delivery target of `ModalDialogKind::ConfirmForceDisconnect`).
    ///
    /// The borrow has 3 sections. The only thing that needs `WindowState` before and after the
    /// confirmation is obtaining the confirmation dialog, and the answer is connected to the
    /// continuation by posting (the re-request is `DisconnectNetworkDriveRequested`, the same as
    /// the other entry points).
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    pub unsafe fn confirm_force_disconnect(window: HWND, letter: char, remote: &str) {
        use super::popup_host;

        // Section 1.
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // Section 2: zero borrow.
        let label = format!("{letter}:");
        let confirmed = dialog_service.show_confirm_dialog(
            Some(window),
            &crate::fl!("confirm-force-disconnect-title"),
            &crate::fl!(
                "confirm-force-disconnect-body",
                drive = label.as_str(),
                path = remote
            ),
        );
        // Section 3.
        if confirmed {
            post_app_message(
                window,
                AppMessage::DisconnectNetworkDriveRequested {
                    letter,
                    force: true,
                    // Tie it to the share that was confirmed. If it was re-assigned during the
                    // confirmation, do not disconnect.
                    expected: Some(remote.to_string()),
                },
            );
        }
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// The next move after the result of disconnecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisconnectStep {
    /// Report with a toast and end.
    Toast(Outcome),
    /// Proceed to the force-disconnect confirmation.
    ConfirmForce,
}

/// The mapping from the result of disconnecting to the next move (a pure function).
///
/// It proceeds to the confirmation only when "there are open files and it has not been forced
/// yet". If it is refused even when forced, it does not repeat the confirmation and reports a
/// failure.
fn disconnect_step(result: &Result<(), DisconnectError>, force: bool) -> DisconnectStep {
    match result {
        Ok(()) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-done",
            Level::Success,
        )),
        Err(DisconnectError::NotConnected) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-not-connected",
            Level::Info,
        )),
        Err(DisconnectError::OpenFiles) if !force => DisconnectStep::ConfirmForce,
        Err(DisconnectError::RemoteChanged) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-changed",
            Level::Warning,
        )),
        Err(DisconnectError::InUse) => DisconnectStep::Toast(Outcome::new(
            "toast-disconnect-network-drive-in-use",
            Level::Warning,
        )),
        Err(DisconnectError::OpenFiles | DisconnectError::Other(_)) => DisconnectStep::Toast(
            Outcome::new("toast-disconnect-network-drive-failed", Level::Error),
        ),
    }
}

/// Turns a wording key into the body (`fl!` takes only literal keys, so each key is written out
/// separately). Only the failure uses `code`.
fn disconnect_message(key: &str, drive: &str, path: &str, code: &str) -> String {
    match key {
        "toast-disconnect-network-drive-done" => {
            crate::fl!(
                "toast-disconnect-network-drive-done",
                drive = drive,
                path = path
            )
        }
        "toast-disconnect-network-drive-not-connected" => {
            crate::fl!("toast-disconnect-network-drive-not-connected")
        }
        "toast-disconnect-network-drive-in-use" => {
            crate::fl!("toast-disconnect-network-drive-in-use")
        }
        "toast-disconnect-network-drive-changed" => {
            crate::fl!("toast-disconnect-network-drive-changed", drive = drive)
        }
        _ => crate::fl!(
            "toast-disconnect-network-drive-failed",
            drive = drive,
            code = code
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// If disconnecting fails, the "ejecting" mark is removed and the watching is restored. If it
    /// were forgotten, that letter would never be auto-refreshed afterwards. A double request is
    /// rejected by the mark (a disconnect does not run twice for the same letter).
    ///
    /// It uses process-wide state, so it uses V, which does not overlap with the other tests
    /// (ejecting uses R/S/T/U, watching uses Q).
    #[test]
    fn failed_disconnect_releases_the_watch_exclusion() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use std::path::Path;
        let mut state = create_test_state();
        let hwnd = HWND(std::ptr::null_mut());

        assert_eq!(removable_drives::begin_ejecting('V'), Some(vec!['V']));
        let refused = removable_drives::begin_ejecting('V').is_none();
        NetworkDriveController::on_disconnect_finished(
            &mut state,
            hwnd,
            'V',
            r"\\srv\share".to_string(),
            true,
            Err(DisconnectError::OpenFiles),
        );
        let released = !removable_drives::is_ejecting_path(Path::new(r"V:\a"));
        removable_drives::end_ejecting(&['V']);

        assert!(
            refused,
            "a double request for a letter being disconnected is rejected"
        );
        assert!(released, "on failure the watch exclusion is removed");
    }

    fn toast_of(step: DisconnectStep) -> Outcome {
        match step {
            DisconnectStep::Toast(outcome) => outcome,
            DisconnectStep::ConfirmForce => panic!("expected a toast but got the confirmation"),
        }
    }

    /// A refusal due to open files proceeds to the confirmation only when it has not been forced
    /// yet. If it is refused even when forced, the confirmation is not repeated and a failure is
    /// reported (the confirmation does not appear endlessly).
    #[test]
    fn open_files_goes_to_confirmation_only_before_forcing() {
        assert_eq!(
            disconnect_step(&Err(DisconnectError::OpenFiles), false),
            DisconnectStep::ConfirmForce
        );
        let forced = toast_of(disconnect_step(&Err(DisconnectError::OpenFiles), true));
        assert_eq!(
            forced.message_key(),
            "toast-disconnect-network-drive-failed"
        );
        assert_eq!(forced.level, Level::Error);
    }

    /// The wording and severity per result. "No connection" is already the desired state, so info;
    /// in use can be fixed by the user, so warning.
    #[test]
    fn outcomes_map_to_their_toasts() {
        let check = |result: Result<(), DisconnectError>, key: &str, level: Level| {
            let outcome = toast_of(disconnect_step(&result, false));
            assert_eq!(outcome.message_key(), key);
            assert_eq!(outcome.level, level, "{key}");
        };
        check(
            Ok(()),
            "toast-disconnect-network-drive-done",
            Level::Success,
        );
        check(
            Err(DisconnectError::NotConnected),
            "toast-disconnect-network-drive-not-connected",
            Level::Info,
        );
        check(
            Err(DisconnectError::InUse),
            "toast-disconnect-network-drive-in-use",
            Level::Warning,
        );
        check(
            Err(DisconnectError::Other(5)),
            "toast-disconnect-network-drive-failed",
            Level::Error,
        );
        // It was re-assigned and so was not disconnected. Even when forced, it does not go back to
        // the confirmation (PR#2557 P2).
        check(
            Err(DisconnectError::RemoteChanged),
            "toast-disconnect-network-drive-changed",
            Level::Warning,
        );
        assert!(matches!(
            disconnect_step(&Err(DisconnectError::RemoteChanged), true),
            DisconnectStep::Toast(_)
        ));
    }
}
