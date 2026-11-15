use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
use crate::presentation::dialogs::service::DialogService;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

/// The Win32 implementation of `JobUiDelegate`. Shows the overwrite-conflict dialog from a worker
/// thread.
///
/// Showing the dialog is delegated to `DialogService`, isolating the Win32 dependency (the parent
/// HWND) here. The parent window is fixed at construction (the main window's handle does not change
/// for the app's lifetime), so it is held as an `isize`.
///
/// # This is an intentional exception: "running a modal loop on a worker thread" (#1958)
///
/// [`ask_overwrite`] / [`ask_archive_password`] reach `DialogHelper::run_modal_loop`, but they are
/// **not deviating from the borrow rules (#1940 / #1942 / #1957); they are out of scope to begin
/// with** — `GetMessageW` pumps only the queue of the thread that called it, so the UI thread's
/// `wnd_proc` is not re-entered, and `WindowState` is not `Send`, so a borrow never crosses the
/// thread. `without_spawned_threads` in `tests/common/fn_scan.rs` cuts this boundary structurally
/// (what `the_scanner_stops_at_thread_boundaries` in `modal_dialog_borrow_test` pins is **the way
/// it cuts**; there is no check that names this type's route. The anchor is the other one below,
/// `auth_orchestrator::run_login`).
///
/// There is **one more** route that runs a modal loop from outside the UI thread —
/// `run_login` in `command_handler/auth_orchestrator.rs` opens an `AuthWaitDialog` inside a
/// `std::thread::spawn` (the parent is likewise the main window). It is the same family, but the
/// 4 points below have been **measured only for this one**.
///
/// The behavior **as a dialog whose parent is owned by another thread** was measured on a real
/// machine in #1958 (showing `NextFilerOverwriteConfirmDialog` in a cross-copy from an archive to
/// local, observed from an external process). There is **no difference** from a modal opened by the
/// UI thread (the control is `NextFilerAboutDialog`):
///
/// - `EnableWindow(parent, FALSE)` takes effect across threads (while shown,
///   `IsWindowEnabled(main)` is `FALSE`, and it returns to `TRUE` when closed)
/// - The input queues are attached. Even if the parent (owner) is a window of another thread, the
///   UI thread's and the worker's `GetGUIThreadInfo` return the same `hwndActive` / `hwndFocus`. In
///   the z-order too the dialog is in front of the parent, and after it closes the
///   `SetFocus(parent)` of `restore_parent_and_close` takes effect and the focus returns to the
///   main window. There is no need to set up `AttachThreadInput` ourselves
/// - There is a route where the parent is destroyed first. `WM_CLOSE` calls `DestroyWindow` without
///   looking at running jobs (`main_window/lifecycle.rs`), so the order splits into two cases:
///   **(a) closed, then asked** — the progress dialog of a cross transfer is modeless and does not
///   disable the main window, so it can be closed normally while the job runs (measured: the
///   process exits within 1 second of `WM_CLOSE`, cut off at 115 of 401 items, no hang). Even
///   when it reaches here, `CreateWindowExW` fails and it just falls to `OverwriteChoice::Cancel` /
///   `None`, without entering the modal loop.
///   **(b) opened, then closed** — disabling refuses only user input, and a posted `WM_CLOSE` gets
///   through, so this can also be reached (not measured). The outcome is to leave on the
///   `!IsWindow(handle)` of `run_modal_loop` and return the default `Cancel` / `None`. This type
///   holds only an `Arc<dyn DialogService>` and an `isize` and does not touch `WindowState`, so it
///   never grabs something already freed
/// - **Two job-originated modals never appear at once.** [`ask_overwrite`] and
///   [`ask_archive_password`] pass through the gate this type holds (`modal_gate`), and **the next
///   one does not open until one closes** — the second worker just waits at the gate and does not
///   enter its own modal loop. The types that call `JobContext::ui` are 6: `CopyJob` / `MoveJob` /
///   `ExtractJob` / `SyncApplyJob` / `CreateLinksJob` (#1342) / `DiffFetchJob` (#1382; asks for the
///   encrypted archive's key in the fetch for the diff tool) (`tests/job_ui_modal_premise_test.rs`
///   pins the set), and all of them reach **this one instance** through `Arc<dyn JobUiDelegate>`,
///   so a single gate here covers every route.
///
///   Before #1475, the grounds for the exclusion were that the 4 types of the time all implemented
///   no `lane()` and used the default `JobLane::Exclusive` (at the time, serial execution by a
///   single worker). The Exclusive lane came to run jobs whose keys do not intersect in parallel
///   (the `JobManager` dispatcher), which made it possible for separate worker threads to open
///   modals against the same parent at once, so the exclusion was separated from the lane and put
///   here. **The Win32 behavior when "two separate threads hold the same parent at once" has not
///   been measured** — instead of measuring it, the structure makes it not happen (what
///   `modal_parent` counts is nesting; two at once is not assumed).
///
/// On the other hand, it **can overlap with a modal opened by the UI thread**. While a worker's
/// modal is showing, the UI thread keeps running its normal main loop, and what
/// `EnableWindow(FALSE)` refuses is only user input — an already-posted `AppMessage` is still
/// delivered to `wnd_proc`, and another one opens from there. There was a defect where, with them
/// overlapping, closing the inner one re-enabled the main window, but it was **not specific to
/// worker threads** — the same happened when nesting on the UI thread alone (the control was
/// measured in #1958). The cause was that the `EnableWindow` in `run_modal_loop` does not count
/// nesting, and in #1973 [`modal_parent`](crate::presentation::dialogs::modal_parent) was
/// reworked to hold, per parent, "the set of dialogs that are holding it down". What is not
/// counted here (OS modals) is described in that module's doc.
///
/// [`ask_overwrite`]: JobUiDelegate::ask_overwrite
/// [`ask_archive_password`]: JobUiDelegate::ask_archive_password
pub struct Win32JobUiDelegate {
    dialog_service: Arc<dyn DialogService>,
    hwnd: isize,
    /// The gate of job-originated modals (#1475). Held only while a dialog is showing, and the
    /// next worker that wants to ask waits here. It guards only "one at a time"; the order does not
    /// matter.
    modal_gate: std::sync::Mutex<()>,
}

impl Win32JobUiDelegate {
    pub fn new(dialog_service: Arc<dyn DialogService>, hwnd: HWND) -> Self {
        Self {
            dialog_service,
            hwnd: hwnd.0 as isize,
            modal_gate: std::sync::Mutex::new(()),
        }
    }

    /// Takes the gate. The contents are `()`, so there is nothing that carries over the poisoning
    /// (another worker panicked while showing a dialog), and it is let through as is — propagating
    /// the panic here would make every later job unable to ask because of one job's accident.
    fn enter_modal(&self) -> std::sync::MutexGuard<'_, ()> {
        self.modal_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl JobUiDelegate for Win32JobUiDelegate {
    fn ask_overwrite(&self, conflict: &ConflictInfo, multiple: bool) -> OverwriteChoice {
        if self.hwnd == 0 {
            // With the window undetermined (equivalent to headless) it cannot ask, so it overwrites
            return OverwriteChoice::Overwrite;
        }
        let parent = HWND(self.hwnd as *mut _);
        let _gate = self.enter_modal();
        // Attention (#2669). Request it inside the gate — while waiting at the gate it has not
        // asked yet.
        crate::presentation::windows::attention::request_from_worker(parent);
        // Passing null for h_font makes the dialog side create the default font (Body 14px)
        self.dialog_service.show_overwrite_confirm_dialog(
            parent,
            conflict,
            HFONT(std::ptr::null_mut()),
            multiple,
        )
    }

    fn ask_archive_password(&self, archive_name: &str, retry: bool) -> Option<String> {
        if self.hwnd == 0 {
            // With the window undetermined (equivalent to headless) there is nobody to ask.
            // **Do not guess** — unlike the overwrite default (`Overwrite`), a key has no "safe
            // default".
            return None;
        }
        let parent = HWND(self.hwnd as *mut _);
        let _gate = self.enter_modal();
        crate::presentation::windows::attention::request_from_worker(parent);
        let prompt = if retry {
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
        } else {
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
        };
        self.dialog_service.show_archive_password_dialog(
            parent,
            archive_name,
            prompt,
            HFONT(std::ptr::null_mut()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::job_ui::{ConflictInfo, ConflictSide};
    use crate::tests::mocks::MockDialogService;

    fn side(size: u64) -> ConflictSide {
        ConflictSide {
            size: Some(size),
            modified: None,
            is_dir: false,
            subkind: None,
        }
    }

    #[test]
    fn the_conflict_reaches_the_dialog_unchanged() {
        // The comparison material (#801) is gathered on the worker thread side and carried to the
        // dialog. If it fell to just the name here, the dialog could not show the size and
        // modified-time rows.
        let service = std::sync::Arc::new(MockDialogService::new());
        service.push_overwrite_result(OverwriteChoice::KeepBoth);
        // A dummy HWND whose contents are not touched. If it is not 0 it is treated as "window
        // determined".
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::dangling_mut()));

        let conflict = ConflictInfo::new("a.txt", side(10), side(20));
        assert_eq!(
            delegate.ask_overwrite(&conflict, true),
            OverwriteChoice::KeepBoth
        );

        let seen = service.overwrite_conflicts.lock().unwrap();
        assert_eq!(seen.as_slice(), &[conflict]);
    }

    /// A request to ask for the password reaches the dialog as is (#1397).
    #[test]
    fn the_archive_name_and_retry_flag_reach_the_dialog() {
        let service = std::sync::Arc::new(MockDialogService::new());
        service.push_archive_password_result(Some("hunter2".to_string()));
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::dangling_mut()));

        assert_eq!(
            delegate.ask_archive_password("secret.zip", true),
            Some("hunter2".to_string())
        );
        assert_eq!(
            service.archive_password_calls.lock().unwrap().as_slice(),
            &[(
                "secret.zip".to_string(),
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
            )]
        );
    }

    /// **With no window, it aborts without asking** (#1397).
    ///
    /// Unlike the overwrite default (`Overwrite`), a key has no "safe default". Returning an empty
    /// string and moving on would add one extra round trip on the route that tries to open the
    /// encrypted archive without a key and fails.
    #[test]
    fn a_missing_window_never_asks_for_a_password() {
        let service = std::sync::Arc::new(MockDialogService::new());
        service.push_archive_password_result(Some("never used".to_string()));
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::null_mut()));

        assert_eq!(delegate.ask_archive_password("secret.zip", false), None);
        assert!(service.archive_password_calls.lock().unwrap().is_empty());
    }

    /// **The second job-originated modal does not open until the first closes** (#1475).
    ///
    /// Keep the first open (a mock with a gate), run the second worker, and check with an upper
    /// bound that it "does not reach the entrance". Without the gate the second reaches the
    /// entrance at once, and the sequence becomes `enter, enter`. The deadline stays short because
    /// it is a negative check (#1689).
    #[test]
    fn a_second_job_modal_waits_for_the_first_to_close() {
        let service = std::sync::Arc::new(MockDialogService::new());
        service.hold_overwrite_dialogs();
        let delegate = std::sync::Arc::new(Win32JobUiDelegate::new(
            service.clone(),
            HWND(std::ptr::dangling_mut()),
        ));
        let events = || service.overwrite_events.lock().unwrap().clone();
        let ask = |name: &'static str| {
            let delegate = delegate.clone();
            std::thread::spawn(move || delegate.ask_overwrite(&ConflictInfo::named(name), true))
        };

        let first = ask("a.txt");
        crate::tests::wait::until(|| events().len() == 1, "entrance of the first dialog");
        let second = ask("b.txt");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(
            events(),
            vec!["enter"],
            "the second reached the entrance while the first was open"
        );

        service.release_overwrite_dialogs();
        first.join().unwrap();
        second.join().unwrap();
        assert_eq!(events(), vec!["enter", "exit", "enter", "exit"]);
    }

    #[test]
    fn a_missing_window_overwrites_without_asking() {
        // With the HWND undetermined (equivalent to headless) there is nobody to ask, so no dialog
        // opens.
        let service = std::sync::Arc::new(MockDialogService::new());
        let delegate = Win32JobUiDelegate::new(service.clone(), HWND(std::ptr::null_mut()));

        assert_eq!(
            delegate.ask_overwrite(&ConflictInfo::named("a.txt"), true),
            OverwriteChoice::Overwrite
        );
        assert!(service.overwrite_conflicts.lock().unwrap().is_empty());
    }
}
