//! The command body of the duplicate file search (#879).
//!
//! Throws a job that scans below the origin folders, shows the result dialog on the completion
//! notification (`op_type = FIND_DUPLICATES`), and hands the chosen files to the existing deletion
//! route. It has the same "throw and return → continue on completion" shape as
//! `FolderSyncController` (#940); running the scan and hash computation synchronously on the UI
//! thread would freeze on a large folder and could not even be canceled.
//!
//! The judgment itself belongs to [`duplicate_finder`](crate::application::duplicate_finder) and
//! `DuplicateScanJob`; this side is responsible only for "where to take as the origin", "how to
//! interpose the dialog" and "how to connect to deletion".
//!
//! [`on_scan_complete`]: DuplicateFinderController::on_scan_complete

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::duplicate_finder::{DuplicateCandidate, DuplicateMode, DuplicateScan};
use crate::application::item_condition::ItemCondition;
use crate::application::job_manager::{DuplicateReference, DuplicateScanRoot};
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest;
use crate::presentation::utils::is_non_folder_listing;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The information looked up on the completion of the scan job.
///
/// The FS is held so that deletion goes to **the FS at the time of scanning**. If it were looked
/// up again from the active pane at completion, then when the pane had moved to another location
/// (another FS) during the scan, the deletion would go there.
pub struct PendingDuplicateScan {
    pub collected: Arc<Mutex<DuplicateScan>>,
    /// The heading of the result dialog (what was searched for and where). Carries the string
    /// built at submission.
    pub heading: String,
    /// The FS to delete on = the FS of the search destination (roots). In reference mode it is the
    /// opposite pane's FS, not the reference side's (own pane).
    pub fs: Arc<dyn FileSystem>,
}

/// The material gathered by value before the dialog is opened (section 1). It is not re-resolved
/// even if the pane navigates during the modal (the scan destination is the place the user saw in
/// the dialog).
struct OptionsContext {
    /// The origins of all-duplicates mode (the own pane's selected folders; the current folder if
    /// none).
    roots: Vec<VirtualPath>,
    own_fs: Arc<dyn FileSystem>,
    /// The reference candidates (the selected files).
    references: Vec<DuplicateCandidate>,
    /// Where reference mode searches (the opposite pane's current folder and its FS). `None` if
    /// unusable.
    other: Option<(VirtualPath, Arc<dyn FileSystem>)>,
    initial: (DuplicateMode, String),
    font: windows::Win32::Graphics::Gdi::HFONT,
    dialog_service: Arc<dyn crate::presentation::dialogs::service::DialogService>,
}

pub struct DuplicateFinderController;

impl DuplicateFinderController {
    /// The body of `IDM_TOOLS_FIND_DUPLICATES`. It only posts the options dialog.
    ///
    /// Opening it here would carry `&mut WindowState` into `run_modal_loop` (#1942). The origins,
    /// the references and the opposite pane can all be re-taken from `WindowState`, so no material
    /// is attached.
    pub fn start(window: HWND) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::DuplicateOptions),
        );
    }

    /// The body of the pre-scan options (the delivery target of
    /// [`ModalDialogKind::DuplicateOptions`], #1466).
    ///
    /// The borrow has 3 sections (the same shape as `open_result`): take the material by value
    /// before opening, zero borrows during the modal, and re-take after closing to submit the job.
    ///
    /// [`ModalDialogKind::DuplicateOptions`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::DuplicateOptions
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    pub unsafe fn open_options(window: HWND) {
        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let ctx = Self::options_context(state);
        let request = DuplicateOptionsRequest {
            root_labels: ctx.roots.iter().map(|r| r.address_bar_path()).collect(),
            reference_names: ctx.references.iter().map(|c| c.name.clone()).collect(),
            reference_search_root: ctx.other.as_ref().map(|(p, _)| p.address_bar_path()),
            initial_mode: ctx.initial.0,
            initial_filter: ctx.initial.1.clone(),
        };

        // --- 2. During the modal: zero borrows of `WindowState` ---
        let options = ctx
            .dialog_service
            .show_duplicate_options_dialog(window, request, ctx.font);

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(options) = options else {
            LayoutController::restore_focus(state);
            return;
        };
        state.ui.ui_components.duplicate_options =
            Some((options.mode, options.filter_text.clone()));
        // The dialog has already done the validation.
        let filter = (!options.filter_text.trim().is_empty())
            .then(|| ItemCondition::parse(&options.filter_text).condition);

        match options.mode {
            DuplicateMode::All => {
                let heading = crate::fl!(
                    "duplicate-root",
                    path = ctx
                        .roots
                        .iter()
                        .map(|r| r.address_bar_path())
                        .collect::<Vec<_>>()
                        .join("; ")
                );
                let labels = Self::root_labels(&ctx.roots);
                let roots = ctx
                    .roots
                    .iter()
                    .zip(labels)
                    .map(|(r, label)| Self::scan_root(r, label, ctx.own_fs.clone()))
                    .collect();
                Self::submit(state, roots, Vec::new(), filter, heading, ctx.own_fs);
            }
            DuplicateMode::Reference => {
                let Some((search_root, other_fs)) = ctx.other else {
                    LayoutController::restore_focus(state);
                    return;
                };
                if ctx.references.is_empty() {
                    LayoutController::restore_focus(state);
                    return;
                }
                let heading = crate::fl!(
                    "duplicate-root-reference",
                    count = ctx.references.len(),
                    path = search_root.address_bar_path()
                );
                let references = ctx
                    .references
                    .into_iter()
                    .map(|candidate| DuplicateReference {
                        candidate,
                        fs: ctx.own_fs.clone(),
                    })
                    .collect();
                let label = Self::root_labels(std::slice::from_ref(&search_root)).remove(0);
                let roots = vec![Self::scan_root(&search_root, label, other_fs.clone())];
                Self::submit(state, roots, references, filter, heading, other_fs);
            }
        }
    }

    fn scan_root(root: &VirtualPath, label: String, fs: Arc<dyn FileSystem>) -> DuplicateScanRoot {
        DuplicateScanRoot {
            path: root.to_fs_path(),
            label,
            fs,
        }
    }

    /// Submits the scan job and notes the `pending` looked up on completion. `fs` is the FS of the
    /// deletion destination (the search destination).
    fn submit(
        state: &mut WindowState,
        roots: Vec<DuplicateScanRoot>,
        references: Vec<DuplicateReference>,
        filter: Option<ItemCondition>,
        heading: String,
        fs: Arc<dyn FileSystem>,
    ) {
        let pending = PendingDuplicateScan {
            collected: Arc::new(Mutex::new(DuplicateScan::default())),
            heading,
            fs,
        };
        let collected = pending.collected.clone();

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-find-duplicates"
        )));
        // `pending` must be tied to the numbered JobId, so carry what was submitted out of the
        // closure. No Undo context is registered (a scan changes nothing; the deletion's Undo is
        // registered by the deletion job that follows).
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_duplicate_scan(roots, references, filter, collected);
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_duplicate_scan.insert(id, pending);
        }
    }

    /// Before the dialog is opened (section 1), gathers the origins, the references and the
    /// opposite pane by value.
    ///
    /// The origins are **all the selected folders**, or the current folder if none. `..` is
    /// dropped. The `FileItem` of `..` has the parent folder itself as its path, so picking it
    /// would scan **outside the current folder** (the same entrance guard as #1113 / #643). The
    /// references are the selected files.
    fn options_context(state: &WindowState) -> OptionsContext {
        let pane_count = state.ui.pane_manager.panes.len();
        let active = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active];
        let current = pane.get_current_path().clone();
        let own_fs = pane.get_current_fs();
        let location = current.address_bar_path();
        let own_is_listing = is_non_folder_listing(&current);

        // Whether it is a link (a symbolic link, a junction, or another opaque reparse point). The
        // same rule as the scan job's `walk` not following them below.
        let is_link = |item: &crate::domain::FileItem| {
            item.file_type == FileType::Symlink || item.is_opaque_reparse_point()
        };
        // (origin, is it a link). How to treat links is decided after the choosing is finished.
        let mut root_candidates: Vec<(VirtualPath, bool)> = Vec::new();
        let mut references = Vec::new();
        for item in pane.get_selected_file_items() {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            if item.is_dir() {
                root_candidates.push((
                    current.child_for_listing_item(&item.path.to_string_lossy(), &item.name),
                    is_link(&item),
                ));
            } else if is_link(&item) {
                // Do not take a link as a reference. If a link and its real entity were made a
                // group and the real entity deleted, the link would be left dangling.
                continue;
            } else {
                references.push(DuplicateCandidate {
                    path: item.path,
                    name: item.name,
                    size: item.size,
                    modified: item.last_modified,
                    location: location.clone(),
                    source: 0,
                    is_reference: true,
                });
            }
        }
        // When there are two or more origins, a link folder (e.g. when both `A` and a junction `J`
        // pointing at `A` are selected) is not made an origin. Following both would make `A\x` and
        // `J\x` a group as "duplicates" of the same real entity. When only one is selected no
        // self-group arises, so it is followed as before.
        let roots = Self::choose_roots(root_candidates, current);

        // The opposite pane is taken the same way as folder comparison. When there are not two
        // panes, or either is a list that is not a real-entity folder (a synthetic view, etc.),
        // reference mode cannot be chosen.
        let other = if pane_count >= 2 && !own_is_listing {
            let other_pane = &state.ui.pane_manager.panes[if active == 0 { 1 } else { 0 }];
            let path = other_pane.get_current_path();
            (!is_non_folder_listing(path)).then(|| (path.clone(), other_pane.get_current_fs()))
        } else {
            None
        };

        OptionsContext {
            roots,
            own_fs,
            references,
            other,
            initial: state
                .ui
                .ui_components
                .duplicate_options
                .clone()
                .unwrap_or_default(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            dialog_service: state.services.dialog_service.clone(),
        }
    }

    /// Decides the actual origins from the origin candidates (`(origin, is it a link)`). If there
    /// are two or more candidates, links are removed, and if nothing remains it is the current
    /// folder alone.
    fn choose_roots(
        candidates: Vec<(VirtualPath, bool)>,
        current: VirtualPath,
    ) -> Vec<VirtualPath> {
        let multiple = candidates.len() > 1;
        let roots: Vec<VirtualPath> = candidates
            .into_iter()
            .filter(|(_, link)| !(multiple && *link))
            .map(|(root, _)| root)
            .collect();
        if roots.is_empty() {
            vec![current]
        } else {
            roots
        }
    }

    /// The display names of the origins (they go at the head of the result's "Location"). Normally
    /// it is the folder name, but folders of the same name in different places can be chosen (a
    /// search-result list, etc.), so **a colliding name becomes the address bar path**. If the
    /// names stayed the same, the origins could not be told apart in the result's Location column.
    fn root_labels(roots: &[VirtualPath]) -> Vec<String> {
        let names: Vec<String> = roots
            .iter()
            .map(|r| r.file_name().unwrap_or_else(|| r.address_bar_path()))
            .collect();
        roots
            .iter()
            .zip(&names)
            .map(|(root, name)| {
                if names.iter().filter(|n| *n == name).count() > 1 {
                    root.address_bar_path()
                } else {
                    name.clone()
                }
            })
            .collect()
    }

    /// Shows the result on completion of the scan job and hands the chosen files to deletion.
    ///
    /// The caller (`FileOperationController`) calls it after closing the progress dialog. If
    /// called before closing, the result would overlap the scan's progress dialog (the same as
    /// #940 / #643). **It does not open here but posts** (#1942). The caller holds
    /// `&mut WindowState`, and the list's modal loop would overlap that borrow. The scan result is
    /// settled at the time of completion, so `pending` is simply taken along.
    pub fn on_scan_complete(window: HWND, pending: PendingDuplicateScan) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::DuplicateResult {
                pending: Box::new(pending),
            }),
        );
    }

    /// Shows the list of duplicates (the delivery target of [`ModalDialogKind::DuplicateResult`],
    /// #1942).
    ///
    /// The borrow has 3 sections (the same shape as `popup_host`):
    /// 1. **Before opening** — take the font and the services **by value** (with zero duplicates it
    ///    is wrapped up here).
    /// 2. **During the modal** — zero borrows.
    /// 3. **After closing** — re-take, and hand the chosen targets to the existing deletion route.
    ///
    /// [`ModalDialogKind::DuplicateResult`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::DuplicateResult
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    pub unsafe fn open_result(window: HWND, pending: PendingDuplicateScan) {
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let scan = pending
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // Showing the list with zero duplicates would make the operation just closing an empty
        // table. The result is returned as a toast.
        //
        // However, if there was something that could not be read, it must not end with "No
        // duplicate files were found" — the scan is incomplete by that much, and **it has not been
        // confirmed that those are not duplicates**. A dialog showing the counts is shown (there
        // is no deletion target, so "Delete" stays disabled). The same judgment as #940 / #643.
        if scan.groups.is_empty() && scan.is_conclusively_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-duplicates-none")));
            }
            LayoutController::restore_focus(state);
            return;
        }

        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();
        let root_label = pending.heading.clone();

        // --- 2. During the modal: zero borrows of `WindowState` ---
        let targets = dialog_service.show_duplicate_dialog(window, scan, &root_label, h_font);

        // --- 3. After closing: re-take, then continue ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(targets) = targets else {
            LayoutController::restore_focus(state);
            return;
        };

        // Deletion is handed to the existing route — the confirmation dialog, the Recycle Bin and
        // Undo (#563) take effect as they are. **The FS is the one at the time of scanning** that
        // is passed (it is not looked up again from the active pane).
        FileOperationController::handle_delete_paths_with_fs(
            state, targets, pending.fs, window, false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical(path: &str) -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from(path))
    }

    /// When folders of the same name in different places are chosen, the colliding origins are
    /// told apart by the address bar path. Origins that did not collide stay as the folder name.
    /// Fails when: the collision is ignored and the folder name is always used (two origins become
    /// the same string in the Location column).
    #[test]
    fn root_labels_are_unique_when_names_collide() {
        let roots = vec![
            physical(r"C:\a\data"),
            physical(r"C:\b\data"),
            physical(r"C:\c\other"),
        ];
        let labels = DuplicateFinderController::root_labels(&roots);
        assert_eq!(
            labels,
            vec![
                r"C:\a\data".to_string(),
                r"C:\b\data".to_string(),
                "other".to_string()
            ]
        );
        let mut unique = labels.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), labels.len());
    }
}
