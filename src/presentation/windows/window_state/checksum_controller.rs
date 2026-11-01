//! The command bodies for creating checksum files and verifying them in bulk (#1391).
//!
//! Flow (create):
//!
//! 1. [`start_create`](ChecksumController::start_create) — fixes the target at the moment of the
//!    press (the selected files) and the output destination, and posts
//!    [`ModalDialogKind::ChecksumCreate`].
//! 2. [`open_create`](ChecksumController::open_create) (the delivery target) — the options dialog
//!    → submit the job.
//! 3. [`on_create_complete`](ChecksumController::on_create_complete) — shows the number of files
//!    created in a toast.
//!
//! Flow (verify): [`start_verify`](ChecksumController::start_verify) submits the job, and on the
//! completion notification [`on_verify_complete`](ChecksumController::on_verify_complete) posts the
//! result dialog (the same "submit and return → continue on completion" as file verification
//! #643).
//!
//! The format and parsing live in [`checksum_file`](crate::application::checksum_file); the
//! computation, the writing and the name resolution belong to the jobs (`CreateChecksumJob` /
//! `VerifyChecksumJob`). This module is only responsible for "what is the target", "in which
//! locations is the command accepted" and "how the dialogs are interposed".

use super::{FileOperationController, FileVerifyController, OpLabel, WindowState, popup_host};
use crate::application::checksum_file::{ChecksumCreateOutcome, ChecksumVerifyOutcome};
use crate::application::file_hash::HashTarget;
use crate::application::job_manager::JobId;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::checksum_create_dialog::{
    ChecksumCreateChoice, ChecksumCreateRequest,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The material of a create, fixed at the moment of the press (carried by
/// [`ModalDialogKind::ChecksumCreate`]).
///
/// **The target and the output destination are fixed here and carried by value** (the same
/// practice as the list export #1366). Even if an enumeration completes before the delivery and
/// the selection shifts, what is computed is the files at the moment of the press.
pub struct ChecksumCreateModal {
    pub dialog: ChecksumCreateRequest,
    pub items: Vec<HashTarget>,
    pub fs: Arc<dyn FileSystem>,
    /// The output destination (the FS boundary path of the pane's current location).
    pub dest_dir: PathBuf,
}

/// The receiver for the result of a running create job. It is looked up on the completion
/// notification (`op_type = CREATE_CHECKSUM`).
pub struct PendingCreateChecksum {
    pub outcome: Arc<Mutex<Option<ChecksumCreateOutcome>>>,
}

/// The receiver for the result of a running verify job. It is looked up on the completion
/// notification (`op_type = VERIFY_CHECKSUMS`) and carried to the result dialog.
pub struct PendingVerifyChecksum {
    pub outcome: Arc<Mutex<ChecksumVerifyOutcome>>,
}

pub struct ChecksumController;

impl ChecksumController {
    /// The body of `IDM_TOOLS_CREATE_CHECKSUM`.
    ///
    /// **If the location is not writable, refuse before showing the dialog** (on top of the
    /// condition of `can_write_to_current`, it is limited to file systems that can guarantee an
    /// exclusive new creation — the local one). The menu dimming stops at `needs_target`, and the
    /// keys of `[keybindings]` do not pass through it (the same relation as split and merge). If
    /// the flow went on to the dialog inside an archive and the job then failed with
    /// `Unsupported`, it would not tell what to fix.
    pub fn start_create(state: &mut WindowState, window: HWND, pane_index: usize) {
        match Self::create_modal(state, pane_index) {
            Ok(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            Err(message) => Self::toast_warn(state, message),
        }
    }

    /// Builds the material to post. When it refuses, the error is the text of the reason.
    pub(crate) fn create_modal(
        state: &WindowState,
        pane_index: usize,
    ) -> Result<ModalDialogKind, String> {
        let Some((fs, items)) = FileVerifyController::collect_targets(state, pane_index) else {
            return Err(crate::fl!("toast-checksum-no-files"));
        };
        if items.is_empty() {
            return Err(crate::fl!("toast-checksum-no-files"));
        }
        // Refuse file links (symbolic links, SFTP / FTP links, opaque reparse points).
        // Verification does not follow links (#2634), so writing a line that hashed the link target
        // would make the checksum file we created unverifiable by ourselves, ending in "Cannot
        // resolve location". Silently dropping them would produce an artifact that looks as if
        // everything was checked while only part was, so the whole request is refused with the
        // name. Folder links (junctions, etc.) are dropped as folders by `collect_targets`.
        if let Some(link) = state.ui.pane_manager.panes[pane_index]
            .get_selected_file_items()
            .into_iter()
            .find(|item| {
                !item.is_dir()
                    && (item.file_type == crate::domain::file_system::FileType::Symlink
                        || item.is_opaque_reparse_point())
            })
        {
            return Err(crate::fl!("toast-checksum-create-link", name = link.name));
        }
        let current = state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .clone();
        // Only a file system whose `create_file` is guaranteed not to change an existing file can
        // create it (`WritableFileSystem::supports_exclusive_create`; FTP and archives are out).
        // On a file system without that guarantee, `create_file` may empty an existing file, which
        // would destroy a same-named file that appeared during the computation.
        let exclusive = fs
            .as_writable()
            .is_some_and(|w| w.supports_exclusive_create());
        if !exclusive || current.is_synthetic_view() {
            return Err(crate::fl!("toast-checksum-create-unsupported"));
        }
        let dialog = ChecksumCreateRequest {
            file_count: items.len(),
            single_name: (items.len() == 1).then(|| items[0].name.clone()),
            folder_name: folder_name_for_default(&current),
        };
        Ok(ModalDialogKind::ChecksumCreate {
            request: Box::new(ChecksumCreateModal {
                dialog,
                items,
                fs,
                dest_dir: current.fs_boundary_path(),
            }),
        })
    }

    /// Shows the options dialog and, once confirmed, submits the job (the delivery target of
    /// [`ModalDialogKind::ChecksumCreate`]).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`):
    /// 1. **Before opening** — take the font and the service **by value**.
    /// 2. **While modal** — zero borrows.
    /// 3. **After closing** — re-acquire and submit.
    ///
    /// # Safety
    ///
    /// `window` must be the main window, and this must be called from the UI thread.
    pub unsafe fn open_create(window: HWND, modal: ChecksumCreateModal) {
        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. While modal: zero borrows of `WindowState` ---
        let choice = dialog_service.show_checksum_create_dialog(window, &modal.dialog, h_font);

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            // A name that cannot be written in the chosen format (`/` in every format, a leading
            // `;` in SFV, `\` or a line break, a trailing space) is refused with its reason before
            // the job is submitted. The job's `InvalidFileName` can only say "Invalid file name",
            // which does not convey that the same name could be written in SHA-256 (confirmed on a
            // real machine).
            if let Some((_, reason)) = crate::application::checksum_file::unrepresentable_name(
                choice.format,
                modal.items.iter().map(|i| i.name.as_str()),
            ) {
                Self::toast_warn(state, unrepresentable_toast(reason));
                return;
            }
            // An output name that does not become a name directly under the output destination (one
            // file per file where the input name contains `:` or `\`; a name given for one combined
            // file that contains `/`, `\` or `:`, etc.) is also refused with its reason, ahead of
            // the job's reasonless `InvalidFileName` (#2664).
            if let Some(unplaceable) = crate::application::checksum_file::unplaceable_output(
                choice.format,
                &choice.mode,
                modal.items.iter().map(|i| i.name.as_str()),
            ) {
                Self::toast_warn(state, unplaceable_toast(unplaceable));
                return;
            }
            Self::submit_create(state, modal, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// Submits the create job and notes the receiver to look up on completion.
    ///
    /// No history context is registered — there is no reverse operation that deletes the created
    /// files, and on completion `is_recordable_mutation` pushes an entry that is "record only"
    /// (the same as split and merge).
    pub(crate) fn submit_create(
        state: &mut WindowState,
        modal: ChecksumCreateModal,
        choice: ChecksumCreateChoice,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(None));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = modal.items.iter().map(|i| i.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-create-checksum"))
                .with_target(summarize_targets(&names, None)),
        );
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_create_checksum(
                modal.items,
                modal.fs,
                modal.dest_dir,
                choice.format,
                choice.mode,
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_create_checksum
                .insert(id, PendingCreateChecksum { outcome });
        }
        job_id
    }

    /// Reports the count when the create job completes. Only on success — a failure is reported by
    /// the error notification (the generic route), and a cancel is already expressed by the user's
    /// own intent.
    pub fn on_create_complete(
        state: &mut WindowState,
        pending: PendingCreateChecksum,
        result: &Result<(), AppError>,
    ) {
        if result.is_err() {
            return;
        }
        let count = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |o| o.written.len());
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-checksum-created",
                count = count
            )));
        }
    }

    /// The body of `IDM_TOOLS_VERIFY_CHECKSUM`. Submits a job that verifies against the chosen
    /// checksum files.
    ///
    /// The base of the names is **the pane's current location**. Every chosen file sits directly
    /// under the current location, so the relative paths written in them are resolved from there.
    /// A listing whose current location is not a real folder (search results, tags, cross-FS
    /// aggregation, section headings) is refused — its rows come from different folders so no base
    /// is defined, and re-fetching the listing of a pseudo file system turns into things like
    /// redoing the search (the same hole as the infinite recursion of #660).
    pub fn start_verify(state: &mut WindowState, pane_index: usize) {
        let Some((fs, sources)) = FileVerifyController::collect_targets(state, pane_index) else {
            return;
        };
        if sources.is_empty() {
            Self::toast_warn(state, crate::fl!("toast-checksum-no-files"));
            return;
        }
        let current = state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .clone();
        if !supports_verify_base(&current) {
            Self::toast_warn(state, crate::fl!("toast-checksum-verify-unsupported"));
            return;
        }
        let outcome = Arc::new(Mutex::new(ChecksumVerifyOutcome::default()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-verify-checksum"))
                .with_target(summarize_targets(&names, None)),
        );
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_verify_checksums(
                sources,
                fs,
                current.fs_boundary_path(),
                crate::infrastructure::preview_resolver::ansi_default(),
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_verify_checksum
                .insert(id, PendingVerifyChecksum { outcome });
        }
    }

    /// On the completion of the verify job, posts the result dialog. The caller invokes it after
    /// closing the progress dialog. **It posts here instead of opening** (#1942; the caller holds
    /// `&mut WindowState`, and the modal loop would overlap that borrow).
    pub fn on_verify_complete(window: HWND, pending: PendingVerifyChecksum) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::ChecksumVerify {
                pending: Box::new(pending),
            }),
        );
    }

    /// Shows the verification result (the delivery target of [`ModalDialogKind::ChecksumVerify`]).
    /// The 3 borrow segments are the same as [`open_create`](Self::open_create).
    ///
    /// # Safety
    ///
    /// `window` must be the main window, and this must be called from the UI thread.
    pub unsafe fn open_verify_result(window: HWND, pending: PendingVerifyChecksum) {
        let outcome = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // If nothing was collected (stopped right after submission, etc.) the list would be empty,
        // so do not show it.
        if outcome.rows.is_empty() && outcome.sources.is_empty() {
            return;
        }
        // Segment 1.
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
        // Segment 2.
        dialog_service.show_checksum_verify_dialog(window, outcome, h_font);
        // Segment 3.
        if let Some(state) = unsafe { popup_host::state_of(window) } {
            LayoutController::restore_focus(state);
        }
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

/// The toast for each reason a name cannot be written. It names which form cannot be written (the
/// toast wraps but is kept short enough to read through, so the guidance on the other formats goes
/// in the specification. Before #2772 it was cut off at about 27 characters).
fn unrepresentable_toast(reason: crate::application::checksum_file::Unrepresentable) -> String {
    use crate::application::checksum_file::Unrepresentable;
    match reason {
        Unrepresentable::Slash => crate::fl!("toast-checksum-slash"),
        Unrepresentable::CommentMark => crate::fl!("toast-checksum-sfv-unrepresentable"),
        Unrepresentable::BackslashOrNewline => {
            crate::fl!("toast-checksum-sfv-backslash-newline")
        }
        Unrepresentable::TrailingWhitespace => crate::fl!("toast-checksum-sfv-trailing-space"),
    }
}

/// The toast for each reason an output name cannot be placed (#2664). The name itself is not
/// included (before #2772 it was cut off at about 27 characters; it now wraps, but is kept short
/// enough to read through). That "it can be created if combined" in the one-file-per-file case
/// goes in the specification.
fn unplaceable_toast(reason: crate::application::checksum_file::UnplaceableOutput) -> String {
    use crate::application::checksum_file::UnplaceableOutput;
    match reason {
        UnplaceableOutput::PerFileSource => crate::fl!("toast-checksum-per-file-unplaceable"),
        UnplaceableOutput::CombinedName => crate::fl!("toast-checksum-combined-name-invalid"),
    }
}

/// The folder name used for the default file name when there are several files.
///
/// It is taken **only from the location's path (`VirtualPath`)**. Asking the file system for a
/// display name would make the UI thread wait on the network on a cloud. For locations that have
/// no name — directly under a drive, a cloud root, a server root, directly under a Seafile
/// library (the segment is the repo_id), an id segment without a name — it is `None`, and the
/// name falls back to `checksums` ([`default_output_name`]). Since #2627 extended creation beyond
/// the local file system, a remote folder also builds its default name from its name.
///
/// [`default_output_name`]: crate::application::checksum_file::default_output_name
fn folder_name_for_default(current: &VirtualPath) -> Option<String> {
    let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_string());
    match current {
        VirtualPath::Physical(p) if p.is_absolute() => {
            p.file_name().map(|n| n.to_string_lossy().into_owned())
        }
        // An id segment counts only when it comes with a name (without one, `file_name` returns the
        // id or a fixed service name).
        VirtualPath::GoogleDrive { segments }
        | VirtualPath::Box { segments }
        | VirtualPath::PCloud { segments } => {
            if current.is_root_location() {
                return None;
            }
            segments.last().and_then(|(_, name)| non_empty(name))
        }
        VirtualPath::Sftp { path, .. }
        | VirtualPath::Ftp { path, .. }
        | VirtualPath::WebDav { path, .. }
        | VirtualPath::Wpd { path, .. }
        | VirtualPath::S3 { path, .. } => path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .and_then(non_empty),
        // The first segment is the repo_id (not the library name), so only the levels below it.
        VirtualPath::Seafile { path, .. } => {
            let trimmed = path.trim_matches('/');
            match trimmed.split_once('/') {
                Some((_repo, inner)) => inner.rsplit('/').next().and_then(non_empty),
                None => None,
            }
        }
        // A MEGA segment is a node handle, not a name (at every level, #2536). A display name would
        // have to be asked of the file system and the UI thread would wait on the network, so the
        // default name falls back to `checksums`.
        VirtualPath::Mega { .. } => None,
        VirtualPath::OneDrive { .. }
        | VirtualPath::SharePoint { .. }
        | VirtualPath::Dropbox { .. } => {
            if current.is_root_location() {
                None
            } else {
                current.file_name().and_then(|n| non_empty(&n))
            }
        }
        _ => None,
    }
}

/// Whether the current location is a real folder that can serve as the base of the relative paths
/// written in a checksum file.
fn supports_verify_base(current: &VirtualPath) -> bool {
    if current.is_synthetic_view() || crate::application::navigator::is_cross_fs_listing(current) {
        return false;
    }
    !matches!(current, VirtualPath::Physical(p)
        if crate::application::navigator::is_section_root(&p.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// For each reason a name cannot be placed, the toast that names that form is chosen (#2664).
    #[test]
    fn unplaceable_toast_names_the_reason() {
        use crate::application::checksum_file::UnplaceableOutput::*;
        crate::tests::i18n::init_i18n();
        assert_eq!(
            unplaceable_toast(PerFileSource),
            crate::fl!("toast-checksum-per-file-unplaceable")
        );
        assert_eq!(
            unplaceable_toast(CombinedName),
            crate::fl!("toast-checksum-combined-name-invalid")
        );
        assert_ne!(
            crate::fl!("toast-checksum-per-file-unplaceable"),
            crate::fl!("toast-checksum-combined-name-invalid")
        );
    }

    /// For each reason, the toast that names that form is chosen (mixing up the match arms is not
    /// visible to the entry-point tests — the test harness has no toast).
    #[test]
    fn unrepresentable_toast_names_the_reason() {
        use crate::application::checksum_file::Unrepresentable::*;
        crate::tests::i18n::init_i18n();
        assert_eq!(
            unrepresentable_toast(Slash),
            crate::fl!("toast-checksum-slash")
        );
        assert_eq!(
            unrepresentable_toast(CommentMark),
            crate::fl!("toast-checksum-sfv-unrepresentable")
        );
        assert_eq!(
            unrepresentable_toast(BackslashOrNewline),
            crate::fl!("toast-checksum-sfv-backslash-newline")
        );
        assert_eq!(
            unrepresentable_toast(TrailingWhitespace),
            crate::fl!("toast-checksum-sfv-trailing-space")
        );
    }

    #[test]
    fn folder_name_for_local_paths() {
        assert_eq!(
            folder_name_for_default(&VirtualPath::from_physical(PathBuf::from(r"C:\work\dist"))),
            Some("dist".to_string())
        );
        // A drive root has no name → falls back to the default name.
        assert_eq!(
            folder_name_for_default(&VirtualPath::from_physical(PathBuf::from(r"C:\"))),
            None
        );
    }

    /// #2627: a remote folder also builds its default name from its name. A location that has no
    /// name (a root, a segment that is only an id, directly under a Seafile library) is `None`, and
    /// an id or a service name is not used as the name.
    #[test]
    fn folder_name_for_remote_paths_uses_the_folder_name_only_when_it_has_one() {
        let name = |s: &str| folder_name_for_default(&VirtualPath::from_string(s));
        assert_eq!(
            name("sftp://tester@127.0.0.1:2222/upload/dist"),
            Some("dist".into())
        );
        assert_eq!(name("sftp://tester@127.0.0.1:2222/"), None);
        assert_eq!(
            name("davs://alice@cloud.example.com:443/dav/dist"),
            Some("dist".into())
        );
        assert_eq!(
            name("s3http://key@127.0.0.1:9000/bucket/dist"),
            Some("dist".into())
        );
        assert_eq!(
            name("seafilehttp://h:8000/d0664aa4-3f97-4a7b-8164-edb48e5adc62/dist"),
            Some("dist".into())
        );
        assert_eq!(
            name("seafilehttp://h:8000/d0664aa4-3f97-4a7b-8164-edb48e5adc62"),
            None
        );
        assert_eq!(
            name("https://www.dropbox.com/home/Work"),
            Some("Work".into())
        );
        assert_eq!(name("https://www.dropbox.com/home"), None);
        assert_eq!(
            name("https://onedrive.live.com/Documents/folder"),
            Some("folder".into())
        );
        // A drive root (no `parent()`) is not used as a name. The personal drive root has 0 levels,
        // and `Documents` is the folder directly under it (#2790).
        assert_eq!(name("https://onedrive.live.com"), None);
        assert_eq!(
            name("https://onedrive.live.com/Documents"),
            Some("Documents".into())
        );
        assert_eq!(
            name("gdrive://root:Google%20Drive/abc123:dist"),
            Some("dist".into())
        );
        assert_eq!(name("gdrive://abc123"), None);
        assert_eq!(name("gdrive://root"), None);
        assert_eq!(name("box://0"), None);
    }

    /// A real folder (local, inside an archive, connection file system) can serve as the base, but
    /// search results, cross-FS aggregation and section headings cannot.
    #[test]
    fn verify_base_rejects_listings_without_a_single_folder() {
        assert!(supports_verify_base(&VirtualPath::from_physical(
            PathBuf::from(r"C:\work")
        )));
        assert!(supports_verify_base(&VirtualPath::from_archive(
            PathBuf::from(r"C:\work\dist.zip"),
            PathBuf::new(),
        )));
        assert!(supports_verify_base(&VirtualPath::from_string(
            "sftp://user@host:22/srv"
        )));
        for pseudo in ["pinned://", "drives://"] {
            assert!(
                !supports_verify_base(&VirtualPath::from_physical(Path::new(pseudo).into())),
                "{pseudo}"
            );
        }
    }
}
