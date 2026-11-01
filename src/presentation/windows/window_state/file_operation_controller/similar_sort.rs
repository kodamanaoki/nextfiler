//! The command body of auto-sorting copy / move into similarly named folders (#1368; derived from
//! AFxW's SimilarCopy).
//!
//! The flow (the same "fixed when the key is pressed → post → dialog → submit" as copy / move
//! excluding patterns, #1406):
//!
//! 1. [`handle_similar_sort`](FileOperationController::handle_similar_sort) — fixes the targets
//!    (the list's selection), the candidate folders (per scan target) and the destinations at the
//!    moment of the key press, and posts [`ModalDialogKind::SimilarSort`].
//! 2. [`open_similar_sort`](FileOperationController::open_similar_sort) (the delivery target) —
//!    opens the preview.
//! 3. [`finish_similar_sort`](FileOperationController::finish_similar_sort) — puts the sort
//!    destination's subfolder ([`TransferSource::rel_dir`]) on the confirmed rows and hands them
//!    to the **merge point of an ordinary transfer**
//!    ([`FileOperationController::submit_transfer`]).
//!
//! # Carried in one transfer
//!
//! The destination is the scan target folder itself, and each item has
//! `rel_dir = [name of the sort destination]` — carried the same way as the
//! hierarchy-preserving copy / move (#1645). If the transfer were split per destination, one sort
//! would stack as many Undo records as there are sort destinations and require `Z` N times (the
//! form that the doc of [`OperationRecord::Duplicate`] rejected). The placement is recorded per
//! item by `PendingTransfer::from_sources`, so the Redo repeats the same sort.
//!
//! Because it goes through the merge point, the pre-operation confirmation (#1484), unattended
//! mode (#1448), tag following (#1319) and the completion list (#1904) all take effect as they
//! are. Even after the preview is confirmed, a user who enabled `before_move` / `before_copy` is
//! asked once more — the confirmation setting does not change meaning per entry point (the reason
//! #1484 put it at the merge point).
//!
//! # Candidates are taken from the displayed rows of the list
//!
//! The scan targets are "this folder" and "the opposite pane's folder", and in both cases the
//! candidates are taken from the displayed rows the pane has already enumerated
//! ([`Pane::listed_folders`]). The UI thread does not enumerate the FS (it can stall for tens of
//! seconds on SMB).
//!
//! [`OperationRecord::Duplicate`]: crate::presentation::windows::window_state::undo_controller::OperationRecord::Duplicate
//! [`Pane::listed_folders`]: crate::presentation::components::pane::Pane::listed_folders

use super::FileOperationController;
use super::operations::PasteFollowUp;
use crate::application::tag_follow::TagSourceKeys;
use crate::domain::FileSystem;
use crate::domain::file_system::{TransferPlacement, TransferSource};
use crate::domain::similar_name::{SortItem, plan_sort};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::similar_sort_dialog::{
    SimilarSortChoice, SimilarSortRequest, SimilarSortTarget,
};
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::FocusedPane;
use crate::presentation::windows::window_state::OpLabel;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::popup_host;
use crate::presentation::windows::window_state::state::WindowState;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// The material carried to the preview (fixed at the moment of the key press).
///
/// **The delivery target looks nothing up again** — navigation and watch events are still
/// delivered during the modal, so re-taking the selection or the destination after it closes
/// would give a transfer different from what the preview showed (the same convention as
/// [`FileOperationController::confirm_transfer_and_submit`]).
pub struct SimilarSortModal {
    pub(super) request: SimilarSortRequest,
    /// In the same order and of the same length as `request.items`.
    pub(super) sources: Vec<TransferSource>,
    pub(super) tag_keys: TagSourceKeys,
    pub(super) undo_src_dir: Option<PathBuf>,
    /// In the same order and of the same length as `request.targets`.
    pub(super) dests: Vec<SortDest>,
}

/// The destination of a scan target (that folder itself).
pub(super) struct SortDest {
    pub(super) path: VirtualPath,
    pub(super) fs: Arc<dyn FileSystem>,
}

/// Whether the listing can be a sort target / source of candidates.
///
/// It refuses listings whose rows do not represent "directly under that place" — synthetic views
/// (search results, tag aggregation), cross-FS aggregated listings (`pinned://` etc.) and Shell
/// listings (including the Recycle Bin). A folder row of search results can be at any depth, and
/// even if `rel_dir` is appended under the current folder (`search:`) it does not become a real
/// location.
fn sortable_listing(path: &VirtualPath) -> bool {
    !path.is_synthetic_view()
        && !crate::application::navigator::is_cross_fs_listing(path)
        && !path.is_shell()
}

/// The indices of the folders that must not be candidates.
///
/// Drops the candidates whose destination would be one of the following — the preview shows them
/// as the best match, so the user has no clue to stop it:
///
/// - **The selected item itself** (it cannot be carried into itself).
/// - **Under a selected folder** (a move / copy into its own subtree. Locally the shell refuses
///   it, but there is no guarantee that an FS that carries by streaming refuses it).
/// - **The folder the source currently sits in** (when the opposite pane has the parent open. The
///   transfer would not move anything, and depending on the conflict policy it would overwrite the
///   item with itself). An ordinary transfer has `is_redundant_transfer` drop this form, but that
///   judges only when all items match, so it is dropped here row by row.
/// - **A folder whose name appears more than once** (an FS that allows duplicate names, such as
///   Google Drive). On carrying, the destination is looked up again by name
///   (`ensure_dest_subdir`), so there is no guarantee that it goes into the one seen in the
///   preview.
///
/// The first three (path comparisons) are done **only when `same_store`**. `FileItem::path` held
/// by a list row is merely a path inside its store, and the spellings can coincide between
/// different stores — SFTP / FTP return `/work/ABC` without the host, so comparing a source on
/// host-a with a folder on host-b would wrongly drop a legitimate sort destination as "the place
/// it is in now" (PR#2729 review P2). Dropping same names is needed regardless of the store.
fn unreachable_candidates(
    folders: &[crate::domain::FileItem],
    selected: &[crate::domain::FileItem],
    same_store: bool,
) -> Vec<usize> {
    folders
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            (same_store
                && selected.iter().any(|s| {
                    f.path == s.path
                        || (s.is_dir() && f.path.starts_with(&s.path))
                        || s.path.parent() == Some(f.path.as_path())
                }))
                || folders.iter().filter(|other| other.name == f.name).count() > 1
        })
        .map(|(index, _)| index)
        .collect()
}

impl FileOperationController {
    /// The entry point of `sort-similar`.
    ///
    /// The order of refusals matches the transfer entry point (`transfer_paths_inner`): an empty
    /// selection returns silently, a root gets "Drives and cloud service roots cannot be copied or
    /// moved", and if the sources cannot be built, the wording of the merge point (#2115) is used.
    /// The gatekeepers specific to sorting (tree origin, location, no candidates) are reported in
    /// a toast.
    pub fn handle_similar_sort(state: &mut WindowState, window: HWND) {
        // The candidates are taken from the list, so the targets are limited to the list's
        // selection too. If a tree node were the source, "directly under which folder to sort"
        // would drift from the place the user is looking at.
        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-tree"));
            return;
        }
        let active_index = state.ui.pane_manager.active_pane_index();
        let items = state.ui.pane_manager.panes[active_index].get_selected_file_items();
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let current = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        if !sortable_listing(&current) {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-unsupported"));
            return;
        }
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // The held filter (#2229) is applied — this is a copy / move entry point chosen from the
        // menu, and like F5 / F6 it carries "only what is visible" (the candidates are taken from
        // the displayed rows too). If there is a mask, the merge point confirms regardless of the
        // setting.
        let (sources, tag_keys) = match Self::selection_transfer_sources_scoped_with_tag_keys(
            state,
            TransferPlacement::Flat,
        ) {
            Ok(resolved) => resolved,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // The sources are built in the same order from the list's selection
        // (`pane_selection_entries`). If the counts differ, rows and sources cannot be tied
        // together, so refuse rather than silently carry a different item.
        if sources.len() != items.len() {
            log::error!(
                "Auto-sort: {} selected items but {} sources",
                items.len(),
                sources.len()
            );
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-unsupported"));
            return;
        }
        let sort_items: Vec<SortItem> = items
            .iter()
            .map(|item| SortItem {
                name: item.name.clone(),
                is_dir: item.is_dir(),
            })
            .collect();

        let (targets, dests) = Self::similar_sort_targets(state, active_index, &current, &items);
        if targets.is_empty() {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-no-folders"));
            return;
        }
        // If no scan target has even one candidate, the preview would open but could not be run.
        let any_candidate = targets.iter().any(|t| {
            plan_sort(&sort_items, &t.folders, &t.excluded)
                .iter()
                .any(Option::is_some)
        });
        if !any_candidate {
            Self::warn_and_restore(state, crate::fl!("toast-similar-sort-no-candidates"));
            return;
        }
        // A selection that cannot be removed from its source lets the user choose copy only (the
        // same two cases in which the transfer entry point refuses a move: a synced-folder root
        // #2440, and a move from a read-only location #1328).
        let move_allowed = !Self::synced_root_selection(state)
            && sources.iter().all(|s| s.fs.as_writable().is_some());
        let undo_src_dir = Self::selection_src_parent(state);
        Self::post_modal(
            window,
            ModalDialogKind::SimilarSort {
                request: Box::new(SimilarSortModal {
                    request: SimilarSortRequest {
                        items: sort_items,
                        targets,
                        move_allowed,
                    },
                    sources,
                    tag_keys,
                    undo_src_dir,
                    dests,
                }),
            },
        );
    }

    /// The scan targets (this folder, the opposite pane's folder) and their destinations. A target
    /// with no candidate folder at all is not listed.
    fn similar_sort_targets(
        state: &WindowState,
        active_index: usize,
        current: &VirtualPath,
        selected: &[crate::domain::FileItem],
    ) -> (Vec<SimilarSortTarget>, Vec<SortDest>) {
        let mut targets = Vec::new();
        let mut dests = Vec::new();
        let panes = &state.ui.pane_manager.panes;

        let folders = panes[active_index].listed_folders();
        if !folders.is_empty() {
            // This is the listing of the same pane as the source, so the store is always the same.
            let excluded = unreachable_candidates(&folders, selected, true);
            targets.push(SimilarSortTarget {
                label: crate::fl!(
                    "similar-sort-target-current",
                    count = folders.len(),
                    place = current.address_bar_path()
                ),
                folders: folders.into_iter().map(|f| f.name).collect(),
                excluded,
            });
            dests.push(SortDest {
                path: current.clone(),
                fs: panes[active_index].get_current_fs(),
            });
        }

        if panes.len() > 1 {
            let opposite_index = if active_index == 0 { 1 } else { 0 };
            let opposite = panes[opposite_index].get_current_path();
            if opposite != current && sortable_listing(opposite) {
                let folders = panes[opposite_index].listed_folders();
                if !folders.is_empty() {
                    // The opposite side may have the source's parent or the inside of a selected
                    // folder open (self-review before the PR). Without dropping them by the same
                    // rule, items would be carried into the place they are in now or into their
                    // own subtree.
                    let same_store = crate::domain::file_system::is_same_store(
                        panes[active_index].get_current_fs().as_ref(),
                        panes[opposite_index].get_current_fs().as_ref(),
                    );
                    let excluded = unreachable_candidates(&folders, selected, same_store);
                    targets.push(SimilarSortTarget {
                        label: crate::fl!(
                            "similar-sort-target-opposite",
                            count = folders.len(),
                            place = opposite.address_bar_path()
                        ),
                        folders: folders.into_iter().map(|f| f.name).collect(),
                        excluded,
                    });
                    dests.push(SortDest {
                        path: opposite.clone(),
                        fs: panes[opposite_index].get_current_fs(),
                    });
                }
            }
        }
        (targets, dests)
    }

    /// The preview of the auto-sort (the delivery target of [`ModalDialogKind::SimilarSort`]).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`). The gatekeeper has already run
    /// in [`Self::handle_similar_sort`].
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_similar_sort(window: HWND, modal: SimilarSortModal) {
        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let dialog_service = state.services.dialog_service.clone();
        let font = state.ui.theme_state.ui_font.unwrap_or_default();

        // --- 2. During the modal: zero borrows of `WindowState` ---
        let choice = dialog_service.show_similar_sort_dialog(window, &modal.request, font);

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        Self::finish_similar_sort(state, window, modal, choice);
    }

    /// After the preview closes (segment 3 of [`Self::open_similar_sort`]). If `choice` is `None`
    /// (canceled), nothing is carried.
    pub(super) fn finish_similar_sort(
        state: &mut WindowState,
        window: HWND,
        modal: SimilarSortModal,
        choice: Option<SimilarSortChoice>,
    ) {
        let Some(choice) = choice else {
            LayoutController::restore_focus(state);
            return;
        };
        let SimilarSortModal {
            request,
            sources,
            tag_keys,
            undo_src_dir,
            mut dests,
        } = modal;
        let (Some(target), true) = (
            request.targets.get(choice.target),
            choice.target < dests.len(),
        ) else {
            LayoutController::restore_focus(state);
            return;
        };
        // When a move cannot be chosen the dialog lists only copy, but the confirmed value is
        // bound here as well.
        let is_move = choice.is_move && request.move_allowed;
        let picked: Vec<TransferSource> = choice
            .rows
            .iter()
            .filter_map(|&(item, folder)| {
                let source = sources.get(item)?.clone();
                let name = target.folders.get(folder)?.clone();
                // The check (`similar_name`) narrows by the same test, but this is the step that
                // creates a folder under the destination, so it is verified at the submitting
                // side too (`with_rel_segments` does not check).
                if !crate::domain::fs_boundary_path::is_plain_child_name(&name) {
                    return None;
                }
                Some(source.with_rel_segments(vec![name]))
            })
            .collect();
        if picked.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let dest = dests.swap_remove(choice.target);
        if !Self::writable_or_warn(state, &dest.fs) {
            return;
        }
        state.ui.current_op_label = Some(OpLabel::new(if is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        Self::submit_transfer(
            state,
            is_move,
            picked,
            dest.path,
            dest.fs,
            window,
            undo_src_dir,
            tag_keys,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }
}

#[cfg(test)]
mod tests {
    use super::unreachable_candidates;
    use crate::domain::{FileItem, FileType};
    use std::path::PathBuf;

    fn item(path: &str, is_dir: bool) -> FileItem {
        let path = PathBuf::from(path);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        FileItem::new(
            name,
            path,
            if is_dir {
                FileType::Directory
            } else {
                FileType::File
            },
            0,
            None,
            0,
        )
    }

    /// The opposite pane has the source's parent open: the folder the source currently sits in is
    /// not a candidate (carrying there would be a transfer that moves nothing, or an overwrite of
    /// the item with itself).
    #[test]
    fn source_parent_is_not_a_candidate() {
        let folders = [
            item(r"C:\取引先\ABC商事", true),
            item(r"C:\取引先\DEF物産", true),
        ];
        let selected = [item(r"C:\取引先\ABC商事\ABC商事_見積.pdf", false)];
        assert_eq!(unreachable_candidates(&folders, &selected, true), vec![0]);
    }

    /// The opposite pane has the inside of a selected folder open: folders under it are not
    /// candidates.
    #[test]
    fn folder_under_selected_folder_is_not_a_candidate() {
        let folders = [
            item(r"C:\a\ABC商事\ABC商事_2023", true),
            item(r"C:\b\ABC商事_2023x", true),
        ];
        let selected = [item(r"C:\a\ABC商事", true)];
        assert_eq!(unreachable_candidates(&folders, &selected, true), vec![0]);
    }

    /// The selected folder itself is not a candidate. A sibling whose name merely shares a prefix
    /// is not dropped.
    #[test]
    fn selected_folder_itself_is_not_a_candidate() {
        let folders = [item(r"C:\a\ABC", true), item(r"C:\a\ABC2", true)];
        let selected = [item(r"C:\a\ABC", true)];
        assert_eq!(unreachable_candidates(&folders, &selected, true), vec![0]);
    }

    /// In a different store (another SFTP host, etc.), a path whose spelling matches is not
    /// regarded as the place it is in now. Only the exclusion of same names remains.
    #[test]
    fn path_rules_apply_only_within_the_same_store() {
        let folders = [
            item("/work/ABC", true),
            item("/work/DEF", true),
            item("/x/DEF", true),
        ];
        let selected = [item("/work/ABC/ABC_見積.pdf", false)];
        assert_eq!(
            unreachable_candidates(&folders, &selected, true),
            vec![0, 1, 2]
        );
        assert_eq!(
            unreachable_candidates(&folders, &selected, false),
            vec![1, 2]
        );
    }

    /// A folder whose name appears more than once (an FS that allows duplicate names) is not a
    /// candidate, because which one it goes into is undetermined.
    #[test]
    fn duplicated_folder_names_are_not_candidates() {
        let folders = [
            item(r"C:\x\1\ガイド", true),
            item(r"C:\x\2\ガイド", true),
            item(r"C:\x\ABC", true),
        ];
        let selected = [item(r"C:\y\ガイド.txt", false)];
        assert_eq!(
            unreachable_candidates(&folders, &selected, true),
            vec![0, 1]
        );
    }
}
