use super::{WindowState, layout_controller::LayoutController};
use crate::domain::error::AppError;
use crate::domain::shortcut::ShortcutTarget;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::NavigationController;
use std::path::Path;
use windows::Win32::Foundation::HWND;

/// Where executing a link item (`.lnk` / `.url`) leads (#1054 / #1055 / #1062).
///
/// An intermediate representation that separates resolving the referent (Win32-dependent, file
/// reading) from the UI's behavior on the resolved result. So that both the local referent of a
/// `.lnk` and the cloud referent of a `.url` fit the same representation, the navigation target
/// is held as a [`VirtualPath`] rather than a physical path.
#[derive(Debug)]
enum LinkOpen {
    /// Navigate the active pane to this location.
    Navigate(VirtualPath),
    /// Open a settled URI externally (desktop Office / browser) (#1063).
    OpenUri(String),
    /// Execute the resolved local referent path (#1062). The route for when the link item itself
    /// is on a FS (cloud, etc.) that cannot be handed to the shell.
    ExecuteLocal(std::path::PathBuf),
    /// Continue the conventional route (open the link item itself according to the capabilities
    /// of the FS it is placed on). A shell execute for local, a browser / Office URI for cloud
    /// (before #1062 only the former existed).
    OpenDirectly,
    /// Open the symbolic link's row itself **as a folder row** (#2879). Deriving the destination
    /// is owned by the same entry point as for a folder row (`open_directory_listing_item`).
    EnterLinkedDirectory,
    /// Notify that the target cannot be reached, and finish.
    Report(AppError),
}

/// What actually happens when `V` (open with the registered viewer, #855) is pressed.
///
/// The decision part that does not involve launching a process is cut out here so that it can be
/// verified as a table (all 3 rejection conditions have "do not leave it unresponsive" as their
/// acceptance condition, so a miss can only be noticed on a real machine).
#[derive(Debug, PartialEq, Eq)]
enum ViewerAction {
    /// Launch the viewer with this command-line prefix and path.
    Launch {
        command: String,
        path: std::path::PathBuf,
    },
    /// The matching row has **two or more things to open with**, so let the user choose at run
    /// time (#1919).
    ///
    /// It has exactly the same meaning as on the `X` / Enter side ([`OpenRuleAction::Choose`]).
    /// If only `V` breaks the premise of the shared type that a row is read one way even when the
    /// container differs, a second entry added in the same edit dialog would take effect on only
    /// one of them.
    Choose {
        candidates: Vec<String>,
        path: std::path::PathBuf,
    },
    /// Tell the reason it cannot be launched with a toast.
    Warn(ViewerBlocked),
    /// There is no target at all (no focus row). The command is already disabled, so it returns
    /// silently.
    Nothing,
}

/// The reasons the viewer cannot be launched (#855 / #1384).
///
/// The order of the checks is the order in which the user's next possible action is shortest.
/// Unregistered is looked at first because, when pressed with the cursor on a folder, leading
/// the user to the settings from the start is faster than making them notice in two steps — "a
/// folder cannot be opened" → move to a file → "no viewer is registered".
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ViewerBlocked {
    /// No viewer application is registered in the settings (zero dispatch rows and zero
    /// fallbacks).
    NotConfigured,
    /// The target is a folder (there is no point in handing it to a view-only application).
    IsDirectory,
    /// There is no real path that can be handed to an external process (cloud / archive /
    /// pseudo FS / Recycle Bin). An item of the search results (`search://`) is a real local
    /// file, so it does not fall here (#1278).
    NotLocal,
    /// A dispatch (#1384) is registered, but no row matches this name, and the fallback
    /// `[viewer] command` is not registered either.
    ///
    /// **Do not fold it into [`NotConfigured`](Self::NotConfigured).** Telling a user who has
    /// registered a dispatch "no viewer is registered" is not what happened, and where to go to
    /// fix it (add a `command`, or fix the pattern) differs as well.
    NoRuleMatched,
    /// The assembled command line exceeds the length limit of `CreateProcessW` (the convention
    /// of #1490).
    ///
    /// A launch must not be attempted. If it is, the failure becomes
    /// [`AppError::ExternalOpenFailed`], and a **guidance with a different cause** appears, with
    /// the prefix inserted: "Check that the corresponding app is installed".
    TooLong,
}

/// What `[[open_rules]]` (#1358) decided when an item is opened with `X` / Enter.
///
/// **This table does not replace the Windows file association; it only overlays it from above.**
/// Therefore the default is [`Fallthrough`](Self::Fallthrough) — both when no row matches and
/// when the item cannot be handed to an external process, it falls to exactly the same route as
/// before #1358 (according to the capabilities of the FS it is placed on).
///
/// Unlike [`ViewerAction`], it has no branch corresponding to "unregistered", because where it
/// falls is the OS, not the settings. There is nothing to tell a user who has written no dispatch
/// at all.
#[derive(Debug, PartialEq, Eq)]
enum OpenRuleAction {
    /// Launch with the prefix of the matching row.
    Launch(String),
    /// The matching row has **two or more things to open with**, so let the user choose at run
    /// time (#1919).
    ///
    /// The order is the registration order as it is, and this becomes the menu order. The length
    /// check is **not done here** because the result differs per candidate, and dropping before
    /// listing would make "an application that was surely registered does not appear in the
    /// menu" vanish in a way whose cause cannot be read (the check is after the choice, in
    /// `open_with_menu`).
    Choose(Vec<String>),
    /// It matched, but the assembled command line exceeds the length limit of `CreateProcessW`.
    ///
    /// **Do not fall to the association; tell the user with a toast.** Falling would give a
    /// result indistinguishable from the settings not taking effect: "I wrote a dispatch but it
    /// opened with the default application" (for the same reason as [`ViewerBlocked::TooLong`] of
    /// `V`, a launch must not be attempted either — the failure becomes
    /// [`AppError::ExternalOpenFailed`], and a guidance with a different cause appears).
    TooLong,
    /// The dispatch does not apply. Open by the capabilities of the FS it is placed on, as before.
    Fallthrough,
}

/// What actually happens when `E` (edit, #1886 / #1490) is pressed.
///
/// For the same reason as [`ViewerAction`], the decision part that does not involve launching a
/// process is cut out (all rejection conditions have "do not leave it unresponsive" as their
/// acceptance condition, so a miss can only be noticed on a real machine).
enum EditAction {
    /// Launch according to this plan.
    Launch(EditPlan),
    /// Tell the reason it cannot be opened with a toast.
    Warn(EditBlocked),
    /// Fetch one remote item into a temporary folder and edit it (#1458).
    Remote(super::remote_edit_controller::RemoteEditRequest),
    /// There is no target at all (no focus row / empty selection). The command is already
    /// disabled, so it returns silently.
    Nothing,
}

/// The launch plan of `E` (#1490).
///
/// The count gate ([`confirm_from`](Self::confirm_from)) is carried **on the plan** because the
/// threshold is a config value. Re-reading it on the side-effect side would make
/// `ConfigStore::load()` read the disk twice per keystroke, and the decision and the gate could
/// see different generations of the settings.
pub struct EditPlan {
    /// How to launch.
    method: EditLaunch,
    /// If the target count is **at least** this, confirm before launching. `None` does not
    /// confirm (threshold `0`).
    confirm_from: Option<usize>,
}

/// The launch method of `E` (#1490).
///
/// [`Verb`](Self::Verb) carries the FS because **which FS to hand it to is the decision itself**
/// (the same point `open_directly` fixed in #857). The path is carried along because the item's
/// location and the form the FS accepts are different things (#963 / #1318).
enum EditLaunch {
    /// The editor explicitly specified in the settings (`[editor] command`). **The outer list is
    /// the number of launches**, and the inner one is the paths handed to that one launch —
    /// `"together"` is all items in one launch, `"separate"` is N launches, one item each.
    ///
    /// It does not carry the FS because this route hands the OS path directly to the external
    /// process. That it can be handed over has been confirmed by the decision side with
    /// `is_same_shell_backend`.
    Editor {
        command: String,
        launches: Vec<Vec<std::path::PathBuf>>,
    },
    /// The Windows `edit` verb (no explicit specification, #1886). `ShellExecuteW` accepts only
    /// one file per call, so if there are several targets it is called one item at a time.
    Verb {
        targets: Vec<(
            std::sync::Arc<dyn crate::domain::FileSystem>,
            std::path::PathBuf,
        )>,
    },
}

impl EditPlan {
    /// The number of files about to be opened. Used for the gate decision and the wording.
    ///
    /// What is counted is the **number of files**, not the number of processes started. Even in
    /// one `"together"` process, handing over 500 items is still an accident, and what the user
    /// wants to confirm is "how many are being opened".
    fn target_count(&self) -> usize {
        match &self.method {
            EditLaunch::Editor { launches, .. } => launches.iter().map(Vec::len).sum(),
            EditLaunch::Verb { targets } => targets.len(),
        }
    }

    /// Whether a confirmation dialog should be shown before launching.
    fn needs_confirm(&self) -> bool {
        self.confirm_from
            .is_some_and(|threshold| self.target_count() >= threshold)
    }
}

/// The first failure of a run of launches, after **all of them** ran (see
/// [`FileExecuteController::run_edit_plan`] for why the rest is not abandoned).
///
/// **A cancel ([`AppError::OperationCancelled`]) gives way to a real failure** (#3077). The user
/// declined the security warning of one item; that is not what the toast should be spent on when
/// another item really failed — and a cancel is not shown, so letting it win would swallow the
/// failure. It is returned only when nothing else failed, so the caller still knows that not
/// everything was opened.
fn first_failure(results: impl Iterator<Item = Result<(), AppError>>) -> Result<(), AppError> {
    let is_cancel = |error: &AppError| matches!(error, AppError::OperationCancelled);
    let mut first: Option<AppError> = None;
    for result in results {
        let Err(error) = result else { continue };
        let replaces = match &first {
            None => true,
            Some(kept) => is_cancel(kept) && !is_cancel(&error),
        };
        if replaces {
            first = Some(error);
        }
    }
    first.map_or(Ok(()), Err)
}

/// Handing an item to the shell, carried by [`ModalDialogKind::ShellLaunch`] to
/// [`FileExecuteController::run_shell_launch`] (#3073).
///
/// For a file with the Mark of the Web, `ShellExecuteExW` shows "Open File - Security Warning"
/// and waits in a nested message loop on the calling thread — measured on 2026-11-15 for the
/// default verb (`.bat`) and for the `edit` verb (`.bat` / `.vbs`). Closing the main window
/// inside it frees the `WindowState` before the call returns, so the call is made with no borrow.
///
/// The warning is not the only way in (#3082): `ShellExecuteExW` dispatches the messages posted to
/// the calling thread even when it shows nothing — measured on 2026-11-21 with the `edit` verb of
/// a `.bat` without the Mark of the Web (`NOTEPAD.EXE %1`), 202 posted messages delivered during
/// an 85 ms call. The *Properties* verb, whose sheet is modeless and whose call returns at once,
/// was left out by #3073 for that reason, and is here since #3170: measured the same day, 1,242 to
/// 23,179 posted messages delivered during a 7 to 67 ms call (a file, a folder, a drive root, the
/// Recycle Bin).
///
/// **The target is fixed at the time of the press.**
pub enum ShellLaunch {
    /// The default verb of an item (`X` / Enter / double-click / *Open*, and the local referent
    /// of a `.lnk` on a remote FS).
    Open {
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        target: std::path::PathBuf,
    },
    /// `E` through the shell's `edit` verb (no `[editor] command`).
    Edit(Box<EditPlan>),
    /// A remote file's fetched copy (#2880), opened by the local file system.
    FetchedCopy {
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pending: super::remote_open_controller::PendingOpenFetch,
    },
    /// A remote file's fetched copy for editing (#1458), launched through the `edit` verb when no
    /// `[editor] command` is set (#3082). Only the id travels: the launch itself waits in the
    /// window state, so that a window destroyed with this post still queued does not leave the
    /// fetched copy behind (a discarded post would never drop what it owned).
    RemoteEdit(super::remote_edit_controller::RemoteEditId),
    /// The OS property sheet of an item (`I` in the list or the tree, IPC `ShowItemProperties`,
    /// #3170). Only the id travels: the FS and the path wait in the window state
    /// ([`QueuedProperties`](super::QueuedProperties)), so that a window destroyed with this post
    /// still queued does not leave them behind.
    Properties(super::PropertiesId),
}

/// The reasons `E` (edit) cannot open (#1886 / #1490).
///
/// With a multiple selection, **if even one item applies, the whole thing is stopped**
/// ([`edit_action`](FileExecuteController::edit_action)), so what is listed here is "why that one
/// item cannot be opened".
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum EditBlocked {
    /// The target is a folder (including `..`). With a multiple selection only the folders drop
    /// out, so this is what results when **not a single item remained**.
    IsDirectory,
    /// An item inside the Recycle Bin (#1672). If passed through, a deleted file would open in
    /// the editor.
    InRecycleBin,
    /// The FS it is placed on cannot hand the target to the outside (e.g. trying to hand the OS
    /// shell's namespace to an explicitly specified editor). Cloud / connection file systems /
    /// archives go to the side that fetches and edits them in #1458 ([`EditAction::Remote`]), so
    /// they do not fall here. Search results (`search://`) are delegated to the base, so they do
    /// not fall here (#1278).
    ///
    /// **The condition checked changes with the way of opening** (#1490). The `edit` verb is
    /// executed by the FS itself, so "can the path be handed to the OS shell"
    /// (`as_shell_actionable`) is enough, but an explicitly specified editor receives the OS path
    /// directly in an external process, so it also checks "is it a local real-entity FS"
    /// (`is_same_shell_backend`). The wording returned to the user ("Only local files can be
    /// opened for editing") is the same for both, so the reason is kept as one.
    NotShellActionable,
    /// The command line handed to the explicitly specified editor exceeds the limit of
    /// `CreateProcessW` (PR review P2 of #1490). It is reached when many long paths are selected
    /// with `"together"`.
    ///
    /// It is separated from [`NotShellActionable`](Self::NotShellActionable) because the action
    /// available to the user differs — reducing the selection makes it openable. It does not
    /// exist on the `edit` verb route (items are handed over one at a time).
    CommandLineTooLong,
    /// **The source FS could not be resolved** from a row of the cross-FS aggregated listing
    /// (signed out, unsupported scheme). It is separated from
    /// [`NotShellActionable`](Self::NotShellActionable) because the reason returned to the user
    /// differs — "only local files" is no guidance for a row that could not be resolved.
    Unresolvable,
    /// A multiple selection that includes remote items (#1458). Remote editing monitors and
    /// confirms one item at a time.
    RemoteMultiple,
    /// Remote but cannot be written back (a location such as an archive, or an item without a
    /// real byte sequence such as a Google native format, #1458). Even if edited, there is
    /// nowhere to save to.
    NotWritable,
}

pub struct FileExecuteController;

impl FileExecuteController {
    /// Opens a file in the editor (`E`, #1886 / #1490).
    ///
    /// How to open is decided by the setting `[editor] command`. If it is specified, that
    /// application is launched; if not, it goes to the Windows **`edit` verb** as before. The
    /// target is by default **the one cursor row of the active pane** (`Scope::List`), and only a
    /// user who sets `[editor] multiple` reaches the checked multiple selection.
    ///
    /// The 4 conditions that cannot be opened (a folder, the Recycle Bin, a FS that cannot be
    /// handed to the outside, a row whose source cannot be resolved) and a launch failure are all
    /// returned by notification. For the same reason as the sibling `V`
    /// ([`handle_view_file`](Self::handle_view_file)), if it were unresponsive, the user could not
    /// tell whether "the key is not working" or "that is the specification".
    pub fn handle_edit_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        match Self::edit_action(state, active_idx) {
            EditAction::Launch(plan) => {
                // If a confirmation is needed, ask **after posting** (#1957). This is a context
                // that holds `&mut WindowState`, and `MessageBoxW` also delivers an `AppMessage`
                // already posted, inside the OS, to the `wnd_proc` of the same thread. With a
                // setting that does not need it, it launches as it is, so posting is interposed
                // only when actually asking (the same practice as the delete confirmation, #1942).
                if plan.needs_confirm() {
                    post_app_message(
                        window,
                        AppMessage::ShowModalDialog(ModalDialogKind::BulkEditConfirm {
                            plan: Box::new(plan),
                        }),
                    );
                    return;
                }
                // The `edit` verb can show the security warning of a file with the Mark of the
                // Web, whose nested message loop may destroy the window (#3073): post it. The
                // configured editor is started with `CreateProcessW`, which shows nothing here.
                // One exhaustive `match`: a new launch method must decide which side it is on.
                match &plan.method {
                    EditLaunch::Verb { .. } => {
                        Self::post_shell_launch(window, ShellLaunch::Edit(Box::new(plan)));
                    }
                    EditLaunch::Editor { command, launches } => {
                        if let Err(error) = Self::launch_in_editor(command, launches) {
                            Self::notify_error(window, &error);
                        }
                    }
                }
            }
            // Rejections are handled in one exhaustive `match`. If the arms were split and the gap
            // plugged with `unreachable!`, adding one reason would make it fail at run time.
            EditAction::Warn(reason) => match reason {
                EditBlocked::IsDirectory => {
                    Self::show_warning(state, crate::fl!("toast-edit-file-only"));
                }
                EditBlocked::NotShellActionable => {
                    Self::show_warning(state, crate::fl!("toast-edit-local-only"));
                }
                // Keep the wording short. The toast width is fixed (measured 480px @144dpi), and
                // what exceeds it is cut with an ellipsis — adding "one sentence that guides to
                // the registration place" and making the essential advice unreadable was the
                // failure of #855.
                EditBlocked::CommandLineTooLong => {
                    Self::show_warning(state, crate::fl!("toast-edit-too-long"));
                }
                // The wording and the route are shared with `open_file_item`. Do not create a
                // state where pressing `X` and `E` on the same item says different things.
                EditBlocked::InRecycleBin => {
                    Self::notify_error(window, &AppError::RecycleBinItemNotOpenable);
                }
                // A row that could not be resolved also gets the same wording as
                // `open_directly`. Saying "Only local files" would be a **guidance with a
                // different cause** for a pin of a signed-out cloud.
                EditBlocked::Unresolvable => {
                    Self::notify_error(window, &AppError::ExternalOpenUnavailable);
                }
                EditBlocked::RemoteMultiple => {
                    Self::show_warning(state, crate::fl!("toast-edit-remote-multiple"));
                }
                EditBlocked::NotWritable => {
                    Self::show_warning(state, crate::fl!("toast-edit-not-writable"));
                }
            },
            EditAction::Remote(request) => {
                super::RemoteEditController::start(state, request);
            }
            EditAction::Nothing => {}
        }
    }

    /// The count gate (#1490 / #1371). `true` if it is fine to continue.
    ///
    /// #1371 was passed over because a threshold "cannot be crossed" on its own, since there was
    /// no route at all that hands a multiple selection to an external process. `[editor]
    /// multiple` creates that route, so the gate is introduced at the same time.
    /// Confirms the launch of editing for several items, and launches if approved
    /// (the delivery target of [`ModalDialogKind::BulkEditConfirm`], #1957).
    ///
    /// The borrow has 2 stages (the same shape as `popup_host`. The launch itself does not need
    /// `WindowState`, so what is re-taken "after closing" is only the failure notification, and
    /// that is posted too). The count gate is carried on the plan by [`EditPlan::needs_confirm`],
    /// so no decision remains here.
    ///
    /// [`ModalDialogKind::BulkEditConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::BulkEditConfirm
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn confirm_bulk_edit_and_run(window: HWND, plan: EditPlan) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. Before opening ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let title = crate::fl!("confirm-edit-many-title");
        let message = crate::fl!("confirm-edit-many-message", count = plan.target_count());
        if !dialog_service.show_confirm_dialog(Some(window), &title, &message) {
            return;
        }
        Self::notify_edit_failure(window, Self::run_edit_plan(plan, window));
    }

    /// Reports the result of an `E` launch: a failure is shown, **a cancel is not** (#3077) — the
    /// user pressed Cancel on the shell's security warning, so nothing went wrong. The one merge
    /// point of the two deliveries that launch an [`EditPlan`] (`run_shell_launch`'s
    /// [`ShellLaunch::Edit`] and [`Self::confirm_bulk_edit_and_run`]).
    fn notify_edit_failure(window: HWND, result: Result<(), AppError>) {
        match result {
            Ok(()) | Err(AppError::OperationCancelled) => {}
            Err(error) => Self::notify_error(window, &error),
        }
    }

    /// Posts a hand-over to the shell (#3073). See [`ShellLaunch`]. Returns whether the post was
    /// queued (`PostMessageW` fails when the thread's queue is full): a caller that keeps the
    /// launch's material elsewhere cleans it up on `false` (#3082).
    pub(crate) fn post_shell_launch(window: HWND, launch: ShellLaunch) -> bool {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::ShellLaunch(launch)),
        )
    }

    /// Hands an item to the shell to open or edit it, or to show its property sheet (the delivery
    /// target of [`ModalDialogKind::ShellLaunch`], #3073 / #3170).
    ///
    /// For a file with the Mark of the Web the shell's security warning runs **a nested message
    /// loop on this thread**, in which `WM_CLOSE` is processed: `DestroyWindow` → `WM_DESTROY`
    /// frees the `WindowState` (`Box::from_raw`) while `ShellExecuteExW` is still on the stack.
    /// The command used to call it holding `&mut WindowState` and then put the focus back through
    /// it — measured on 2026-11-15, the window was already gone when the call returned. So the
    /// borrow is split into the 3 stages of `popup_host`, and **when the window is gone after the
    /// shell returns, nothing that needs the state is done**.
    ///
    /// The follow-up, when the window is still there: the focus goes back to the list for an open
    /// (the warning took it; `X` did this right after the call before #3073, and from the list —
    /// Enter, a double-click — it is already there), a built-in command sequence (#1536) is told
    /// that the step did its work (it starts no job), and a fetched copy gets its toast. The
    /// cleanup of a fetched copy whose launch was cancelled or failed needs no state and is done
    /// either way.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window, and no borrow of its
    /// `WindowState` may be alive at the time of the call.
    pub(crate) unsafe fn run_shell_launch(window: HWND, launch: ShellLaunch) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. Before calling: the window must still carry its state ---
        if unsafe { popup_host::state_of(window) }.is_none() {
            if let ShellLaunch::FetchedCopy { pending, .. } = launch {
                super::RemoteOpenController::after_launch(
                    window,
                    pending,
                    Err(AppError::OperationCancelled),
                );
            }
            // A remote edit's queued launch and a queued property sheet went with the window
            // state.
            return;
        }
        // --- 2. During the shell's dialog: zero borrows ---
        let hwnd = Some(window.0 as isize);
        let mut remote_edit = None;
        let (launched, toast, refocus) = match launch {
            ShellLaunch::Open { fs, target } => {
                // The result is not reported (as before #3073). For a command sequence only a
                // cancel at the warning stops the step: the other failures are not shown, so a
                // stop would come with "Stopped after the execute dialog" for a dialog nobody
                // saw — before #3073 the sequence moved on past them, and it still does.
                let result = match fs.as_shell_actionable() {
                    Some(shell_fs) => shell_fs.execute(&target, hwnd),
                    None => Err(AppError::ExternalOpenUnavailable),
                };
                (
                    !matches!(result, Err(AppError::OperationCancelled)),
                    None,
                    true,
                )
            }
            ShellLaunch::Edit(plan) => {
                let result = Self::run_edit_plan(*plan, window);
                let ok = result.is_ok();
                Self::notify_edit_failure(window, result);
                // `E` did not move the focus after launching (as before).
                (ok, None, false)
            }
            ShellLaunch::FetchedCopy { fs, pending } => {
                let result = match fs.as_shell_actionable() {
                    Some(shell_fs) => {
                        shell_fs.execute(super::RemoteOpenController::local_path(&pending), hwnd)
                    }
                    None => Err(AppError::ExternalOpenUnavailable),
                };
                let toast = super::RemoteOpenController::after_launch(window, pending, result);
                // The fetch's completion handler did not move the focus either (as before).
                (toast.is_some(), toast, false)
            }
            ShellLaunch::RemoteEdit(id) => {
                // The launch is taken out of the state with a borrow that ends before the call.
                // The watch, the launch and the cleanup of a failure or a cancel need no state.
                let queued = unsafe { popup_host::state_of(window) }
                    .and_then(|state| super::RemoteEditController::take_queued(state, id));
                remote_edit = queued.map(|launch| {
                    (
                        id,
                        super::RemoteEditController::start_by_edit_verb(window, launch),
                    )
                });
                // Always "accomplished" for a command sequence (#1536): the step's work was the
                // fetch job, whose outcome the sequence already counts. Before #3082 the launch
                // was not posted and a failed or declined one did not stop the sequence; reporting
                // it as not launched here would stop it as "after the dialog" for a dialog that
                // was never shown. A real failure is reported by its own notification.
                (true, None, false)
            }
            ShellLaunch::Properties(id) => {
                // Taken out of the state with a borrow that ends before the call.
                let Some((fs, target)) = (unsafe { popup_host::state_of(window) })
                    .and_then(|state| state.ui.queued_properties.take(id))
                else {
                    return;
                };
                // A failure is reported with no state. For a command sequence this delivery
                // always counts as done (there is no cancel: the sheet is modeless); a failure
                // still stops the sequence, through the delivery of its error notification — a
                // counted modal that closes without starting anything, as before #3170, when the
                // call was synchronous. The focus is not moved (as before; the sheet takes it).
                let result = match fs.as_shell_actionable() {
                    Some(shell_fs) => shell_fs.show_properties(&target, hwnd),
                    None => Err(AppError::ExternalOpenUnavailable),
                };
                if let Err(error) = result {
                    Self::notify_error(window, &error);
                }
                (true, None, false)
            }
        };
        // --- 3. After the shell returned: take the borrow again ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            // A started remote edit is dropped unregistered, as when the window closes during an
            // edit (its `Drop` stops the watch and keeps a copy with unsaved changes).
            log::info!("the window was closed during the shell call; skipping the follow-up");
            return;
        };
        if launched {
            super::CommandSequenceController::on_modal_accomplished(state);
        }
        if let Some((id, started)) = remote_edit {
            super::RemoteEditController::finish_launch(state, window, id, started);
        }
        if let Some(message) = toast {
            super::RemoteOpenController::show_opened_toast(state, message);
        }
        if refocus {
            LayoutController::restore_focus(state);
        }
    }

    /// Launches according to the plan. Returns the **first failure** (`Ok` on success).
    ///
    /// Even if one fails midway, the remaining launches continue. That one item could not be
    /// opened is no reason not to open the rest — what the user asked for is "open this list",
    /// and the decision to give up is not ours. The return is narrowed to the first one because
    /// only one toast is shown (stacking N of them would fill the screen and make the first
    /// reason unreadable).
    ///
    /// It does not take `state` because this is the pure launch part that is responsible for
    /// **everything up to the notification**. No side effect is interposed between the decision
    /// (`edit_action`) and the notification (`handle_edit_file`).
    fn run_edit_plan(plan: EditPlan, window: HWND) -> Result<(), AppError> {
        match plan.method {
            EditLaunch::Editor { command, launches } => Self::launch_in_editor(&command, &launches),
            EditLaunch::Verb { targets } => Self::launch_by_edit_verb(&targets, window),
        }
    }

    /// The configured editor's part of [`Self::run_edit_plan`]. `CreateProcessW` shows no dialog
    /// in this process, so it may run where `WindowState` is borrowed — kept apart from the shell's
    /// part so that this stays visible to `tests/modal_dialog_borrow_test.rs` (#3073).
    fn launch_in_editor(
        command: &str,
        launches: &[Vec<std::path::PathBuf>],
    ) -> Result<(), AppError> {
        first_failure(launches.iter().map(|paths| {
            crate::infrastructure::external_app_launch::open_in_external_app(command, paths)
        }))
    }

    /// The `edit` verb's part of [`Self::run_edit_plan`]. It can show the shell's security
    /// warning, so it is called only from a delivery target (#3073).
    fn launch_by_edit_verb(
        targets: &[(
            std::sync::Arc<dyn crate::domain::FileSystem>,
            std::path::PathBuf,
        )],
        window: HWND,
    ) -> Result<(), AppError> {
        first_failure(targets.iter().map(|(fs, path)| {
            // The capability has been confirmed by `edit_action`, but it can only be taken out
            // again from the `Arc<dyn FileSystem>` (it cannot be carried across the borrow). When
            // it cannot be taken out, **do not return silently** — that is exactly the
            // unresponsiveness removed in #1886.
            match fs.as_shell_actionable() {
                Some(shell_fs) => shell_fs.edit(path, Some(window.0 as isize)),
                None => Err(AppError::ExternalOpenUnavailable),
            }
        }))
    }

    /// Shows a warning toast (does nothing on a headless route that has no toast manager).
    fn show_warning(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// The decision body of `E`. It does not launch a process; it only returns what should be
    /// done.
    ///
    /// **The FS and the path are taken from [`open_target`](Self::open_target)** (#857 / #1318).
    /// Previously the edit verb was thrown at `services.file_system` (= the one
    /// `LocalFileSystem` for the whole application) regardless of the pane, and the paths of
    /// items on cloud / connection file systems / inside archives could not be resolved as OS
    /// paths and did not launch. `open_directly` fixed this in #857, but only `E` was left behind
    /// by that migration. If the merge point is shared, the matter that the FS differs per row in
    /// the cross-FS aggregated listing (`pinned://` / `tag://`) and the path form the FS
    /// accepts (#963) are also aligned at the same time.
    ///
    /// The order of the decisions is "folder → Recycle Bin → resolving the source → FS
    /// capability". The folder is looked at first because, for a folder row of the Recycle Bin,
    /// "Only files can be opened for editing" connects more directly to the user's next possible
    /// action than "Recycle Bin items cannot be opened. Restore it first."
    ///
    /// # The predicate changes when there is an explicit specification (#1490)
    ///
    /// The `edit` verb is **executed by the FS itself**, so `as_shell_actionable()` alone is
    /// needed. An explicitly specified editor **receives the OS path directly in an external
    /// process**, so that is not enough, and it also checks "is it a local real-entity FS"
    /// (`is_same_shell_backend`). It is the same point of view as
    /// `FileOperationController::local_physical_source_ok` of `V`, but that one is **per pane**
    /// (`pane.get_current_fs()`) and has no per-row resolution for the cross-FS aggregated
    /// listing (`pinned://` / `tag://`). `E` goes through `open_target` since #1886, so it can be
    /// applied to the FS resolved there — it becomes a stronger form. Whether to align `V` is
    /// within the territory of #1384 (dispatching the viewer's external application).
    ///
    /// # If even one item does not pass, nothing is launched
    ///
    /// If a row that cannot be opened is mixed into a multiple selection, **not a single item is
    /// launched**. Opening partially becomes "I pressed it and only some opened", and there is no
    /// means to return which ones did not open (a toast is one, and cannot carry N reasons). If
    /// everything is stopped, the reason is settled as one, and the user can uncheck and press
    /// again.
    fn edit_action(state: &mut WindowState, pane_index: usize) -> EditAction {
        use crate::domain::config::EditorMultiple;

        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let command = config.editor_command().map(str::to_string);
        let mode = config.editor_multiple();
        let confirm_from = match config.editor_confirm_threshold() {
            0 => None,
            threshold => Some(threshold),
        };

        let items = Self::edit_targets(state, pane_index, mode);
        if items.is_empty() {
            return EditAction::Nothing;
        }
        // `..` is also included in `is_dir()` (`Directory | ParentDir`). An archive (`Archive`)
        // is not included and is a target to open as before — going inside is the job of the
        // activation side, and `E` is "edit".
        //
        // With a multiple selection, folders are **dropped** and processing goes on. Situations
        // where folders and files are checked together (e.g. the whole view was selected) are
        // ordinary, and opening not a single item there is far from the intent. If dropping
        // leaves 0 items, it returns the same "only files" as for a single item.
        let files: Vec<_> = items
            .into_iter()
            .filter(|item| !item.file_type.is_dir())
            .collect();
        if files.is_empty() {
            return EditAction::Warn(EditBlocked::IsDirectory);
        }
        // Items in the Recycle Bin are not opened (#1672). If this is not blocked, **a deleted
        // file opens in the editor** — the row's path `C:\$Recycle.Bin\{SID}\$R….txt` is a real
        // local path, so the `edit` verb straightforwardly succeeds. It uses the same predicate
        // as `open_file_item`, so as not to create a mismatch where `X` stops but `E` opens.
        if files
            .iter()
            .any(|item| crate::domain::virtual_path::is_recycle_bin_internal_path(&item.path))
        {
            return EditAction::Warn(EditBlocked::InRecycleBin);
        }

        let mut targets = Vec::with_capacity(files.len());
        for item in &files {
            let Some(resolved) = Self::open_target(state, pane_index, &item.path) else {
                return EditAction::Warn(EditBlocked::Unresolvable);
            };
            targets.push(resolved);
        }

        // Items that are remote (cloud / connection file systems / S3 / archives) are fetched
        // into a temporary folder, edited, and the save is written back (#1458). The "remote"
        // predicate is the same as the diff tool's fetch (`DiffController::resolve_side`) — what
        // is neither a local real entity nor the OS shell's namespace (a FS that has its own
        // `as_shell_actionable`. It has no `open_read`).
        if let Some(index) = targets
            .iter()
            .position(|(fs, _)| Self::is_fetchable_remote(state, fs.as_ref()))
        {
            // A session monitors and confirms one item at a time, so several are not started
            // together (so that it is not confused which confirmation belongs to which file). A
            // selection mixed with local ones is refused for the same reason.
            if targets.len() > 1 {
                return EditAction::Warn(EditBlocked::RemoteMultiple);
            }
            let (fs, path) = targets.swap_remove(index);
            // On a location that cannot be written back (a nested archive, an archive other than
            // ZIP, etc.), even if edited there is nowhere to save to.
            if fs.as_writable().is_none() {
                return EditAction::Warn(EditBlocked::NotWritable);
            }
            let item = &files[0];
            // An item without a real byte sequence (a Google native format, a Box bookmark) turns
            // out, when fetched, to be an exported other format (docx, etc.) or a URL, and
            // writing back would overwrite the position of the original item with that.
            if item.subkind.is_some() {
                return EditAction::Warn(EditBlocked::NotWritable);
            }
            let location = Self::remote_edit_location(state, pane_index, item);
            return EditAction::Remote(super::remote_edit_controller::RemoteEditRequest {
                fs,
                path,
                name: item.name.clone(),
                size: item.size,
                location,
                command,
            });
        }

        let method = match command {
            Some(command) => {
                if targets.iter().any(|(fs, _)| {
                    !crate::domain::file_system::is_same_shell_backend(
                        fs.as_ref(),
                        state.services.file_system.as_ref(),
                    )
                }) {
                    return EditAction::Warn(EditBlocked::NotShellActionable);
                }
                let paths: Vec<_> = targets.into_iter().map(|(_, path)| path).collect();
                let launches: Vec<Vec<_>> = match mode {
                    EditorMultiple::Together => vec![paths],
                    _ => paths.into_iter().map(|path| vec![path]).collect(),
                };
                // Check the length limit of `CreateProcessW` **before launching** (PR #1902 review
                // P2). If it is passed over the limit, the process creation itself fails, no item
                // opens, and `ExternalOpenFailed` inserts the prefix so that it can be read as
                // "the registered editor is bad" — a guidance with a different cause (confirmed
                // on a real machine: with 200 long paths only "Could not open with an external
                // app (pwsh.exe …" appeared).
                //
                // It is placed before the gate (the confirmation dialog). Having the user confirm
                // the count and then refusing would make the user make a pointless decision.
                if launches.iter().any(|paths| {
                    !crate::infrastructure::external_app_launch::fits_command_line(&command, paths)
                }) {
                    return EditAction::Warn(EditBlocked::CommandLineTooLong);
                }
                EditLaunch::Editor { command, launches }
            }
            // Without an explicit specification, the `edit` verb. **`mode` is not looked at
            // here** — `ShellExecuteW` accepts only one file per call, so `"together"` naturally
            // becomes the same one-item-at-a-time sequence as `"separate"`. The folding is not
            // done on the config accessor side because the settings panel needs to read and write
            // the value the user chose as it is (if folded, merely clearing the explicit
            // specification and reopening would silently change the combo box's selection).
            None => {
                if targets
                    .iter()
                    .any(|(fs, _)| fs.as_shell_actionable().is_none())
                {
                    return EditAction::Warn(EditBlocked::NotShellActionable);
                }
                EditLaunch::Verb { targets }
            }
        };

        EditAction::Launch(EditPlan {
            method,
            confirm_from,
        })
    }

    /// The location shown in the confirmation of remote editing (the item's parent folder,
    /// #1458). `None` if unknown.
    ///
    /// **It is used for display only.** The write-back destination is the path of the item used
    /// for the fetch itself (for an ID-based FS, its real entity), so editing can start even if
    /// this is not settled — refusing would make it impossible to edit from cloud search results
    /// (PR#2568 review P2).
    ///
    /// - An ordinary folder listing: the item's parent is **the displayed folder itself**. It is
    ///   not derived backwards from the item's path — an item of an ID-based FS (Google Drive /
    ///   Box) has the form `gdrive://{fileId}` that does not contain the parent, and `parent()`
    ///   would be the "Cloud Drives" section (`cloud://`).
    /// - Search results: the existing parent resolution that looks up the location the row
    ///   carries ([`search_hit_parent`]. The origin if directly under the origin, the location
    ///   of `relative_dir` if below it).
    /// - Otherwise (rows of a cross-FS aggregated listing or a recursive listing): looked up from
    ///   the item's path, and for an ID-based one with only one segment it is unknown.
    ///
    /// [`search_hit_parent`]: crate::application::navigator::search_hit_parent
    fn remote_edit_location(
        state: &WindowState,
        pane_index: usize,
        item: &crate::domain::FileItem,
    ) -> Option<VirtualPath> {
        let current = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)?
            .get_current_path();
        if current.is_search() {
            return crate::application::navigator::search_hit_parent(current, item);
        }
        if !crate::application::navigator::is_cross_fs_listing(current)
            && item.relative_dir.is_none()
        {
            return Some(current.clone());
        }
        match VirtualPath::from_string(&item.path.to_string_lossy()) {
            VirtualPath::GoogleDrive { segments }
            | VirtualPath::Box { segments }
            | VirtualPath::PCloud { segments }
                if segments.len() <= 1 =>
            {
                None
            }
            path => path.parent(),
        }
    }

    /// Whether it is a target to fetch and edit (#1458). A FS that is neither a local real entity
    /// nor the OS shell's namespace.
    fn is_fetchable_remote(state: &WindowState, fs: &dyn crate::domain::FileSystem) -> bool {
        !crate::domain::file_system::is_same_shell_backend(fs, state.services.file_system.as_ref())
            && fs.as_shell_actionable().is_none()
    }

    /// The list of targets `E` opens (#1490).
    ///
    /// `Focused` is the one cursor row, which is exactly the behavior up to #1886. Otherwise it
    /// goes through the central
    /// [`Pane::get_selected_file_items`](crate::presentation::components::Pane::get_selected_file_items)
    /// — with no check it falls to the one cursor row, and `..` is removed. The way of
    /// collecting targets is **not rewritten here** because back when the exclusion of `..` was
    /// placed per entry point, misses recurred as many times as there were entry points (#1274).
    fn edit_targets(
        state: &WindowState,
        pane_index: usize,
        mode: crate::domain::config::EditorMultiple,
    ) -> Vec<crate::domain::FileItem> {
        use crate::domain::config::EditorMultiple;

        if mode == EditorMultiple::Focused {
            return NavigationController::get_focused_item(state, pane_index)
                .into_iter()
                .collect();
        }
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_selected_file_items())
            .unwrap_or_default()
    }

    /// Opens the focused file with the **view-only application** registered in the settings
    /// (#855, `V`).
    ///
    /// Whereas `X` ([`handle_execute_file`](Self::handle_execute_file)) follows the Windows file
    /// association, this always hands the file to the same registered application regardless of
    /// the extension. It corresponds to `V` = View of FD / AFxW-family file managers, and lets
    /// one fix a single application for "taking a quick look at the contents".
    ///
    /// Only when the matching row has **two or more things to open with** does it not launch, and
    /// posts a choice menu (#1919. It merges into the same frame as the `X` / Enter side).
    ///
    /// The launch is fast (one `CreateProcessW`, with no read that involves network I/O like
    /// `.lnk` resolution), so it is called on the UI thread. The same treatment as the terminal
    /// launch of #877.
    ///
    /// The conditions under which it does not launch (unregistered, folder, non-local, no
    /// matching dispatch, command line too long) are all returned with a toast. If it were
    /// unresponsive, the user could not tell whether "the key is not working" or "that is the
    /// specification". **Use a separate wording for each reason** — where to go to fix it
    /// differs, so folding them would give guidance that does not match the facts (#1384).
    ///
    /// **Do not put a pointer to where to go** such as "Settings > General > Viewer" in the
    /// wording. The toast width is fixed (measured 480px @144dpi), and what exceeds it is cut
    /// with an ellipsis — on a real machine "No viewer application is registered (Settings >
    /// General > Vie…" appeared and the essential pointer became unreadable. The registration
    /// place is visible in the tree when the settings dialog is opened.
    pub fn handle_view_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        match Self::viewer_action(state, active_idx) {
            ViewerAction::Launch { command, path } => {
                if let Err(error) = crate::infrastructure::external_app_launch::open_in_external_app(
                    &command,
                    std::slice::from_ref(&path),
                ) {
                    Self::notify_error(window, &error);
                }
            }
            ViewerAction::Choose { candidates, path } => Self::request_open_with_menu(
                window,
                path,
                candidates,
                crate::presentation::windows::window_state::open_with_menu::OpenWithOrigin::View,
            ),
            ViewerAction::Warn(reason) => {
                let message = match reason {
                    ViewerBlocked::NotConfigured => crate::fl!("toast-viewer-not-configured"),
                    ViewerBlocked::IsDirectory => crate::fl!("toast-viewer-file-only"),
                    ViewerBlocked::NotLocal => crate::fl!("toast-viewer-local-only"),
                    ViewerBlocked::NoRuleMatched => crate::fl!("toast-viewer-no-rule-matched"),
                    ViewerBlocked::TooLong => crate::fl!("toast-viewer-command-too-long"),
                };
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(message));
                }
            }
            ViewerAction::Nothing => {}
        }
    }

    /// The decision body of `V`. It does not launch a process; it only returns what should be
    /// done.
    ///
    /// The target is **the one cursor row of the active pane** (not a checked multiple
    /// selection). A viewer is a tool for looking at one file, and opening 10 checked files at
    /// once in separate processes is close to an accident. The binding is `Scope::Any`, but even
    /// when the tree has the focus the target stays the cursor row of the active pane (the
    /// tree's selected node is always a folder, and there is no point handing it to a viewer).
    ///
    /// **Which application opens it is decided by the target's name** (#1384). The resolution is
    /// owned by [`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch), and here
    /// only "is it unregistered" is looked at first — if `[viewer]` has neither a dispatch nor a
    /// `command`, whatever the target is, the next action to take is to open the settings, so it
    /// is returned before the folder check.
    ///
    /// For the local check it uses [`FileOperationController::local_physical_source_ok`], which
    /// looks at the **target item** (#1278). Only an OS file system path can be handed to an
    /// external process, and items on cloud / archive / pseudo FS / Recycle Bin have no
    /// corresponding real entity.
    ///
    /// It does **not reuse** `local_physical_dest_ok` of #877 (terminal) and #882 (`.lnk`
    /// creation). That one asks "can the current location be a write destination", and is the
    /// check for commands whose target is the current folder itself. The target of `V` is the
    /// focus row, so the point of view differs, and they disagree on search results
    /// (`search://`, #482) — the current location is a search location with no real entity, but
    /// the item is a real local file and can be handed over. It is aligned to the same point of
    /// view as the sibling `E` (edit) working on search results.
    fn viewer_action(state: &WindowState, pane_index: usize) -> ViewerAction {
        use crate::application::viewer_rules::ViewerDispatch;
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let Some(item) = NavigationController::get_focused_item(state, pane_index) else {
            return ViewerAction::Nothing;
        };
        let is_dir = item.file_type.is_dir();
        let name = item.name.clone();
        let path = item.path.clone();

        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let dispatch = ViewerDispatch::from_config(&config);
        if dispatch.is_empty() {
            return ViewerAction::Warn(ViewerBlocked::NotConfigured);
        }

        if is_dir {
            return ViewerAction::Warn(ViewerBlocked::IsDirectory);
        }
        if !FileOperationController::local_physical_source_ok(state, pane_index) {
            return ViewerAction::Warn(ViewerBlocked::NotLocal);
        }

        // The dispatch is resolved **only after passing all the rejection conditions**. Returning
        // "no row matches" for a folder or a non-local item could be misread as the pattern being
        // what to fix.
        let Some(commands) = dispatch.resolve(&name) else {
            return ViewerAction::Warn(ViewerBlocked::NoRuleMatched);
        };
        // A row with two or more entries lets the user choose at run time (#1919). The length
        // check gives a different result per candidate, so it is deferred to after the choice
        // (`open_with_menu`).
        let [command] = commands else {
            return ViewerAction::Choose {
                candidates: commands.to_vec(),
                path,
            };
        };
        let command = command.clone();

        // The length is measured on the **assembled result**, per launch (#1490). What `V` hands
        // over is always one item, but the prefix is free-form, so the limit can be reached here
        // alone.
        if !crate::infrastructure::external_app_launch::fits_command_line(
            &command,
            std::slice::from_ref(&path),
        ) {
            return ViewerAction::Warn(ViewerBlocked::TooLong);
        }

        ViewerAction::Launch { command, path }
    }

    /// Opens a non-folder row of the list (#2879). The entry points (Enter / double-click / `X` /
    /// "Open") merge here still holding the row — [`open_file_item`](Self::open_file_item)
    /// receives only the path and the name, and cannot see the row's kind.
    ///
    /// **A symbolic link on a FS that cannot hand the path to the shell (SFTP / FTP)** may have a
    /// folder as its referent, so before opening it as a file the link is followed in a
    /// background job. If it is a folder, the link row itself is opened through the same entry
    /// point as a folder row (the address stays the link's path), and if it is a file it returns
    /// to the conventional file route. Following involves network round trips, so it is not done
    /// on the UI thread.
    ///
    /// A local (shell-capable) `Symlink` row is handed to the shell as before. Locally, a link to
    /// a folder is enumerated as `Directory`, so only links to files come here.
    pub fn open_non_directory_item(
        state: &mut WindowState,
        pane_index: usize,
        item: &crate::domain::FileItem,
        window: HWND,
    ) {
        if item.file_type == crate::domain::FileType::Symlink
            && Self::request_symlink_resolution(state, pane_index, item)
        {
            return;
        }
        Self::open_file_item(state, pane_index, &item.path, &item.name, window);
    }

    /// If it is a symbolic link on a FS without shell capability, submits the check of the
    /// referent's kind to a background job and returns `true` (= opening was held back) (#2879).
    /// The FS is looked at by the **row's source** ([`open_target`]; a row of the cross-FS
    /// aggregated listing cannot be represented by the pane's FS).
    ///
    /// The Recycle Bin's internal representation is not submitted — it is sent to the rejection
    /// of [`open_file_item`](Self::open_file_item).
    ///
    /// [`open_target`]: Self::open_target
    fn request_symlink_resolution(
        state: &mut WindowState,
        pane_index: usize,
        item: &crate::domain::FileItem,
    ) -> bool {
        if crate::domain::virtual_path::is_recycle_bin_internal_path(&item.path) {
            return false;
        }
        let Some((source_fs, _)) = Self::open_target(state, pane_index, &item.path) else {
            return false;
        };
        if source_fs.as_shell_actionable().is_some() {
            return false;
        }
        Self::submit_link_resolution(
            state,
            pane_index,
            &item.path,
            &item.name,
            crate::application::job_manager::LinkSubject::Symlink(item.clone()),
        )
    }

    /// "Executes" a non-directory item (the only route shared by Enter / double-click, #857 /
    /// #858).
    ///
    /// The decision is made by the **capability of the active pane's FS** (previously the local
    /// FS was used regardless of the pane, so even an item on the cloud fell to the local FS's
    /// `ShellExecuteW`):
    ///
    /// 1. [`ShellActionFileSystem`](crate::domain::file_system::ShellActionFileSystem) —
    ///    local / shell namespace / search results. Delegated to the OS shell as before.
    /// 2. [`WebOpenableFileSystem`](crate::domain::file_system::WebOpenableFileSystem) — a cloud
    ///    that cannot be executed by the OS shell. First try whether the direct link of
    ///    `document_url()` can be wrapped in an Office URI scheme (= editing and saving are
    ///    reflected in the original), and if it cannot, hand `browser_url()` to the default
    ///    handler (the browser).
    /// 3. A FS with neither capability (SFTP / FTP / S3 / MEGA / WPD / inside an archive) is
    ///    fetched into a temporary folder as a read-only copy and then opened by the association
    ///    (#2880, [`RemoteOpenController`](super::RemoteOpenController)). The fetch is a job, and
    ///    the launch is after the completion notification.
    ///
    /// The Office route is chosen only when both "an Office target extension" and "it is a direct
    /// link" are satisfied. This dispatch itself is concentrated in
    /// [`web_open_uri`](crate::application::web_open::web_open_uri), and the case where the
    /// `.url` target is a file on the cloud (#1063) also goes through the same function, so the
    /// way of opening does not disagree depending on the route.
    ///
    /// When the launch fails it does not stay unresponsive, and tells with a toast
    /// (`ExternalOpen*` is Recoverable).
    ///
    /// **Before** this dispatch comes the **resolution of the referent of a link item (`.lnk` /
    /// `.url`)** (#1054 / #1055 / #1062). If a `.lnk` whose referent is a folder is thrown whole
    /// at the shell, Explorer starts in a separate process, and a `.url` pointing to a cloud
    /// folder opens in the browser. In both cases, as a file manager, it navigates in its own
    /// pane. The resolution continues **asynchronously** to
    /// [`handle_shortcut_resolved`](Self::handle_shortcut_resolved).
    ///
    /// Submitting the resolution does not depend on the FS kind (#1062). If it were placed inside
    /// the shell route, a `.lnk` on cloud / WebDAV / FTP / SFTP / archives would pass through and
    /// merely open a Web URL in the browser (= it would not work as a shortcut). The difference
    /// in how they are read is absorbed by the resolution side.
    pub fn open_file_item(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        window: HWND,
    ) {
        // Items in the Recycle Bin are not targets to open (#1672). What is passed here is the
        // internal representation `C:\$Recycle.Bin\{SID}\$R…`, and if passed through, a deleted
        // file launches in the associated application (Explorer does not execute it). It uses
        // the **same predicate** as `prepare_set_path`, which stops navigation on the folder
        // side, so as not to create a mismatch where a folder cannot be opened but a file can.
        //
        // It is dropped **before** the link resolution. If placed after it, a resolution job
        // would run for a deleted `.lnk`, and execution would slip out through another entry
        // point, the arrival of the resolution result (`handle_shortcut_resolved`).
        if crate::domain::virtual_path::is_recycle_bin_internal_path(path) {
            Self::notify_error(window, &AppError::RecycleBinItemNotOpenable);
            return;
        }
        // The resolution can stall, so it is thrown to a background job, and here execution is
        // held back and it returns.
        if Self::request_link_resolution(state, pane_index, path, name) {
            return;
        }
        Self::open_directly(state, pane_index, path, name, window);
    }

    /// Opens the item **according to the capabilities of the FS it is placed on**, without
    /// interposing link resolution (the dispatch of 1–3 above).
    ///
    /// It is called both when the item was not a link item and when resolution failed and it
    /// falls back to the conventional route. If the latter were fixed to "shell execute", a
    /// `.lnk` on a cloud without shell capability that could not be resolved would be
    /// **unresponsive** (#1062).
    ///
    /// **This is where `[[open_rules]]` (#1358) takes effect.** It is a form that interposes one
    /// tier before 1–3 above, and if nothing matches the conventional route continues as it is.
    /// The entry points (`X` / Enter / double-click / right-click "Open") already merge here, so
    /// there is also only one point where the dispatch is applied.
    fn open_directly(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        window: HWND,
    ) {
        let Some((fs, target)) = Self::open_target(state, pane_index, path) else {
            Self::notify_error(window, &AppError::ExternalOpenUnavailable);
            return;
        };

        if Self::launch_by_open_rule(state, window, fs.as_ref(), &target, name) {
            return;
        }

        // The shell may show its security warning (a file with the Mark of the Web) in a nested
        // message loop that can destroy the window, so the call is posted (#3073).
        if fs.as_shell_actionable().is_some() {
            Self::post_shell_launch(window, ShellLaunch::Open { fs, target });
            return;
        }

        // A FS that can be handed to neither the shell nor the browser opens a fetched copy
        // (#2880). The predicate is the same as the "fetchable remote" of `E` and the diff tool
        // (so that the range of targets does not disagree between `X` and `E`). A FS with shell
        // capability has already left just before, so what matters here is only whether it has
        // Web capability.
        if fs.as_web_openable().is_none() && Self::is_fetchable_remote(state, fs.as_ref()) {
            super::RemoteOpenController::start(state, fs, target, name);
            return;
        }
        let Some(web_fs) = fs.as_web_openable() else {
            Self::notify_error(window, &AppError::ExternalOpenUnavailable);
            return;
        };

        // The dispatch between an Office URI and a browser URL is shared with the route that
        // opens the target of a `.url` (#1063) (so that the same file is not opened differently
        // depending on the route).
        let result =
            crate::application::web_open::web_open_uri(web_fs, &target, name).and_then(|uri| {
                crate::infrastructure::external_open::open_uri(&uri, Some(window.0 as isize))
            });

        if let Err(error) = result {
            Self::notify_error(window, &error);
        }
    }

    /// Whether it could be opened by `[[open_rules]]` (#1358). If `true`, it launched or told the
    /// reason, so the caller must not proceed to the conventional route.
    ///
    /// The decision and the side effects are separated, and the decision is owned by
    /// [`open_rule_action`](Self::open_rule_action) (in a form that can be verified as a table
    /// without launching a process). Here there is only reading the settings, launching and
    /// notifying.
    fn launch_by_open_rule(
        state: &mut WindowState,
        window: HWND,
        fs: &dyn crate::domain::FileSystem,
        target: &Path,
        name: &str,
    ) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        // Only an OS file system path can be handed to an external process. Items of cloud /
        // archive / pseudo FS / Recycle Bin / shell namespace have no corresponding real entity,
        // so they are dropped before looking up the dispatch (the same predicate as `V`'s
        // `local_physical_source_ok`, but what is looked at is **not the pane's FS but the FS of
        // the row's source** — a row of the cross-FS aggregated listing cannot be represented
        // by the pane's pseudo FS, #1318).
        let passable = crate::domain::file_system::is_same_shell_backend(
            fs,
            state.services.file_system.as_ref(),
        );
        let path = target.to_path_buf();

        match Self::open_rule_action(&config, passable, &path, name) {
            OpenRuleAction::Launch(command) => {
                if let Err(error) = crate::infrastructure::external_app_launch::open_in_external_app(
                    &command,
                    std::slice::from_ref(&path),
                ) {
                    Self::notify_error(window, &error);
                }
                true
            }
            OpenRuleAction::Choose(candidates) => {
                Self::request_open_with_menu(
                    window,
                    path,
                    candidates,
                    crate::presentation::windows::window_state::open_with_menu::OpenWithOrigin::Open,
                );
                true
            }
            OpenRuleAction::TooLong => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-open-rule-command-too-long"
                    )));
                }
                true
            }
            OpenRuleAction::Fallthrough => false,
        }
    }

    /// The decision body of `[[open_rules]]` (#1358). It does not launch a process; it only
    /// returns what should be done.
    ///
    /// `passable` is "can this item be handed to an external process as an OS path". The point is
    /// to **not let an item that cannot be handed over look up the dispatch**: if it did, a "no
    /// match" decision corresponding to `V`'s `NoRuleMatched` would come out for cloud items too,
    /// and could be misread as the pattern being what to fix.
    ///
    /// The length is measured on the **assembled result** (the convention of #1490). What `X`
    /// hands over is always one item, but the prefix is free-form, so the limit can be reached
    /// here alone.
    fn open_rule_action(
        config: &crate::domain::config::AppConfig,
        passable: bool,
        path: &Path,
        name: &str,
    ) -> OpenRuleAction {
        if !passable {
            return OpenRuleAction::Fallthrough;
        }
        let rules = crate::application::launch_rules::LaunchRules::from_rules(config.open_rules());
        let Some(commands) = rules.resolve(name) else {
            return OpenRuleAction::Fallthrough;
        };
        // A row with two or more entries lets the user choose at run time (#1919). The length
        // check gives a different result per candidate, so it is deferred to after the choice
        // (`open_with_menu`).
        let [command] = commands else {
            return OpenRuleAction::Choose(commands.to_vec());
        };
        if !crate::infrastructure::external_app_launch::fits_command_line(
            command,
            std::slice::from_ref(&path.to_path_buf()),
        ) {
            return OpenRuleAction::TooLong;
        }
        OpenRuleAction::Launch(command.clone())
    }

    /// Posts the choice menu of the application to open with (#1919).
    ///
    /// **It cannot be opened synchronously.** The merge points that come here
    /// ([`open_directly`](Self::open_directly) / [`handle_view_file`](Self::handle_view_file)) are
    /// called while holding `&mut WindowState`, and an `AppMessage` that arrives during the
    /// popup's modal loop creates another `&mut WindowState` from the same window and re-enters
    /// (#1725). So that it can be opened after the borrow is closed, it is thrown again to its
    /// own window with `PostMessageW`.
    ///
    /// **The candidates are settled here and carried.** If the receiving side re-reads the
    /// settings, then when the settings change while the menu is open, an external process
    /// different from the one chosen would launch (the same way of breaking as #1440 / #1358).
    fn request_open_with_menu(
        window: HWND,
        path: std::path::PathBuf,
        candidates: Vec<String>,
        origin: crate::presentation::windows::window_state::open_with_menu::OpenWithOrigin,
    ) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::open_with_menu::OpenWithRequest;

        post_app_message(
            window,
            AppMessage::ShowOpenWithMenu(OpenWithRequest {
                path,
                candidates,
                origin,
            }),
        );
    }

    /// Decides the **FS and the path handed to that FS** used when opening an item (#1318).
    ///
    /// In an ordinary list, "the FS it is placed on" = the pane's current FS, and the row's path
    /// is handed over as it is.
    ///
    /// **Only the cross-FS aggregated listing (`pinned://` / `tag://{id}`) is the exception**
    /// (`is_cross_fs_listing` of #1644). The rows point to real entities in different places,
    /// and the pane's current FS cannot read those items — a tag list has local and cloud items
    /// together, so it cannot be represented by a single FS in the first place. The capability
    /// accessors (`as_shell_actionable()` / `as_web_openable()`) **take no path argument**, so a
    /// pseudo FS has no way to answer per item, and the decision is made here.
    ///
    /// **The merge point for verbs that hand over to the outside is this one place** (besides
    /// execute, double-click, right-click "Open" and submitting link resolution, the `edit` verb
    /// of `E` (#1886) also goes through it). If written per entry point, misses recur as many
    /// times as there are added entry points — `E` did not go through here at the time of #857,
    /// so it was left behind fixed to the local FS.
    ///
    /// Returning the path as well is the point. The item's location (`gdrive://{id}`, etc.) and
    /// the form that FS accepts (the trailing id) are different things, and swapping only the FS
    /// and passing the path as it is gives a 404 (#963).
    pub(crate) fn open_target(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        std::path::PathBuf,
    )> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        if !crate::application::navigator::is_cross_fs_listing(pane.get_current_path()) {
            return Some((pane.get_current_fs(), path.to_path_buf()));
        }
        let vpath = crate::domain::virtual_path::VirtualPath::from_string(&path.to_string_lossy());
        let boundary = vpath.fs_boundary_path();
        let fs = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)?
            .active_tab_mut()
            .navigator
            .resolve_fs(&vpath)
            .map_err(|e| log::error!("cannot resolve FS of synthetic list item {:?}: {}", path, e))
            .ok()?;
        Some((fs, boundary))
    }

    /// If it is a link item (`.lnk` / `.url`), submits the referent resolution to a background
    /// job and returns `true` (= execution was held back). If it is not a link item, it does
    /// nothing and returns `false`, and the caller continues on the conventional route.
    ///
    /// The decision of the target extensions has [`link_kind`](crate::domain::shortcut::link_kind)
    /// as the single source (it looks at the same set as the dispatch on the resolving backend
    /// side). **The display name is looked at first** because some FSs, such as Google Drive /
    /// Box, have paths that are opaque IDs and do not contain the file name (#1062). The decided
    /// kind is handed to the job as it is, and the resolving side does not re-examine the
    /// extension.
    ///
    /// **Why the resolution is not done on the UI thread**: following `IShellLinkW::Resolve`,
    /// checking the referent's real entity, and reading a `.url` all involve network I/O, and on
    /// an unresponsive UNC share they do not return until the timeout. A link file on a remote FS
    /// also needs the real entity to be downloaded. Called synchronously, the window would freeze
    /// the moment "Open" is pressed.
    ///
    /// If the previous resolution is unfinished, it is discarded. This prevents an old result
    /// from arriving later and causing an unintended navigation when another link item is opened
    /// after opening an unresponsive referent.
    ///
    /// The wait also holds the **submitting pane**, so that this resolution is not swept up in
    /// another pane's navigation (#1106. The cancel decision is in
    /// `NavigationController::request_navigation`).
    ///
    /// When there is no `JobManager` (tests, headless), it cannot be submitted, so it returns
    /// `false` and falls to the conventional route (opening the link item itself). It does not
    /// stay unresponsive.
    fn request_link_resolution(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
    ) -> bool {
        let Some(kind) = crate::domain::shortcut::link_kind(path, name) else {
            return false;
        };
        Self::submit_link_resolution(
            state,
            pane_index,
            path,
            name,
            crate::application::job_manager::LinkSubject::File(kind),
        )
    }

    /// The submission body of the resolution job (shared by link files and symbolic links,
    /// #2879). It keeps the replacement of the wait, the submitter's identifier and the choice of
    /// the row source's FS in one place.
    fn submit_link_resolution(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        subject: crate::application::job_manager::LinkSubject,
    ) -> bool {
        let Some(view_id) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab().view_id)
        else {
            return false;
        };
        // The FS used for the resolution is also decided by the **row's source** (#1318). Trying
        // to read a `.lnk` / `.url` placed in the cross-FS aggregated listing with the pane's
        // read-only pseudo FS always fails. If it cannot be resolved, it falls to the
        // conventional route (`open_directly`) and does not stay unresponsive (#1062).
        let Some((source_fs, path)) = Self::open_target(state, pane_index, path) else {
            return false;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            return false;
        };
        // On a new submission it is discarded **for whichever pane**. Only one wait can be held,
        // so keeping it would only waste a round trip that the receiving side discards as a
        // `JobId` mismatch (the same treatment as #1087).
        if let Some((_, old)) = state.ui.in_flight_shortcut.take() {
            jm.request_cancel(old);
        }
        let job_id = jm.request_resolve_shortcut(
            crate::application::job_manager::ShortcutResolveRequest {
                pane_index,
                view_id,
                link_path: path.to_path_buf(),
                link_name: name.to_string(),
                subject,
                source_fs,
            },
            state.services.shortcut_resolver.clone(),
            state.services.cloud_fs.clone(),
        );
        state.ui.in_flight_shortcut = Some((pane_index, job_id));
        true
    }

    /// Receives the referent of a link item resolved by a background job, and dispatches it to
    /// its destination (#1054 / #1055).
    ///
    /// - A directory referent → navigate within the pane (Explorer is not launched).
    /// - A cloud folder (`.url`) → navigate if available, otherwise the conventional route.
    /// - A cloud file (`.url`, #1063) → if available, open the resolved URI externally (desktop
    ///   Office / browser). The result is the same as opening the same file within the pane.
    /// - A broken link → handing it to the shell would show a repair dialog, so a toast is shown
    ///   here instead.
    /// - The referent cannot be read (not a link file / shell namespace item / a general Web URL)
    ///   → fall back to the conventional route (open the link item itself according to the
    ///   capabilities of the FS it is placed on). It does not stay unresponsive.
    ///
    /// A file referent of a local `.lnk` is also on the **conventional route** (= the `.lnk`
    /// itself is executed by the shell). A `.lnk` holds arguments, a working directory and a show
    /// state, and to make them take effect the shortcut itself, not the resolved path, must be
    /// executed. A `.lnk` on a remote FS (#1062) cannot have the link item itself handed to the
    /// shell, so the resolving side returns [`ShortcutTarget::LocalFile`] with the referent path,
    /// and that path is executed on the local FS.
    ///
    /// Stale results are discarded. The decision has 2 tiers:
    ///
    /// 1. It matches the `JobId` held at submission (if it does not, a **newer** request is
    ///    running, so it returns without touching anything, so as not to break that wait).
    /// 2. The submitting tab is still the active tab of that pane. A tab switch is
    ///    `refresh_pane()` = `NavKind::Replace`, so it is outside the navigation side's cancel
    ///    targets, and without this, switching or closing before the resolution completes would
    ///    apply the result to a different tab.
    pub fn handle_shortcut_resolved(
        state: &mut WindowState,
        window: HWND,
        payload: crate::application::job_manager::ShortcutResolvedPayload,
    ) {
        if state.ui.in_flight_shortcut.map(|(_, id)| id) != Some(payload.job_id) {
            return;
        }
        let current_view = state
            .ui
            .pane_manager
            .panes
            .get(payload.pane_index)
            .map(|pane| pane.active_tab().view_id);
        state.ui.in_flight_shortcut = None;
        if current_view != Some(payload.view_id) {
            return;
        }

        let open = Self::link_open_for(payload.target, &payload.link_name, |target| {
            Self::can_open_location(state, target)
        });
        match open {
            LinkOpen::Navigate(target) => {
                NavigationController::navigate_to_path(
                    state,
                    window,
                    payload.pane_index,
                    target,
                    Some(String::new()),
                );
            }
            LinkOpen::OpenUri(uri) => {
                if let Err(error) =
                    crate::infrastructure::external_open::open_uri(&uri, Some(window.0 as isize))
                {
                    Self::notify_error(window, &error);
                }
            }
            LinkOpen::ExecuteLocal(target) => {
                // Do not execute if the referent is inside the Recycle Bin (#1672). The guard of
                // `open_file_item` looks at the path of the **link item itself**, so the
                // combination where only the referent is the internal representation (a `.lnk`
                // placed outside the Recycle Bin pointing to `$R…`) passes through here. When it
                // points to a folder, the `Navigate` branch is stopped by `prepare_set_path`, so
                // only execution remains.
                if crate::domain::virtual_path::is_recycle_bin_internal_path(&target) {
                    Self::notify_error(window, &AppError::RecycleBinItemNotOpenable);
                    return;
                }
                // The referent is always a local physical path (a `.lnk` can only hold `C:\…` /
                // UNC), so it is executed on the local FS, not on the FS of the pane where the
                // link item is placed.
                //
                // **The dispatch (#1358) is passed through here too.** This branch opens the
                // referent file **itself** — both the name checked and the path handed over are
                // the referent's, and opening it with a different application from when the same
                // file is opened directly from the list would be unexplainable.
                //
                // **A `.lnk` on a local physical path does not come here.** That one hands the
                // `.lnk` itself to the shell with [`ShortcutTarget::File`] →
                // [`LinkOpen::OpenDirectly`] (`FileTargetMode::ExecuteLink`), so what the
                // dispatch checks is the name of the `.lnk`. This is not a miss of #1358 but the
                // design of #1062 itself — if the referent were extracted and launched on our
                // own, the **arguments, working directory and show state that the `.lnk` holds
                // would be lost** (a shortcut pointing to `foo.exe --flag` would turn into a
                // plain launch of `foo.exe`). This branch is only for a `.lnk` on a remote FS,
                // where the `.lnk` itself cannot be handed to the shell, so the arguments are
                // lost from the start.
                let local_fs = state.services.file_system.clone();
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if Self::launch_by_open_rule(state, window, local_fs.as_ref(), &target, &name) {
                    return;
                }
                // Posted for the same reason as in `open_directly` (#3073).
                if local_fs.as_shell_actionable().is_some() {
                    Self::post_shell_launch(
                        window,
                        ShellLaunch::Open {
                            fs: local_fs,
                            target,
                        },
                    );
                }
            }
            LinkOpen::EnterLinkedDirectory => {
                // Flow the row itself as a folder row (deriving the destination is the same single
                // place as for a folder row). The row is always carried for a symbolic link
                // resolution. If it is missing, go to the conventional route.
                let Some(mut item) = payload.symlink_item else {
                    // A combination that should not happen. Dropping it silently would return to
                    // the symptom of #2879 (treated as a file), so it is logged.
                    log::warn!(
                        "linked directory without the listing row: {:?}",
                        payload.link_path
                    );
                    Self::open_directly(
                        state,
                        payload.pane_index,
                        &payload.link_path,
                        &payload.link_name,
                        window,
                    );
                    return;
                };
                item.file_type = crate::domain::FileType::Directory;
                crate::presentation::windows::listview_notify_handler::open_directory_listing_item(
                    state,
                    window,
                    payload.pane_index,
                    &item,
                );
            }
            LinkOpen::Report(error) => Self::notify_error(window, &error),
            // When the symbolic link was not a folder (or its kind could not be decided), the row
            // is returned to the **file entry point** (#2879). Going straight to `open_directly`
            // would skip the link file resolution (reading the contents and opening the referent)
            // when the link itself is named `.url` / `.lnk` — `open_file_item` has that resolution
            // as a front stage, and proceeds to `open_directly` if there is no such extension.
            LinkOpen::OpenDirectly => match payload.symlink_item {
                Some(item) => {
                    Self::open_file_item(state, payload.pane_index, &item.path, &item.name, window)
                }
                None => Self::open_directly(
                    state,
                    payload.pane_index,
                    &payload.link_path,
                    &payload.link_name,
                    window,
                ),
            },
        }
    }

    /// Maps the resolution result to its destination. A pure function that does not touch UI
    /// state, so it can be verified on its own.
    ///
    /// Only for a cloud location (`.url`) does whether it can be opened depend on the settings
    /// and the authentication state, so that decision is received from outside as
    /// `can_open_location` (confining the state reference to the caller, and keeping this in a
    /// form that can be verified as a table). When it cannot be opened, the conventional route =
    /// hand the `.url` to the shell and open it in the browser.
    fn link_open_for(
        target: ShortcutTarget,
        link_name: &str,
        can_open_location: impl Fn(&VirtualPath) -> bool,
    ) -> LinkOpen {
        match target {
            ShortcutTarget::Directory(target) => {
                LinkOpen::Navigate(VirtualPath::from_physical(target))
            }
            ShortcutTarget::Location(target) => {
                if can_open_location(&target) {
                    LinkOpen::Navigate(target)
                } else {
                    LinkOpen::OpenDirectly
                }
            }
            // A file on the cloud (#1063). The condition for opening is the same as for a folder
            // (enabled in the settings and signed in). When it is not met, the `.url` is handed
            // to the shell and opened in the browser.
            ShortcutTarget::CloudFile { location, uri } => {
                if can_open_location(&location) {
                    LinkOpen::OpenUri(uri)
                } else {
                    LinkOpen::OpenDirectly
                }
            }
            // The file referent of a `.lnk` on a remote FS (#1062). The link item itself cannot be
            // handed to the shell, so the resolved local path is executed.
            ShortcutTarget::LocalFile(target) => LinkOpen::ExecuteLocal(target),
            // A general Web URL of a `.url` on a remote FS (#1062). Locally it is enough to hand
            // the `.url` to the shell, but remotely the only way is to hand the parsed URL
            // directly to the browser.
            ShortcutTarget::WebUrl(uri) => LinkOpen::OpenUri(uri),
            ShortcutTarget::Broken(shown) => {
                LinkOpen::Report(AppError::ShortcutTargetNotFound(shown))
            }
            // A symbolic link (#2879). The referent string has not been read, so it is reported
            // by the link's own name.
            ShortcutTarget::LinkedDirectory => LinkOpen::EnterLinkedDirectory,
            ShortcutTarget::BrokenLink => {
                LinkOpen::Report(AppError::SymlinkTargetNotFound(link_name.to_string()))
            }
            ShortcutTarget::UnreadableLink => {
                LinkOpen::Report(AppError::SymlinkTargetUnreadable(link_name.to_string()))
            }
            ShortcutTarget::File | ShortcutTarget::Unresolved => LinkOpen::OpenDirectly,
        }
    }

    /// Whether it is fine to navigate within the pane to the cloud that a `.url` points to
    /// (#1055).
    ///
    /// It navigates only when both "enabled in the settings" and "signed in" are satisfied. Even
    /// if it navigated with either missing, it would only produce a sign-in confirmation dialog
    /// or an enumeration error, and the user's purpose (looking at that link target) would not
    /// be fulfilled. If it falls to the browser, at least the contents can be seen.
    fn can_open_location(state: &WindowState, target: &VirtualPath) -> bool {
        let Some(service) = target.service_type() else {
            return false;
        };
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        if !crate::application::navigator::service_enabled(service, &config) {
            return false;
        }
        state
            .services
            .auth_services
            .get(service)
            .as_ref()
            .and_then(|auth| auth.is_authenticated().ok())
            .unwrap_or(false)
    }

    /// Reports a launch-type failure in the same form as this group of commands.
    ///
    /// It is `pub(crate)` because the choice menu of the application to open with (#1919,
    /// `open_with_menu`) needs to return it in the same form. If that side had its own copy, the
    /// same "Could not open with an external app" would get a different title and a different
    /// presentation depending on the route.
    pub(crate) fn notify_error(window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// Opens a terminal with the current folder as the working directory (#877).
    ///
    /// The target is not the selected item but **the active pane's current folder**, so it opens
    /// in the same place even if the cursor is on `..` or nothing is selected.
    ///
    /// It cannot be opened unless it is a local real folder (including UNC shares) — only an OS
    /// file system path can be handed to a terminal, and cloud / archive / pseudo FS have no
    /// corresponding real entity. The command is already grayed out by the registry's
    /// `local_dest`, but the pane can also change after the menu is opened, so the same decision
    /// is made here and returned with a toast (the same shape as #882).
    pub fn open_terminal_here(state: &mut WindowState, window: HWND) {
        Self::open_current_folder_with(
            state,
            window,
            crate::fl!("toast-terminal-local-only"),
            crate::infrastructure::terminal_launch::open_terminal_at,
        );
    }

    /// Opens a terminal **as administrator** with the current folder as the working directory
    /// (#1360).
    ///
    /// How the target is decided and the enabling conditions are the same as the
    /// [normal version](Self::open_terminal_here); the only difference is launching with the
    /// `runas` verb. The UAC consent dialog is shown by the OS.
    ///
    /// When consent is not given, `TerminalLaunch::Cancelled` is returned, but it is discarded
    /// here — there is no information to convey by showing a notification for an operation the
    /// user declined themselves (Explorer also ends silently). "Not proceeding to the next
    /// candidate after a refusal" is the essential part, and that is pinned on the
    /// [`terminal_launch`](crate::infrastructure::terminal_launch) side.
    pub fn open_admin_terminal_here(state: &mut WindowState, window: HWND) {
        Self::open_current_folder_with(
            state,
            window,
            crate::fl!("toast-terminal-local-only"),
            |dir| crate::infrastructure::terminal_launch::open_admin_terminal_at(dir).map(|_| ()),
        );
    }

    /// Opens the current folder in Windows Explorer (#1360).
    pub fn open_in_explorer_here(state: &mut WindowState, window: HWND) {
        Self::open_current_folder_with(
            state,
            window,
            crate::fl!("toast-explorer-local-only"),
            crate::infrastructure::explorer_launch::open_in_explorer,
        );
    }

    /// The common part of the 3 "open the current folder externally" commands (#877 / #1360).
    ///
    /// It puts the flow "decide the target → toast if it is a place that cannot be opened → open
    /// → report a failure" in one place. The reason for being local-only and the decision are the
    /// same for all 3, and the only differences are **what opens it** and **the wording when it
    /// cannot be opened**. If written separately, the decisions would drift each time a command
    /// is added, and "it appears in the menu but warns when pressed" would come out inconsistent.
    fn open_current_folder_with(
        state: &mut WindowState,
        window: HWND,
        local_only_message: String,
        open: impl FnOnce(&std::path::Path) -> Result<(), AppError>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(dir) = Self::terminal_working_dir(state, active_idx) else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(local_only_message));
            }
            return;
        };

        // Process creation itself is fast, so it is called on the UI thread (unlike `.lnk`
        // resolution, there is no read that waits on an unresponsive share).
        //
        // **Only the administrator version is an exception, and it stops here while waiting for
        // the UAC consent** (68 seconds measured; `ShellExecuteExW` does not return on the
        // calling thread until the result of the consent is out). On default Windows, the
        // consent dialog appears on the secure desktop, and no application can be operated in
        // the meantime, so it does not look stopped to the user. **Do not read "because it is
        // fast" as applying to the administrator version too** — if it is sent to a worker, the
        // COM initialization has to be moved along with it.
        if let Err(error) = open(&dir) {
            Self::notify_error(window, &error);
        }
    }

    /// The current folder that can be the terminal's working directory. `None` if it cannot.
    ///
    /// The decision shares the same single place
    /// ([`FileOperationController::local_physical_dest_ok`]) as the command's enabling condition
    /// and its listing in the context menu. If they were split, "it appears in the menu but warns
    /// when pressed" would come out inconsistent.
    fn terminal_working_dir(state: &WindowState, pane_index: usize) -> Option<std::path::PathBuf> {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        if !FileOperationController::local_physical_dest_ok(state, pane_index) {
            return None;
        }
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_current_path().fs_boundary_path())
    }

    /// `X` ([`menu::IDM_FILE_EXECUTE`](crate::presentation::components::menu::IDM_FILE_EXECUTE)).
    /// If it is a folder, move into it; otherwise go to association execution.
    ///
    /// **The destination of a folder is the same single place as activation (double-click /
    /// Enter) and `IDM_FILE_OPEN`** ([`open_directory_listing_item`]). Previously there was a
    /// derivation of its own here (special-casing only Pinned, hand-writing Google Drive / Box,
    /// and using `from_physical` for the rest), and in the synthetic listing of a pseudo root it
    /// merely wrapped the row's real URL in `Physical`, so it stopped with `UnsupportedUrl` /
    /// `UnsupportedScheme` (#1718).
    ///
    /// `..` is a navigation operation, not a "place to open", so it flows to the same "go up" as
    /// activation (including the handling of #1442, where it navigates even while a filter is
    /// active). An archive (`Archive`) is not included in `is_dir()`, so it is association
    /// execution as before — `X` is "execute", and going inside is the job of the activation
    /// side.
    ///
    /// [`open_directory_listing_item`]:
    ///     crate::presentation::windows::listview_notify_handler::open_directory_listing_item
    pub fn handle_execute_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        let Some(item) = NavigationController::get_focused_item(state, active_idx) else {
            return;
        };
        match item.file_type {
            crate::domain::FileType::Directory => {
                crate::presentation::windows::listview_notify_handler::open_directory_listing_item(
                    state, window, active_idx, &item,
                );
            }
            crate::domain::FileType::ParentDir => {
                NavigationController::navigate_go_up_ignoring_filter(state, window, active_idx);
            }
            _ => {
                Self::open_non_directory_item(state, active_idx, &item, window);
                LayoutController::restore_focus(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_observing_dialogs, create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    // Both notifications and confirmations are now posts of an `AppMessage` (#1957), so an entry
    // point is observed by running it through to delivery.
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    /// A stand-in `ShortcutResolver` that fixes the resolution result and records the paths it
    /// was asked to resolve.
    struct StubShortcutResolver {
        target: ShortcutTarget,
        asked: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl crate::domain::shortcut::ShortcutResolver for StubShortcutResolver {
        fn resolve(&self, link_path: &Path) -> ShortcutTarget {
            self.asked.lock().unwrap().push(link_path.to_path_buf());
            self.target.clone()
        }

        /// The remote route is put in the same record too (which entry point was taken is
        /// checked by the job-side tests).
        fn resolve_remote(
            &self,
            _fs: &dyn crate::domain::file_system::FileSystem,
            link_path: &Path,
            _kind: crate::domain::shortcut::LinkKind,
        ) -> ShortcutTarget {
            self.asked.lock().unwrap().push(link_path.to_path_buf());
            self.target.clone()
        }
    }

    /// Replaces the resolving backend of `state` and returns an Arc for peeking at the query
    /// record.
    fn stub_resolver(state: &mut WindowState, target: ShortcutTarget) -> Arc<Mutex<Vec<PathBuf>>> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        state.services.shortcut_resolver = Arc::new(StubShortcutResolver {
            target,
            asked: asked.clone(),
        });
        asked
    }

    /// Builds the resolution completion message. `job_id` / `view_id` are made to match those at
    /// submission.
    fn resolved_payload(
        state: &WindowState,
        link: &Path,
        target: ShortcutTarget,
    ) -> crate::application::job_manager::ShortcutResolvedPayload {
        crate::application::job_manager::ShortcutResolvedPayload {
            job_id: state
                .ui
                .in_flight_shortcut
                .map(|(_, id)| id)
                .expect("a resolution job should have been submitted"),
            pane_index: 0,
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            link_path: link.to_path_buf(),
            link_name: link
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            symlink_item: None,
            target,
        }
    }

    /// Sets up a `JobManager` that runs listing jobs and returns the receiver of the submitted
    /// paths (the boilerplate of #977). The real thing is the shared version in
    /// `pane_test_support` (#1715 brought two identical implementations into one).
    fn attach_job_manager(state: &mut WindowState) -> mpsc::Receiver<VirtualPath> {
        crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(
            state,
        )
    }

    /// The terminal's working directory is the active pane's current location, and does not
    /// depend on the selected item (#877).
    #[test]
    fn terminal_working_dir_is_the_current_folder_of_the_pane() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let state = create_test_state_with_fs(pane_fs);

        assert_eq!(
            FileExecuteController::terminal_working_dir(&state, 0),
            Some(PathBuf::from("C:\\"))
        );
    }

    /// It cannot be opened when the pane is showing something other than the local FS (cloud /
    /// archive / pseudo FS) (#877).
    ///
    /// A pseudo root (`drives://`, etc.) also has a `Physical` path, so it cannot be rejected by
    /// the path kind alone. That it shares `local_physical_dest_ok`, which looks as far as
    /// **whether it is the local FS's real entity itself**, is checked by making only the pane's
    /// FS a different thing from the app's local FS.
    #[test]
    fn terminal_working_dir_is_none_outside_the_local_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());

        assert_eq!(FileExecuteController::terminal_working_dir(&state, 0), None);
    }

    /// The execution branch is decided by **the active pane's FS** (#857). Previously
    /// `services.file_system` (= always the local FS) was used regardless of the pane, and even
    /// an item on the cloud fell to the local FS's `ShellExecuteW`.
    #[test]
    fn open_file_item_dispatches_to_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let global_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = global_fs.clone();

        let path = PathBuf::from("C:\\a.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.txt", w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Execute(path.clone())),
            "it should be executed on the pane's FS: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            !global_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "the global FS should not be used: {:?}",
            global_fs.get_calls()
        );
    }

    /// Items in the Recycle Bin are not executed (#1672). The path held by the Recycle Bin's list
    /// is the internal representation `C:\$Recycle.Bin\{SID}\$R…`, and if passed through,
    /// **a deleted file opens in the associated application** (the real entity remains, so
    /// `ShellExecuteW` succeeds). It uses the same predicate as `Navigator::prepare_set_path`,
    /// which stops navigation on the folder side, and aligns to the same conclusion.
    ///
    /// The pane's FS is made shell-capable — the claim here is that it **does not open even on a
    /// FS that can open**, not **that it does not open because it lacks capability**.
    #[test]
    fn open_file_item_refuses_items_in_the_recycle_bin() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "report.txt", w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "a deleted file must not be executed: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "it should tell the reason instead of staying unresponsive"
        );
    }

    /// A shortcut whose **referent** is inside the Recycle Bin is not executed either (#1672).
    ///
    /// The guard of `open_file_item` looks at the path of the link item **itself**, so the
    /// combination where a `.lnk` placed outside the Recycle Bin points to `$R…` passes through
    /// it and slips out to execution through another entry point, the arrival of the resolution
    /// result. Note also that execution is done on the local FS (`services.file_system`).
    #[test]
    fn shortcut_resolved_refuses_a_target_inside_the_recycle_bin() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let target = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.txt");
        let _asked = stub_resolver(&mut state, ShortcutTarget::LocalFile(target.clone()));

        // The link item itself is outside the Recycle Bin (= it does not hit the guard of
        // `open_file_item`).
        let lnk = PathBuf::from(r"C:\work\deleted.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "deleted.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            !local_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "it must not be executed if the referent is inside the Recycle Bin: {:?}",
            local_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "it should tell the reason instead of staying unresponsive"
        );
    }

    /// The contents of a same-named folder the user created are opened as before (the guard of
    /// #1672 is not too broad. PR#1685 review P2).
    ///
    /// `$Recycle.Bin` can be created as an ordinary directory name. The real one exists only
    /// directly under the volume root, so matching regardless of depth would make
    /// `C:\work\$Recycle.Bin\notes.txt` impossible to open.
    #[test]
    fn open_file_item_still_opens_a_same_named_folder_that_is_not_at_a_volume_root() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());

        let path = PathBuf::from(r"C:\work\$Recycle.Bin\notes.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "notes.txt", w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Execute(path.clone())),
            "if it is not directly under the volume it is an ordinary folder: {:?}",
            pane_fs.get_calls()
        );
    }

    /// A FS without shell capability (cloud) falls back to Web URL capability.
    ///
    /// The extension is an Office target, so `document_url()` is tried first, and if it cannot be
    /// obtained it falls to `browser_url()` (#858). If both fail, the error is reported instead
    /// of staying unresponsive (a dialog when no toast is set).
    #[test]
    fn open_file_item_falls_back_to_web_openable_and_reports_failure() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/a.xlsx");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.xlsx", w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::DocumentUrl(path.clone())),
            "an Office target extension should try the direct link first: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::BrowserUrl(path.clone())),
            "if the direct link cannot be obtained it should fall to the browser URL: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "a failure should be reported instead of staying unresponsive"
        );
    }

    /// For an extension that is not an Office target, the direct link is not queried and it goes
    /// straight to the browser route (#858).
    ///
    /// Some FSs (personal OneDrive) make an API round trip in `document_url()`, so the UI thread
    /// must not be made to wait on a call whose result is known to be discarded.
    #[test]
    fn open_file_item_skips_document_url_for_non_office_extension() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, _dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/a.pdf");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.pdf", w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::DocumentUrl(_))),
            "the direct link should not be queried for a non-Office target: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::BrowserUrl(path.clone())),
            "the browser URL should be used: {:?}",
            pane_fs.get_calls()
        );
    }

    /// A file on a FS with neither capability (SFTP / FTP / inside an archive, etc.) is not
    /// refused with a toast; a job that fetches it into a temporary folder is submitted (#2880).
    /// Up to #858 it ended with the "no destination to open" notification. The launch is after
    /// the fetch's completion notification, so nothing is executed yet here.
    #[test]
    fn open_file_item_fetches_a_file_on_a_filesystem_without_open_capability() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        // Make the pane's FS a different thing from the app's local FS (if they are the same it
        // is judged to be a "local real entity").
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.file_system = local_fs.clone();
        attach_job_manager(&mut state);
        let temp = tempfile::tempdir().unwrap();
        state.ui.remote_opens.root = temp.path().to_path_buf();
        let since = state.services.job_manager.as_ref().unwrap().next_job_id();

        let path = PathBuf::from("archive://a.zip/a.xlsx");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.xlsx", w)
        });
        // The job creates the fetch destination folder on another thread. If `temp` is dropped
        // before it finishes, the folder is recreated after the drop and remains in the real
        // %TEMP% (a self-review finding).
        let jm = state.services.job_manager.as_ref().unwrap();
        crate::tests::wait::until(|| !jm.has_pending_since(since), "end of the fetch job");

        let pending = state.ui.remote_opens.pending_locals();
        assert_eq!(pending.len(), 1, "a fetch job should be submitted");
        assert!(
            pending[0].starts_with(temp.path()),
            "the fetch destination is under the place for opening: {:?}",
            pending[0]
        );
        assert_eq!(
            pending[0].file_name().and_then(|n| n.to_str()),
            Some("a.xlsx"),
            "keep the name and extension so that the association works"
        );
        assert!(
            dialog.error_calls.lock().unwrap().is_empty(),
            "it must not notify \"no destination to open\": {:?}",
            dialog.error_calls.lock().unwrap()
        );
        for fs in [&pane_fs, &local_fs] {
            assert!(
                !fs.get_calls()
                    .iter()
                    .any(|c| matches!(c, CallLog::Execute(_))),
                "it must not execute until the fetch is done: {:?}",
                fs.get_calls()
            );
        }
    }

    /// A URL resolution failure is given the **same** "no destination to open" notification as a
    /// FS without capability (#858).
    ///
    /// If it were notified as a provider-specific error (`GoogleDriveError`, etc.), `severity()`
    /// would be `Blocking`, and a modal dialog would appear merely because the URL could not be
    /// obtained (the acceptance condition is "a toast appears"). It also pins that the raw error
    /// text is not shown.
    #[test]
    fn open_file_item_normalizes_url_resolution_failure() {
        // A web_openable FS with no URL registered = the situation where browser_url() fails with
        // a provider error.
        let resolving_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, resolving_dialog) =
            create_test_state_observing_dialogs(resolving_fs.clone());
        let path = PathBuf::from("gdrive://abc123");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.pdf", w)
        });

        // The wording of the "no destination to open" notification itself. A FS without
        // capability is fetched and opened since #2880, so the baseline for the comparison is
        // made by raising the notification directly.
        let no_capability_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, no_capability_dialog) =
            create_test_state_observing_dialogs(no_capability_fs);
        with_modal_pump(&mut state, |_, w| {
            FileExecuteController::notify_error(w, &AppError::ExternalOpenUnavailable)
        });

        let resolving = resolving_dialog.error_calls.lock().unwrap();
        let no_capability = no_capability_dialog.error_calls.lock().unwrap();
        assert_eq!(
            resolving.len(),
            1,
            "a URL resolution failure should be notified"
        );
        assert_eq!(
            resolving[0].1, no_capability[0].1,
            "when the URL cannot be resolved it should also be the same notification as 'no destination to open'"
        );
        assert!(
            !resolving[0].1.contains("gdrive://abc123"),
            "the raw text of a provider-specific error should not be shown: {}",
            resolving[0].1
        );
    }

    /// When a `.lnk` is opened, the resolution is **not done on the spot** but thrown to a
    /// background job (#1054).
    ///
    /// Resolution involves network I/O and does not return on an unresponsive UNC share. Run on
    /// the UI thread, the window would freeze the moment "Open" is pressed. At the time of
    /// submission the shell execution is held back, and it waits for the result.
    #[test]
    fn open_file_item_defers_shortcut_resolution_to_background() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\folder.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "folder.lnk", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "a resolution job should be submitted and it should go into waiting"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "it should not be handed to the shell before resolution: {:?}",
            pane_fs.get_calls()
        );
        // Resolution runs on a worker thread, so wait until the query arrives.
        crate::tests::wait::until(
            || !asked.lock().unwrap().is_empty(),
            "resolution request from the background job",
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![lnk],
            "the background job should request resolution of the `.lnk`"
        );
    }

    /// A `.url` is also resolved in a background job, like a `.lnk` (#1055). The read target may
    /// be a network share, and reading on the UI thread would freeze.
    #[test]
    fn open_file_item_defers_url_shortcut_resolution_to_background() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let url = PathBuf::from("C:\\team.url");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &url, "team.url", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "a `.url` should also submit a resolution job and go into waiting"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "it should not be handed to the browser before resolution: {:?}",
            pane_fs.get_calls()
        );
        crate::tests::wait::until(
            || !asked.lock().unwrap().is_empty(),
            "resolution request from the background job",
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![url],
            "the background job should request resolution of the `.url`"
        );
    }

    /// For anything other than `.lnk`, no resolution is interposed and the shell executes on the
    /// spot. A background job is not started for an unrelated extension.
    #[test]
    fn open_file_item_skips_shortcut_resolution_for_other_extensions() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let path = PathBuf::from("C:\\a.txt");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "a.txt", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "no resolution job should be submitted for anything other than `.lnk`"
        );
        assert!(
            asked.lock().unwrap().is_empty(),
            "resolution should not be called for anything other than `.lnk`: {:?}",
            asked.lock().unwrap()
        );
        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(path)),
            "it should be executed by the shell on the spot as before: {:?}",
            pane_fs.get_calls()
        );
    }

    /// The extension check is case-insensitive (`SHORTCUT.LNK` is also a target).
    #[test]
    fn open_file_item_resolves_shortcut_case_insensitively() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\SHORTCUT.LNK");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "SHORTCUT.LNK", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "an uppercase `.LNK` should also be a resolution target"
        );
    }

    /// When there is no `JobManager` (headless), it cannot be submitted, so it falls to the
    /// conventional route and does not stay unresponsive.
    #[test]
    fn open_file_item_falls_back_to_shell_without_job_manager() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        assert!(state.services.job_manager.is_none());

        let lnk = PathBuf::from("C:\\app.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "if it cannot be submitted, the `.lnk` should be left to the shell as it is: {:?}",
            pane_fs.get_calls()
        );
    }

    /// When the resolution result of a folder referent is received, the active pane is
    /// navigated to the referent **without handing it to the shell** (#1054). If thrown whole at
    /// the shell, Explorer starts in a separate process.
    #[test]
    fn shortcut_resolved_navigates_to_directory_target() {
        let target = PathBuf::from("C:\\link_target");
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\link_target"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\folder.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "folder.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::Directory(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("a listing of the referent folder should be submitted");
        assert_eq!(
            requested,
            VirtualPath::from_physical(target),
            "it should navigate to the resolved referent"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "a folder referent should not fall to shell execution: {:?}",
            pane_fs.get_calls()
        );
    }

    /// When `X` / Enter is pressed on a symbolic link row of a SFTP-like FS (no shell
    /// capability), **the check of the referent's kind is submitted to a background job** before
    /// opening it as a file (#2879). Previously a `Symlink` fell straight to the file route, and
    /// a link to a folder produced the notification "Could not determine a URL to open this file
    /// with."
    #[test]
    fn symlink_row_on_non_shell_filesystem_defers_to_resolution() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let row = symlink_row("C:\\upload\\link");

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_non_directory_item(s, 0, &row, w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "a symbolic link should wait for the check of its referent"
        );
        assert!(
            !pane_fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::BrowserUrl(_) | CallLog::DocumentUrl(_) | CallLog::Execute(_)
            )),
            "it should not be opened as a file before the check: {:?}",
            pane_fs.get_calls()
        );
    }

    /// A local (shell-capable) `Symlink` row is handed to the shell as before (#2879). Locally, a
    /// link to a folder is enumerated as `Directory`, so only links to files come here.
    #[test]
    fn symlink_row_on_shell_filesystem_still_executes() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let row = symlink_row("C:\\work\\tool.exe");

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_non_directory_item(s, 0, &row, w)
        });

        assert!(state.ui.in_flight_shortcut.is_none());
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Execute(row.path.clone())),
            "a local symbolic link stays on shell execution: {:?}",
            pane_fs.get_calls()
        );
    }

    /// Once the referent is found to be a folder, **the link row itself** is opened as a folder
    /// row (#2879). The destination is the link's path, not the referent's path. It is not
    /// opened as a file either.
    #[test]
    fn symlink_resolved_to_directory_enters_the_link_row() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let row = symlink_row("C:\\upload\\link");

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_non_directory_item(s, 0, &row, w)
        });
        let mut payload = resolved_payload(&state, &row.path, ShortcutTarget::LinkedDirectory);
        payload.symlink_item = Some(row.clone());
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        let requested = requested_paths
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("a listing of the link row should be submitted");
        assert_eq!(requested, VirtualPath::from_physical(row.path.clone()));
        assert!(
            !pane_fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::BrowserUrl(_) | CallLog::DocumentUrl(_) | CallLog::Execute(_)
            )),
            "a link to a folder should not be opened as a file: {:?}",
            pane_fs.get_calls()
        );
    }

    /// If the name of a symbolic link pointing to a file is `.url` / `.lnk`, after following it
    /// it **continues to the link file resolution** (PR review P2 of #2879). Previously the
    /// contents could be read through the link and the referent opened. The same for both `File`
    /// (a file on SFTP) and `Unresolved` (FTP, which cannot be followed).
    #[test]
    fn symlink_to_a_file_named_like_a_shortcut_continues_to_link_resolution() {
        for target in [ShortcutTarget::File, ShortcutTarget::Unresolved] {
            let pane_fs = Arc::new(MockFileSystem::new(vec![]));
            let mut state = create_test_state_with_fs(pane_fs.clone());
            let _requested_paths = attach_job_manager(&mut state);
            let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);
            let row = symlink_row("C:\\upload\\alias.url");

            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::open_non_directory_item(s, 0, &row, w)
            });
            let mut payload = resolved_payload(&state, &row.path, target.clone());
            payload.symlink_item = Some(row.clone());
            let first = payload.job_id;
            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::handle_shortcut_resolved(s, w, payload)
            });

            assert!(
                state
                    .ui
                    .in_flight_shortcut
                    .is_some_and(|(_, id)| id != first),
                "{target:?}: a link named `.url` should newly submit a link file resolution"
            );
            crate::tests::wait::until(
                || !asked.lock().unwrap().is_empty(),
                "link file resolution request from the background job",
            );
            assert_eq!(*asked.lock().unwrap(), vec![row.path.clone()]);
        }
    }

    /// A symbolic link with no referent or one that cannot be checked is reported with **the
    /// link's own name** attached (#2879).
    #[test]
    fn broken_symlink_is_reported_with_the_link_name() {
        match FileExecuteController::link_open_for(
            ShortcutTarget::BrokenLink,
            "2879dangling",
            |_| true,
        ) {
            LinkOpen::Report(AppError::SymlinkTargetNotFound(name)) => {
                assert_eq!(name, "2879dangling")
            }
            other => panic!("it should be a notification with the link name: {other:?}"),
        }
        match FileExecuteController::link_open_for(ShortcutTarget::UnreadableLink, "x", |_| true) {
            LinkOpen::Report(AppError::SymlinkTargetUnreadable(name)) => assert_eq!(name, "x"),
            other => panic!("it should be a notification with the link name: {other:?}"),
        }
    }

    /// A symbolic link row of the list (the kind is `Symlink` as with SFTP's `readdir`, and the
    /// size is the length of the referent string).
    fn symlink_row(path: &str) -> crate::domain::FileItem {
        let path = PathBuf::from(path);
        crate::domain::FileItem::new(
            path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            crate::domain::FileType::Symlink,
            8,
            None,
            0,
        )
    }

    /// A file referent is left to the shell. What is executed is **the `.lnk` itself**, not the
    /// resolved path (so that the arguments, working directory and show state take effect).
    #[test]
    fn shortcut_resolved_executes_shortcut_itself_for_file_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\app.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::File);
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "the `.lnk` itself should be executed: {:?}",
            pane_fs.get_calls()
        );
    }

    /// A `.lnk` whose referent cannot be determined (a shell namespace item, etc.) falls back to
    /// the conventional route. It must not stay unresponsive.
    #[test]
    fn shortcut_resolved_falls_back_when_unresolved() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\control-panel.lnk");
        FileExecuteController::open_file_item(
            &mut state,
            0,
            &lnk,
            "control-panel.lnk",
            null_window(),
        );
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::Unresolved);
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "a `.lnk` that cannot be resolved should be left to the shell: {:?}",
            pane_fs.get_calls()
        );
    }

    /// A broken `.lnk` is not handed to the shell (handing it over would show the shell's repair
    /// dialog). Instead it is reported with the referent path attached.
    #[test]
    fn shortcut_resolved_reports_broken_without_shell_execute() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        // We check that the referent path is substituted into the wording, so i18n is actually
        // loaded (when uninitialized the message key is returned as it is, and the substitution
        // cannot be verified).
        crate::tests::i18n::init_i18n();

        let lnk = PathBuf::from("C:\\broken.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "broken.lnk", w)
        });
        let payload = resolved_payload(
            &state,
            &lnk,
            ShortcutTarget::Broken("C:\\gone\\target.txt".to_string()),
        );
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "a broken link should not be handed to the shell: {:?}",
            pane_fs.get_calls()
        );
        let errors = dialog.error_calls.lock().unwrap();
        assert_eq!(
            errors.len(),
            1,
            "a broken link should be reported instead of staying unresponsive"
        );
        assert!(
            errors[0].1.contains("C:\\gone\\target.txt"),
            "it should show which referent was not found: {}",
            errors[0].1
        );
    }

    /// When a resolution in progress is overwritten, the old result is discarded (#1054).
    ///
    /// If another `.lnk` is opened after opening an unresponsive referent, the earlier result
    /// arrives later. Adopting it would navigate on its own to a place the user did not last
    /// ask for.
    #[test]
    fn shortcut_resolved_discards_stale_result() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\stale"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let first = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &first, "slow.lnk", w)
        });
        let stale = resolved_payload(
            &state,
            &first,
            ShortcutTarget::Directory(PathBuf::from("C:\\stale")),
        );

        // The second resolution request replaces the in-flight one (the first is already
        // canceled).
        let second = PathBuf::from("C:\\other.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &second, "other.lnk", w)
        });

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, stale)
        });

        assert!(
            requested_paths
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "it must not navigate on an old resolution result"
        );
        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "the wait for the new request should remain"
        );
    }

    /// The discriminant of [`LinkOpen`]. It compares "which route it was dispatched to", not the
    /// destination itself.
    #[derive(Debug, PartialEq, Eq)]
    enum LinkOpenKind {
        Navigate,
        OpenUri,
        ExecuteLocal,
        OpenDirectly,
        EnterLinkedDirectory,
        Report,
    }

    fn kind_of(open: &LinkOpen) -> LinkOpenKind {
        match open {
            LinkOpen::Navigate(_) => LinkOpenKind::Navigate,
            LinkOpen::OpenUri(_) => LinkOpenKind::OpenUri,
            LinkOpen::ExecuteLocal(_) => LinkOpenKind::ExecuteLocal,
            LinkOpen::OpenDirectly => LinkOpenKind::OpenDirectly,
            LinkOpen::EnterLinkedDirectory => LinkOpenKind::EnterLinkedDirectory,
            LinkOpen::Report(_) => LinkOpenKind::Report,
        }
    }

    /// The mapping table resolution result → destination (#1054 / #1055). If this breaks, the
    /// behavior of "Open" changes wholesale.
    #[test]
    fn link_open_for_maps_each_target_kind() {
        let cloud = VirtualPath::from_string("https://www.dropbox.com/home/Projects");
        // (description, resolution result, whether the cloud can be opened, expected destination)
        let cases: Vec<(&str, ShortcutTarget, bool, LinkOpenKind)> = vec![
            (
                "a local folder referent navigates within the pane",
                ShortcutTarget::Directory(PathBuf::from("C:\\link_target")),
                false,
                LinkOpenKind::Navigate,
            ),
            (
                "an enabled and signed-in cloud navigates within the pane",
                ShortcutTarget::Location(cloud.clone()),
                true,
                LinkOpenKind::Navigate,
            ),
            (
                "a disabled / not signed-in cloud takes the conventional route (= browser)",
                ShortcutTarget::Location(cloud.clone()),
                false,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "a file on an enabled and signed-in cloud opens externally (#1063)",
                ShortcutTarget::CloudFile {
                    location: cloud.clone(),
                    uri: "ms-excel:ofe|u|https://contoso.sharepoint.com/a.xlsx".to_string(),
                },
                true,
                LinkOpenKind::OpenUri,
            ),
            (
                "a file on a disabled / not signed-in cloud takes the conventional route (= browser)",
                ShortcutTarget::CloudFile {
                    location: cloud.clone(),
                    uri: "ms-excel:ofe|u|https://contoso.sharepoint.com/a.xlsx".to_string(),
                },
                false,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "a file referent of a local `.lnk` takes the conventional route (= execute the `.lnk` itself)",
                ShortcutTarget::File,
                true,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "a file referent of a remote `.lnk` executes the resolved path (#1062)",
                ShortcutTarget::LocalFile(PathBuf::from("C:\\link_target\\app.exe")),
                true,
                LinkOpenKind::ExecuteLocal,
            ),
            (
                "a general Web URL of a remote `.url` goes to the browser as it is (#1062)",
                ShortcutTarget::WebUrl("https://example.com/docs".to_string()),
                false,
                LinkOpenKind::OpenUri,
            ),
            (
                "a link that cannot be determined takes the conventional route",
                ShortcutTarget::Unresolved,
                true,
                LinkOpenKind::OpenDirectly,
            ),
            (
                "a broken link is reported (not handed to the shell)",
                ShortcutTarget::Broken("C:\\gone\\target.txt".to_string()),
                true,
                LinkOpenKind::Report,
            ),
            (
                "a symbolic link to a folder opens the link row as a folder (#2879)",
                ShortcutTarget::LinkedDirectory,
                false,
                LinkOpenKind::EnterLinkedDirectory,
            ),
            (
                "a symbolic link with no referent is reported (#2879)",
                ShortcutTarget::BrokenLink,
                true,
                LinkOpenKind::Report,
            ),
            (
                "a symbolic link whose referent cannot be checked is also reported (not dropped to the file route, #2879)",
                ShortcutTarget::UnreadableLink,
                true,
                LinkOpenKind::Report,
            ),
        ];

        for (desc, target, can_open, expected) in cases {
            let actual = FileExecuteController::link_open_for(target, "link", |_| can_open);
            assert_eq!(kind_of(&actual), expected, "{desc}: {actual:?}");
        }
    }

    /// The navigation target of a cloud that can be opened is **the cloud's `VirtualPath` as it
    /// is** (#1055). If dropped to a physical path, `https://…` is treated as a local path and
    /// the listing target disappears.
    #[test]
    fn link_open_for_keeps_cloud_virtual_path() {
        let cloud = VirtualPath::from_string("https://www.dropbox.com/home/Projects");
        match FileExecuteController::link_open_for(
            ShortcutTarget::Location(cloud.clone()),
            "link",
            |_| true,
        ) {
            LinkOpen::Navigate(target) => assert_eq!(target, cloud),
            other => panic!("it should be a navigation within the pane: {other:?}"),
        }
    }

    /// A file on the cloud is handed externally with **the URI settled by the background job as
    /// it is** (#1063). If rebuilt on the UI side, the CID round trip of personal OneDrive would
    /// come back onto the UI thread.
    #[test]
    fn link_open_for_keeps_resolved_uri() {
        let uri = "ms-excel:ofe|u|https://contoso.sharepoint.com/sites/T/Docs/a.xlsx";
        let target = ShortcutTarget::CloudFile {
            location: VirtualPath::from_string(
                "https://contoso.sharepoint.com/sites/T/Docs/a.xlsx",
            ),
            uri: uri.to_string(),
        };
        match FileExecuteController::link_open_for(target, "link", |_| true) {
            LinkOpen::OpenUri(actual) => assert_eq!(actual, uri),
            other => panic!("it should be the route that opens externally: {other:?}"),
        }
    }

    /// When the target service is disabled / not signed in, the `.url` itself is handed to the
    /// shell instead of staying unresponsive (#1055). The test `WindowState` has neither
    /// settings nor authentication loaded, so it is exactly this "unavailable" state.
    #[test]
    fn shortcut_resolved_executes_url_file_when_cloud_unavailable() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let url = PathBuf::from("C:\\team.url");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &url, "team.url", w)
        });
        let payload = resolved_payload(
            &state,
            &url,
            ShortcutTarget::Location(VirtualPath::from_string(
                "https://www.dropbox.com/home/Projects",
            )),
        );
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(url)),
            "an unavailable cloud should leave the `.url` itself to the shell: {:?}",
            pane_fs.get_calls()
        );
    }

    /// A `.lnk` on a **FS without shell capability** (cloud / WebDAV / FTP / SFTP / archive) is
    /// also put on a resolution job (#1062).
    ///
    /// Previously the submission of the resolution was inside the shell route, so a `.lnk` on the
    /// cloud passed through and `browser_url()` merely opened = it did not work as a shortcut.
    #[test]
    fn open_file_item_resolves_shortcuts_on_non_shell_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/folder.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "folder.lnk", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "a `.lnk` on the cloud should also submit a resolution job and go into waiting"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::BrowserUrl(_) | CallLog::DocumentUrl(_))),
            "it should not be handed to the browser before resolution: {:?}",
            pane_fs.get_calls()
        );
        crate::tests::wait::until(
            || !asked.lock().unwrap().is_empty(),
            "resolution request from the background job",
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![lnk],
            "the background job should request resolution of the `.lnk` on the cloud"
        );
    }

    /// On a FS whose paths are opaque IDs (Google Drive / Box), a `.lnk` is recognized by the
    /// **display name** (#1062). Looking only at the path, `gdrive://<id>` has no extension and
    /// no resolution is submitted.
    #[test]
    fn open_file_item_detects_shortcut_by_display_name_on_opaque_path() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let path = PathBuf::from("gdrive://abc123");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "folder.lnk", w)
        });

        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "if the display name is `.lnk` it should be a resolution target"
        );
    }

    /// A link item on the cloud that could not be resolved falls to the **conventional route**
    /// (= browser URL) (#1062). If the conventional route were fixed to shell execution, it would
    /// be unresponsive on a FS without shell capability.
    #[test]
    fn shortcut_resolved_falls_back_to_web_open_on_non_shell_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/x.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "x.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::Unresolved);
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::BrowserUrl(lnk)),
            "a `.lnk` on the cloud that cannot be resolved should fall to the browser URL: {:?}",
            pane_fs.get_calls()
        );
    }

    /// A file referent of a remote `.lnk` is executed via the **local FS**'s shell route (#1062).
    ///
    /// The referent is always a local physical path, so it cannot be opened on the FS of the pane
    /// where the link item is placed (no shell capability). Only here, the global local FS is
    /// used.
    #[test]
    fn shortcut_resolved_executes_local_file_target_via_local_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/app.lnk");
        let target = PathBuf::from("C:\\Program Files\\app.exe");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            local_fs.get_calls().contains(&CallLog::Execute(target)),
            "the resolved local referent should be executed: {:?}",
            local_fs.get_calls()
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "it cannot be executed on the FS where the link item is placed: {:?}",
            pane_fs.get_calls()
        );
    }

    /// `[[open_rules]]` also applies to the resolved local referent (#1358).
    ///
    /// What is checked is **the referent's name** (`app.md`), not the `.lnk`'s name (`app.lnk`).
    /// This branch opens the referent file itself, so opening it with a different application
    /// from when it is opened directly from the list would be unexplainable.
    ///
    /// The above `shortcut_resolved_executes_local_file_target_via_local_filesystem` does not set
    /// up `config_repository` = zero dispatch rows, so it **stays green even if this wiring is
    /// removed**. For the same reason as on the `open_directly` side, a separate test that pins
    /// the wiring itself is placed.
    #[test]
    fn an_open_rule_also_applies_to_a_resolved_local_link_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);
        // Point to an executable that does not exist (the launch fails and falls to a
        // notification, but the claim here is that it is **not handed to the shell**, so that is
        // fine).
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md",
                "nextfiler-test-no-such-app.exe",
            )]))));

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/app.lnk");
        let target = PathBuf::from(r"C:\docs\app.md");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            !local_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "when the referent's name matches a dispatch, the shell association is not called: {:?}",
            local_fs.get_calls()
        );
    }

    /// If the referent's name does not match, it is executed by the shell association as before
    /// (#1358).
    ///
    /// Without looking at the non-matching side too, the above test cannot distinguish whether
    /// "it stopped because the dispatch was looked up" or "it stopped executing at all".
    #[test]
    fn an_unmatched_link_target_still_goes_to_the_shell() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = local_fs.clone();
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md", "md.exe",
            )]))));

        let lnk = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/app.lnk");
        let target = PathBuf::from(r"C:\Program Files\app.exe");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "app.lnk", w)
        });
        let payload = resolved_payload(&state, &lnk, ShortcutTarget::LocalFile(target.clone()));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            local_fs.get_calls().contains(&CallLog::Execute(target)),
            "a non-matching referent should fall to the association: {:?}",
            local_fs.get_calls()
        );
    }

    /// The staleness check also works on a non-shell FS (#1062). Matching the `JobId` does not
    /// depend on FS capability.
    #[test]
    fn shortcut_resolved_discards_stale_result_on_non_shell_filesystem() {
        let pane_fs = Arc::new(
            MockFileSystem::new(vec!["https://contoso.sharepoint.com/sites/T/Docs"]).web_openable(),
        );
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let first = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &first, "slow.lnk", w)
        });
        let stale = resolved_payload(
            &state,
            &first,
            ShortcutTarget::Directory(PathBuf::from("C:\\stale")),
        );

        // The second resolution request replaces the in-flight one (the first is already
        // canceled).
        let second = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/other.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &second, "other.lnk", w)
        });

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, stale)
        });

        assert!(
            requested_paths
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "it must not navigate on an old resolution result"
        );
        assert!(
            state.ui.in_flight_shortcut.is_some(),
            "the wait for the new request should remain"
        );
    }

    /// The broken-link notification is a toast (Recoverable), not a modal.
    #[test]
    fn broken_shortcut_error_is_recoverable() {
        use crate::domain::error::ErrorSeverity;
        assert_eq!(
            AppError::ShortcutTargetNotFound("C:\\x".into()).severity(),
            ErrorSeverity::Recoverable
        );
    }

    /// If the user navigates to another place midway through a resolution, that resolution is
    /// discarded (#1054).
    ///
    /// Resolving an unresponsive referent takes several seconds. A user who navigated away in the
    /// meantime must not be pulled back by a result that arrives later. It is discarded at
    /// `request_navigation`, the only entry point of navigation.
    #[test]
    fn navigation_cancels_pending_shortcut_resolution() {
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\elsewhere"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        let _requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "slow.lnk", w)
        });
        let pending = state
            .ui
            .in_flight_shortcut
            .map(|(_, id)| id)
            .expect("a resolution job should have been submitted");

        // The user navigates to another place.
        NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "the resolution wait should be discarded after navigating"
        );

        // A result that arrives late is not adopted (the `job_id` does not match).
        let stale = crate::application::job_manager::ShortcutResolvedPayload {
            job_id: pending,
            pane_index: 0,
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            link_path: lnk,
            link_name: "slow.lnk".to_string(),
            symlink_item: None,
            target: ShortcutTarget::Directory(PathBuf::from("C:\\link_target")),
        };
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, stale)
        });
        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "a discarded resolution should not rewrite the state"
        );
    }

    /// What is discarded is **only navigation of the submitting pane** (#1106). The wait is one
    /// for the whole UI, so discarding it without looking at the pane would make the "Open" in
    /// pane 0 end unresponsive merely because pane 1 was navigated while pane 0 was waiting for a
    /// link resolution (since #1054 made resolution a background task, that operation is
    /// realistically possible). It is an unresponsiveness with neither a toast nor an error, so
    /// the cause is hard to find on a real machine.
    ///
    /// The same shape as #1087's `other_panes_navigation_keeps_pending_duplicate_resolution`.
    #[test]
    fn other_panes_navigation_keeps_pending_shortcut_resolution() {
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\elsewhere"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        push_second_pane(&mut state);
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "slow.lnk", w)
        });
        let pending = state
            .ui
            .in_flight_shortcut
            .expect("a resolution job should have been submitted");
        assert_eq!(
            pending.0, 0,
            "the submitting pane should be held along with it"
        );

        // Pane 1 navigates to another folder (pane 0's tab has not moved).
        NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            1,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        // Pin with the listing request that the navigation actually went through
        // `request_navigation`. Without this, the assert below would pass even if the navigation
        // itself had been a no-op.
        assert!(
            requested_paths
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .is_ok(),
            "pane 1's navigation should have reached the listing"
        );
        assert_eq!(
            state.ui.in_flight_shortcut,
            Some(pending),
            "another pane's navigation must not discard the submitting pane's resolution wait"
        );

        // When the submitting pane moves, it is discarded.
        NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        assert!(
            state.ui.in_flight_shortcut.is_none(),
            "the resolution wait should be discarded when the submitting pane navigates"
        );
    }

    /// If another tab of the same pane is switched to before the resolution completes, the
    /// result is not applied (#1054).
    ///
    /// A tab switch only changes `active_tab_index` and calls `refresh_pane()`, and that request
    /// is `NavKind::Replace`, so it is outside the navigation side's cancel targets. Matching by
    /// `JobId` alone would send tab B to the referent of a `.lnk` opened in tab A.
    #[test]
    fn shortcut_resolved_discards_result_after_tab_switch() {
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\link_target"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let _asked = stub_resolver(&mut state, ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\slow.lnk");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &lnk, "slow.lnk", w)
        });
        let payload = resolved_payload(
            &state,
            &lnk,
            ShortcutTarget::Directory(PathBuf::from("C:\\link_target")),
        );

        // Switch to another tab (the `view_id` changes. The `JobId` does not).
        let switched = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\")));
        state.ui.pane_manager.panes[0].set_active_tab_index(switched);
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab().view_id,
            payload.view_id,
            "after the switch it should point to a different tab"
        );

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_shortcut_resolved(s, w, payload)
        });

        assert!(
            requested_paths
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "a tab that is not the submitter must not be sent to the referent"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "it must not be executed on the FS of the tab after the switch either: {:?}",
            pane_fs.get_calls()
        );
    }

    // ===== Open with the registered viewer (#855, `V`) =====

    /// A `ConfigStore` that returns a fixed `AppConfig`. Used to switch only whether a viewer is
    /// registered.
    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// Replaces the viewer registration of `state`. `None` is equivalent to an old config with
    /// "no section at all".
    fn set_viewer_command(state: &mut WindowState, command: Option<&str>) {
        set_viewer_config(state, command, &[]);
    }

    /// Replaces the viewer registration of `state`, including the fallback and the dispatch
    /// (#1384).
    ///
    /// If `command` is `None` and `rules` is empty, it is an old config with "no `[viewer]`
    /// section at all".
    fn set_viewer_config(state: &mut WindowState, command: Option<&str>, rules: &[(&str, &str)]) {
        use crate::domain::config::{LaunchRuleConfig, ViewerConfig};

        let viewer = (command.is_some() || !rules.is_empty()).then(|| ViewerConfig {
            command: command.map(str::to_string),
            rules: (!rules.is_empty()).then(|| {
                rules
                    .iter()
                    .map(|(patterns, command)| LaunchRuleConfig {
                        patterns: Some((*patterns).to_string()),
                        command: Some((*command).to_string()),
                        commands: None,
                    })
                    .collect()
            }),
        });
        let config = crate::domain::config::AppConfig {
            viewer,
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    /// Plugs a `MockListView` into the active tab and puts the focus on `item`.
    fn focus_item(state: &mut WindowState, item: crate::domain::FileItem) {
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(item);
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    fn local_state() -> WindowState {
        // The local checks (`local_physical_dest_ok` / `local_physical_source_ok`) both look as
        // far as "the pane's FS is the same as the app's local FS", so the same Arc is put in
        // both (as `create_test_state_with_fs` does).
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        create_test_state_with_fs(fs)
    }

    fn file_item(name: &str) -> crate::domain::FileItem {
        crate::presentation::windows::window_state::pane_test_support::mk_item(name)
    }

    fn dir_item(name: &str) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            crate::domain::FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// It launches when a registered viewer and a focused local file are both present (#855).
    ///
    /// The prefix is handed over as it is without processing (so that a registration with
    /// arguments passes through). The target is the **focus row**, and assembling the command
    /// line is the responsibility of the `external_app_launch` side, so it is not touched here.
    #[test]
    fn viewer_action_launches_for_a_focused_local_file() {
        let mut state = local_state();
        set_viewer_command(&mut state, Some(r#""C:\app\v.exe" -readonly"#));
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: r#""C:\app\v.exe" -readonly"#.to_string(),
                path: PathBuf::from(r"C:\a.txt"),
            }
        );
    }

    /// Each of the 3 conditions under which it does not launch gives a **toast with a different
    /// reason** (the acceptance condition of #855).
    ///
    /// If it were unresponsive, one could not tell whether "the key is not working" or "that is
    /// the specification". Unregistered in particular is resolved only by opening the settings,
    /// so it must not be buried among the other reasons.
    #[test]
    fn viewer_action_warns_with_a_distinct_reason_for_each_refusal() {
        // Unregistered (an old config with no section at all).
        let mut state = local_state();
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured),
            "if the config has no viewer section it is unregistered"
        );

        // A registration of an empty string is also unregistered (the state cleared in the
        // settings dialog is saved as `Some("")`).
        let mut state = local_state();
        set_viewer_command(&mut state, Some("   "));
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured),
            "a registration of only whitespace should be treated as unregistered"
        );

        // A folder.
        let mut state = local_state();
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, dir_item("sub"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::IsDirectory)
        );

        // Non-local (cloud / archive / pseudo FS). There is no real entity to hand to an
        // external process.
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    // ===== Dispatch by extension (#1384) =====

    /// The row is decided by the cursor row's **name**, and the first row that matches from the
    /// top wins (#1384).
    ///
    /// The order itself being the evaluation order is the meaning of "Up / Down" in the settings
    /// UI, so this fails if a later row starts to win.
    #[test]
    fn viewer_action_launches_the_first_rule_that_matches_the_focused_name() {
        let rules = [("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")];

        for (name, expected) in [("app.log", "tail.exe"), ("readme.txt", "editor.exe")] {
            let mut state = local_state();
            set_viewer_config(&mut state, Some("fallback.exe"), &rules);
            focus_item(&mut state, file_item(name));

            assert_eq!(
                FileExecuteController::viewer_action(&state, 0),
                ViewerAction::Launch {
                    command: expected.to_string(),
                    path: PathBuf::from(format!(r"C:\{name}")),
                },
                "{name} should be opened with {expected}"
            );
        }
    }

    /// If a `[[viewer.rules]]` row has two or more prefixes, `V` also **lets the user choose**
    /// (#1919).
    ///
    /// That it has the same meaning as the `X` / Enter side (`OpenRuleAction::Choose`) is pinned
    /// here. If the premise of the shared type that a row is read one way even when the
    /// container differs breaks, a second entry added in the same edit dialog would be silently
    /// ignored only on `V`.
    #[test]
    fn viewer_action_asks_which_one_to_use_when_the_rule_carries_several_commands() {
        use crate::domain::config::{LaunchRuleConfig, ViewerConfig};

        let mut state = local_state();
        let config = crate::domain::config::AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("fallback.exe".to_string()),
                rules: Some(vec![LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: Some(vec!["hex.exe".to_string()]),
                }]),
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        focus_item(&mut state, file_item("app.log"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Choose {
                candidates: vec!["tail.exe".to_string(), "hex.exe".to_string()],
                path: PathBuf::from(r"C:\app.log"),
            }
        );
    }

    /// If no row matches, it falls to `[viewer] command` (the registration of #855 stays alive
    /// as it is).
    #[test]
    fn viewer_action_falls_back_to_the_single_command_when_no_rule_matches() {
        let mut state = local_state();
        set_viewer_config(&mut state, Some("fallback.exe"), &[("*.log", "tail.exe")]);
        focus_item(&mut state, file_item("photo.png"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: "fallback.exe".to_string(),
                path: PathBuf::from(r"C:\photo.png"),
            }
        );
    }

    /// When there is a dispatch but nothing matches and there is no fallback either, it refuses
    /// with a **reason different from unregistered**.
    ///
    /// If folded into `NotConfigured`, a user who has registered a dispatch gets the guidance
    /// "No viewer application is registered", which is not what happened (where to go to fix it
    /// also changes).
    #[test]
    fn viewer_action_distinguishes_no_matching_rule_from_no_registration_at_all() {
        let mut state = local_state();
        set_viewer_config(&mut state, None, &[("*.log", "tail.exe")]);
        focus_item(&mut state, file_item("photo.png"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NoRuleMatched)
        );

        // With neither a dispatch nor a fallback, it is "unregistered" as before.
        let mut state = local_state();
        focus_item(&mut state, file_item("photo.png"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured)
        );
    }

    /// A folder and a non-local item keep **their own reasons** even when a dispatch is
    /// registered.
    ///
    /// If the resolution were done before the rejection conditions, merely having no matching row
    /// would give "No viewer is registered for this file", and it could be misread as the pattern
    /// being what to fix.
    #[test]
    fn viewer_action_reports_the_refusal_reason_before_resolving_a_rule() {
        // The folder name matches no row.
        let mut state = local_state();
        set_viewer_config(&mut state, None, &[("*.log", "tail.exe")]);
        focus_item(&mut state, dir_item("sub"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::IsDirectory)
        );

        // A non-local item has no real entity to hand over even if its name matches a row.
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_viewer_config(&mut state, None, &[("*.log", "tail.exe")]);
        focus_item(&mut state, file_item("app.log"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    /// If the assembled command line exceeds the limit, it refuses with a dedicated reason
    /// **without attempting a launch** (#1490).
    ///
    /// If attempted, `CreateProcessW` fails, and the **guidance with a different cause** of
    /// `ExternalOpenFailed`, "Check that the corresponding app is installed", appears.
    #[test]
    fn viewer_action_refuses_a_command_line_that_would_exceed_the_limit() {
        use crate::infrastructure::external_app_launch::MAX_COMMAND_LINE;

        // A registration that reaches the limit with the prefix alone (the settings input field
        // is free-form, so this can be reached).
        let too_long = "x".repeat(MAX_COMMAND_LINE);
        let mut state = local_state();
        set_viewer_config(&mut state, Some(&too_long), &[]);
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::TooLong)
        );

        // If the length fits, it launches (a cross-check that the decision is not always true).
        // The length at which `x`*n + a space + `"C:\a.txt"` + the terminating NUL come out
        // exactly at the limit.
        let quoted_path_len = r#""C:\a.txt""#.len();
        let fits = "x".repeat(MAX_COMMAND_LINE - quoted_path_len - 2);
        let mut state = local_state();
        set_viewer_config(&mut state, Some(&fits), &[]);
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: fits,
                path: PathBuf::from(r"C:\a.txt"),
            }
        );
    }

    /// Builds a state that imitates a search results pane (`search://`, #482) (#1278).
    ///
    /// The pane's FS is set to the **real `SearchFileSystem`**. The delegation of
    /// `as_shell_actionable` to the base is the very basis of "an item has an OS path", so
    /// imitating it with a stub would stay green even if the delegation broke. The current
    /// location is also advanced to `VirtualPath::Search` as in production (that the decision
    /// does not fail with a current location that has no real entity is the requirement itself).
    fn search_state(base_fs: Arc<MockFileSystem>, app_fs: Arc<MockFileSystem>) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::SearchFileSystem;

        let mut state = create_test_state_with_fs(app_fs);
        let query = SearchQuery::new("a");
        let search_fs = Arc::new(SearchFileSystem::new(
            base_fs,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            query.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(VirtualPath::from_physical(PathBuf::from("C:\\"))),
                    query: Box::new(query),
                },
                fs: search_fs,
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// A hit row of search results. It is not necessarily directly under the base, so it holds
    /// the real entity's absolute path as it is.
    fn found_item(path: &str) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            std::path::Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            PathBuf::from(path),
            crate::domain::FileType::File,
            0,
            None,
            0,
        )
    }

    /// The viewer also launches for a hit row of search results (`search://`) (#1278).
    ///
    /// The current location is a search location with no real entity, but the item is a real
    /// local file. Back when the destination check (`local_physical_dest_ok`) was reused for the
    /// target, this produced the "local only" toast, and only the sibling `E` (edit) behaved
    /// differently.
    ///
    /// The path handed over is **the absolute path of the real entity the item holds**, and it is
    /// not reinterpreted as directly under the base.
    #[test]
    fn viewer_action_launches_for_a_search_result_backed_by_the_local_filesystem() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = search_state(local.clone(), local);
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, found_item(r"C:\docs\deep\a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Launch {
                command: "notepad.exe".to_string(),
                path: PathBuf::from(r"C:\docs\deep\a.txt"),
            }
        );
    }

    /// A search whose base is the cloud (assumed for #652) is rejected as before (#1278).
    ///
    /// A fix of "let it pass if the current location is `search://`" does not look at the base,
    /// so even a search with the cloud as its base would pass. That this can be rejected is the
    /// control showing that it looks as far as **what the base is** (it is not passing on the
    /// appearance of `search://`).
    #[test]
    fn viewer_action_still_refuses_a_search_over_a_non_local_filesystem() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let app_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = search_state(cloud, app_fs);
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, found_item(r"C:\docs\a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    /// **Another** FS that has shell capability, such as the Recycle Bin, stays rejected (#1278).
    ///
    /// `ShellFileSystem` also returns `as_shell_actionable`, but the item's path is the shell's
    /// parsing name and cannot be handed to an external process. If decided by the presence of
    /// the capability alone, this would pass through.
    #[test]
    fn viewer_action_refuses_another_shell_backend_such_as_the_recycle_bin() {
        let shell_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(shell_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_viewer_command(&mut state, Some("notepad.exe"));
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotLocal)
        );
    }

    /// The unregistered check comes **before** the folder check (#855).
    ///
    /// In the reverse order, a user who pressed it with the cursor on a folder could reach the
    /// settings only in two steps — "Only files can be opened in the viewer" → move to a file →
    /// "No viewer application is registered".
    #[test]
    fn viewer_action_reports_missing_registration_before_the_directory_check() {
        let mut state = local_state();
        focus_item(&mut state, dir_item("sub"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Warn(ViewerBlocked::NotConfigured)
        );
    }

    /// If there is no focus row, nothing is done (not even a toast).
    ///
    /// The command is already disabled by `needs_target`, so it comes here only when the list is
    /// empty. A warning each time `V` is pressed on an empty list would be mere noise.
    #[test]
    fn viewer_action_is_silent_without_a_focused_item() {
        let mut state = local_state();
        set_viewer_command(&mut state, Some("notepad.exe"));

        assert_eq!(
            FileExecuteController::viewer_action(&state, 0),
            ViewerAction::Nothing
        );
    }

    // ===== `E` (the edit verb) — #1886 =====

    /// Folds the decision down to **just the reason for a refusal**. [`EditAction::Launch`]
    /// carries a FS, so it cannot have `PartialEq` / `Debug`, and the whole enum cannot be put in
    /// `assert_eq!`. For the launching side, looking at "which FS it reached" with `CallLog` is
    /// a stronger claim.
    fn refusal(state: &mut WindowState) -> Option<EditBlocked> {
        match FileExecuteController::edit_action(state, 0) {
            EditAction::Warn(reason) => Some(reason),
            _ => None,
        }
    }

    /// Extracts the list of "the group of paths for one launch" from the plan that `edit_action`
    /// built.
    ///
    /// Both the `edit` verb and the explicit specification are dropped to the same shape, so
    /// **whether the way of opening switched** (how many items per launch) and **which paths are
    /// opened** can be seen in a single assert.
    fn launches(state: &mut WindowState) -> Vec<Vec<PathBuf>> {
        match FileExecuteController::edit_action(state, 0) {
            EditAction::Launch(plan) => match plan.method {
                EditLaunch::Editor { launches, .. } => launches,
                EditLaunch::Verb { targets } => {
                    targets.into_iter().map(|(_, path)| vec![path]).collect()
                }
            },
            EditAction::Warn(reason) => panic!("it should launch: {reason:?}"),
            EditAction::Remote(request) => {
                panic!(
                    "it should launch: judged to be remote editing ({:?})",
                    request.path
                )
            }
            EditAction::Nothing => panic!("it should launch: judged to have no target"),
        }
    }

    /// The `..` row. `is_dir()` includes both `Directory | ParentDir`.
    fn parent_dir_item() -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            crate::domain::FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// A row held by the Recycle Bin's list (internal representation, #1672). The real entity
    /// remains, so it **exists as a local path** — which is exactly why the `edit` verb would
    /// succeed if it were passed through.
    fn recycle_bin_item() -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            "report.txt".to_string(),
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-1-1-1000\$R1MRPYA.txt"),
            crate::domain::FileType::File,
            0,
            None,
            0,
        )
    }

    /// Builds a pane whose current location is the cross-FS aggregated listing (`pinned://`)
    /// (#1318 / #1644).
    ///
    /// The pane's current FS is given a mock **without shell capability**. Whether the row's FS
    /// is resolved per item cannot be distinguished unless this is separated — an implementation
    /// that uses the pane's FS as it is stops at "cannot be handed to the shell", and only an
    /// implementation that goes through `open_target` reaches the local real entity.
    fn pinned_state(local: Arc<MockFileSystem>) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let mut state = create_test_state_with_fs(local);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
                fs: Arc::new(MockFileSystem::new(vec![])),
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// For a focused local file, the edit verb is thrown at the pane's FS (#1886).
    #[test]
    fn edit_action_launches_for_a_focused_local_file() {
        let mut state = local_state();
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(launches(&mut state), vec![vec![PathBuf::from(r"C:\a.txt")]]);
    }

    /// Each of the 3 conditions that cannot be opened gives a **notification with a different
    /// reason** (the acceptance condition of #1886).
    ///
    /// If it were unresponsive, one could not tell whether "the key is not working" or "that is
    /// the specification". The sibling `V` returns the same conditions with a toast, but only
    /// `E` was returning silently.
    #[test]
    fn edit_action_warns_with_a_distinct_reason_for_each_refusal() {
        // A folder.
        let mut state = local_state();
        focus_item(&mut state, dir_item("sub"));
        assert_eq!(refusal(&mut state), Some(EditBlocked::IsDirectory));

        // `..` (included in `is_dir()`. Treated the same as a folder).
        let mut state = local_state();
        focus_item(&mut state, parent_dir_item());
        assert_eq!(
            refusal(&mut state),
            Some(EditBlocked::IsDirectory),
            "`..` should also be treated as a folder"
        );

        // An item in the Recycle Bin (#1672). The pane's FS is made **shell-capable** — the claim
        // here is that it does not open even on a FS that can open, not that it does not open
        // because it lacks capability.
        let mut state = local_state();
        focus_item(&mut state, recycle_bin_item());
        assert_eq!(refusal(&mut state), Some(EditBlocked::InRecycleBin));

        // Tried to hand the OS shell's namespace, which is not a local real entity, to an
        // explicitly specified editor. Cloud / connection file systems / archives go to the side
        // that fetches and edits them in #1458, so what remains under this reason is only another
        // FS with shell capability (a `shell:` namespace, etc.).
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, file_item("a.txt"));
        assert_eq!(
            refusal(&mut state),
            Some(EditBlocked::NotShellActionable),
            "even if the app's local FS has shell capability, it should be decided by the pane's FS"
        );
    }

    /// Moves the pane to a non-local folder (`sftp://host/dir`) where `fs` is placed (#1458).
    fn remote_state(fs: Arc<dyn crate::domain::FileSystem>) -> WindowState {
        remote_state_at(fs, VirtualPath::from_string("sftp://host/dir"))
    }

    /// Moves the pane to the non-local folder `path` where `fs` is placed (#1458).
    fn remote_state_at(fs: Arc<dyn crate::domain::FileSystem>, path: VirtualPath) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};

        let mut state = local_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path,
                fs,
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// An item of a FS that points to items by ID (Google Drive) does not contain the parent in
    /// its path (`gdrive://{fileId}`). The write-back destination is **that ID itself**
    /// (looking it up again by name would write to a different file of the same name), and the
    /// location shown in the confirmation is the displayed folder — derived backwards from the
    /// item's path it would be the "Cloud Drives" section (`cloud://`).
    #[test]
    fn remote_edit_writes_to_the_item_itself_for_an_id_based_fs() {
        use crate::presentation::windows::window_state::pane_test_support::gd_path;

        let folder = gd_path(&[("root", "My Drive"), ("FOLDER", "Work")]);
        let mut state = remote_state_at(Arc::new(MockFileSystem::new(vec![])), folder.clone());
        focus_item(
            &mut state,
            crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("gdrive://FILEID"),
                crate::domain::FileType::File,
                1,
                None,
                0,
            ),
        );

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Remote(request) => {
                assert_eq!(request.path, PathBuf::from("gdrive://FILEID"));
                assert_eq!(request.location, Some(folder));
            }
            EditAction::Warn(reason) => panic!("it should be remote editing: {reason:?}"),
            _ => panic!("it should be remote editing"),
        }
    }

    /// A row of cloud (Google Drive) search results has a single-segment path (`gdrive://{id}`),
    /// and no parent comes out of the item's path. Refusing would break it (the write-back
    /// destination is the item itself, and the location is used only for display). The location
    /// is looked up from the location the row carries — the search origin if directly under the
    /// origin (PR#2568 review P2).
    #[test]
    fn remote_edit_accepts_a_cloud_search_hit_and_shows_its_parent() {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::virtual_path::SearchQuery;
        use crate::presentation::windows::window_state::pane_test_support::gd_path;

        let base = gd_path(&[("root", "My Drive"), ("FOLDER", "Work")]);
        let mut state = local_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(base.clone()),
                    query: Box::new(SearchQuery::new("a")),
                },
                fs: Arc::new(MockFileSystem::new(vec![])),
                kind: NavKind::Push,
                target_name: None,
            });
        focus_item(
            &mut state,
            crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("gdrive://FILEID"),
                crate::domain::FileType::File,
                1,
                None,
                0,
            ),
        );

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Remote(request) => {
                assert_eq!(request.path, PathBuf::from("gdrive://FILEID"));
                assert_eq!(request.location, Some(base));
            }
            EditAction::Warn(reason) => panic!("it should be remote editing: {reason:?}"),
            _ => panic!("it should be remote editing"),
        }
    }

    /// An item without a real byte sequence (a Google native format) is refused without starting
    /// the fetch. If started, the exported docx would be written back over the position of the
    /// original document.
    #[test]
    fn edit_action_refuses_a_google_native_document() {
        let mut state = remote_state(Arc::new(MockFileSystem::new(vec![])));
        let mut item = remote_item("memo");
        item.subkind = Some(crate::domain::file_system::ItemSubkind::GoogleNative(
            crate::domain::google_export::GoogleNativeKind::Document,
        ));
        focus_item(&mut state, item);
        assert_eq!(refusal(&mut state), Some(EditBlocked::NotWritable));
    }

    /// A Google app item that cannot be exported (a Form, #3066) has no byte sequence either, so it
    /// is refused the same way.
    #[test]
    fn edit_action_refuses_a_google_app_form() {
        let mut state = remote_state(Arc::new(MockFileSystem::new(vec![])));
        let mut item = remote_item("survey");
        item.subkind = Some(crate::domain::file_system::ItemSubkind::GoogleApp(
            crate::domain::google_export::GoogleAppKind::Form,
        ));
        focus_item(&mut state, item);
        assert_eq!(refusal(&mut state), Some(EditBlocked::NotWritable));
    }

    fn remote_item(name: &str) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!("sftp://host/dir/{name}")),
            crate::domain::FileType::File,
            42,
            None,
            0,
        )
    }

    /// One writable non-local item becomes a plan to fetch and edit (#1458). The write-back
    /// destination is the item's parent, and the explicitly specified editor is carried too. If
    /// it were refused with "Only local files can be opened for editing" as before, the entry
    /// point of remote editing would be blocked.
    #[test]
    fn edit_action_plans_remote_for_writable_connection_fs() {
        let mut state = remote_state(Arc::new(MockFileSystem::new(vec![])));
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, remote_item("a.txt"));

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Remote(request) => {
                assert_eq!(request.path, PathBuf::from("sftp://host/dir/a.txt"));
                assert_eq!(request.name, "a.txt");
                assert_eq!(request.size, 42);
                assert_eq!(
                    request.location,
                    Some(VirtualPath::from_string("sftp://host/dir"))
                );
                assert_eq!(request.command.as_deref(), Some("code.exe"));
            }
            EditAction::Warn(reason) => panic!("it should be remote editing: {reason:?}"),
            _ => panic!("it should be remote editing"),
        }
    }

    /// A location that cannot be written back (an archive, etc.) is refused without starting the
    /// fetch (#1458). If started, the user would be made to save with nowhere for the edited
    /// contents to go.
    #[test]
    fn edit_action_refuses_archive_as_not_writable() {
        let mut state = remote_state(Arc::new(
            crate::tests::mocks::file_system_mock::MockReadOnlyFs(MockFileSystem::new(vec![])),
        ));
        focus_item(&mut state, remote_item("a.txt"));
        assert_eq!(refusal(&mut state), Some(EditBlocked::NotWritable));
    }

    /// A multiple selection that includes remote items starts none (#1458). A confirmation
    /// appears per session, so starting them together would confuse which confirmation belongs
    /// to which file.
    #[test]
    fn edit_action_refuses_multi_with_remote() {
        let mut state = remote_state(Arc::new(MockFileSystem::new(vec![])));
        set_editor(&mut state, None, Some("together"), None);
        check_items(&mut state, vec![remote_item("a.txt"), remote_item("b.txt")]);
        assert_eq!(refusal(&mut state), Some(EditBlocked::RemoteMultiple));
    }

    /// If there is no focus row, nothing is done (not even a toast).
    ///
    /// The command is already disabled by `needs_target`, so it comes here only when the list is
    /// empty.
    #[test]
    fn edit_action_is_silent_without_a_focused_item() {
        let mut state = local_state();

        assert!(matches!(
            FileExecuteController::edit_action(&mut state, 0),
            EditAction::Nothing
        ));
    }

    /// Closing the main window while the shell's security warning is up must not leave the
    /// follow-up of `X` running on the freed state (#3073). `E` has no focus follow-up; its
    /// window-closed case is pinned on the command sequence
    /// (`a_window_closed_inside_a_launch_steps_warning_leaves_the_sequence_untouched`).
    ///
    /// For a file with the Mark of the Web, `ShellExecuteExW` waits in a nested message loop in
    /// which `WM_CLOSE` -> `WM_DESTROY` frees `WindowState`. `X` held `&mut WindowState` across
    /// the call and then put the focus back through it (measured on the real machine: the window
    /// was already gone when the call returned). The hook stands in for the window being
    /// destroyed inside the warning: `state_of` returns `None` from then on, as after
    /// `WM_NCDESTROY`, and anything the follow-up does to the list after that moment is a write
    /// through a dangling borrow. The window that stays open is the positive control — there the
    /// focus does come back after the warning, so the observation can see a follow-up.
    #[test]
    fn a_window_closed_during_the_security_warning_skips_the_follow_up() {
        use crate::presentation::windows::window_state::FocusedPane;
        use crate::tests::modal_pump::simulate_window_destroyed;

        for closed in [false, true] {
            let view = crate::tests::mocks::MockListView::new();
            view.model_items.lock().unwrap().push(file_item("a.bat"));
            *view.selected_index.lock().unwrap() = Some(0);
            let view_calls = view.calls.clone();
            // Where the list's record stood when the warning came up.
            let at_warning = Arc::new(Mutex::new(None::<usize>));
            let hook = {
                let view_calls = view_calls.clone();
                let at_warning = at_warning.clone();
                move || {
                    *at_warning.lock().unwrap() = Some(view_calls.lock().unwrap().len());
                    if closed {
                        simulate_window_destroyed();
                    }
                }
            };
            let fs = Arc::new(
                MockFileSystem::new(vec!["C:\\"])
                    .shell_actionable()
                    .on_shell_dialog(hook),
            );
            let mut state = create_test_state_with_fs(fs.clone());
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(view));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::handle_execute_file(s, 0, w)
            });

            let desc = format!("window closed: {closed}");
            let reached = CallLog::Execute(PathBuf::from(r"C:\a.bat"));
            assert!(
                fs.get_calls().contains(&reached),
                "{desc}: the shell was not called: {:?}",
                fs.get_calls()
            );
            let at_warning = at_warning
                .lock()
                .unwrap()
                .expect("the hook did not run inside the shell call");
            let refocused = view_calls.lock().unwrap()[at_warning..]
                .iter()
                .any(|c| c == "set_focus");
            if closed {
                assert!(
                    !refocused,
                    "{desc}: the focus was put back after the window was gone (the follow-up ran \
                     on the freed state): {:?}",
                    view_calls.lock().unwrap()
                );
            } else {
                assert!(
                    refocused,
                    "{desc}: the focus did not come back after the warning: {:?}",
                    view_calls.lock().unwrap()
                );
            }
        }
    }

    /// **The branch of `E` is also decided by the active pane's FS** (#1886).
    ///
    /// `X` was fixed here in #857, but `E` was left behind still throwing at
    /// `services.file_system` (= the one `LocalFileSystem` for the whole application). It has the
    /// same shape as the paired test on the `open_file_item` side
    /// (`open_file_item_dispatches_to_active_pane_fs`).
    #[test]
    fn handle_edit_file_dispatches_to_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let global_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = global_fs.clone();
        focus_item(&mut state, file_item("a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\a.txt"))),
            "it should be edited on the pane's FS: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            !global_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Edit(_))),
            "the global FS should not be used: {:?}",
            global_fs.get_calls()
        );
    }

    /// In the cross-FS aggregated listing (`pinned://` / `tag://{id}`) the FS is resolved **per
    /// row** (#1318).
    ///
    /// The pane's current FS is a read-only pseudo FS, and it has no shell capability. An
    /// implementation that looks at the pane's FS as it is would stop at "cannot be handed to the
    /// shell", and a local pin could no longer be edited.
    #[test]
    fn edit_action_resolves_the_item_fs_in_a_cross_fs_listing() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = pinned_state(local.clone());

        // Premise: the pane's current FS has no shell capability (if it did, no discrepancy
        // would arise).
        assert!(
            state.ui.pane_manager.panes[0]
                .get_current_fs()
                .as_shell_actionable()
                .is_none(),
            "premise: the pane FS of pinned:// cannot be handed to the shell"
        );

        focus_item(&mut state, file_item("a.txt"));
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            local
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\a.txt"))),
            "it should be edited on the row's source FS (local): {:?}",
            local.get_calls()
        );
    }

    /// A row whose source cannot be resolved is returned with a **reason different from "Only
    /// local files can be opened for editing"** (#1886).
    ///
    /// A pin of a signed-out cloud or an unsupported scheme falls here. Folding it into the same
    /// warn would give a guidance with a different cause for a row that merely could not be
    /// resolved.
    #[test]
    fn edit_action_separates_an_unresolvable_row_from_a_non_shell_filesystem() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = pinned_state(local);
        // A pin whose FS cannot be resolved (the same shape as `UNRESOLVABLE_PIN` in
        // `operations.rs`).
        focus_item(
            &mut state,
            crate::domain::FileItem::new(
                "docs".to_string(),
                PathBuf::from("gdrive://abc123:docs"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ),
        );

        assert_eq!(refusal(&mut state), Some(EditBlocked::Unresolvable));
    }

    /// Editing also launches for a hit row of search results (`search://`) (#1278).
    ///
    /// The current location is a search location with no real entity, but `SearchFileSystem`
    /// delegates shell capability to the base, so if the base is local it can be handed over.
    #[test]
    fn edit_action_launches_for_a_search_result_backed_by_the_local_filesystem() {
        let local = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = search_state(local.clone(), local);
        focus_item(&mut state, found_item(r"C:\docs\deep\a.txt"));

        assert_eq!(
            launches(&mut state),
            vec![vec![PathBuf::from(r"C:\docs\deep\a.txt")]],
            "it should launch for search results too"
        );
    }

    /// A search whose base is the cloud is not opened as local but fetched and edited (#1458).
    ///
    /// `SearchFileSystem` delegates reading, writing and shell capability all to the base, so if
    /// the base is non-local the search results are also "remote", and the write-back reaches the
    /// base too. The point of view of #1278 (decide by the base) stays as it is, and the
    /// destination changed from a local launch to remote editing.
    #[test]
    fn edit_action_plans_remote_for_a_search_over_a_non_local_filesystem() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let app = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = search_state(cloud, app);
        focus_item(&mut state, found_item(r"C:\docs\a.txt"));

        assert!(
            matches!(
                FileExecuteController::edit_action(&mut state, 0),
                EditAction::Remote(_)
            ),
            "search results whose base is non-local should be remote editing"
        );
    }

    /// Items in the Recycle Bin are not edited (#1672 / #1886).
    ///
    /// The row's path `C:\$Recycle.Bin\{SID}\$R….txt` is a **real local path**, so without the
    /// guard the `edit` verb would straightforwardly succeed and a deleted file would open in the
    /// editor. Do not create a mismatch where `X` stops but `E` opens.
    #[test]
    fn handle_edit_file_refuses_items_in_the_recycle_bin() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        focus_item(&mut state, recycle_bin_item());

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Edit(_))),
            "a deleted file must not be opened for editing: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "it should tell the reason instead of staying unresponsive"
        );
    }

    /// A launch failure is also returned to the user (#1886).
    ///
    /// Previously the return value was discarded with `let _ =`, so even for an extension with no
    /// application that answers the `edit` verb (`SE_ERR_NOASSOC` in production) it stayed
    /// unresponsive.
    #[test]
    fn handle_edit_file_reports_a_failed_launch() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        pane_fs.set_error(PathBuf::from(r"C:\a.txt"), "no association".to_string());
        focus_item(&mut state, file_item("a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\a.txt"))),
            "a launch should be attempted: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "a failure must not be swallowed"
        );
    }

    /// A cancel at the shell's security warning shows nothing (#3077).
    ///
    /// Before, the `edit` verb went through `ShellExecuteW`, whose 5 on Cancel came back as an
    /// access-denied error for a file the user chose not to open.
    #[test]
    fn handle_edit_file_is_silent_when_the_security_warning_is_cancelled() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        pane_fs
            .edit_errors
            .lock()
            .unwrap()
            .insert(PathBuf::from(r"C:\a.txt"), || AppError::OperationCancelled);
        focus_item(&mut state, file_item("a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\a.txt"))),
            "a launch should be attempted: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            dialog.error_calls.lock().unwrap().is_empty(),
            "a cancel at the security warning is not an error: {:?}",
            dialog.error_calls.lock().unwrap()
        );
    }

    /// In a confirmed bulk launch, a cancel on one item **does not hide a real failure** on
    /// another, and a run with only cancels shows nothing (#3077).
    ///
    /// Only one toast is shown (the first failure). Had the cancel been kept as "the first", it
    /// would have been dropped as silent and the real failure after it never reported.
    #[test]
    fn a_cancel_in_a_bulk_edit_gives_way_to_a_real_failure() {
        for (b_fails, expected) in [(true, 1usize), (false, 0)] {
            let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
            let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
            set_editor(&mut state, None, Some("separate"), Some(2));
            check_items(&mut state, vec![file_item("a.txt"), file_item("b.txt")]);
            dialog.confirm_results.lock().unwrap().push_back(true);
            {
                let mut errors = pane_fs.edit_errors.lock().unwrap();
                errors.insert(PathBuf::from(r"C:\a.txt"), || AppError::OperationCancelled);
                if b_fails {
                    errors.insert(PathBuf::from(r"C:\b.txt"), || {
                        AppError::Io(std::io::Error::other("ShellExecuteExW(edit) failed"))
                    });
                } else {
                    errors.insert(PathBuf::from(r"C:\b.txt"), || AppError::OperationCancelled);
                }
            }

            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::handle_edit_file(s, 0, w)
            });

            let edits = pane_fs
                .get_calls()
                .iter()
                .filter(|c| matches!(c, CallLog::Edit(_)))
                .count();
            assert_eq!(edits, 2, "b_fails: {b_fails}: both items are handed over");
            // Copied out first: `assert_eq!` keeps its operands alive while formatting the
            // message, so locking the same mutex in both would deadlock on a failure.
            let errors = dialog.error_calls.lock().unwrap().clone();
            assert_eq!(errors.len(), expected, "b_fails: {b_fails}: {errors:?}");
        }
    }

    /// The order rule of [`first_failure`] itself: a cancel is kept only while nothing else failed,
    /// and among real failures the first one wins.
    #[test]
    fn first_failure_prefers_a_real_failure_over_a_cancel() {
        let io = |text: &str| Err(AppError::Io(std::io::Error::other(text.to_string())));
        let cancel = || Err(AppError::OperationCancelled);

        assert!(first_failure([Ok(()), Ok(())].into_iter()).is_ok());
        assert!(matches!(
            first_failure([Ok(()), cancel(), cancel()].into_iter()),
            Err(AppError::OperationCancelled)
        ));
        for results in [
            vec![cancel(), io("first"), io("second")],
            vec![io("first"), cancel(), io("second")],
        ] {
            match first_failure(results.into_iter()) {
                Err(AppError::Io(e)) => assert_eq!(e.to_string(), "first"),
                other => panic!("the first real failure should win: {other:?}"),
            }
        }
    }

    // ===== Explicit editor specification and multiple selection (#1490) =====

    /// Replaces the `[editor]` of `state`. `None` is equivalent to an old config with "no section
    /// at all".
    fn set_editor(
        state: &mut WindowState,
        command: Option<&str>,
        multiple: Option<&str>,
        confirm_threshold: Option<i64>,
    ) {
        let config = crate::domain::config::AppConfig {
            editor: Some(crate::domain::config::EditorConfig {
                command: command.map(str::to_string),
                multiple: multiple.map(str::to_string),
                confirm_threshold,
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    /// Plugs a `MockListView` into the active tab, checks every item, and puts the cursor at the
    /// top.
    ///
    /// The cursor is placed together so that it can be told apart **whether the checks or the
    /// cursor are being looked at**. If only the one cursor row comes out although two or more
    /// are checked, that is the `Focused` route.
    fn check_items(state: &mut WindowState, items: Vec<crate::domain::FileItem>) {
        let mock = crate::tests::mocks::MockListView::new();
        // `get_selected_file_items` scans the checks **within the range of `get_item_count()`**.
        // If the count is forgotten, the scan runs 0 times and falls back to the one focus row
        // even when there are checks — a form in which all the multiple selection tests go green
        // with "one item", so the model and the count must always be put in together.
        *mock.item_count.lock().unwrap() = items.len() as i32;
        *mock.checked_indices.lock().unwrap() = (0..items.len() as i32).collect();
        *mock.model_items.lock().unwrap() = items;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// In an environment where `[editor]` has not been touched, it stays at the one cursor row no
    /// matter how many are checked.
    ///
    /// This is the **default acceptance condition** of this Issue. `E` was consistently one item
    /// up to #1886, so changing the default would silently change the behavior for users who have
    /// not touched the settings.
    #[test]
    fn edit_action_still_opens_only_the_cursor_row_by_default() {
        let mut state = local_state();
        check_items(
            &mut state,
            vec![file_item("a.txt"), file_item("b.txt"), file_item("c.txt")],
        );

        assert_eq!(launches(&mut state), vec![vec![PathBuf::from(r"C:\a.txt")]]);
    }

    /// With `multiple = "together"` + an explicitly specified editor, all items are handed to
    /// **one launch**.
    #[test]
    fn edit_action_passes_every_checked_file_in_one_launch_when_together() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe -n"), Some("together"), None);
        check_items(&mut state, vec![file_item("a.txt"), file_item("b.txt")]);

        assert_eq!(
            launches(&mut state),
            vec![vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")]]
        );
    }

    /// `multiple = "separate"` launches once per item.
    #[test]
    fn edit_action_launches_once_per_file_when_separate() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("separate"), None);
        check_items(&mut state, vec![file_item("a.txt"), file_item("b.txt")]);

        assert_eq!(
            launches(&mut state),
            vec![
                vec![PathBuf::from(r"C:\a.txt")],
                vec![PathBuf::from(r"C:\b.txt")]
            ]
        );
    }

    /// Without an explicit specification, `"together"` behaves the same as `"separate"`.
    ///
    /// The `edit` verb (`ShellExecuteW`) accepts only one file per call, so there is nothing to
    /// hand items over to together. **The setting is kept as it is** (only the launch decision
    /// folds it), so if the editor is specified again, `"together"` takes effect as it is.
    #[test]
    fn together_falls_back_to_one_launch_per_file_without_an_explicit_editor() {
        let mut state = local_state();
        set_editor(&mut state, None, Some("together"), None);
        check_items(&mut state, vec![file_item("a.txt"), file_item("b.txt")]);

        assert_eq!(
            launches(&mut state),
            vec![
                vec![PathBuf::from(r"C:\a.txt")],
                vec![PathBuf::from(r"C:\b.txt")]
            ]
        );
    }

    /// When there is an explicit specification, it does not go to the `edit` verb (= the FS's
    /// `edit` is not called).
    ///
    /// `launches` folds both routes into the same shape, so **which one was taken** is checked
    /// separately here. Looking only at the folded shape, even an implementation that ignores the
    /// explicit specification and opens by the association as before would be green.
    #[test]
    fn an_explicit_editor_bypasses_the_edit_verb() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, file_item("a.txt"));

        match FileExecuteController::edit_action(&mut state, 0) {
            EditAction::Launch(plan) => assert!(
                matches!(plan.method, EditLaunch::Editor { .. }),
                "with an explicit specification the editor should be launched, not the edit verb"
            ),
            other => panic!("it should launch: {:?}", refusal_of(other)),
        }
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Edit(_))),
            "the FS is not called at the decision stage: {:?}",
            pane_fs.get_calls()
        );
    }

    /// Drops an `EditAction` to a refusal reason (for the test's `panic!` wording).
    fn refusal_of(action: EditAction) -> Option<EditBlocked> {
        match action {
            EditAction::Warn(reason) => Some(reason),
            _ => None,
        }
    }

    /// If folders are mixed into a multiple selection, only the folders are dropped and the rest
    /// are opened.
    ///
    /// Selecting the whole view and then pressing `E` is an ordinary use, and opening not a
    /// single item there is far from the intent. Unlike the Recycle Bin or non-local items, the
    /// mere presence of folders is **not the user's mistake**.
    #[test]
    fn folders_are_dropped_from_a_multi_selection_instead_of_blocking_it() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("together"), None);
        check_items(
            &mut state,
            vec![file_item("a.txt"), dir_item("sub"), file_item("b.txt")],
        );

        assert_eq!(
            launches(&mut state),
            vec![vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")]]
        );
    }

    /// If only folders are selected, it returns the same "only files" as for a single item.
    #[test]
    fn a_selection_of_only_folders_warns_that_edit_takes_files() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("together"), None);
        check_items(&mut state, vec![dir_item("sub"), dir_item("other")]);

        assert_eq!(refusal(&mut state), Some(EditBlocked::IsDirectory));
    }

    /// If even one row that cannot be opened is mixed in, **not a single item is launched**.
    ///
    /// Opening partially becomes "I pressed it and only some opened", and there is no means to
    /// return which ones did not open (a toast is one, and cannot carry N reasons). If everything
    /// is stopped, the reason is settled as one. A Recycle Bin row is mixed in here because
    /// **if passed through, a deleted file actually opens**, which makes it the only condition
    /// where a miss becomes real harm as it is (#1672).
    #[test]
    fn one_blocked_row_stops_the_whole_multi_selection() {
        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("together"), None);
        check_items(
            &mut state,
            vec![file_item("a.txt"), recycle_bin_item(), file_item("b.txt")],
        );

        assert_eq!(refusal(&mut state), Some(EditBlocked::InRecycleBin));
    }

    /// An explicitly specified editor looks as far as "is it a local real-entity FS" (#1490).
    ///
    /// The `edit` verb is **executed by the FS itself**, so `as_shell_actionable()` is enough,
    /// but this one hands the OS path directly to an external process, so it must not let through
    /// things like shell namespace items that "can be handed to the shell but are not necessarily
    /// file system paths".
    ///
    /// It has been confirmed that it **actually fails under a mutation that reverts the
    /// predicate** to `as_shell_actionable().is_none()` (= the `edit` verb side's decision) —
    /// the pane's FS is `shell_actionable`, so the weaker predicate lets it through.
    #[test]
    fn an_explicit_editor_requires_a_local_physical_filesystem() {
        // The pane has shell capability, but it is a different thing from the app's local FS
        // (= equivalent to a shell namespace).
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let app_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = app_fs;
        set_editor(&mut state, Some("code.exe"), None, None);
        focus_item(&mut state, file_item("a.txt"));

        assert_eq!(refusal(&mut state), Some(EditBlocked::NotShellActionable));
    }

    /// The count gate fires at "the target count is **at least** this count" (#1490 / #1371).
    ///
    /// It also checks that it does not fire one below the boundary. Even if `>=` were mistaken
    /// for `>`, the difference shows only exactly at the threshold.
    #[test]
    fn the_confirmation_fires_at_the_threshold_not_above_it() {
        // (description, threshold, target count, whether it confirms)
        let cases: [(&str, Option<i64>, usize, bool); 5] = [
            ("fires exactly at the threshold", Some(3), 3, true),
            ("fires above the threshold too", Some(3), 4, true),
            ("does not fire one below the threshold", Some(3), 2, false),
            ("0 does not confirm", Some(0), 50, false),
            ("does not fire below the default (10)", None, 9, false),
        ];

        for (desc, threshold, count, expected) in cases {
            let mut state = local_state();
            set_editor(&mut state, Some("code.exe"), Some("separate"), threshold);
            check_items(
                &mut state,
                (0..count)
                    .map(|i| file_item(&format!("f{i}.txt")))
                    .collect(),
            );

            let needs = match FileExecuteController::edit_action(&mut state, 0) {
                EditAction::Launch(plan) => {
                    assert_eq!(plan.target_count(), count, "{desc}: target count");
                    plan.needs_confirm()
                }
                other => panic!("{desc}: it should launch: {:?}", refusal_of(other)),
            };
            assert_eq!(needs, expected, "{desc}");
        }
    }

    /// If "No" is chosen at the confirmation, **not a single item is opened** (#1490 / #1371).
    ///
    /// The route is checked on the `edit` verb side — the mock FS records the calls, so "did it
    /// launch" can be observed without actually starting a process. Whether it stopped for
    /// another reason after passing the gate is cross-checked with the count on the "Yes" side.
    #[test]
    fn declining_the_confirmation_launches_nothing() {
        for (answer, expected) in [(false, 0), (true, 3)] {
            let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
            let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
            set_editor(&mut state, None, Some("separate"), Some(3));
            check_items(
                &mut state,
                vec![file_item("a.txt"), file_item("b.txt"), file_item("c.txt")],
            );
            dialog.confirm_results.lock().unwrap().push_back(answer);

            with_modal_pump(&mut state, |s, w| {
                FileExecuteController::handle_edit_file(s, 0, w)
            });

            let edits = pane_fs
                .get_calls()
                .iter()
                .filter(|c| matches!(c, CallLog::Edit(_)))
                .count();
            assert_eq!(
                edits, expected,
                "launch count when the answer to the confirmation is {answer}"
            );
        }
    }

    /// A list that exceeds the length limit of `CreateProcessW` is refused with a dedicated
    /// reason **without attempting a launch** (PR #1902 review P2).
    ///
    /// The way it broke, confirmed on a real machine, was "no item opens, and the toast says
    /// 'Could not open with an external app (pwsh.exe …' — a guidance that reads as **the
    /// registered editor is bad**". The user has no way to tell that the length is the cause.
    ///
    /// **The control is "the same count with short paths".** Even seeing that it passes with a
    /// reduced count, one cannot tell whether the cause of the failure was the count or the
    /// length — on the real machine too, it was only with this control that the length was
    /// first established.
    #[test]
    fn a_command_line_over_the_limit_is_refused_before_launching() {
        use crate::infrastructure::external_app_launch::MAX_COMMAND_LINE;

        let command = "code.exe";
        // Make each one about 1/4 of the limit, so that 4 of them surely exceed it.
        let long = "x".repeat(MAX_COMMAND_LINE / 4);
        let long_items: Vec<_> = (0..4)
            .map(|i| {
                crate::domain::FileItem::new(
                    format!("{i}{long}.txt"),
                    PathBuf::from(format!(r"C:\{i}{long}.txt")),
                    crate::domain::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();

        let mut state = local_state();
        set_editor(&mut state, Some(command), Some("together"), None);
        check_items(&mut state, long_items.clone());
        assert_eq!(refusal(&mut state), Some(EditBlocked::CommandLineTooLong));

        // Control: with the same count and the same operation, it passes if only the paths are
        // short.
        let mut state = local_state();
        set_editor(&mut state, Some(command), Some("together"), None);
        check_items(
            &mut state,
            vec![
                file_item("a.txt"),
                file_item("b.txt"),
                file_item("c.txt"),
                file_item("d.txt"),
            ],
        );
        assert_eq!(
            launches(&mut state).len(),
            1,
            "if short, it opens in one launch"
        );
    }

    /// The length check applies **per launch**, so with `"separate"` the same list passes (PR
    /// #1902 review P2).
    ///
    /// An implementation that looks at the total would refuse even a list that fits if opened one
    /// item at a time. This is the basis on which the advice to the user ("reduce the selection",
    /// "open one at a time") holds.
    #[test]
    fn the_limit_applies_per_launch_not_to_the_whole_selection() {
        use crate::infrastructure::external_app_launch::MAX_COMMAND_LINE;

        let long = "x".repeat(MAX_COMMAND_LINE / 4);
        let items: Vec<_> = (0..4)
            .map(|i| {
                crate::domain::FileItem::new(
                    format!("{i}{long}.txt"),
                    PathBuf::from(format!(r"C:\{i}{long}.txt")),
                    crate::domain::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();

        let mut state = local_state();
        set_editor(&mut state, Some("code.exe"), Some("separate"), None);
        check_items(&mut state, items);

        assert_eq!(
            launches(&mut state).len(),
            4,
            "one item at a time fits in one launch, so it opens"
        );
    }

    /// Even if one item fails, the rest are opened, and only one notification is shown (#1490).
    ///
    /// The decision to give up is not ours — what the user asked for is "open this list". On the
    /// other hand, stacking N toasts would fill the screen and make the first reason unreadable.
    #[test]
    fn a_failure_partway_through_does_not_stop_the_rest() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        pane_fs.set_error(PathBuf::from(r"C:\a.txt"), "no association".to_string());
        set_editor(&mut state, None, Some("separate"), Some(0));
        check_items(
            &mut state,
            vec![file_item("a.txt"), file_item("b.txt"), file_item("c.txt")],
        );

        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::handle_edit_file(s, 0, w)
        });

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Edit(PathBuf::from(r"C:\c.txt"))),
            "the rest should be opened even if the first fails: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "the notification should be combined into one"
        );
    }

    // ===== Dispatch of the application to open with for `X` / Enter (#1358, `[[open_rules]]`)
    // =====

    /// An `AppConfig` with `[[open_rules]]` replaced.
    fn open_rules_config(rules: &[(&str, &str)]) -> crate::domain::config::AppConfig {
        crate::domain::config::AppConfig {
            open_rules: (!rules.is_empty()).then(|| {
                rules
                    .iter()
                    .map(
                        |(patterns, command)| crate::domain::config::LaunchRuleConfig {
                            patterns: Some((*patterns).to_string()),
                            command: Some((*command).to_string()),
                            commands: None,
                        },
                    )
                    .collect()
            }),
            ..Default::default()
        }
    }

    /// With a setting that has no dispatch, nothing changes (it falls to exactly the same route as
    /// before #1358).
    #[test]
    fn without_open_rules_everything_falls_through() {
        let config = open_rules_config(&[]);

        assert_eq!(
            FileExecuteController::open_rule_action(&config, true, Path::new(r"C:\a.txt"), "a.txt"),
            OpenRuleAction::Fallthrough
        );
    }

    /// It launches with the prefix of the matching row. A name that does not match falls to the
    /// association.
    #[test]
    fn a_matching_open_rule_decides_the_command() {
        let config = open_rules_config(&[("*.md", "md.exe"), ("*.log;*.txt", "tail.exe")]);

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::Launch("md.exe".to_string())
        );
        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\app.log"),
                "app.log"
            ),
            OpenRuleAction::Launch("tail.exe".to_string())
        );
        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\photo.png"),
                "photo.png"
            ),
            OpenRuleAction::Fallthrough,
            "if nothing matches it falls to the Windows association"
        );
    }

    /// An item that cannot be handed to an external process (cloud / archive / pseudo FS /
    /// Recycle Bin) **does not look up the dispatch**.
    ///
    /// If it did, an unlaunchable combination would arise: the pattern hits but the path cannot
    /// be handed over. By dropping it here, such an item stays on the same route as before #1358
    /// (Office URI / browser / "Could not determine a URL to open this file with.").
    #[test]
    fn an_item_that_cannot_be_passed_to_a_process_never_consults_the_open_rules() {
        let config = open_rules_config(&[("*.md", "md.exe")]);

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                false,
                Path::new("gdrive://abc123"),
                "readme.md"
            ),
            OpenRuleAction::Fallthrough
        );
    }

    /// If the assembled command line exceeds the limit, the reason is reported **without falling
    /// to the association**.
    ///
    /// Falling would become "I wrote a dispatch but it opened with the default application", and
    /// be indistinguishable from the settings not taking effect (the same convention as #1490 /
    /// #1384).
    #[test]
    fn an_open_rule_over_the_command_line_limit_warns_instead_of_falling_through() {
        let long = "x".repeat(crate::infrastructure::external_app_launch::MAX_COMMAND_LINE);
        let config = open_rules_config(&[("*.md", &long)]);

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::TooLong
        );
    }

    /// When it matches, **the shell association execution is not called**.
    ///
    /// Looking only at the decision as a table, it would stay green even if the wiring were
    /// forgotten (or a branch that does not go through the decision remained). What this looks at
    /// is that the decision is interposed in the route of `open_file_item`.
    #[test]
    fn a_matching_open_rule_replaces_the_shell_association() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, _dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        // Point to an executable that does not exist (the launch fails and falls to a
        // notification, but the claim here is that it is **not handed to the shell**, so that is
        // fine).
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md",
                "nextfiler-test-no-such-app.exe",
            )]))));

        let path = PathBuf::from(r"C:\readme.md");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "readme.md", w)
        });

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "when the dispatch takes effect the shell association is not called: {:?}",
            pane_fs.get_calls()
        );
    }

    /// If nothing matches, it opens with the shell association as before.
    #[test]
    fn an_unmatched_name_still_goes_to_the_shell() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let (mut state, _dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        state.services.config_repository =
            Some(Arc::new(FixedConfigStore(open_rules_config(&[(
                "*.md", "md.exe",
            )]))));

        let path = PathBuf::from(r"C:\photo.png");
        with_modal_pump(&mut state, |s, w| {
            FileExecuteController::open_file_item(s, 0, &path, "photo.png", w)
        });

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(path)),
            "a name that does not match should fall to the association: {:?}",
            pane_fs.get_calls()
        );
    }

    /// If it hits a row that has two or more entries written in one row, it does not launch but
    /// **lets the user choose** (#1919).
    ///
    /// The order is the registration order as it is (`command` first, `commands` after it), and
    /// this becomes the menu order. If this is swapped, what the user wrote thinking of it as the
    /// "first one" appears second.
    #[test]
    fn an_open_rule_with_several_commands_asks_which_one_to_use() {
        let config = crate::domain::config::AppConfig {
            open_rules: Some(vec![crate::domain::config::LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
            }]),
            ..Default::default()
        };

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::Choose(vec![
                "md.exe".to_string(),
                "code.exe".to_string(),
                "notepad.exe".to_string(),
            ])
        );
    }

    /// When there are two or more candidates, **the choice menu is shown first even if a length
    /// is exceeded** (#1919).
    ///
    /// The length gives a different result per candidate, so deciding before listing them would
    /// refuse the remaining candidates as well on the ground that "one is long". The decision is
    /// after the choice (`open_with_menu`).
    #[test]
    fn an_overlong_candidate_does_not_stop_the_menu_from_appearing() {
        let long = "x".repeat(crate::infrastructure::external_app_launch::MAX_COMMAND_LINE);
        let config = crate::domain::config::AppConfig {
            open_rules: Some(vec![crate::domain::config::LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some(long.clone()),
                commands: Some(vec!["code.exe".to_string()]),
            }]),
            ..Default::default()
        };

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                true,
                Path::new(r"C:\readme.md"),
                "readme.md"
            ),
            OpenRuleAction::Choose(vec![long, "code.exe".to_string()])
        );
    }

    /// For an item that cannot be handed to an external process, **the menu is not shown** even
    /// for a row with several candidates (#1919).
    ///
    /// The condition under which the dispatch is not looked up does not depend on the number of
    /// candidates. If this leaks, a dead end arises: for a file on the cloud, choices appear but
    /// nothing chosen can be launched.
    #[test]
    fn an_unpassable_item_never_opens_the_choice_menu() {
        let config = crate::domain::config::AppConfig {
            open_rules: Some(vec![crate::domain::config::LaunchRuleConfig {
                patterns: Some("*.md".to_string()),
                command: Some("md.exe".to_string()),
                commands: Some(vec!["code.exe".to_string()]),
            }]),
            ..Default::default()
        };

        assert_eq!(
            FileExecuteController::open_rule_action(
                &config,
                false,
                Path::new("gdrive://abc123"),
                "readme.md"
            ),
            OpenRuleAction::Fallthrough
        );
    }
}
