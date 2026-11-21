//! Editing a remote file (#1458, the non-local branch of `E`).
//!
//! # Flow
//!
//! 1. **Fetch** — submit a job that fetches the target to
//!    `%TEMP%\nextfiler-edit\<session>\<name>` ([`request_edit_fetch`]). The SHA-256 of the
//!    content is taken together with the fetch, and it becomes the baseline value.
//! 2. **Launch** — once the fetch is done, launch the external editor **with a process handle**
//!    (`[editor] command` if there is one, otherwise the `edit` verb).
//! 3. **Detecting a save** — watch the session folder with a [`DirectoryWatcher`], take a hash on
//!    the watcher thread at every change and post [`AppMessage::RemoteEditSaved`]. If it has
//!    changed, ask whether to write it back ([`ModalDialogKind::RemoteEditUpload`]), and on
//!    [Yes] submit an overwriting transfer.
//! 4. **End** — [`ProcessExitWaiter`] waits for the process to end and posts
//!    [`AppMessage::RemoteEditProcessExited`] with the hash at the time of exit. A single-instance
//!    editor (the launched process hands over to an existing window and ends right away) is
//!    recognized by the decision ([`RemoteEditSession`]) from the fact that it "ended in a short
//!    time without changing the content", and the watching continues.
//!
//! **Detecting a save is the main mechanism** because the end of the process alone cannot pick up
//! any edit with a single-instance editor (VS Code, Notepad++, the Windows 11 Notepad, etc.). The
//! end is used only as the signal to close the session, and when it cannot be followed (no handle
//! is returned, or a hand-over), the watching continues until the window is closed.
//!
//! # Separating the decision from the side effects
//!
//! "Whether to ask, whether to write back, whether to close" is decided by [`RemoteEditSession`]
//! (a pure decision in the application layer), and this code only posts, submits and cleans up
//! according to that result.
//!
//! # Cleanup of the temporary copy
//!
//! The `Drop` of [`ActiveRemoteEdit`] handles it in one place. If there is no change that has not
//! been written back, it deletes the copy; if there is, it **does not delete** it (the user's
//! edit exists only in the temporary copy). What is left is deleted by the cleanup at startup
//! ([`diff_temp::EDIT_STALE_AFTER`]). Closing the window goes through the same `Drop`.
//!
//! [`request_edit_fetch`]: crate::application::job_manager::JobManager::request_edit_fetch
//! [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher
//! [`ProcessExitWaiter`]: crate::infrastructure::process_exit_wait::ProcessExitWaiter
//! [`AppMessage::RemoteEditSaved`]: crate::presentation::windows::main_window::app_message::AppMessage::RemoteEditSaved
//! [`AppMessage::RemoteEditProcessExited`]: crate::presentation::windows::main_window::app_message::AppMessage::RemoteEditProcessExited
//! [`ModalDialogKind::RemoteEditUpload`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::RemoteEditUpload

use super::{FileExecuteController, FileOperationController, OpLabel, WindowState};
use crate::application::job_manager::{DiffFetchTarget, JobId};
use crate::application::remote_edit::{
    AnswerDecision, ContentHash, EndOutcome, ExitDecision, RemoteEditSession, SaveDecision,
    UploadFollowUp,
};
use crate::domain::FileSystem;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::diff_temp;
use crate::infrastructure::directory_watcher::DirectoryWatcher;
use crate::infrastructure::process_exit_wait::ProcessExitWaiter;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::core::Owned;

/// The identifier of one editing session (numbered per window).
pub type RemoteEditId = u64;

/// The window in which save notifications are gathered. An editor's save arrives as multiple
/// changes, such as "write to a temporary file and rename", so the notifications are gathered and
/// the hash is taken only once.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

/// The material for one remote edit, decided by the judgment of `E` (`edit_action`).
pub(crate) struct RemoteEditRequest {
    /// The FS where the target lives (already resolved per row by `open_target`).
    pub fs: Arc<dyn FileSystem>,
    /// The path in the form `fs` accepts. Both the fetch and the write-back **use this as it
    /// is** — for an ID-based FS (`gdrive://{id}`) it points at the real entity and is not looked
    /// up again by name, so it never writes to a different file with the same name (PR#2568
    /// review P1).
    pub path: PathBuf,
    /// The display name (the source of the temporary file name and the confirmation wording).
    pub name: String,
    /// The size the list holds (the total for the fetch's progress).
    pub size: u64,
    /// The location shown in the confirmation wording (the item's parent folder). **Used for
    /// display only** — the write-back destination is [`path`](Self::path). For a row where it is
    /// unknown (a search result that does not carry its parent) it is `None`, and the wording
    /// hides the location.
    pub location: Option<VirtualPath>,
    /// `[editor] command`. `None` means the `edit` verb.
    pub command: Option<String>,
}

/// The note held while waiting for the fetch job to complete ([`RemoteEditState::pending_fetch`]).
pub struct PendingEditFetch {
    request: RemoteEditRequest,
    session_dir: PathBuf,
    local: PathBuf,
    digest: Arc<OnceLock<ContentHash>>,
}

/// A fetched copy waiting to be launched (#3082): numbered, but no watch and no editor yet.
///
/// Queued in the window state (`RemoteEditState::queued`) by the fetch's completion handler
/// (which holds `WindowState`) and taken out by the launch through the `edit` verb (which must
/// not hold it), named by the id that `ShellLaunch::RemoteEdit` carries. Dropping it without
/// starting a session removes the folder ([`SessionDirGuard`]) — the window gone before the
/// delivery, a failed watch, a failed or declined launch.
pub struct RemoteEditLaunch {
    id: RemoteEditId,
    request: RemoteEditRequest,
    session_dir: SessionDirGuard,
    local: PathBuf,
    baseline: ContentHash,
}

/// A session whose editor was launched, not yet registered with the window.
pub struct StartedRemoteEdit {
    id: RemoteEditId,
    edit: ActiveRemoteEdit,
}

/// Removes the session folder when dropped, unless it was handed to an [`ActiveRemoteEdit`]
/// ([`Self::disarm`]), whose own `Drop` decides from then on.
struct SessionDirGuard(Option<PathBuf>);

impl SessionDirGuard {
    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or(Path::new(""))
    }

    fn disarm(mut self) -> PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for SessionDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take()
            && let Err(e) = diff_temp::remove_session(&dir)
            && dir.exists()
        {
            log::warn!(
                "cannot delete the remote-edit temp folder (the startup cleanup will): {dir:?}: {e}"
            );
        }
    }
}

/// One running editing session.
pub struct ActiveRemoteEdit {
    session: RemoteEditSession,
    fs: Arc<dyn FileSystem>,
    /// The write-back destination (the path of the item used for the fetch).
    path: PathBuf,
    location: Option<VirtualPath>,
    name: String,
    local: PathBuf,
    session_dir: PathBuf,
    started: Instant,
    /// The watcher and the exit waiter are stopped in `Drop` **before the folder is deleted** (the
    /// folder cannot be deleted while the watch handle remains), so they are held as an `Option`
    /// and `take`n first.
    watcher: Option<DirectoryWatcher>,
    waiter: Option<ProcessExitWaiter>,
}

impl ActiveRemoteEdit {
    /// Re-reads the temporary copy and gives the latest content to the decision (if it cannot be
    /// read, what was already observed stays).
    fn observe_current_content(&mut self) {
        if let Some(hash) = hash_file(&self.local) {
            self.session.observe(hash);
        }
    }

    /// Makes the snapshot that becomes the source of the write-back, and returns the snapshot's
    /// path **only when its content matches the confirmed content (`asked`)**. If it does not
    /// match, `Ok(None)` (it is not sent).
    ///
    /// Even if reading the snapshot twice gives matching results, if the save is stopped midway
    /// (e.g. empty right after truncation), both reads see the same midway content — the only
    /// thing that can guarantee a completed save is that the watcher observed it after the
    /// debounce wait and that it was checked against the content the user confirmed (PR#2568
    /// review P2).
    fn take_snapshot(&self, asked: ContentHash) -> Result<Option<PathBuf>, AppError> {
        let snapshot = self.upload_snapshot_path();
        if let Some(parent) = snapshot.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&self.local, &snapshot)?;
        let actual = hash_file(&snapshot).ok_or_else(|| {
            AppError::Io(
                ErrorDetail::key("error-detail-remote-edit-snapshot-unreadable")
                    .into_io(std::io::ErrorKind::Other),
            )
        })?;
        Ok((actual == asked).then_some(snapshot))
    }

    /// The source of the write-back (the snapshot of the temporary copy). If the temporary copy
    /// itself were sent, a save during the transfer (an editor that truncates and then writes)
    /// could make it read midway content. The watcher is non-recursive, so a snapshot inside a
    /// subfolder is not notified as a save.
    fn upload_snapshot_path(&self) -> PathBuf {
        let name = self.local.file_name().unwrap_or_default();
        self.session_dir.join("upload").join(name)
    }
}

impl Drop for ActiveRemoteEdit {
    fn drop(&mut self) {
        // The `Drop` of the exit waiter lets the wait out with a stop event and joins (it does not
        // call `on_exit`).
        self.waiter.take();
        self.watcher.take();
        // Do not decide only from the content observed through notifications. A save notification
        // is delayed by the debounce wait (`SAVE_DEBOUNCE`) and does not arrive if the watcher
        // has stopped — closing the window right after a save would see an unreflected edit as
        // "matching" and delete it.
        self.observe_current_content();
        match self.session.end_outcome() {
            EndOutcome::DeleteTemp => {
                if let Err(e) = diff_temp::remove_session(&self.session_dir)
                    && self.session_dir.exists()
                {
                    log::warn!(
                        "cannot delete the remote-edit temp folder (the startup cleanup will): {:?}: {e}",
                        self.session_dir
                    );
                }
            }
            EndOutcome::KeepTemp => log::info!(
                "keeping the temporary copy because there are changes not written back: {:?}",
                self.local
            ),
        }
    }
}

/// The remote-edit state per window (`state.ui.remote_edits`).
#[derive(Default)]
pub struct RemoteEditState {
    next_id: RemoteEditId,
    active: HashMap<RemoteEditId, ActiveRemoteEdit>,
    /// Running fetch jobs (`op_type = FETCH_FOR_EDIT`).
    pending_fetch: HashMap<JobId, PendingEditFetch>,
    /// Running write-back jobs. On completion they are passed to
    /// [`RemoteEditSession::on_upload_done`].
    pending_upload: HashMap<JobId, RemoteEditId>,
    /// Launches through the `edit` verb waiting for their posted delivery (#3082). The post
    /// carries only the id: a message still queued when the window is destroyed is discarded by
    /// the system, and a payload it owned would never be dropped. Held here, the launch goes with
    /// the window state and its guard removes the fetched copy.
    queued: HashMap<RemoteEditId, RemoteEditLaunch>,
    /// Launches whose shell call is running, with the last save notification the watcher posted
    /// meanwhile (`None` until one arrives). The watch starts before the launch, and its
    /// notifications are dispatched inside the shell call — before the session is registered.
    /// They are already debounced, so the registration takes the last one as a save; reading the
    /// copy there instead could catch an editor halfway through a write (PR #3168 review P2).
    launching: HashMap<RemoteEditId, Option<ContentHash>>,
}

impl RemoteEditState {
    /// Takes out the note of a fetch job (removed whatever the outcome).
    pub(crate) fn take_fetch(&mut self, job_id: JobId) -> Option<PendingEditFetch> {
        self.pending_fetch.remove(&job_id)
    }

    /// Takes out the note of a write-back job (removed whatever the outcome).
    pub(crate) fn take_upload(&mut self, job_id: JobId) -> Option<RemoteEditId> {
        self.pending_upload.remove(&job_id)
    }
}

pub struct RemoteEditController;

impl RemoteEditController {
    /// Submits the fetch job (when the judgment of `E` returned a remote edit).
    pub(crate) fn start(state: &mut WindowState, request: RemoteEditRequest) {
        let session_dir = diff_temp::new_session_dir(&diff_temp::edit_root());
        let local = session_dir.join(diff_temp::sanitize_file_name(&request.name));
        let digest = Arc::new(OnceLock::new());
        let target = DiffFetchTarget {
            fs: request.fs.clone(),
            path: request.path.clone(),
            name: request.name.clone(),
            size: request.size,
            dest: local.clone(),
            digest: Some(digest.clone()),
        };

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-fetch-for-edit"
        )));
        // To tie the note to the numbered JobId, carry what was submitted out of the closure (the
        // same as the diff tool's fetch). No Undo context is registered (a fetch changes
        // nothing).
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_edit_fetch(target);
            submitted = Some(id);
            Some(id)
        });
        match submitted {
            Some(id) => {
                state.ui.remote_edits.pending_fetch.insert(
                    id,
                    PendingEditFetch {
                        request,
                        session_dir,
                        local,
                        digest,
                    },
                );
            }
            None => {
                let _ = diff_temp::remove_session(&session_dir);
            }
        }
    }

    /// Completion of the fetch job. On success, launches the editor and starts watching. On
    /// failure or cancellation, deletes the temporary folder (the generic route has already
    /// reported the failure).
    ///
    /// The caller (`FileOperationController`) calls it after closing the progress dialog, **holding
    /// `&mut WindowState`**. Only what needs the state (numbering the session) is done here:
    ///
    /// - With `[editor] command` the editor is launched on the spot ([`Self::start_session`]):
    ///   `CreateProcessW` shows nothing in this process and pumps no messages.
    /// - Through the `edit` verb the launch is **posted** ([`ShellLaunch::RemoteEdit`]) and made
    ///   with no borrow (#3082). `ShellExecuteExW` dispatches the messages posted to this thread
    ///   while it runs — measured on 2026-11-21 with the plain `NOTEPAD.EXE %1` handler of `.bat`
    ///   (no Mark of the Web, no dialog): 202 posted messages were delivered during an 85 ms call.
    ///   A posted `AppMessage` or `WM_CLOSE` would enter `wnd_proc` while this borrow is alive.
    ///
    /// [`ShellLaunch::RemoteEdit`]: super::file_execute_controller::ShellLaunch::RemoteEdit
    pub(crate) fn on_fetch_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingEditFetch,
        result: &Result<(), AppError>,
    ) {
        let PendingEditFetch {
            request,
            session_dir,
            local,
            digest,
        } = pending;
        // From here on the folder goes with the guard: every route that drops the launch without
        // starting a session removes it.
        let session_dir = SessionDirGuard(Some(session_dir));
        let baseline = match (result, digest.get()) {
            (Ok(()), Some(hash)) => *hash,
            _ => return,
        };

        let edits = &mut state.ui.remote_edits;
        let id = edits.next_id;
        edits.next_id += 1;
        let launch = RemoteEditLaunch {
            id,
            request,
            session_dir,
            local,
            baseline,
        };

        match launch.request.command.clone() {
            Some(command) => {
                let started = Self::start_session(window, launch, |local| {
                    crate::infrastructure::external_app_launch::open_in_external_app_tracked(
                        &command, local,
                    )
                    .map(Some)
                });
                if let Some(started) = started {
                    // `CreateProcessW` dispatched nothing, so no save notification was missed.
                    Self::register(state, window, started, None);
                }
            }
            None => {
                state.ui.remote_edits.queued.insert(id, launch);
                if !FileExecuteController::post_shell_launch(
                    window,
                    super::file_execute_controller::ShellLaunch::RemoteEdit(id),
                ) {
                    // Nothing will come for it: drop it now (its guard removes the copy) rather
                    // than leave it until the window closes (PR #3168 review P3).
                    log::warn!("cannot post the remote edit's launch; dropping it: id={id}");
                    state.ui.remote_edits.queued.remove(&id);
                }
            }
        }
    }

    /// Takes a queued launch out of the window state for its delivery, and marks it as running so
    /// that the save notifications dispatched inside the shell call are kept. `None` when it is
    /// not there (nothing to launch).
    pub(crate) fn take_queued(
        state: &mut WindowState,
        id: RemoteEditId,
    ) -> Option<RemoteEditLaunch> {
        let edits = &mut state.ui.remote_edits;
        let launch = edits.queued.remove(&id)?;
        edits.launching.insert(id, None);
        Some(launch)
    }

    /// After the shell call of a launch returned, with the window still there: ends the running
    /// mark and registers the session if the editor started, with the save made meanwhile.
    pub(crate) fn finish_launch(
        state: &mut WindowState,
        window: HWND,
        id: RemoteEditId,
        started: Option<StartedRemoteEdit>,
    ) {
        let early_save = state.ui.remote_edits.launching.remove(&id).flatten();
        if let Some(started) = started {
            Self::register(state, window, started, early_save);
        }
    }

    /// Launches the fetched copy through the shell's `edit` verb (the delivery target of
    /// [`ShellLaunch::RemoteEdit`], called from `FileExecuteController::run_shell_launch` with
    /// **no borrow of `WindowState`**, #3082). Returns the started session; the caller registers it
    /// with [`Self::register`] only if the window is still there.
    ///
    /// [`ShellLaunch::RemoteEdit`]: super::file_execute_controller::ShellLaunch::RemoteEdit
    pub(crate) fn start_by_edit_verb(
        window: HWND,
        launch: RemoteEditLaunch,
    ) -> Option<StartedRemoteEdit> {
        Self::start_session(window, launch, |local| {
            Self::launch_by_edit_verb(local, window)
        })
    }

    /// The `edit` verb itself. `ShellExecuteExW` runs a message loop on this thread, so this is
    /// called only where no `WindowState` is borrowed (`tests/modal_dialog_borrow_test.rs` counts
    /// it as an origin).
    ///
    /// In a unit test it goes to `test_edit_verb` and never reaches the shell — a test that
    /// pumps the posted launch would otherwise open a real editor.
    fn launch_by_edit_verb(local: &Path, window: HWND) -> Result<Option<Owned<HANDLE>>, AppError> {
        #[cfg(test)]
        {
            let _ = window;
            test_edit_verb::call(local)
        }
        #[cfg(not(test))]
        {
            crate::infrastructure::local_filesystem::shell_action::shell_edit_tracked(
                local,
                Some(window.0 as isize),
            )
        }
    }

    /// Sets up the watch, launches the editor with `launch_editor` and builds the session —
    /// **without `WindowState`**, so that it can run where the shell's message loop may free it.
    ///
    /// A failure or a cancel removes the folder (the watch is stopped first: the folder cannot be
    /// deleted while its handle remains) and reports a real failure. Neither needs the state.
    fn start_session(
        window: HWND,
        launch: RemoteEditLaunch,
        launch_editor: impl FnOnce(&Path) -> Result<Option<Owned<HANDLE>>, AppError>,
    ) -> Option<StartedRemoteEdit> {
        let RemoteEditLaunch {
            id,
            request,
            session_dir,
            local,
            baseline,
        } = launch;
        // `HWND` is not `Send`, so it is passed to the watcher and waiter threads as an integer.
        let hwnd_raw = window.0 as isize;
        let dir = session_dir.path().to_path_buf();

        // The watch is set up **before the editor is launched**. If the editor were launched
        // without it being set up, the user could edit and save but nothing would be written back
        // (and it would go unnoticed until the session is closed).
        let watcher = {
            let local = local.clone();
            DirectoryWatcher::new(
                &dir,
                Box::new(move || {
                    // With an editor that saves by renaming, the file may be missing at the moment
                    // of the notification. If it cannot be read, leave it to the next
                    // notification (once the save is done another one always arrives).
                    if let Some(hash) = hash_file(&local) {
                        post_app_message(
                            HWND(hwnd_raw as *mut _),
                            AppMessage::RemoteEditSaved { id, hash },
                        );
                    }
                }),
                None,
                SAVE_DEBOUNCE,
                false,
            )
        };
        let watcher = match watcher {
            Ok(watcher) => watcher,
            Err(e) => {
                log::warn!("cannot start watching the remote edit: {dir:?}: {e}");
                drop(session_dir);
                FileExecuteController::notify_error(
                    window,
                    &AppError::Io(std::io::Error::other(e.to_string())),
                );
                return None;
            }
        };

        let process = match launch_editor(&local) {
            Ok(process) => process,
            Err(error) => {
                // Stop the watch first (the folder cannot be deleted while the handle remains).
                drop(watcher);
                drop(session_dir);
                // A prompt the shell showed before running was declined (#3077): nothing failed.
                // The copy for editing carries no Mark of the Web (#2896), so this is not the
                // security warning of `E` on a local file, but the `edit` verb folds the cancel
                // the same way and it must not come back as an error here either.
                if !matches!(error, AppError::OperationCancelled) {
                    FileExecuteController::notify_error(window, &error);
                }
                return None;
            }
        };

        let waiter = process.and_then(|process| {
            let local = local.clone();
            ProcessExitWaiter::new(
                process,
                Box::new(move || {
                    // For a save right before the exit, the exit can arrive before the watcher's
                    // notification (which is delayed by the debounce wait). Attach the content at
                    // the time of exit so the last save is not missed.
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::RemoteEditProcessExited {
                            id,
                            hash: hash_file(&local),
                        },
                    );
                }),
            )
            .map_err(|e| log::warn!("cannot wait for editor exit (watching until close): {e}"))
            .ok()
        });

        Some(StartedRemoteEdit {
            id,
            edit: ActiveRemoteEdit {
                session: RemoteEditSession::new(baseline),
                fs: request.fs,
                path: request.path,
                location: request.location,
                name: request.name,
                local,
                session_dir: session_dir.disarm(),
                started: Instant::now(),
                watcher: Some(watcher),
                waiter,
            },
        })
    }

    /// Registers a started session with the window and tells the user. A session that is never
    /// registered (the window was closed while the shell ran) goes through the `Drop` of
    /// [`ActiveRemoteEdit`], the same as closing the window during an edit.
    ///
    /// `early_save` is the last save notification the watcher posted before the registration
    /// (kept in `launching` by [`Self::on_saved`]): the shell's call dispatches posted messages
    /// while it runs (#3082), and a slow handler (DDE) can outlast the debounce wait. It is asked
    /// about now, not left to the next save or the editor's exit. The copy is **not** read here —
    /// only the watcher's debounced observation counts as a finished save.
    fn register(
        state: &mut WindowState,
        window: HWND,
        started: StartedRemoteEdit,
        early_save: Option<ContentHash>,
    ) {
        let StartedRemoteEdit { id, mut edit } = started;
        let message = crate::fl!("toast-remote-edit-started", name = edit.name.as_str());
        let early_save = early_save.map(|hash| edit.session.on_saved(hash));
        state.ui.remote_edits.active.insert(id, edit);
        Self::show_toast(state, ToastOptions::info(message));
        if let Some(SaveDecision::Ask(hash)) = early_save {
            Self::post_ask(window, id, hash);
        }
    }

    /// The temporary copy was saved (posted from the watcher thread).
    pub(crate) fn on_saved(
        state: &mut WindowState,
        window: HWND,
        id: RemoteEditId,
        hash: ContentHash,
    ) {
        let edits = &mut state.ui.remote_edits;
        let Some(edit) = edits.active.get_mut(&id) else {
            // A save during the launch: kept for the registration (`launching`).
            if let Some(last) = edits.launching.get_mut(&id) {
                *last = Some(hash);
            }
            return;
        };
        match edit.session.on_saved(hash) {
            SaveDecision::Ask(hash) => Self::post_ask(window, id, hash),
            SaveDecision::Ignore => {}
        }
    }

    /// The editor's process ended (posted from the waiter thread).
    pub(crate) fn on_process_exit(
        state: &mut WindowState,
        window: HWND,
        id: RemoteEditId,
        hash: Option<ContentHash>,
    ) {
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        // The waiter thread has done its job (the join returns immediately).
        edit.waiter.take();
        // When the content at the time of exit could not be read (deleted, locked), decide from
        // the content observed last.
        let hash = hash.unwrap_or_else(|| edit.session.latest());
        match edit.session.on_process_exit(edit.started.elapsed(), hash) {
            ExitDecision::KeepWatching | ExitDecision::Wait => {}
            ExitDecision::Ask(hash) => Self::post_ask(window, id, hash),
            ExitDecision::End => Self::end(state, id),
        }
    }

    /// Asks whether to write back and follows the answer (the delivery target of
    /// [`ModalDialogKind::RemoteEditUpload`]).
    ///
    /// The borrow has 3 stages (the same shape as `confirm_apply_view_props`, #1957).
    ///
    /// # Safety
    ///
    /// Must be called from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn confirm_upload(window: HWND, id: RemoteEditId, hash: ContentHash) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. Before opening ---
        let Some((dialog_service, name, location)) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| {
                let edit = state.ui.remote_edits.active.get(&id)?;
                Some((
                    state.services.dialog_service.clone(),
                    edit.name.clone(),
                    edit.location.as_ref().map(VirtualPath::address_bar_path),
                ))
            })
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let title = crate::fl!("confirm-remote-edit-upload-title");
        let message = match &location {
            Some(location) => crate::fl!(
                "confirm-remote-edit-upload-message",
                name = name.as_str(),
                location = location.as_str()
            ),
            // A row that does not carry its parent (some cloud search results). The write-back
            // destination is the item itself, so it can be written even if the location is
            // unknown, but a location that is not known is not claimed.
            None => crate::fl!(
                "confirm-remote-edit-upload-message-here",
                name = name.as_str()
            ),
        };
        // The user is in front of the editor, so show it in a form that is visible above other
        // applications (if it were hidden behind them, it would look like "nothing appears when I
        // save").
        let upload =
            dialog_service.show_confirm_dialog_over_other_apps(Some(window), &title, &message);
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        debug_assert!(
            edit.session.is_asking(hash),
            "the content that was asked about matches the content the decision awaits"
        );
        match edit.session.on_answer(upload) {
            AnswerDecision::Upload(asked) => Self::upload(state, window, id, asked),
            AnswerDecision::Ask(hash) => Self::post_ask(window, id, hash),
            AnswerDecision::End => Self::end(state, id),
            AnswerDecision::Idle => {}
        }
    }

    /// Completion of the write-back job.
    pub(crate) fn on_upload_complete(
        state: &mut WindowState,
        window: HWND,
        id: RemoteEditId,
        result: &Result<(), AppError>,
    ) {
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        match edit.session.on_upload_done(result.is_ok()) {
            UploadFollowUp::Ask(hash) => Self::post_ask(window, id, hash),
            UploadFollowUp::End => Self::end(state, id),
            UploadFollowUp::Idle => {}
        }
    }

    /// Submits the write-back job. If it cannot be submitted, it is returned to the decision as a
    /// failure.
    ///
    /// What is sent is not the temporary copy itself but **the snapshot taken at this point**
    /// ([`ActiveRemoteEdit::upload_snapshot_path`]). A job may wait behind other jobs, and saves
    /// happen during that time and during the transfer too — reading the temporary copy directly
    /// could send the midway state of a save by an editor that truncates and then writes, and
    /// could even record that content as "written back". The snapshot is made on the UI thread —
    /// files of the size handled in an editor are assumed, and handing the snapshot to the job
    /// would need one more route to return "the content that was copied" to the decision.
    ///
    /// **The snapshot itself can also overlap with a save** (a save is possible while the
    /// confirmation is displayed. PR#2568 review P2). It is sent **only when the snapshot's
    /// content matches the confirmed content (`asked`)**. If they differ, it is called off
    /// without sending, and the user is asked again — with the content of a newer save if one has
    /// already been observed, otherwise after waiting for the save notification
    /// ([`RemoteEditSession::on_upload_aborted`]).
    ///
    /// The write destination is **the path of the item itself** that was used for the fetch
    /// ([`ActiveRemoteEdit::path`]). Routing it through a transfer (copy) would look the
    /// destination up again by name and destroy a different entity with the same name on Google
    /// Drive (PR#2568 review P1; the full reason is in `EditWriteBackJob`).
    ///
    /// [`ActiveRemoteEdit::path`]: ActiveRemoteEdit
    fn upload(state: &mut WindowState, window: HWND, id: RemoteEditId, asked: ContentHash) {
        let Some(edit) = state.ui.remote_edits.active.get_mut(&id) else {
            return;
        };
        let snapshot = match edit.take_snapshot(asked) {
            Ok(Some(snapshot)) => snapshot,
            Err(error) => {
                log::warn!("write-back copy failed: {:?}: {error}", edit.local);
                FileExecuteController::notify_error(window, &error);
                Self::on_upload_complete(state, window, id, &Err(error));
                return;
            }
            Ok(None) => {
                log::info!(
                    "the write-back snapshot differs from the confirmed content (a save started after the confirmation); asking again without sending"
                );
                match edit.session.on_upload_aborted() {
                    UploadFollowUp::End => Self::end(state, id),
                    UploadFollowUp::Ask(hash) => Self::post_ask(window, id, hash),
                    UploadFollowUp::Idle => {}
                }
                return;
            }
        };
        let name = edit.name.clone();
        let path = edit.path.clone();
        let fs = edit.fs.clone();

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-write-back")));
        // To tie the note to the numbered JobId, carry what was submitted out of the closure (the
        // same as the fetch). No Undo context is registered (the original content is not at hand,
        // so an undo would not hold).
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let job = jm.request_edit_write_back(snapshot, fs, path, name);
            submitted = Some(job);
            Some(job)
        });
        match submitted {
            Some(job) => {
                state.ui.remote_edits.pending_upload.insert(job, id);
            }
            None => Self::on_upload_complete(state, window, id, &Err(AppError::OperationCancelled)),
        }
    }

    /// Closes the session. The cleanup of the temporary copy is handled by `Drop`. The user is
    /// notified only when the copy is kept.
    fn end(state: &mut WindowState, id: RemoteEditId) {
        let Some(mut edit) = state.ui.remote_edits.active.remove(&id) else {
            return;
        };
        // The decision whether to notify is also made from the content of the real file, as in
        // `Drop` (to pick up a save whose notification has not arrived).
        edit.observe_current_content();
        if edit.session.end_outcome() == EndOutcome::KeepTemp {
            let path = edit.local.display().to_string();
            Self::show_toast(
                state,
                ToastOptions::warning(crate::fl!("toast-remote-edit-kept", path = path.as_str())),
            );
        }
        drop(edit);
    }

    /// The confirmation is posted and shown afterward (#1957. This is a context holding
    /// `&mut WindowState`).
    fn post_ask(window: HWND, id: RemoteEditId, hash: ContentHash) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::RemoteEditUpload { id, hash }),
        );
    }

    fn show_toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// The SHA-256 of the file content. `None` if it cannot be read (midway through a save, locked).
fn hash_file(path: &Path) -> Option<ContentHash> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;

    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Some(hasher.finalize().into())
}

/// The stand-in for the shell's `edit` verb in unit tests (#3082). Nothing is installed by
/// default, and then the launch "hands over to an existing instance" (`Ok(None)`) without
/// launching anything.
#[cfg(test)]
pub(crate) mod test_edit_verb {
    use super::*;
    use std::cell::RefCell;

    type Hook = Box<dyn Fn(&Path) -> Result<Option<Owned<HANDLE>>, AppError>>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Installs `hook` for the duration of `f` on this thread.
    pub(crate) fn with<R>(
        hook: impl Fn(&Path) -> Result<Option<Owned<HANDLE>>, AppError> + 'static,
        f: impl FnOnce() -> R,
    ) -> R {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                HOOK.with(|h| h.borrow_mut().take());
            }
        }
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        let _reset = Reset;
        f()
    }

    pub(super) fn call(local: &Path) -> Result<Option<Owned<HANDLE>>, AppError> {
        HOOK.with(|h| match h.borrow().as_ref() {
            Some(hook) => hook(local),
            None => Ok(None),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    /// Builds a session with `content` placed in a temporary folder (no watcher, no exit waiter).
    fn session_with(dir: &Path, content: &[u8]) -> ActiveRemoteEdit {
        let session_dir = dir.join("session");
        std::fs::create_dir_all(&session_dir).unwrap();
        let local = session_dir.join("a.txt");
        std::fs::write(&local, content).unwrap();
        ActiveRemoteEdit {
            session: RemoteEditSession::new(hash_file(&local).unwrap()),
            fs: Arc::new(MockFileSystem::new(vec![])),
            path: PathBuf::from("sftp://host/dir/a.txt"),
            location: Some(VirtualPath::from_string("sftp://host/dir")),
            name: "a.txt".to_string(),
            local,
            session_dir,
            started: Instant::now(),
            watcher: None,
            waiter: None,
        }
    }

    /// A completed fetch of `a.txt` into `dir/session` (the note `on_fetch_complete` receives),
    /// edited with `command` (`None` = the `edit` verb).
    fn fetched(dir: &Path, command: Option<String>) -> (PendingEditFetch, PathBuf) {
        let session_dir = dir.join("session");
        std::fs::create_dir_all(&session_dir).unwrap();
        let local = session_dir.join("a.txt");
        std::fs::write(&local, b"remote").unwrap();
        let digest = Arc::new(OnceLock::new());
        digest.set(hash_file(&local).unwrap()).unwrap();
        let pending = PendingEditFetch {
            request: RemoteEditRequest {
                fs: Arc::new(MockFileSystem::new(vec![])),
                path: PathBuf::from("sftp://host/dir/a.txt"),
                name: "a.txt".to_string(),
                size: 6,
                location: Some(VirtualPath::from_string("sftp://host/dir")),
                command,
            },
            session_dir: session_dir.clone(),
            local,
            digest,
        };
        (pending, session_dir)
    }

    /// Closing the window while the shell's `edit` verb runs leaves no session behind on the
    /// freed state (#3082).
    ///
    /// `ShellExecuteExW` dispatches posted messages on this thread while it runs (measured with a
    /// plain `NOTEPAD.EXE %1` handler), so `WM_CLOSE` can free `WindowState` inside it. The hook
    /// stands in for that: `simulate_window_destroyed` makes `state_of` return `None`, as after
    /// `WM_NCDESTROY`. The window that stays open is the positive control.
    ///
    /// **Fails when**: the launch goes back inside `on_fetch_complete` (holding the borrow) — the
    /// session is then registered on the state the window no longer has — or the delivery skips
    /// the re-take of the state after the shell returned.
    #[test]
    fn a_window_closed_during_the_edit_verb_registers_nothing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::modal_pump::{simulate_window_destroyed, with_modal_pump};
        use std::cell::Cell;
        use std::rc::Rc;

        for closed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (pending, session_dir) = fetched(dir.path(), None);
            let mut state = create_test_state();
            let shell_calls = Rc::new(Cell::new(0));

            let hook = {
                let shell_calls = shell_calls.clone();
                move |_: &Path| {
                    shell_calls.set(shell_calls.get() + 1);
                    if closed {
                        simulate_window_destroyed();
                    }
                    Ok(None)
                }
            };
            test_edit_verb::with(hook, || {
                with_modal_pump(&mut state, |s, w| {
                    RemoteEditController::on_fetch_complete(s, w, pending, &Ok(()))
                })
            });

            assert_eq!(
                shell_calls.get(),
                1,
                "closed={closed}: the shell was not called"
            );
            let active = state.ui.remote_edits.active.len();
            if closed {
                assert_eq!(
                    active, 0,
                    "a session was registered after the window was gone (the follow-up ran on \
                     the freed state)"
                );
                assert!(
                    !session_dir.exists(),
                    "the unregistered session's unchanged copy should be removed"
                );
            } else {
                assert_eq!(active, 1, "the open window should get the session");
                assert!(session_dir.exists(), "a running session keeps its copy");
            }
        }
    }

    /// A window destroyed while the posted launch is still queued leaves no fetched copy behind
    /// (PR #3168 review P2).
    ///
    /// The system discards a message still queued for a destroyed window, so whatever the post
    /// owned would never be dropped. The launch therefore waits in the window state and goes with
    /// it. The hook-free scaffold stands in for the order of the queue: the window goes before
    /// the launch is delivered (`simulate_window_destroyed`), then its state is dropped, as
    /// `WM_DESTROY` does.
    ///
    /// **Fails when**: the launch travels inside the post again (the state does not hold it, so
    /// the copy survives the state), the first stage calls the shell for a closed window, or the
    /// queued launch stops removing its folder when dropped.
    #[test]
    fn a_window_destroyed_with_the_launch_queued_removes_the_folder() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::modal_pump::{simulate_window_destroyed, with_modal_pump};
        use std::cell::Cell;
        use std::rc::Rc;

        let dir = tempfile::tempdir().unwrap();
        let (pending, session_dir) = fetched(dir.path(), None);
        let mut state = create_test_state();
        let shell_calls = Rc::new(Cell::new(0));

        let hook = {
            let shell_calls = shell_calls.clone();
            move |_: &Path| {
                shell_calls.set(shell_calls.get() + 1);
                Ok(None)
            }
        };
        test_edit_verb::with(hook, || {
            with_modal_pump(&mut state, |s, w| {
                RemoteEditController::on_fetch_complete(s, w, pending, &Ok(()));
                // The window goes before the queue reaches the posted launch.
                simulate_window_destroyed();
            })
        });

        assert_eq!(
            shell_calls.get(),
            0,
            "the shell was called for a closed window"
        );
        assert!(state.ui.remote_edits.active.is_empty());
        assert_eq!(
            state.ui.remote_edits.queued.len(),
            1,
            "the undelivered launch is not held by the window state"
        );
        drop(state);
        assert!(
            !session_dir.exists(),
            "the launch left its folder when the window state went"
        );
    }

    /// A launch whose post fails is dropped at once, and its fetched copy with it (PR #3168
    /// review P3). Nothing would ever take it out of `queued`, so it would wait for the window to
    /// close. The post is made to a handle that is not a window, where `PostMessageW` fails the
    /// same way a full queue makes it fail.
    ///
    /// **Fails when**: the result of the post is ignored again (the launch stays queued and the
    /// copy stays on disk).
    #[test]
    fn a_launch_that_cannot_be_posted_is_dropped_with_its_copy() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;

        let dir = tempfile::tempdir().unwrap();
        let (pending, session_dir) = fetched(dir.path(), None);
        let mut state = create_test_state();
        let not_a_window = HWND(0x7fff_fff0 as *mut _);
        // SAFETY: `IsWindow` only checks the handle.
        assert!(!unsafe { IsWindow(Some(not_a_window)) }.as_bool());

        RemoteEditController::on_fetch_complete(&mut state, not_a_window, pending, &Ok(()));

        assert!(
            state.ui.remote_edits.queued.is_empty(),
            "the launch stayed queued after its post failed"
        );
        assert!(!session_dir.exists(), "the copy was left behind");
    }

    /// A save the watcher reported while the shell's call was still running is asked about at
    /// registration; a copy that changed **without** a report is not (PR #3168 review P2).
    ///
    /// The watch is set up before the launch, and its notification is dispatched inside the
    /// shell call, before the session is registered. That notification is debounced, so it is a
    /// finished save. Reading the copy at the registration instead could catch an editor halfway
    /// through a write, and a confirmed write-back of that content would overwrite the remote.
    /// The hook stands in for both: it rewrites the copy, and in one case also delivers the
    /// watcher's notification as the shell's loop would.
    ///
    /// **Fails when**: the notification during the launch is dropped (no question until the next
    /// save or the exit), or the registration reads the copy itself (an unreported change asks).
    #[test]
    fn only_a_reported_save_during_the_launch_is_asked_about_at_registration() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::modal_pump::{installed_state, with_modal_pump};

        for reported in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (pending, _session_dir) = fetched(dir.path(), None);
            let (mut state, dialogs) =
                create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));

            test_edit_verb::with(
                move |local: &Path| {
                    std::fs::write(local, b"edited while the shell ran").unwrap();
                    if reported {
                        // The watcher's debounced post, dispatched inside the shell call. No
                        // borrow of the state is alive here (that is the point of #3082).
                        let state = unsafe { &mut *installed_state().unwrap() };
                        let hash = hash_file(local).unwrap();
                        RemoteEditController::on_saved(state, HWND::default(), 0, hash);
                    }
                    Ok(None)
                },
                || {
                    with_modal_pump(&mut state, |s, w| {
                        RemoteEditController::on_fetch_complete(s, w, pending, &Ok(()))
                    })
                },
            );

            assert_eq!(state.ui.remote_edits.active.len(), 1, "reported={reported}");
            assert!(
                state.ui.remote_edits.launching.is_empty(),
                "reported={reported}: the running mark was left behind"
            );
            assert_eq!(
                dialogs.confirm_calls.lock().unwrap().len(),
                usize::from(reported),
                "reported={reported}: the write-back question does not match"
            );
        }
    }

    /// A declined or failed launch through the `edit` verb removes the folder and registers
    /// nothing, with no state; only the real failure is reported (#3082, the cancel as in #3077).
    ///
    /// **Fails when**: the guard no longer removes the folder on a dropped launch, or a cancel is
    /// reported as an error (or a real failure is not).
    #[test]
    fn a_declined_or_failed_edit_verb_cleans_up_and_reports_only_failures() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::modal_pump::with_modal_pump;

        for (error, reported) in [
            (AppError::OperationCancelled, 0),
            (AppError::EditActionUnavailable, 1),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (pending, session_dir) = fetched(dir.path(), None);
            let (mut state, dialogs) =
                create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
            let label = format!("{error:?}");
            let error = std::cell::RefCell::new(Some(error));

            test_edit_verb::with(
                move |_: &Path| Err(error.borrow_mut().take().expect("called once")),
                || {
                    with_modal_pump(&mut state, |s, w| {
                        RemoteEditController::on_fetch_complete(s, w, pending, &Ok(()))
                    })
                },
            );

            assert!(state.ui.remote_edits.active.is_empty(), "{label}");
            assert!(!session_dir.exists(), "{label}: the folder was left behind");
            assert_eq!(
                dialogs.error_calls.lock().unwrap().len(),
                reported,
                "{label}: the report does not match"
            );
        }
    }

    /// `[editor] command` launches on the spot (`CreateProcessW` pumps nothing) and does not go
    /// through the posted shell launch: the posted one would make the launch wait for delivery
    /// for no reason. A command that cannot start reports and cleans up there and then.
    ///
    /// **Fails when**: the command route is posted (the `edit` verb's hook is reached) or its
    /// failure leaves the folder.
    #[test]
    fn an_editor_command_is_launched_without_posting() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use std::cell::Cell;
        use std::rc::Rc;

        let dir = tempfile::tempdir().unwrap();
        // A program that does not exist: the launch fails inside `CreateProcessW`.
        let missing = dir.path().join("no-such-editor.exe");
        let (pending, session_dir) =
            fetched(dir.path(), Some(format!("\"{}\"", missing.display())));
        let (mut state, dialogs) =
            create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
        let verb_calls = Rc::new(Cell::new(0));

        let hook = {
            let verb_calls = verb_calls.clone();
            move |_: &Path| {
                verb_calls.set(verb_calls.get() + 1);
                Ok(None)
            }
        };
        test_edit_verb::with(hook, || {
            crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
                RemoteEditController::on_fetch_complete(s, w, pending, &Ok(()))
            })
        });

        assert_eq!(
            verb_calls.get(),
            0,
            "the command route reached the `edit` verb"
        );
        assert!(state.ui.remote_edits.active.is_empty());
        assert!(!session_dir.exists(), "the failed launch left the folder");
        assert_eq!(dialogs.error_calls.lock().unwrap().len(), 1);
    }

    /// `hash_file` is the SHA-256 of the content (including empty and multi-chunk content, it
    /// matches the value taken directly with `sha2`). A file that cannot be read gives `None`.
    #[test]
    fn hash_file_matches_sha256_and_tolerates_missing_files() {
        use sha2::{Digest as _, Sha256};

        let dir = tempfile::tempdir().unwrap();
        for content in [Vec::new(), vec![7u8; 200 * 1024 + 3]] {
            let path = dir.path().join("f.bin");
            std::fs::write(&path, &content).unwrap();
            let expected: ContentHash = Sha256::digest(&content).into();
            assert_eq!(hash_file(&path), Some(expected));
        }
        assert_eq!(hash_file(&dir.path().join("missing")), None);
    }

    /// Closing while still matching the remote deletes the temporary folder (if left, they would
    /// pile up in temp).
    #[test]
    fn dropping_a_synced_session_deletes_the_temp_folder() {
        let dir = tempfile::tempdir().unwrap();
        let edit = session_with(dir.path(), b"same");
        let session_dir = edit.session_dir.clone();
        drop(edit);
        assert!(!session_dir.exists(), "it should be deleted if it matches");
    }

    /// Even when closing before the save notification arrives (during the debounce wait, or after
    /// the watcher has stopped), an unreflected edit is not deleted. Deciding only from the content
    /// observed through notifications would delete the user's edit here.
    #[test]
    fn dropping_keeps_an_edit_whose_save_was_never_notified() {
        let dir = tempfile::tempdir().unwrap();
        let edit = session_with(dir.path(), b"before");
        std::fs::write(&edit.local, b"after").unwrap();
        let local = edit.local.clone();
        drop(edit);
        assert_eq!(
            std::fs::read(&local).unwrap(),
            b"after",
            "an unreflected edit should be kept"
        );
    }

    /// The snapshot is sent **only when it matches the confirmed content**. If a save is stopped
    /// right after truncation, both the snapshot and the re-read see the same empty content —
    /// sending on the grounds that two reads matched would empty the remote here (PR#2568 review
    /// P2). If the content is still the confirmed one, the snapshot is returned, and its body must
    /// be that content.
    #[test]
    fn snapshot_is_sent_only_when_it_matches_the_confirmed_content() {
        let dir = tempfile::tempdir().unwrap();
        let edit = session_with(dir.path(), b"before");
        std::fs::write(&edit.local, b"confirmed").unwrap();
        let confirmed = hash_file(&edit.local).unwrap();

        let snapshot = edit
            .take_snapshot(confirmed)
            .unwrap()
            .expect("sent if it matches");
        assert_eq!(std::fs::read(&snapshot).unwrap(), b"confirmed");

        // A re-save is stopped right after truncation (empty).
        std::fs::write(&edit.local, b"").unwrap();
        assert_eq!(
            edit.take_snapshot(confirmed).unwrap(),
            None,
            "a snapshot that is not the confirmed content is not sent"
        );
    }

    /// The write-back snapshot is placed outside the watched target (directly under the session
    /// folder). If it were placed there, every snapshot made would be notified as a save.
    #[test]
    fn upload_snapshot_lives_outside_the_watched_folder() {
        let dir = tempfile::tempdir().unwrap();
        let edit = session_with(dir.path(), b"x");
        let snapshot = edit.upload_snapshot_path();
        assert_ne!(snapshot.parent(), Some(edit.session_dir.as_path()));
        assert!(
            snapshot.starts_with(&edit.session_dir),
            "a place that is deleted together during cleanup"
        );
        assert_eq!(snapshot.file_name(), edit.local.file_name());
    }
}
