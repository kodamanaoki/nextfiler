//! The command body of Compare with Diff Tool (#1382, `IDM_TOOLS_EXTERNAL_DIFF`).
//!
//! The decision of "what to do" ([`DiffController::plan`]) is separated from the execution
//! ([`DiffController::run`]). The decision starts no process and has no side effects, so it can be
//! examined directly in unit tests (the same shape as `viewer_action`).
//!
//! # Order
//!
//! Resolve the settings → choose the targets → resolve the FS of the rows → launch. As with `V`,
//! **"not configured" is reported first** (even when the targets are in place, if the next action
//! to take is opening the settings, the guidance comes first).
//!
//! # Left and right
//!
//! Left = pane index 0 (the left on screen). If the active pane is the right pane, the item of
//! the opposite pane comes to the left (the choosing is owned by [`select_pair`]).
//!
//! # Local and remote
//!
//! Only an OS path can be handed to an external process. Each item gets (FS, path) from
//! [`FileExecuteController::open_target`] (the merge point that also pulls the rows of a
//! cross-source aggregated list back to their real FS), and [`is_same_shell_backend`] tells
//! whether it is a local real entity. If it is not local, it is [`DiffSide::Remote`].

use super::{FileExecuteController, NavigationController, WindowState};
use super::{FileOperationController, OpLabel};
use crate::application::job_manager::DiffFetchTarget;
use crate::domain::FileSystem;
use crate::domain::diff_target::{DiffPairError, PaneSelection, Picked, select_pair_with_origin};
use crate::domain::file_system::{FileItem, FileType, is_same_shell_backend};
use crate::infrastructure::diff_temp::{self, DiffSlot};
use crate::infrastructure::diff_tool;
use crate::presentation::components::toast_notification::ToastOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// One side of a comparison. A local real entity is a path that can be passed as it is; otherwise
/// it is an item that needs fetching.
pub(crate) enum DiffSide {
    Local(PathBuf),
    /// Fetch it into a temporary file and then pass it ([`DiffController::request_remote`]).
    Remote {
        fs: Arc<dyn FileSystem>,
        /// The path in the form `fs` accepts (the return value of `open_target`).
        path: PathBuf,
        /// The display name used as the basis of the temporary file name.
        name: String,
        /// The size the file list holds (the total for the fetch progress).
        size: u64,
        is_dir: bool,
    },
}

impl DiffSide {
    fn is_dir(&self) -> bool {
        matches!(self, Self::Remote { is_dir: true, .. })
    }
}

/// The reasons for refusing without launching. Each reason gets its own toast (where to go to fix
/// it differs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffBlocked {
    NotConfigured,
    TooManyMarked,
    OtherTooManyMarked,
    NeedsTwo,
    KindMismatch,
    /// Folder comparison is only between locals (only files can be fetched and passed).
    RemoteFolder,
    TooLong,
    /// An item in the Recycle Bin (#1672). Refused for the same reason and with the same wording
    /// as `E` / `X`.
    InRecycleBin,
    /// The source FS could not be resolved from a row of a cross-source aggregated list (signed
    /// out, etc.). Handled the same as `E`.
    Unresolvable,
    /// An item of the shell namespace (libraries, etc.). It does not necessarily have an OS path,
    /// and `open_read` is not implemented either, so sending it to the fetch ends in a read error
    /// whose cause is unclear.
    NotFetchable,
}

impl From<DiffPairError> for DiffBlocked {
    fn from(error: DiffPairError) -> Self {
        match error {
            DiffPairError::TooManyMarked => Self::TooManyMarked,
            DiffPairError::OtherTooManyMarked => Self::OtherTooManyMarked,
            DiffPairError::NeedsTwo => Self::NeedsTwo,
            DiffPairError::KindMismatch => Self::KindMismatch,
        }
    }
}

/// The result of [`DiffController::plan`].
pub(crate) enum DiffPlan {
    Warn(DiffBlocked),
    /// Both are local real entities. Passed to the diff tool as they are.
    Local {
        command: String,
        left: PathBuf,
        right: PathBuf,
    },
    /// One of them is a remote file.
    Remote {
        command: String,
        left: DiffSide,
        right: DiffSide,
    },
}

/// The note kept while waiting for the fetch job to complete (`pending_diff_fetch`). The
/// completion notification does not carry the material needed for launching, so it is left here at
/// submission.
pub struct PendingDiffFetch {
    command: String,
    left: PathBuf,
    right: PathBuf,
    /// The temporary directory of this session (removed on failure or cancellation).
    session: PathBuf,
}

pub struct DiffController;

impl DiffController {
    /// The body of `IDM_TOOLS_EXTERNAL_DIFF`.
    ///
    /// `window` is needed to show a launch failure in the same form as other external launches
    /// ([`FileExecuteController::notify_error`]).
    pub fn run(state: &mut WindowState, window: HWND) {
        match Self::plan(state, diff_tool::detect_winmerge) {
            // The Recycle Bin and unresolvable rows get the same notification as `E` / `X` (so we
            // do not create a state where a different operation on the same item says something
            // different).
            DiffPlan::Warn(DiffBlocked::InRecycleBin) => FileExecuteController::notify_error(
                window,
                &crate::domain::error::AppError::RecycleBinItemNotOpenable,
            ),
            DiffPlan::Warn(DiffBlocked::Unresolvable) => FileExecuteController::notify_error(
                window,
                &crate::domain::error::AppError::ExternalOpenUnavailable,
            ),
            DiffPlan::Warn(reason) => Self::show_warning(state, Self::message(reason)),
            DiffPlan::Local {
                command,
                left,
                right,
            } => {
                // `launch` finishes the failure notification. Between locals there is nothing to
                // clean up.
                Self::launch(window, &command, &left, &right);
            }
            DiffPlan::Remote {
                command,
                left,
                right,
            } => Self::request_remote(state, command, left, right),
        }
    }

    /// The body of the decision. It starts no process and only returns what should be done.
    /// `detect` is the WinMerge detection (replaced in tests).
    pub(crate) fn plan(
        state: &mut WindowState,
        detect: impl FnOnce() -> Option<PathBuf>,
    ) -> DiffPlan {
        // Read the settings once (`ConfigRepository::load` has no cache).
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let Some(command) = diff_tool::resolve_diff_command(config.diff_command(), detect) else {
            return DiffPlan::Warn(DiffBlocked::NotConfigured);
        };

        let active = state.ui.pane_manager.active_pane_index();
        let other = (state.ui.pane_manager.panes.len() > 1).then(|| usize::from(active == 0));
        let active_sel = Self::pane_selection(state, active);
        let other_sel = other.map(|index| Self::pane_selection(state, index));

        let (left, right) =
            match select_pair_with_origin(&active_sel, other_sel.as_ref(), active == 0) {
                Ok(pair) => pair,
                Err(error) => return DiffPlan::Warn(error.into()),
            };
        // Each item is resolved by **its source pane** (the FS can differ between left and right).
        // The choosing returns the source — re-deriving it from the rule here would, when the rule
        // changes, resolve a cloud item with the local pane. If there is an item that came from the
        // opposite side, `other` is always `Some`.
        let pane_of = |picked: &Picked<FileItem>| {
            if picked.from_active {
                active
            } else {
                other.unwrap_or(active)
            }
        };
        let (left_pane, right_pane) = (pane_of(&left), pane_of(&right));

        // Items in the Recycle Bin are not opened (#1672). The row's path is an existing local
        // path, so unless this is blocked a deleted file would open in the diff tool. The same
        // predicate as `E` / `X`.
        if [&left.item, &right.item]
            .iter()
            .any(|item| crate::domain::virtual_path::is_recycle_bin_internal_path(&item.path))
        {
            return DiffPlan::Warn(DiffBlocked::InRecycleBin);
        }

        let left_side = match Self::resolve_side(state, left_pane, &left.item) {
            Ok(side) => side,
            Err(reason) => return DiffPlan::Warn(reason),
        };
        let right_side = match Self::resolve_side(state, right_pane, &right.item) {
            Ok(side) => side,
            Err(reason) => return DiffPlan::Warn(reason),
        };

        match (left_side, right_side) {
            (DiffSide::Local(left), DiffSide::Local(right)) => {
                if !diff_tool::fits(&command, &left, &right) {
                    return DiffPlan::Warn(DiffBlocked::TooLong);
                }
                DiffPlan::Local {
                    command,
                    left,
                    right,
                }
            }
            (left, right) => {
                if left.is_dir() || right.is_dir() {
                    return DiffPlan::Warn(DiffBlocked::RemoteFolder);
                }
                DiffPlan::Remote {
                    command,
                    left,
                    right,
                }
            }
        }
    }

    /// The selection state of one pane. The cursor's `..` is excluded ([`select_pair`] does not
    /// know `..`).
    fn pane_selection(state: &WindowState, pane_index: usize) -> PaneSelection<FileItem> {
        PaneSelection {
            marked: state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .map(|pane| pane.get_marked_file_items())
                .unwrap_or_default(),
            cursor: NavigationController::get_focused_item(state, pane_index)
                .filter(|item| item.file_type != FileType::ParentDir),
        }
    }

    /// Resolves a row into one side of the comparison.
    ///
    /// - An FS that is a local real entity → pass it as it is.
    /// - The OS shell namespace (an FS that has `as_shell_actionable`, distinct from a local real
    ///   entity) → refuse. It does not implement the `open_read` used for fetching.
    /// - Anything else (cloud, connection, archive) → fetch and pass.
    /// - The FS could not be looked up (the log is written by `open_target`) → refuse.
    fn resolve_side(
        state: &mut WindowState,
        pane_index: usize,
        item: &FileItem,
    ) -> Result<DiffSide, DiffBlocked> {
        let (fs, path) = FileExecuteController::open_target(state, pane_index, &item.path)
            .ok_or(DiffBlocked::Unresolvable)?;
        if is_same_shell_backend(fs.as_ref(), state.services.file_system.as_ref()) {
            Ok(DiffSide::Local(path))
        } else if fs.as_shell_actionable().is_some() {
            Err(DiffBlocked::NotFetchable)
        } else {
            Ok(DiffSide::Remote {
                fs,
                path,
                name: item.name.clone(),
                size: item.size,
                is_dir: item.is_dir(),
            })
        }
    }

    /// Launches the diff tool (the only launch point between locals). The length check is already
    /// done by [`plan`](Self::plan). True if it could be launched. A failure is notified here.
    fn launch(window: HWND, command: &str, left: &Path, right: &Path) -> bool {
        match diff_tool::launch_diff(command, left, right) {
            Ok(()) => true,
            Err(error) => {
                FileExecuteController::notify_error(window, &error);
                false
            }
        }
    }

    /// A comparison that includes a remote side. Submits a job that fetches the remote side into a
    /// temporary file, and on the completion notification (`op_type = FETCH_FOR_DIFF`)
    /// [`on_fetch_complete`](Self::on_fetch_complete) launches.
    ///
    /// The location is a new session for each comparison ([`diff_temp`]). A local real-entity side
    /// is passed as it is and not fetched. The length of the command line is measured once the
    /// temporary paths are decided — refusing with "too long" after fetching would waste the time
    /// the user waited.
    fn request_remote(state: &mut WindowState, command: String, left: DiffSide, right: DiffSide) {
        // Cleaning old sessions only at startup is not enough. In resident operation (#1441) the
        // process remains even after the window is closed, and the "next startup" does not come for
        // days. It is cleaned at every fetch too (only what is older than 24 hours is deleted, so
        // the session about to be created and the comparisons that are open are untouched).
        std::thread::spawn(|| {
            diff_temp::sweep_stale(
                &diff_temp::root(),
                std::time::SystemTime::now(),
                diff_temp::STALE_AFTER,
            );
        });
        let session = diff_temp::new_session_dir(&diff_temp::root());
        let mut targets = Vec::new();
        let left = Self::local_path_for(left, &session, DiffSlot::Left, &mut targets);
        let right = Self::local_path_for(right, &session, DiffSlot::Right, &mut targets);
        if !diff_tool::fits(&command, &left, &right) {
            Self::show_warning(state, Self::message(DiffBlocked::TooLong));
            return;
        }

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-fetch-for-diff"
        )));
        // To tie the wait information to the numbered JobId, carry what was submitted out of the
        // closure (the same as file verification). No Undo context is registered (the displayed
        // entity is not changed in any way).
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_diff_fetch(targets);
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_diff_fetch.insert(
                id,
                PendingDiffFetch {
                    command,
                    left,
                    right,
                    session,
                },
            );
        }
    }

    /// Turns one side into the path passed to the diff tool. If it is remote, it is added to the
    /// fetch targets and the temporary path is returned.
    fn local_path_for(
        side: DiffSide,
        session: &Path,
        slot: DiffSlot,
        targets: &mut Vec<DiffFetchTarget>,
    ) -> PathBuf {
        match side {
            DiffSide::Local(path) => path,
            DiffSide::Remote {
                fs,
                path,
                name,
                size,
                ..
            } => {
                let dest = diff_temp::slot_path(session, slot, &name);
                targets.push(DiffFetchTarget {
                    fs,
                    path,
                    name,
                    size,
                    dest: dest.clone(),
                    digest: None,
                });
                dest
            }
        }
    }

    /// The completion of the fetch job. On success it launches the diff tool; otherwise (failure
    /// or cancellation) it deletes the temporary directory (it was not handed to the diff tool, so
    /// there is no reason to keep it).
    ///
    /// The caller (`FileOperationController`) calls it after closing the progress dialog. The
    /// failure notification is already done by the generic route, so it is not issued here.
    pub fn on_fetch_complete(
        window: HWND,
        pending: PendingDiffFetch,
        result: &Result<(), crate::domain::error::AppError>,
    ) {
        // Also delete it when the launch failed (a mistake in `[diff] command`, etc.), since it was
        // not handed to the diff tool.
        let launched =
            result.is_ok() && Self::launch(window, &pending.command, &pending.left, &pending.right);
        if !launched
            && let Err(e) = diff_temp::remove_session(&pending.session)
            && pending.session.exists()
        {
            log::warn!(
                "cannot delete the diff tool's temporary directory (the cleanup after 24 hours will): {:?}: {e}",
                pending.session
            );
        }
    }

    fn message(reason: DiffBlocked) -> String {
        match reason {
            DiffBlocked::NotConfigured => crate::fl!("toast-diff-not-configured"),
            DiffBlocked::TooManyMarked => crate::fl!("toast-diff-too-many"),
            DiffBlocked::OtherTooManyMarked => crate::fl!("toast-diff-other-too-many"),
            DiffBlocked::NeedsTwo => crate::fl!("toast-diff-needs-two"),
            DiffBlocked::KindMismatch => crate::fl!("toast-diff-kind-mismatch"),
            DiffBlocked::RemoteFolder => crate::fl!("toast-diff-remote-folder"),
            DiffBlocked::TooLong => crate::fl!("toast-diff-too-long"),
            DiffBlocked::NotFetchable => crate::fl!("toast-diff-not-fetchable"),
            // `run` dispatches these to the error notification, so they never get here (even if
            // they did, a wording that works as guidance is returned).
            DiffBlocked::InRecycleBin | DiffBlocked::Unresolvable => {
                crate::fl!("toast-diff-not-fetchable")
            }
        }
    }

    /// Shows a warning toast (does nothing on a headless route with no toast manager).
    fn show_warning(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_with_fs, mk_item, push_second_pane,
    };
    use crate::tests::mocks::{MockFileSystem, MockListView};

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

    fn state_with_cursor(command: Option<&str>) -> WindowState {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = create_test_state_with_fs(fs);
        let config = crate::domain::config::AppConfig {
            diff: command.map(|c| crate::domain::config::DiffConfig {
                command: Some(c.to_string()),
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        let mock = MockListView::new();
        mock.model_items.lock().unwrap().push(mk_item("a.txt"));
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        state
    }

    /// In single-pane display one cursor item alone cannot be compared. It refuses with "pick two
    /// items" without launching.
    #[test]
    fn single_pane_with_one_cursor_item_needs_two() {
        let mut state = state_with_cursor(Some(r#""C:\tools\diff.exe""#));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert!(matches!(
            DiffController::plan(&mut state, || None),
            DiffPlan::Warn(DiffBlocked::NeedsTwo)
        ));
    }

    /// If it is not configured and WinMerge is not found either, the guidance to the settings comes
    /// before any excess or shortage of targets (the same "not configured first" as `V`).
    #[test]
    fn not_configured_is_reported_before_the_selection() {
        let mut state = state_with_cursor(None);
        assert!(matches!(
            DiffController::plan(&mut state, || None),
            DiffPlan::Warn(DiffBlocked::NotConfigured)
        ));
    }

    /// Even when not configured, if WinMerge can be detected it proceeds to the choosing instead
    /// of the guidance to the settings.
    #[test]
    fn detected_winmerge_stands_in_for_the_setting() {
        let mut state = state_with_cursor(None);
        assert!(matches!(
            DiffController::plan(&mut state, || Some(PathBuf::from(
                r"C:\WinMerge\WinMergeU.exe"
            ))),
            DiffPlan::Warn(DiffBlocked::NeedsTwo)
        ));
    }

    /// When the fetch ends in failure or cancellation, the temporary directory is deleted (it was
    /// not handed to the diff tool).
    #[test]
    fn failed_fetch_removes_the_session() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("session");
        let file = diff_temp::slot_path(&session, DiffSlot::Left, "a.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        diff_temp::mark_read_only(&file).unwrap();

        DiffController::on_fetch_complete(
            HWND::default(),
            PendingDiffFetch {
                command: "unused".to_string(),
                left: file.clone(),
                right: file.clone(),
                session: session.clone(),
            },
            &Err(crate::domain::error::AppError::OperationCancelled),
        );
        assert!(
            !session.exists(),
            "the temporary directory of the canceled fetch remains"
        );
    }

    // ---- Two panes (#1382 re-review finding: pin down the two-pane route of `plan`) ----

    fn file(name: &str) -> FileItem {
        mk_item(name)
    }

    fn folder(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// Sets a file list that has only a cursor (0 marks) into the pane.
    fn put_cursor(state: &mut WindowState, pane_index: usize, item: FileItem) {
        let mock = MockListView::new();
        mock.model_items.lock().unwrap().push(item);
        *mock.item_count.lock().unwrap() = 1;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .list_view = Some(Box::new(mock));
    }

    /// Replaces the FS of the pane's current location (a state where a non-local location is
    /// open).
    fn open_fs(state: &mut WindowState, pane_index: usize, fs: Arc<dyn FileSystem>) {
        use crate::application::navigator::{NavCommit, NavKind};
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: crate::domain::virtual_path::VirtualPath::from_physical(
                    std::path::PathBuf::from("C:\\"),
                ),
                fs,
                kind: NavKind::Push,
                target_name: None,
            });
    }

    /// Two panes with a cursor item on each of the left and right. Both panes have a local
    /// real-entity FS, and the active one is the right.
    fn dual(left: FileItem, right: FileItem) -> WindowState {
        let mut state = state_with_cursor(Some(r#""C:\tools\diff.exe""#));
        push_second_pane(&mut state);
        put_cursor(&mut state, 0, left);
        put_cursor(&mut state, 1, right);
        state.ui.pane_manager.set_active_pane_index(1);
        state
    }

    fn plan(state: &mut WindowState) -> DiffPlan {
        DiffController::plan(state, || None)
    }

    #[test]
    fn local_pair_in_two_panes_is_planned_as_local_left_pane_first() {
        let mut state = dual(file("a.txt"), file("b.txt"));
        let DiffPlan::Local { left, right, .. } = plan(&mut state) else {
            panic!("locals should be passed as they are");
        };
        assert_eq!(left, std::path::PathBuf::from("C:\\a.txt"));
        assert_eq!(right, std::path::PathBuf::from("C:\\b.txt"));
    }

    /// When the active pane is the right, the left item is resolved with **the left pane's FS**.
    /// If they are mixed up, a cloud item is passed as a local one (or the reverse).
    #[test]
    fn right_active_resolves_the_left_item_on_the_left_pane_fs() {
        let mut state = dual(file("remote.txt"), file("b.txt"));
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_fs(&mut state, 0, remote.clone());

        let DiffPlan::Remote { left, right, .. } = plan(&mut state) else {
            panic!("a remote left should go to the fetch");
        };
        let DiffSide::Remote { fs, name, .. } = left else {
            panic!("the left should be resolved as the remote side");
        };
        assert_eq!(name, "remote.txt");
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&fs) as *const (),
                Arc::as_ptr(&remote) as *const ()
            ),
            "the left item must be resolved with the left pane's FS"
        );
        assert!(matches!(right, DiffSide::Local(ref p) if p == std::path::Path::new("C:\\b.txt")));
    }

    #[test]
    fn remote_folder_is_refused() {
        let mut state = dual(folder("dir"), folder("other"));
        open_fs(&mut state, 0, Arc::new(MockFileSystem::new(vec![])));
        assert!(matches!(
            plan(&mut state),
            DiffPlan::Warn(DiffBlocked::RemoteFolder)
        ));
    }

    /// An item in the Recycle Bin is refused beforehand so that a deleted file is not opened (the
    /// same as `E` / `X`, #1672).
    #[test]
    fn recycle_bin_item_is_refused() {
        let mut recycled = file("x.txt");
        recycled.path = std::path::PathBuf::from("C:\\$Recycle.Bin\\S-1-5-21\\$R1.txt");
        let mut state = dual(recycled, file("b.txt"));
        assert!(matches!(
            plan(&mut state),
            DiffPlan::Warn(DiffBlocked::InRecycleBin)
        ));
    }

    /// A shell namespace distinct from a local real entity is not sent to the fetch (there is no
    /// `open_read`, and after the progress it would end in a read error whose cause is unclear).
    #[test]
    fn shell_namespace_item_is_not_fetched() {
        let mut state = dual(file("lib.txt"), file("b.txt"));
        open_fs(
            &mut state,
            0,
            Arc::new(MockFileSystem::new(vec![]).shell_actionable()),
        );
        assert!(matches!(
            plan(&mut state),
            DiffPlan::Warn(DiffBlocked::NotFetchable)
        ));
    }
}
