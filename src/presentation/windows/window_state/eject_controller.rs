//! Safe removal (ejecting) of drives (#1495).
//!
//! All entry points of ejecting (the command, the drive bar, the tree) converge on the single
//! [`EjectController::start`]. Device enumeration and eject requests
//! (`infrastructure::device_eject`) are I/O that can block, so they are **called only on a
//! background thread**. What the UI thread reads is only the cache of judgment results
//! (`application::removable_drives`) that the background wrote.
//!
//! # The flow of ejecting
//!
//! 1. Raise "ejecting" with `begin_ejecting` (this rejects a double request).
//! 2. Re-establish all windows' watching. `WatchState::allows` excludes what is under a drive being
//!    ejected, so the watch handles NextFiler itself holds are released (if held, it would make
//!    itself refuse the eject as "in use").
//! 3. Wait a little on a background thread (the `Drop` of a watcher thread does not wait for it to
//!    end, so the handles close late), and request the eject. A refusal for being in use is
//!    retried only a few times at short intervals.
//! 4. Return the result with [`AppMessage::DriveEjectFinished`] and report it with a toast.
//!    The toast names the drive by its display name, read by the eject thread itself just
//!    before the request (#3061): when the result arrives the drive has already left the tree
//!    and the drive bar, and the letter alone does not say which device it was.
//!    On success, "ejecting" is left (it comes off with the `WM_DEVICECHANGE` when the drive
//!    vanishes). On failure, it is removed and the watching is re-established.

use super::{DirWatcherController, WindowState};
use crate::application::removable_drives;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::device_eject::{self, EjectError, EjectFailure};
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use crate::presentation::windows::window_registry;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::HWND;

/// The interval to wait for the watch handles to close, and the interval to retry a refusal for
/// being in use.
const SETTLE: Duration = Duration::from_millis(300);
/// The upper limit on retries when refused as in use (`InUse`) (not counting the first attempt).
///
/// On a real USB stick one refusal takes about 0.3 seconds, and together with the interval about
/// 0.6 seconds per attempt. With 3 attempts the user learns the reason in about 2 seconds (5
/// attempts made them wait 3.6 seconds).
const MAX_RETRIES: u32 = 3;

/// Whether the probe thread is running.
static PROBE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
/// Whether a re-request came while it was running. Run once more after it ends.
static PROBE_RERUN: AtomicBool = AtomicBool::new(false);

pub struct EjectController;

impl EjectController {
    /// Updates the judgment of ejectable drives in the background.
    ///
    /// Re-requests during a run are merged into one (if one comes during a run, it runs just once
    /// more after the end).
    pub fn refresh_ejectable_async() {
        // The re-request mark is raised **before** looking at whether it is running. If raised
        // after, right after it looks running the probe thread could lower the mark and finish its
        // last check, and this re-request would vanish unpicked (a USB stick inserted during the
        // startup probe would not appear until the next device event). If raised first, since it
        // looked running, the thread's last `PROBE_RERUN.swap` is guaranteed to see this mark.
        PROBE_RERUN.store(true, Ordering::SeqCst);
        if PROBE_IN_FLIGHT.swap(true, Ordering::SeqCst) {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("nf-eject-probe".to_string())
            .spawn(|| {
                loop {
                    PROBE_RERUN.store(false, Ordering::SeqCst);
                    probe_ejectable_drives();
                    if PROBE_RERUN.swap(false, Ordering::SeqCst) {
                        continue;
                    }
                    PROBE_IN_FLIGHT.store(false, Ordering::SeqCst);
                    // A re-request that arrived just before the mark was lowered saw it as running,
                    // raised only RERUN and returned.
                    if PROBE_RERUN.swap(false, Ordering::SeqCst)
                        && !PROBE_IN_FLIGHT.swap(true, Ordering::SeqCst)
                    {
                        continue;
                    }
                    break;
                }
            })
            .is_ok();
        if !spawned {
            PROBE_IN_FLIGHT.store(false, Ordering::SeqCst);
        }
    }

    /// Starts ejecting the drive that holds the active pane's current folder (the command's entry
    /// point). If it is not a local drive-letter path, returns with a warning toast.
    pub fn eject_current_drive(state: &mut WindowState, hwnd: HWND) {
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
            Some(letter) => Self::start(state, hwnd, PathBuf::from(format!("{letter}:\\"))),
            None => Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-eject-no-drive")),
            ),
        }
    }

    /// Starts ejecting the drive of `drive_root` (`E:\`). The only entry point of ejecting.
    pub fn start(state: &mut WindowState, hwnd: HWND, drive_root: PathBuf) {
        let Some(letter) = device_eject::drive_letter_of(&drive_root) else {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-eject-no-drive")),
            );
            return;
        };
        // The toasts raised here, before the eject thread runs, name the drive by its letter: the
        // drive is still listed in the tree and the drive bar, and reading its display name would
        // be I/O on the UI thread. The result toast gets the name the eject thread reads (#3061).
        let label = format!("{letter}:");
        // Letters hanging off the same device (another partition, another slot of a card reader)
        // are also put into ejecting together. With just one letter, the watching that has another
        // letter open would remain and the eject would be refused.
        let Some(letters) = removable_drives::begin_ejecting(letter) else {
            Self::toast(
                state,
                ToastOptions::info(crate::fl!("toast-eject-busy", drive = label.as_str())),
            );
            return;
        };

        log::info!("eject of {label} requested (releasing watches on {letters:?})");

        // Release NextFiler's own watch handles. Unless re-established first, it would make itself
        // refuse the eject as "in use".
        Self::reapply_everywhere(state, hwnd, false);

        // HWND is not `Send`, so it is carried as an integer. Its only uses are re-resolving the
        // destination at completion (`alive_or_primary`) and `PostMessage`, and the thread side
        // does not operate that window. Even if the window closes first, `alive_or_primary`
        // switches to a live window, so nothing is posted to an invalid handle.
        let origin = hwnd.0 as isize;
        let root = drive_root.clone();
        let group = letters.clone();
        let spawned = std::thread::Builder::new()
            .name("nf-eject".to_string())
            .spawn(move || {
                // The device is pinned first and the name read from it, here, by the thread that
                // requests the eject, and **before** the request (#3061):
                // - every attempt (the first and each in-use retry) goes only to the pinned device,
                //   so a device that took over the letter meanwhile is neither removed nor named;
                // - the read has finished (and its handles are closed) before the request, so it
                //   never overlaps the request and makes it be refused as "in use";
                // - after a successful request the drive is gone and the name cannot be read.
                let pinned = device_eject::pin_eject_target(&root);
                let captured = capture_label(&root, letter);
                // The letter is resolved again by the name read, so the name is kept only if the
                // letter still points to the pinned device afterwards; otherwise it might be
                // another device's name, and the letter is the honest fallback.
                let label = match &pinned {
                    Ok(target) if device_eject::still_points_to(&root, target) => captured,
                    _ => drive_label(letter, None),
                };
                // The `Drop` of a watcher thread does not wait for it to end, so the handles close
                // late.
                std::thread::sleep(SETTLE);
                let result = pinned.and_then(|target| eject_with_retry(&root, &target));
                let preferred = HWND(origin as *mut _);
                // If the requesting window has closed, switch to a live window (re-resolve the
                // result's notification target at completion).
                if let Some(target) = window_registry::alive_or_primary(preferred) {
                    post_app_message(
                        target,
                        AppMessage::DriveEjectFinished {
                            drive: root,
                            label,
                            letters: group,
                            result,
                        },
                    );
                }
            })
            .is_ok();
        if !spawned {
            removable_drives::end_ejecting(&letters);
            Self::reapply_everywhere(state, hwnd, true);
            Self::toast(
                state,
                ToastOptions::error(crate::fl!("toast-eject-failed", drive = label.as_str())),
            );
        }
    }

    /// Receives the result of the eject request and tells the user
    /// ([`AppMessage::DriveEjectFinished`]).
    ///
    /// `label` is the name the eject thread read just before the request (#3061), and `letters`
    /// are the letters [`start`](Self::start) put into ejecting (all letters of the same device).
    pub fn on_finished(
        state: &mut WindowState,
        hwnd: HWND,
        drive: PathBuf,
        label: &str,
        letters: &[char],
        result: Result<(), EjectError>,
    ) {
        let root = drive.display();
        match &result {
            // On success, "ejecting" is left. It comes off with the `WM_DEVICECHANGE` when the
            // drive vanishes.
            Ok(()) => log::info!("eject of {root} ({label}) succeeded"),
            Err(error) => {
                removable_drives::end_ejecting(letters);
                Self::reapply_everywhere(state, hwnd, true);
                log::warn!(
                    "eject of {root} ({label}) failed: {:?} (veto: {:?}, detail: {})",
                    error.failure,
                    error.veto_name,
                    error.detail
                );
            }
        }
        Self::toast(state, finished_toast(label, &result));
    }

    /// Re-establishes this window's and the other windows' watching to the current policy.
    ///
    /// `resync` is raised when the exclusion is **put back** (an eject failure). Changes made while
    /// the watching was removed (a few seconds, including retries) do not arrive as events, and
    /// re-establishing does not re-list, so, like resuming auto-update (`toggle_auto_update`), they
    /// are taken in again by re-listing the file list and re-fetching the tree.
    ///
    /// Disconnecting a network drive (#1378, `NetworkDriveController`) also releases the watching
    /// with the same mark, so this is shared.
    pub(crate) fn reapply_everywhere(state: &mut WindowState, hwnd: HWND, resync: bool) {
        DirWatcherController::reapply_watch_policy(state, hwnd);
        if resync {
            DirWatcherController::resync_after_resume(state, hwnd);
        }
        for other in window_registry::all() {
            if other != hwnd {
                post_app_message(other, AppMessage::ReapplyWatchPolicy { resync });
            }
        }
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// Checks whether every drive is ejectable and replaces the whole cache (background thread only).
fn probe_ejectable_drives() {
    let drives = match crate::infrastructure::local_filesystem::query::list_drives() {
        Ok(drives) => drives,
        Err(e) => {
            log::warn!("eject probe: list_drives failed: {e:?}");
            return;
        }
    };
    // Also note the eject target's node (to exclude the other letters of the same device together).
    let ejectable: Vec<(char, u32)> = drives
        .iter()
        .filter_map(|root| {
            let root = std::path::Path::new(root);
            let letter = device_eject::drive_letter_of(root)?;
            let node = device_eject::resolve_eject_target(root).ok()?;
            Some((letter, node))
        })
        .collect();
    removable_drives::set_ejectable(ejectable);
}

/// Requests the eject. A refusal for being in use is retried at short intervals (background thread
/// only).
///
/// Because it may go through if we wait for the app-side handles to close late, or for a temporary
/// use (thumbnail generation, etc.) to end. Other classifications do not change by waiting, so they
/// return at once.
fn eject_with_retry(
    root: &std::path::Path,
    target: &device_eject::EjectTarget,
) -> Result<(), EjectError> {
    let mut retries = 0;
    loop {
        // Record how long one request was kept waiting. If there is a driver or resident software
        // that takes long to refuse, the number of retries translates directly into the user's
        // wait time.
        let started = std::time::Instant::now();
        let result = device_eject::request_eject(root, target);
        log::info!(
            "eject {}: attempt {} -> {:?} in {} ms",
            root.display(),
            retries + 1,
            result.as_ref().map_err(|e| e.failure),
            started.elapsed().as_millis()
        );
        match result {
            Err(e) if e.failure == EjectFailure::InUse && retries < MAX_RETRIES => {
                retries += 1;
                std::thread::sleep(SETTLE);
            }
            other => return other,
        }
    }
}

/// The name the result toast calls the drive by: its shell display name — the name the tree shows
/// (`SHGetFileInfoW`) — or the bare letter when it cannot be read (#3061).
///
/// Blocking-capable I/O on the drive: the eject thread only, before the eject request. A drive with
/// no media fails at once instead of asking for a disk.
fn capture_label(root: &std::path::Path, letter: char) -> String {
    use crate::infrastructure::drives_root_filesystem::{
        shell_display_name, with_fail_critical_errors,
    };
    // `SHGetFileInfoW` needs COM on the calling thread.
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let name = with_fail_critical_errors(|| shell_display_name(&root.to_string_lossy()));
    drive_label(letter, name)
}

/// The pure rule of [`capture_label`]: the display name (`USB DISK (E:)`, or the drive type and
/// letter when there is no label) wins, and `E:` is the fallback.
fn drive_label(letter: char, name: Option<String>) -> String {
    name.filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("{}:", letter.to_ascii_uppercase()))
}

/// The toast that reports the result, naming the drive by `label` — the name read before the
/// removal, never one rebuilt from the vanished drive (#3061).
fn finished_toast(label: &str, result: &Result<(), EjectError>) -> ToastOptions {
    let name = result
        .as_ref()
        .err()
        .and_then(|e| e.veto_name.as_deref())
        .unwrap_or_default();
    let message = eject_message(eject_toast_key(result), label, name);
    if result.is_ok() {
        ToastOptions::success(message)
    } else {
        ToastOptions::error(message)
    }
}

/// The i18n key corresponding to a result (a pure function).
fn eject_toast_key(result: &Result<(), EjectError>) -> &'static str {
    match result {
        Ok(()) => "toast-eject-done",
        Err(e) => match e.failure {
            EjectFailure::InUse if e.veto_name.is_some() => "toast-eject-in-use-by",
            EjectFailure::InUse => "toast-eject-in-use",
            EjectFailure::NotRemovable => "toast-eject-not-removable",
            EjectFailure::Rejected => "toast-eject-rejected",
            EjectFailure::Other => "toast-eject-failed",
        },
    }
}

/// Builds the wording from the key of [`eject_toast_key`]. `fl!` cannot be used unless the key is
/// a literal, so it is expanded per key.
fn eject_message(key: &str, drive: &str, name: &str) -> String {
    match key {
        "toast-eject-done" => crate::fl!("toast-eject-done", drive = drive),
        "toast-eject-in-use-by" => {
            crate::fl!("toast-eject-in-use-by", drive = drive, name = name)
        }
        "toast-eject-in-use" => crate::fl!("toast-eject-in-use", drive = drive),
        "toast-eject-not-removable" => crate::fl!("toast-eject-not-removable", drive = drive),
        "toast-eject-rejected" => crate::fl!("toast-eject-rejected", drive = drive),
        _ => crate::fl!("toast-eject-failed", drive = drive),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(failure: EjectFailure, veto_name: Option<&str>) -> Result<(), EjectError> {
        Err(EjectError {
            failure,
            veto_name: veto_name.map(str::to_string),
            detail: String::new(),
        })
    }

    /// The wording shown differs per result. For in use, the name-bearing one is chosen only when
    /// the party that refused is known.
    #[test]
    fn toast_key_follows_the_failure() {
        let cases = [
            (Ok(()), "toast-eject-done"),
            (
                err(EjectFailure::InUse, Some("app.exe")),
                "toast-eject-in-use-by",
            ),
            (err(EjectFailure::InUse, None), "toast-eject-in-use"),
            (
                err(EjectFailure::NotRemovable, None),
                "toast-eject-not-removable",
            ),
            (err(EjectFailure::Rejected, None), "toast-eject-rejected"),
            (err(EjectFailure::Other, None), "toast-eject-failed"),
        ];
        for (result, key) in cases {
            assert_eq!(eject_toast_key(&result), key, "{result:?}");
        }
    }

    /// The toast names the drive by the display name read before the removal and falls back to
    /// the letter only when there is none (#3061). If the name were dropped, a toast shown after
    /// the drive vanished would again say only `E:`.
    #[test]
    fn drive_label_prefers_the_captured_name() {
        assert_eq!(
            drive_label('E', Some("USB DISK (E:)".to_string())),
            "USB DISK (E:)"
        );
        assert_eq!(drive_label('e', None), "E:");
        assert_eq!(
            drive_label('E', Some("  ".to_string())),
            "E:",
            "a blank name is not a name"
        );
    }

    /// The eject thread reads the name the tree shows, not just the letter. `C:`, which CI always
    /// has, has a display name ending with `(C:)` (`Local Disk (C:)`, in the OS language). If the
    /// read were dropped (or COM were not initialized and it failed), this would be the bare `C:`.
    #[test]
    fn capture_label_reads_the_shell_display_name() {
        let label = capture_label(std::path::Path::new("C:\\"), 'C');
        assert_ne!(label, "C:", "the display name was not read");
        assert!(label.ends_with("(C:)"), "{label}");
    }

    /// The result toast names the drive by the label the eject thread carried, for success and for
    /// every refusal. If `on_finished` went back to rebuilding the name from the vanished drive's
    /// root, the toast would again say only the letter (the regression of #3061).
    #[test]
    fn finished_toast_names_the_drive_by_the_carried_label() {
        crate::tests::i18n::init_i18n();
        let label = "USB DISK (E:)";
        let results = [
            Ok(()),
            err(EjectFailure::InUse, Some("app.exe")),
            err(EjectFailure::InUse, None),
            err(EjectFailure::NotRemovable, None),
            err(EjectFailure::Rejected, None),
            err(EjectFailure::Other, None),
        ];
        for result in results {
            let toast = finished_toast(label, &result);
            assert!(
                toast.message.contains(label),
                "{result:?}: {}",
                toast.message
            );
        }
    }

    /// On failure, the watching of **all letters** excluded at the start is restored, and on
    /// success the exclusion is left (it comes off with the `WM_DEVICECHANGE` when the drive
    /// vanishes). Removing it on success would go and re-establish the watching on a drive that is
    /// about to vanish. If it were forgotten on failure, that drive would never be auto-refreshed
    /// afterwards.
    ///
    /// It uses process-wide state, so it uses letters (R/S/T/U) that do not overlap with other
    /// tests.
    #[test]
    fn finishing_releases_the_group_only_on_failure() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use std::path::Path;
        let mut state = create_test_state();
        let hwnd = HWND(std::ptr::null_mut());

        removable_drives::set_ejectable([('R', 41), ('S', 41)]);
        assert_eq!(removable_drives::begin_ejecting('R'), Some(vec!['R', 'S']));
        EjectController::on_finished(
            &mut state,
            hwnd,
            PathBuf::from(r"R:\"),
            "R:",
            &['R', 'S'],
            err(EjectFailure::InUse, None),
        );
        let released = !removable_drives::is_ejecting_path(Path::new(r"R:\a"))
            && !removable_drives::is_ejecting_path(Path::new(r"S:\a"));

        removable_drives::set_ejectable([('T', 42), ('U', 42)]);
        assert_eq!(removable_drives::begin_ejecting('T'), Some(vec!['T', 'U']));
        EjectController::on_finished(
            &mut state,
            hwnd,
            PathBuf::from(r"T:\"),
            "T:",
            &['T', 'U'],
            Ok(()),
        );
        let kept = removable_drives::is_ejecting_path(Path::new(r"U:\a"));
        removable_drives::end_ejecting(&['T', 'U']);
        removable_drives::set_ejectable(std::iter::empty());

        assert!(
            released,
            "on failure the exclusion of all letters of the same device is removed"
        );
        assert!(
            kept,
            "on success the exclusion is left until the drive vanishes"
        );
    }
}
