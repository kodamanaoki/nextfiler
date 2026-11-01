//! The command body of the file list's CSV/TSV export (#1366).
//!
//! The flow:
//!
//! 1. [`start`](ListExportController::start) (the arm of `export-list`) — fixes the target as of
//!    the moment of the press and posts [`ModalDialogKind::ExportList`].
//! 2. [`open`](ListExportController::open) (the delivery target) — the options dialog → choosing
//!    the save destination.
//! 3. [`submit`](ListExportController::submit) — submits an `ExportListJob` (Concurrent lane).
//!    Both the scan and the writing are done in the background (if the write destination is a NAS
//!    it would stall the UI thread, so it goes to a job regardless of whether there is recursion).
//! 4. [`on_complete`](ListExportController::on_complete) — shows the count in a toast on the
//!    completion notification.
//!
//! The formatting of rows belongs to [`list_export`](crate::application::list_export), and the
//! scan and the writing belong to `ExportListJob`. This side is responsible only for "what to
//! take as the target" and "how to interpose the dialog".

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::job_manager::{ExportOutcome, ExportTarget, JobId};
use crate::application::list_export::ExportOptions;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::export_list_dialog::{ExportDialogRequest, Recursion};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The target fixed at the moment of the press (carried by [`ModalDialogKind::ExportList`]).
pub struct ExportRequest {
    /// The rows to write (in display order). A folder's `source` is the means of descending by
    /// recursion, and when it cannot descend it is `None` for every row (in that case
    /// `dialog.recursion` is the reason).
    pub targets: Vec<ExportTarget>,
    /// The details of the target shown in the dialog.
    pub dialog: ExportDialogRequest,
}

/// The receiver for the result of the running export job, and the write destination. On the
/// completion notification this entry is looked up and shown in a toast.
pub struct PendingExportList {
    pub outcome: Arc<Mutex<ExportOutcome>>,
    pub dest: PathBuf,
}

pub struct ListExportController;

impl ListExportController {
    /// The body of `IDM_TOOLS_EXPORT_LIST`. If there is not a single thing to write, it is not
    /// opened and the answer is a toast (the operation would just create an empty file; the same
    /// judgment as #1467).
    ///
    /// **The target is fixed here.** If it were counted again at the delivery target, a listing
    /// completion that came in between the post and the delivery could make it write **another
    /// list** (the same reason as #1467).
    pub(crate) fn start(state: &mut WindowState, window: HWND, pane_index: usize) {
        match Self::export_modal(state, pane_index) {
            Some(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            None => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::info(crate::fl!("toast-export-list-none")));
                }
            }
        }
    }

    /// Builds the material to post. `None` if there is nothing to write.
    ///
    /// The delivery target is opened only through `DialogService`, so it can be driven from the
    /// foothold, but how the target is decided (checked rows or all rows, dropping `..`) is closed
    /// in here, so the entrance test hits this. How the means of descent is decided belongs to
    /// [`build_targets`].
    pub(crate) fn export_modal(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Option<ModalDialogKind> {
        let pane = state.ui.pane_manager.panes.get_mut(pane_index)?;
        let (items, from_checked) = pane.active_tab().list_view.as_ref()?.export_targets();
        if items.is_empty() {
            return None;
        }
        let current = pane.get_current_path().clone();
        let mode = DescentMode::of(&current, pane.get_current_fs());
        let navigator = &mut pane.active_tab_mut().navigator;
        let (targets, recursion) =
            build_targets(items, mode, &current, |vpath| navigator.resolve_fs(vpath));
        let has_dirs = targets.iter().any(|t| t.item.is_dir());
        let dialog = ExportDialogRequest {
            item_count: targets.len(),
            from_checked,
            has_dirs,
            recursion,
        };
        Some(ModalDialogKind::ExportList {
            request: Box::new(ExportRequest { targets, dialog }),
        })
    }

    /// Shows the options dialog and the save-destination choice, and submits the job once
    /// confirmed (the delivery target of [`ModalDialogKind::ExportList`]).
    ///
    /// The borrow has 3 sections (the same shape as `popup_host`):
    /// 1. **Before opening** — take the font and the services **by value**.
    /// 2. **During the modal** — zero borrows (the two of the options dialog and
    ///    `IFileDialog::Show`).
    /// 3. **After closing** — re-take and submit.
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    pub unsafe fn open(window: HWND, request: ExportRequest) {
        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. During the modal: zero borrows of `WindowState` ---
        let chosen = dialog_service
            .show_export_list_dialog(window, &request.dialog, &ExportOptions::default(), h_font)
            .and_then(|options| {
                dialog_service
                    .choose_export_list_path(window, options.format)
                    .map(|dest| (options, dest))
            });

        // --- 3. After closing: re-take, then continue ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some((options, dest)) = chosen {
            Self::submit(state, request, options, dest);
        }
        LayoutController::restore_focus(state);
    }

    /// Submits the export job and notes the receiver looked up on completion.
    pub(crate) fn submit(
        state: &mut WindowState,
        request: ExportRequest,
        options: ExportOptions,
        dest: PathBuf,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
        let outcome_for_job = outcome.clone();
        let target_label = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-export-list")).with_target(target_label),
        );
        let dest_for_job = dest.clone();
        // No Undo context is registered (existing entities are not changed, and the written file
        // is an output the user chose).
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            Some(jm.request_export_list(
                request.targets,
                options,
                Arc::new(display_path),
                dest_for_job,
                outcome_for_job,
            ))
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_export_list
                .insert(id, PendingExportList { outcome, dest });
        }
        job_id
    }

    /// Reports the count on completion of the export job.
    ///
    /// It is shown only on success — a failure is covered by the error notification (the generic
    /// route), and a cancellation is expressed by the user's own intent. If there were folders
    /// that could not be read, it becomes a warning with that number attached (the written file
    /// is an **incomplete list** of only what could be read, and that must not be silently called
    /// a success).
    pub fn on_complete(
        state: &mut WindowState,
        pending: PendingExportList,
        result: &Result<(), AppError>,
    ) {
        if let Some(toast) = completion_toast(&pending, result)
            && let Some(manager) = &mut state.ui.toast_manager
        {
            manager.show(toast);
        }
    }
}

/// The completion notice (the judgment part of [`ListExportController::on_complete`]). `None` if
/// nothing is to be shown.
pub(crate) fn completion_toast(
    pending: &PendingExportList,
    result: &Result<(), AppError>,
) -> Option<ToastOptions> {
    if result.is_err() {
        return None;
    }
    let outcome = pending
        .outcome
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let file = pending
        .dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(if outcome.unreadable > 0 {
        ToastOptions::warning(crate::fl!(
            "toast-export-list-partial",
            count = outcome.rows,
            file = file,
            unreadable = outcome.unreadable
        ))
    } else {
        ToastOptions::info(crate::fl!(
            "toast-export-list-done",
            count = outcome.rows,
            file = file
        ))
    })
}

/// The string of the "Path" column. The same rule as copying a path to the clipboard
/// (`path_text`): a local item gets the real path, and an item inside an archive, in the cloud, or
/// on a connection file system gets the canonical URL / webUrl.
///
/// `location` is **that row's location** (built by the job;
/// [`DisplayPathFn`](crate::application::list_export::DisplayPathFn)). The item's `path` is a
/// path at the FS boundary, and for SFTP and the like the scheme has been dropped, so it is not
/// read here.
///
/// It is called from the job's thread (the rows below are built with it too). `path_text` only
/// turns a `VirtualPath` into a string and does not touch UI state.
pub(crate) fn display_path(location: &VirtualPath, item: &FileItem) -> String {
    crate::presentation::itemviews::clipboard::path_text::path_text(
        location,
        item.is_dir(),
        item.subkind,
    )
}

/// How the means of descending below a folder is decided (decided by the kind of list).
pub(crate) enum DescentMode {
    /// An ordinary list. It descends with the pane's current FS, keeping the item's path.
    PaneFs(Arc<dyn FileSystem>),
    /// A list that looks up the FS per item — a cross-source aggregated list (`pinned://` /
    /// `tag://{id}`) and a list of section headings (`drives://` / `cloud://` / `wsl://`, etc.).
    /// The pane FS of the latter does not list anything but its own root (to avoid the infinite
    /// recursion of #660), so it always fails with the pane FS.
    PerItem,
    /// Search results. They do not descend ([`Recursion::SearchResults`]).
    Search,
}

impl DescentMode {
    pub(crate) fn of(current: &VirtualPath, pane_fs: Arc<dyn FileSystem>) -> Self {
        if current.is_search() {
            return Self::Search;
        }
        let section = matches!(current, VirtualPath::Physical(p)
            if crate::application::navigator::is_section_root(&p.to_string_lossy()));
        if section || crate::application::navigator::is_cross_fs_listing(current) {
            Self::PerItem
        } else {
            Self::PaneFs(pane_fs)
        }
    }
}

/// Attaches to the target rows, for a folder, the means of descending below it (the FS and the
/// path on that FS).
///
/// **If even one cannot be looked up in a list that looks up per item, recursion itself is
/// disabled** (the means of every row is removed) — descending only for those that could be
/// looked up would silently leave only some of the folders the user chose without their contents.
/// `resolve` is `Navigator::resolve_fs` (replaced in tests).
///
/// The location of each row ([`ExportTarget::location`]) is also fixed here. A `PerItem` row has
/// a canonical URL, so that is read; otherwise it is built from `current` (the origin for a
/// search) — the row's `path` is a path at the FS boundary, and for a connection file system or
/// an archive reading it with `from_string` drops the scheme (#2434).
pub(crate) fn build_targets(
    items: Vec<FileItem>,
    mode: DescentMode,
    current: &VirtualPath,
    mut resolve: impl FnMut(&VirtualPath) -> Result<Arc<dyn FileSystem>, AppError>,
) -> (Vec<ExportTarget>, Recursion) {
    let mut recursion = match mode {
        DescentMode::Search => Recursion::SearchResults,
        _ => Recursion::Available,
    };
    let mut targets = Vec::with_capacity(items.len());
    for item in items {
        let location = match &mode {
            DescentMode::PerItem => VirtualPath::from_string(&item.path.to_string_lossy()),
            DescentMode::PaneFs(_) | DescentMode::Search => {
                crate::application::navigator::row_location_of(current, &item.path)
            }
        };
        let source = match &mode {
            _ if !item.is_dir() => None,
            DescentMode::Search => None,
            DescentMode::PaneFs(fs) => Some((fs.clone(), item.path.clone())),
            DescentMode::PerItem => match resolve(&location) {
                Ok(fs) => Some((fs, location.fs_boundary_path())),
                Err(e) => {
                    log::warn!(
                        "list export: cannot resolve the FS of item {}: {e}",
                        item.name
                    );
                    recursion = Recursion::Unresolvable;
                    None
                }
            },
        };
        targets.push(ExportTarget {
            item,
            location,
            source,
        });
    }
    if recursion != Recursion::Available {
        for target in &mut targets {
            target.source = None;
        }
    }
    (targets, recursion)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use crate::tests::mocks::MockFileSystem;

    fn item(path: &str, file_type: FileType) -> FileItem {
        let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_string();
        FileItem::new(name, PathBuf::from(path), file_type, 1, None, 0)
    }

    fn local_current() -> VirtualPath {
        VirtualPath::from_string(r"C:\work")
    }

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]))
    }

    /// If even one cannot be looked up in a list that looks up per item, the means of the rows
    /// that could be looked up is removed too and recursion is disabled.
    #[test]
    fn one_unresolvable_folder_disables_recursion_for_every_row() {
        let (targets, recursion) = build_targets(
            vec![
                item(r"C:\ok", FileType::Directory),
                item("gdrive://zzz:missing", FileType::Directory),
            ],
            DescentMode::PerItem,
            &local_current(),
            |vpath| {
                if vpath.to_canonical_url().starts_with("gdrive") {
                    Err(AppError::PathNotFound("unresolvable".to_string()))
                } else {
                    Ok(mock_fs())
                }
            },
        );
        assert_eq!(recursion, Recursion::Unresolvable);
        assert!(
            targets.iter().all(|t| t.source.is_none()),
            "descending only the rows that could be looked up silently empties some folders"
        );
    }

    /// If all can be looked up in a list that looks up per item, only folders get the means.
    /// Files are not looked up.
    #[test]
    fn per_item_listing_resolves_only_folders() {
        let mut asked = Vec::new();
        let (targets, recursion) = build_targets(
            vec![
                item(r"C:\dir", FileType::Directory),
                item(r"C:\a.txt", FileType::File),
            ],
            DescentMode::PerItem,
            &local_current(),
            |vpath| {
                asked.push(vpath.to_canonical_url());
                Ok(mock_fs())
            },
        );
        assert_eq!(recursion, Recursion::Available);
        assert_eq!(
            asked.len(),
            1,
            "the FS of a file is not looked up: {asked:?}"
        );
        assert!(targets[0].source.is_some());
        assert!(targets[1].source.is_none());
    }

    /// Search results do not descend (they would duplicate the rows below that were hit).
    #[test]
    fn search_results_never_descend() {
        let (targets, recursion) = build_targets(
            vec![item(r"C:\dir", FileType::Directory)],
            DescentMode::Search,
            &local_current(),
            |_| panic!("the FS must not be looked up for search results"),
        );
        assert_eq!(recursion, Recursion::SearchResults);
        assert!(targets[0].source.is_none());
    }

    /// A list of section headings (`drives://`) goes to the side that looks up per item. The pane
    /// FS (`SectionRootFileSystem`) does not list anything but its own root, so descending with it
    /// as it is would make every row "could not be read".
    #[test]
    fn section_listing_resolves_per_item() {
        let drives = VirtualPath::from_string("drives://");
        assert!(matches!(
            DescentMode::of(&drives, mock_fs()),
            DescentMode::PerItem
        ));
        let local = VirtualPath::from_string(r"C:\work");
        assert!(matches!(
            DescentMode::of(&local, mock_fs()),
            DescentMode::PaneFs(_)
        ));
    }

    fn sftp_current() -> VirtualPath {
        VirtualPath::from_string("sftp://alice@host:22/home/alice")
    }

    /// An ordinary list (SFTP): the row's `path` is a boundary path, but the location is built from
    /// the current one and becomes Sftp (reading it with `from_string` would turn it into Physical
    /// and drop the scheme, #2434).
    #[test]
    fn pane_fs_row_location_is_built_from_the_current_location() {
        let (targets, _) = build_targets(
            vec![item("/home/alice/dir", FileType::Directory)],
            DescentMode::PaneFs(mock_fs()),
            &sftp_current(),
            |_| panic!("the FS is not looked up for PaneFs"),
        );
        assert_eq!(
            targets[0].location,
            VirtualPath::from_string("sftp://alice@host:22/home/alice/dir")
        );
        assert!(matches!(targets[0].location, VirtualPath::Sftp { .. }));
    }

    /// Search results (the origin is SFTP): the location is built from the origin.
    #[test]
    fn search_row_location_is_built_from_the_search_base() {
        let current = VirtualPath::Search {
            base: Box::new(sftp_current()),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("x")),
        };
        let (targets, _) = build_targets(
            vec![item("/home/alice/dir/a.txt", FileType::File)],
            DescentMode::Search,
            &current,
            |_| panic!("the FS must not be looked up for search results"),
        );
        assert_eq!(
            targets[0].location,
            VirtualPath::from_string("sftp://alice@host:22/home/alice/dir/a.txt")
        );
    }

    /// A list that looks up per item: the row's `path` is a canonical URL, so it becomes the
    /// location as it is.
    #[test]
    fn per_item_row_location_is_the_row_url() {
        let url = "sftp://alice@host:22/home/alice/dir";
        let (targets, _) = build_targets(
            vec![item(url, FileType::Directory)],
            DescentMode::PerItem,
            &local_current(),
            |_| Ok(mock_fs()),
        );
        assert_eq!(targets[0].location, VirtualPath::from_string(url));
        assert!(matches!(targets[0].location, VirtualPath::Sftp { .. }));
    }

    /// The completion notice: success is info, a warning if there were branches that could not be
    /// read, and nothing is shown for a failure or a cancellation.
    #[test]
    fn completion_toast_reflects_the_outcome() {
        use crate::presentation::components::toast_notification::ToastKind;

        let pending = |rows, unreadable| PendingExportList {
            outcome: Arc::new(Mutex::new(ExportOutcome { rows, unreadable })),
            dest: PathBuf::from(r"C:\out\list.csv"),
        };
        let ok = completion_toast(&pending(3, 0), &Ok(())).expect("success is reported");
        assert!(matches!(ok.kind, ToastKind::Info));
        let partial =
            completion_toast(&pending(3, 2), &Ok(())).expect("partial success is reported");
        assert!(
            matches!(partial.kind, ToastKind::Warning),
            "it must not be called a success when there were folders that could not be read"
        );
        assert!(completion_toast(&pending(3, 0), &Err(AppError::OperationCancelled)).is_none());
    }
}
