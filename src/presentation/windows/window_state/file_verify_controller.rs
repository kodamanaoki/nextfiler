//! The command body of file verification (#643 / #1240).
//!
//! It submits a job that computes the hashes of the selected files and verifies their digital
//! signatures, and shows the result dialog on the completion notification
//! (`op_type = HASH_FILES`). It has the same "submit and return → continue on completion" shape
//! as `FolderSyncController` (#940): running the computation synchronously on the UI thread
//! would freeze on a large file and could not be canceled. Signature verification goes out to the
//! network for the revocation check, so for the same reason it cannot be called from the UI
//! thread (#1198 / #1206 / #1214).
//!
//! The hash targets are every file system that has `open_read` (local / inside an archive /
//! cloud / connection file system). It only reads by streaming, so there is no extra cost per
//! file system, and "verify a file on the cloud before downloading it" and "take the hash of a
//! file inside a zip" go through the same route. **Only signature verification is limited to
//! local files** (`WinVerifyTrust` requires a real file path).
//!
//! [`on_hash_complete`]: FileVerifyController::on_hash_complete

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget};
use crate::application::file_signature::SignatureVerifier;
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::authenticode::AuthenticodeVerifier;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The information looked up when the computation job completes.
///
/// Unlike `PendingSync`, there is no need to reload the pane after completion, so it holds no
/// path or file system.
pub struct PendingVerify {
    pub collected: Arc<Mutex<Vec<FileHashEntry>>>,
    /// Whether the target was subject to signature verification (#1240).
    ///
    /// **It cannot be derived from the result.** An empty signature column can mean either "it
    /// was not verified because it is not local" or "reading failed so it never got as far as
    /// verification". The dialog uses this distinction to decide whether to add "signature
    /// verification is only for local files".
    pub signature_checked: bool,
}

pub struct FileVerifyController;

impl FileVerifyController {
    /// The body of `IDM_TOOLS_FILE_VERIFY`. Submits the hash computation of the selected files.
    pub fn start(state: &mut WindowState, pane_index: usize) {
        let Some((fs, targets)) = Self::collect_targets(state, pane_index) else {
            return;
        };

        // There is no up-front check of "does it have `open_read`". `FileSystem` has no such
        // capability predicate (reading has no branch point like `as_writable`), and the pseudo
        // file systems that do not implement `open_read` (`drives://` / `wsl://` / `pinned://`)
        // hold only directories, so they drop out first at "there are no target files" below. In
        // the unlikely case that a file system that holds files turns out to be unsupported, the
        // job returns a failure with a reason for each entry, and the reason appears in the list
        // (it does not vanish silently).
        if targets.is_empty() {
            // This is also reached when only folders are selected. It says "there are no target
            // files" rather than "nothing is selected" (so it conveys that folders are not
            // targets).
            Self::toast_warn(state, crate::fl!("toast-file-verify-no-files"));
            return;
        }

        let verifier = Self::signature_verifier(state, pane_index);
        let pending = PendingVerify {
            collected: Arc::new(Mutex::new(Vec::new())),
            signature_checked: verifier.is_some(),
        };
        let collected = pending.collected.clone();

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-hash-files")));
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_file_hashes(
                targets,
                fs,
                HashAlgorithm::ALL.to_vec(),
                verifier,
                collected,
            );
            submitted = id;
            id
        });
        if let Some(id) = submitted {
            state.ui.pending_file_verify.insert(id, pending);
        }
    }

    /// Receives the completion of the computation job and posts the result dialog.
    ///
    /// The caller (`FileOperationController`) calls it after closing the progress dialog. If it
    /// were called before closing, the result would overlap the computation's progress dialog
    /// (same as #940).
    ///
    /// **It posts instead of opening here** (#1942). The caller holds `&mut WindowState`, and the
    /// dialog's modal loop would overlap that borrow. The result is settled at the time of
    /// completion, so `pending` is carried over as it is.
    pub fn on_hash_complete(window: HWND, pending: PendingVerify) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::FileVerify {
                pending: Box::new(pending),
            }),
        );
    }

    /// Shows the verification result (the delivery target of [`ModalDialogKind::FileVerify`],
    /// #1942).
    ///
    /// The borrow has 3 sections (the same shape as `popup_host`):
    /// 1. **Before opening** — take the font and the service **by value**.
    /// 2. **During the modal** — zero borrows.
    /// 3. **After closing** — re-take it and restore the focus (there is no result to carry
    ///    back).
    ///
    /// [`ModalDialogKind::FileVerify`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::FileVerify
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_result(window: HWND, pending: PendingVerify) {
        let entries = pending
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // When not a single entry was collected (i.e. it was canceled right after submission,
        // etc.), the dialog would only close an empty list, so it is not shown.
        if entries.is_empty() {
            return;
        }
        // Section 1.
        let Some((h_font, dialog_service)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                (
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        // Section 2.
        dialog_service.show_file_verify_dialog(window, entries, pending.signature_checked, h_font);
        // Section 3.
        if let Some(state) = unsafe { popup_host::state_of(window) } {
            LayoutController::restore_focus(state);
        }
    }

    /// Creates the signature verifier (only when the target is local).
    ///
    /// Whether it is local is decided by the **displayed location of the pane**. It must not be
    /// judged by the item's path — an item inside an archive also looks like an absolute path
    /// starting with `C:\...`, so a nonexistent path would be passed to `WinVerifyTrust`.
    fn signature_verifier(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<Arc<dyn SignatureVerifier>> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let current = pane.active_tab().navigator.get_current_path();
        supports_signature_check(current)
            .then(|| Arc::new(AuthenticodeVerifier) as Arc<dyn SignatureVerifier>)
    }

    /// Takes out the target pane's current file system and the group of files to verify.
    ///
    /// Directories and `..` are dropped. The `FileItem` of `..` has a path that is the parent
    /// folder itself, so picking it up through the focus fallback would make the parent folder a
    /// target (the same entry guard as #1113 / #939). Directories are dropped because including
    /// them would turn this into a different feature, recursive hashing of the contents (if that
    /// is needed, it belongs to the duplicate file search #879).
    ///
    /// An out-of-range `pane_index` gives `None` (the same rule as
    /// `NavigationController::get_focused_item`, #2181 / #2184). Indexing would panic, but the
    /// caller can simply fold it into "no target".
    pub(super) fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(Arc<dyn FileSystem>, Vec<HashTarget>)> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let targets = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir && !item.is_dir())
            .map(|item| HashTarget {
                path: item.path,
                name: item.name,
                size: item.size,
            })
            .collect();
        Some((pane.get_current_fs(), targets))
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

/// Whether the displayed location is a place where an Authenticode signature can be verified
/// (#1240).
///
/// `WinVerifyTrust` requires a **real file path**, so only local paths with a real entity are
/// targets. Cloud, inside an archive, connection file systems and search results are excluded.
///
/// `is_absolute()` must not be dropped — pseudo Physical paths (`onedrive-root://` etc.) are held
/// as `Physical` but are not real local paths (the same guard as `watched_local_path` of
/// `DirWatcherController`).
fn supports_signature_check(current: &VirtualPath) -> bool {
    current.as_physical_path().is_some_and(|p| p.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::specs::ListViewOperation;
    use std::path::PathBuf;

    /// Only local paths with a real entity are subject to signature verification.
    #[test]
    fn local_paths_support_signature_check() {
        for path in [r"C:\work\setup.exe", r"\\server\share\setup.exe"] {
            assert!(
                supports_signature_check(&VirtualPath::from_physical(PathBuf::from(path))),
                "{path}"
            );
        }
    }

    /// **A pseudo Physical path is `Physical` but not local.** If the `is_absolute()` check is
    /// dropped, a path with no real entity such as `onedrive-root://` gets passed to
    /// `WinVerifyTrust`.
    #[test]
    fn pseudo_physical_paths_are_not_local() {
        for path in ["onedrive-root://", "drives://", "pinned://"] {
            assert!(
                !supports_signature_check(&VirtualPath::from_physical(PathBuf::from(path))),
                "{path} is not a real local path"
            );
        }
    }

    /// Inside an archive, cloud and connection file systems are excluded.
    #[test]
    fn non_physical_locations_are_excluded() {
        let archive = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\dist.zip"),
            PathBuf::from("bin/setup.exe"),
        );
        assert!(!supports_signature_check(&archive));

        let cloud = VirtualPath::from_string("gdrive://root/setup.exe");
        assert!(!supports_signature_check(&cloud));

        let sftp = VirtualPath::from_string("sftp://user@host:22/srv/setup.exe");
        assert!(!supports_signature_check(&sftp));
    }

    // ---- collect_targets (#2184. Same shape as FilePropertiesController of #2181) ----

    /// Builds a state in which the pane's FS and `services.file_system` are **different
    /// things**. The return value is `(state, local FS)`.
    ///
    /// `create_test_state_with_fs` puts the same mock in both, so as it is, a regression that
    /// returns the fixed local one (the shape of #1123) would slip past the test.
    fn state_with_distinct_local_fs(
        pane_fs: Arc<crate::tests::mocks::MockFileSystem>,
    ) -> (WindowState, Arc<crate::tests::mocks::MockFileSystem>) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        let mut state = create_test_state_with_fs(pane_fs);
        let local_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        state.services.file_system = local_fs.clone();
        (state, local_fs)
    }

    fn file_item(name: &str, size: u64) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    /// Plugs in a list view that holds only the one specified item, and puts the cursor on that
    /// row.
    fn focus_single_item(state: &mut WindowState, item: crate::domain::FileItem) {
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![item]),
        ));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
    }

    /// An out-of-range `pane_index` gives `None` (back when it indexed, it panicked with index
    /// out of bounds).
    #[test]
    fn collect_targets_is_none_for_an_out_of_range_pane() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\a.txt"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        focus_single_item(&mut state, file_item("a.txt", 3));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);

        assert!(FileVerifyController::collect_targets(&state, 1).is_none());
    }

    /// The `Some` side is as before — that pane's current FS and the selected items (focus row
    /// fallback).
    #[test]
    fn collect_targets_keeps_the_pane_fs_and_targets() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\a.txt"]));
        let (mut state, local_fs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", 3));

        let (got_fs, targets) =
            FileVerifyController::collect_targets(&state, 0).expect("an in-range pane is Some");

        assert!(
            std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&pane_fs)),
            "it must return the pane's current FS"
        );
        assert!(
            !std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&local_fs)),
            "it must not return services.file_system (the fixed local one)"
        );
        assert_eq!(
            targets
                .iter()
                .map(|t| (t.name.as_str(), t.size))
                .collect::<Vec<_>>(),
            vec![("a.txt", 3)]
        );
    }

    /// Puts the cursor on one file in a state that can submit jobs (the `JobManager` of
    /// `enable_role_resolve_jobs`). The pane is placed **inside an archive** — left at `C:\`,
    /// `signature_verifier` would return `AuthenticodeVerifier`, and the worker thread would go
    /// and apply `WinVerifyTrust` to the real path.
    fn state_ready_to_submit() -> WindowState {
        use crate::presentation::windows::window_state::pane_test_support::enable_role_resolve_jobs;
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\a.txt"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        enable_role_resolve_jobs(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_archive(
                PathBuf::from(r"C:\work\dist.zip"),
                PathBuf::new(),
            ));
        focus_single_item(&mut state, file_item("a.txt", 3));
        state
    }

    /// The caller folds `None` into "no target" — it does not submit a job.
    /// Back when it indexed, the whole entry point panicked.
    #[test]
    fn start_with_an_out_of_range_pane_does_nothing() {
        let mut state = state_ready_to_submit();

        FileVerifyController::start(&mut state, 1);

        assert!(state.ui.pending_file_verify.is_empty());
    }

    /// Control: in range with a target, it is submitted and goes onto the completion wait. If
    /// this does not pass, the test above would be green even when it "slips through".
    #[test]
    fn start_within_range_submits_the_job() {
        let mut state = state_ready_to_submit();

        FileVerifyController::start(&mut state, 0);

        assert_eq!(state.ui.pending_file_verify.len(), 1);
        assert!(
            state
                .ui
                .pending_file_verify
                .values()
                .all(|p| !p.signature_checked),
            "signature verification is not done because it is inside an archive"
        );
    }
}
