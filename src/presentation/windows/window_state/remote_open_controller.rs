//! Opening a remote file in the app associated with it (#2880, the fetch branch of
//! `FileExecuteController::open_directly`).
//!
//! A file system that can neither hand an OS path to the shell (`as_shell_actionable`) nor give a
//! URL to a browser or Office (`as_web_openable`) — SFTP, FTP, S3, MEGA, WPD, the inside of an
//! archive — has nothing an external app could open. Such a file is fetched into a temporary
//! folder and that copy is opened instead.
//!
//! # Flow
//!
//! 1. **Fetch** — a job copies the file to `%TEMP%\nextfiler-open\<session>\<name>`
//!    ([`request_open_fetch`]). The name keeps the extension, so the association works. The job
//!    runs on the concurrent lane with the progress dialog and cancel, like the fetches for the
//!    diff tool (#1382) and for editing (#1458).
//! 2. **Open** — when the job succeeds, the copy is executed through the local file system's
//!    shell capability (the same default action as a local file), and a toast says that it is a
//!    read-only copy.
//!
//! # Edits
//!
//! The copy is **read-only** and is not written back. Saving is refused by the app at the moment
//! of saving, so an edit is never silently lost; editing with write-back is `E`
//! (`RemoteEditController`). Watching every opened file for saves would ask about write-back for
//! images, videos and the like, which the user only meant to look at.
//!
//! # Programs and scripts
//!
//! The copy is opened with the default action whatever its kind, as a local file is. The fetch job
//! marks it with the **Mark of the Web** (`Zone.Identifier`) first (#2896), so a program or a
//! script shows the Windows security prompt or SmartScreen before it runs, as a downloaded one
//! does. The zone is the source's `FileSystem::fetched_copy_zone`: the Internet zone for a remote
//! file system, and for an archive entry the mark of the physical archive at the root (none when
//! that archive has none). A copy whose mark cannot be written is not opened.
//!
//! # Cleanup
//!
//! When the app closes the copy is unknown (many apps read the file and close it at once, some
//! keep it open for days). Sessions older than [`diff_temp::OPEN_STALE_AFTER`] are removed at
//! start-up and each time a file is opened this way. A session whose fetch failed or was
//! cancelled, or whose launch failed, is removed at once (nothing has it open).
//!
//! [`request_open_fetch`]: crate::application::job_manager::JobManager::request_open_fetch

use super::{FileExecuteController, FileOperationController, OpLabel, WindowState};
use crate::application::job_manager::{DiffFetchTarget, JobId};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::infrastructure::diff_temp;
use crate::presentation::components::toast_notification::ToastOptions;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// What is kept while the fetch job runs ([`RemoteOpenState::take_fetch`]). The completion
/// notice carries only the result, so the material for opening is kept here.
pub struct PendingOpenFetch {
    /// The fetched copy, which is opened.
    local: PathBuf,
    /// The session folder holding the copy (removed when the copy is not opened).
    session_dir: PathBuf,
    /// The display name, for the toast.
    name: String,
    /// Whether *Edit* (`E`) can write the item back (`as_writable`). A nested archive or an
    /// archive other than ZIP cannot, and pointing the user at `E` there only gets a refusal.
    editable: bool,
}

/// The per-window state of opening remote files (`state.ui.remote_opens`).
pub struct RemoteOpenState {
    /// Where sessions are made. Always [`diff_temp::open_root`] outside tests; a test points it
    /// at a temporary folder so that it does not write into the real `%TEMP%`.
    pub(crate) root: PathBuf,
    /// The running fetch jobs (`op_type = FETCH_FOR_OPEN`).
    pending_fetch: HashMap<JobId, PendingOpenFetch>,
}

impl Default for RemoteOpenState {
    fn default() -> Self {
        Self {
            root: diff_temp::open_root(),
            pending_fetch: HashMap::new(),
        }
    }
}

impl RemoteOpenState {
    /// Takes out what was kept for a fetch job (on every outcome, so no entry is left behind).
    pub(crate) fn take_fetch(&mut self, job_id: JobId) -> Option<PendingOpenFetch> {
        self.pending_fetch.remove(&job_id)
    }

    /// The fetches waiting for their job (tests only).
    #[cfg(test)]
    pub(crate) fn pending_locals(&self) -> Vec<PathBuf> {
        self.pending_fetch
            .values()
            .map(|pending| pending.local.clone())
            .collect()
    }
}

pub struct RemoteOpenController;

impl RemoteOpenController {
    /// Submits the job that fetches `path` on `fs` to a new session, to be opened when it is done.
    ///
    /// `path` is the form `fs` takes (the result of `open_target`), so an ID-based file system
    /// reads the item itself, not a name looked up again. The size is left to the job (`0`): not
    /// every entry carries the row, and the job asks `get_item` once for the progress total.
    pub(crate) fn start(
        state: &mut WindowState,
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        name: &str,
    ) {
        let root = state.ui.remote_opens.root.clone();
        // Start-up alone is not enough: with the app kept resident (#1441) the next start may be
        // days away. Only sessions older than the limit are removed, so the one made below and
        // copies opened recently are not touched.
        {
            let root = root.clone();
            std::thread::spawn(move || {
                diff_temp::sweep_stale(
                    &root,
                    std::time::SystemTime::now(),
                    diff_temp::OPEN_STALE_AFTER,
                );
            });
        }
        let session_dir = diff_temp::new_session_dir(&root);
        let local = session_dir.join(diff_temp::sanitize_file_name(name));
        let editable = fs.as_writable().is_some();
        let target = DiffFetchTarget {
            fs,
            path,
            name: name.to_string(),
            size: 0,
            dest: local.clone(),
            digest: None,
        };

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-fetch-for-open"
        )));
        // The id is taken out of the closure to key what is kept (as for the diff and edit
        // fetches). No undo context: fetching changes nothing that is shown.
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_open_fetch(target);
            submitted = Some(id);
            Some(id)
        });
        match submitted {
            Some(id) => {
                state.ui.remote_opens.pending_fetch.insert(
                    id,
                    PendingOpenFetch {
                        local,
                        session_dir,
                        name: name.to_string(),
                        editable,
                    },
                );
            }
            None => Self::remove_session(&session_dir),
        }
    }

    /// The fetch job finished. On success the copy is opened; otherwise (failure, cancel) the
    /// session is removed. The failure itself has already been reported by the generic route.
    ///
    /// Called by `FileOperationController` after the progress dialog is closed.
    ///
    /// The copy carries the Mark of the Web (#2896), so the shell shows its security warning in a
    /// nested message loop before running it. The launch is therefore **posted**
    /// ([`ShellLaunch::FetchedCopy`]) and made with no borrow of `WindowState` (#3073); this
    /// function only fixes the material. The rest is [`Self::after_launch`].
    ///
    /// [`ShellLaunch::FetchedCopy`]: super::file_execute_controller::ShellLaunch::FetchedCopy
    pub(crate) fn on_fetch_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingOpenFetch,
        result: &Result<(), AppError>,
    ) {
        if result.is_err() {
            Self::remove_session(&pending.session_dir);
            return;
        }
        // The copy is a local file, so it is opened by the local file system, the same default
        // action as any local file.
        let fs = state.services.file_system.clone();
        FileExecuteController::post_shell_launch(
            window,
            super::file_execute_controller::ShellLaunch::FetchedCopy { fs, pending },
        );
    }

    /// The path of the copy to launch (read by the delivery target).
    pub(crate) fn local_path(pending: &PendingOpenFetch) -> &Path {
        &pending.local
    }

    /// What follows the launch of a fetched copy, **apart from what needs the window state**.
    ///
    /// A cancel or a failure removes the session (the copy was not opened) and reports a real
    /// failure; neither needs `WindowState`, so it is done even when the window was closed
    /// during the shell's security warning — otherwise the session would wait for the stale
    /// sweep. On success the message of the toast is returned; the caller shows it only if the
    /// window is still there.
    pub(crate) fn after_launch(
        window: HWND,
        pending: PendingOpenFetch,
        launched: Result<(), AppError>,
    ) -> Option<String> {
        match launched {
            Ok(()) => Some(Self::opened_message(&pending.name, pending.editable)),
            // The user pressed Cancel on the security warning the shell shows before running a
            // copy with the Mark of the Web (#2904). Nothing failed, so nothing is reported; the
            // copy was not opened, so the session goes as for a failure.
            Err(AppError::OperationCancelled) => {
                Self::remove_session(&pending.session_dir);
                None
            }
            Err(error) => {
                Self::remove_session(&pending.session_dir);
                FileExecuteController::notify_error(window, &error);
                None
            }
        }
    }

    /// Shows the toast after a fetched copy was opened.
    pub(crate) fn show_opened_toast(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(message));
        }
    }

    /// The toast after opening: it points at *Edit* only where *Edit* can write the item back.
    fn opened_message(name: &str, editable: bool) -> String {
        if editable {
            crate::fl!("toast-remote-open-read-only", name = name)
        } else {
            crate::fl!("toast-remote-open-read-only-no-write-back", name = name)
        }
    }

    fn remove_session(session_dir: &Path) {
        if let Err(e) = diff_temp::remove_session(session_dir)
            && session_dir.exists()
        {
            log::warn!(
                "cannot remove the temporary folder of an opened file (the stale sweep removes it): {session_dir:?}: {e}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_observing_dialogs, create_test_state_with_fs,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;

    /// A fetched copy in its own session, as the job leaves it (read-only).
    fn fetched(root: &Path) -> PendingOpenFetch {
        let session_dir = diff_temp::new_session_dir(root);
        let local = session_dir.join("notes.txt");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(&local, b"x").unwrap();
        diff_temp::mark_read_only(&local).unwrap();
        PendingOpenFetch {
            local,
            session_dir,
            name: "notes.txt".to_string(),
            editable: true,
        }
    }

    /// A launch that fails removes the session (nothing has the copy open) — here the local file
    /// system has no shell capability, so there is nothing to open the copy with.
    #[test]
    fn failed_launch_removes_the_session() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]));
        let mut state = create_test_state_with_fs(local_fs);
        let temp = tempfile::tempdir().unwrap();
        let pending = fetched(temp.path());
        let session_dir = pending.session_dir.clone();

        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            RemoteOpenController::on_fetch_complete(s, w, pending, &Ok(()))
        });

        assert!(
            !session_dir.exists(),
            "the session of a copy that could not be opened is left behind"
        );
    }

    /// A launch the user cancelled at the security warning removes the session **without an
    /// error** (#2904). Before, the cancel came back as "ShellExecuteW failed with error code: 5".
    #[test]
    fn cancelled_launch_removes_the_session_silently() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(local_fs.clone());
        let temp = tempfile::tempdir().unwrap();
        let pending = fetched(temp.path());
        let session_dir = pending.session_dir.clone();
        local_fs
            .execute_errors
            .lock()
            .unwrap()
            .insert(pending.local.clone(), || AppError::OperationCancelled);

        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            RemoteOpenController::on_fetch_complete(s, w, pending, &Ok(()))
        });

        assert!(
            !session_dir.exists(),
            "the session of a copy whose launch was cancelled is left behind"
        );
        assert!(
            dialog.error_calls.lock().unwrap().is_empty(),
            "a cancel at the security warning is not an error: {:?}",
            dialog.error_calls.lock().unwrap()
        );
    }

    /// When the window is closed inside the security warning of a fetched copy, the cleanup that
    /// needs no window still happens (#3073).
    ///
    /// The launch is posted and its follow-up skips everything that needs the window state once
    /// the window is gone — but removing the session of a copy that was not opened needs none, and
    /// leaving it would keep the copy until the stale sweep. A copy that was opened keeps its
    /// session either way (the app may still be reading it).
    #[test]
    fn a_window_closed_during_the_warning_still_settles_the_session() {
        use crate::tests::modal_pump::simulate_window_destroyed;

        for cancelled in [true, false] {
            let local_fs = Arc::new(
                MockFileSystem::new(vec![])
                    .shell_actionable()
                    .on_shell_dialog(simulate_window_destroyed),
            );
            let mut state = create_test_state_with_fs(local_fs.clone());
            let temp = tempfile::tempdir().unwrap();
            let pending = fetched(temp.path());
            let session_dir = pending.session_dir.clone();
            if cancelled {
                local_fs
                    .execute_errors
                    .lock()
                    .unwrap()
                    .insert(pending.local.clone(), || AppError::OperationCancelled);
            }

            crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
                RemoteOpenController::on_fetch_complete(s, w, pending, &Ok(()))
            });

            assert!(
                local_fs
                    .get_calls()
                    .iter()
                    .any(|c| matches!(c, CallLog::Execute(_))),
                "cancelled: {cancelled}: the copy was not handed to the shell"
            );
            assert_eq!(
                session_dir.exists(),
                !cancelled,
                "cancelled: {cancelled}: the session was not settled as for an open window"
            );
            let _ = diff_temp::remove_session(&session_dir);
        }
    }

    /// A launch that really fails still reports it — the cancel above must not swallow failures.
    #[test]
    fn failed_launch_still_reports() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(local_fs.clone());
        let temp = tempfile::tempdir().unwrap();
        let pending = fetched(temp.path());
        let session_dir = pending.session_dir.clone();
        local_fs
            .execute_errors
            .lock()
            .unwrap()
            .insert(pending.local.clone(), || {
                AppError::Io(std::io::Error::other("ShellExecuteExW failed"))
            });

        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            RemoteOpenController::on_fetch_complete(s, w, pending, &Ok(()))
        });

        assert!(
            !session_dir.exists(),
            "the failed copy's session is left behind"
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "a real launch failure must be reported"
        );
    }

    /// Where *Edit* cannot write the item back, the toast does not point at it.
    #[test]
    fn the_toast_points_at_edit_only_where_it_can_write_back() {
        assert_ne!(
            RemoteOpenController::opened_message("a.txt", true),
            RemoteOpenController::opened_message("a.txt", false)
        );
    }

    /// A failed or cancelled fetch removes its session: nothing has the copy open.
    #[test]
    fn failed_open_fetch_removes_the_session() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(local_fs.clone());
        let temp = tempfile::tempdir().unwrap();
        let pending = fetched(temp.path());
        let session_dir = pending.session_dir.clone();

        RemoteOpenController::on_fetch_complete(
            &mut state,
            HWND::default(),
            pending,
            &Err(AppError::OperationCancelled),
        );

        assert!(
            !session_dir.exists(),
            "the session of a cancelled fetch is left behind"
        );
        assert!(
            !local_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "a copy that was not fetched must not be opened: {:?}",
            local_fs.get_calls()
        );
    }

    /// A finished fetch opens the copy through the local file system and keeps the session (the
    /// app may still be reading it; the stale sweep removes it later).
    #[test]
    fn finished_open_fetch_opens_the_copy_and_keeps_it() {
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(local_fs.clone());
        let temp = tempfile::tempdir().unwrap();
        let pending = fetched(temp.path());
        let local = pending.local.clone();
        let session_dir = pending.session_dir.clone();

        // The launch is posted (#3073), so it is run through to delivery.
        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            RemoteOpenController::on_fetch_complete(s, w, pending, &Ok(()))
        });

        assert!(
            local_fs
                .get_calls()
                .contains(&CallLog::Execute(local.clone())),
            "the fetched copy is opened by the local file system: {:?}",
            local_fs.get_calls()
        );
        assert!(local.exists(), "the opened copy must not be removed");
        let _ = diff_temp::remove_session(&session_dir);
    }
}
