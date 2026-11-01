use crate::presentation::dialogs::duplicate_dialog::DeleteTarget;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
};
use windows::core::PCWSTR;

/// The progress dialog. **UI thread only; it does not require `Send` / `Sync`** (#2036).
///
/// The implementation shares ownership of the window and an `Rc<RefCell<…>>`
/// (`file_progress_dialog`). Both the `Rc` reference count and the `RefCell` borrow state are
/// **non-atomic**, so touching them from another thread is a data race. Adding `Send + Sync` here
/// would make the implementation back that lie with an `unsafe impl`, and **safe code that merely
/// moves a `Box<dyn ProgressDialog>` to another thread and drops it could reach undefined
/// behavior** — neither `Drop` nor a clone passes through an `unsafe` block.
///
/// That the bound is not needed has been confirmed by measurement. `DialogService` is shared as an
/// `Arc<dyn DialogService>`, so it needs `Send + Sync`, but this one is merely placed in
/// `WindowState.ui` as a `Box<dyn>`. **If you are tempted to add it back, first find out who wants
/// to carry it across threads.**
pub trait ProgressDialog {
    fn show(
        &mut self,
        title: &str,
        operation: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> anyhow::Result<()>;
    fn set_progress(&self, info: &crate::domain::file_system::ProgressInfo);
    /// Updates the text of the operation label (the title line).
    /// Called when the remaining count of the Exclusive queue changes.
    fn set_operation_label(&self, text: &str);
    /// Updates the transfer rate / remaining time line (#904). For a transfer that cannot be
    /// estimated yet or has no byte progress, an empty string is passed and the line stays empty.
    fn set_rate(&self, text: &str);
    /// Actually shows the dialog (called when the first progress arrives).
    fn reveal(&self);
    fn close(&mut self);
}

pub trait DialogService: Send + Sync {
    /// Shows an error message dialog.
    fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str);

    /// Shows a confirmation dialog (Yes/No) and returns true on Yes.
    fn show_confirm_dialog(&self, parent: Option<HWND>, title: &str, message: &str) -> bool;

    /// A confirmation dialog (Yes/No) shown **while another app is in the foreground**. Returns
    /// true on Yes (#1458).
    ///
    /// The write-back confirmation of a remote edit, shown right after saving in an external
    /// editor, is such a case. What the user is working in is the editor, and NextFiler is in the
    /// background — shown normally, it cannot come to the front because of Windows' restrictions on
    /// bringing a window to the foreground, and **it hides behind the editor, so it looks as if
    /// "nothing appears"** (confirmed on a real machine: after saving in Notepad, the confirmation
    /// opened under Notepad). It is shown topmost (`MB_TOPMOST`) so that it is visible above the
    /// other apps, and it also asks for the foreground (`MB_SETFOREGROUND`; if that is not allowed,
    /// the taskbar button flashes instead).
    ///
    /// The default is the same as [`show_confirm_dialog`](Self::show_confirm_dialog) (a mock
    /// returns the answer).
    fn show_confirm_dialog_over_other_apps(
        &self,
        parent: Option<HWND>,
        title: &str,
        message: &str,
    ) -> bool {
        self.show_confirm_dialog(parent, title, message)
    }

    /// Shows an input dialog.
    #[allow(clippy::too_many_arguments)]
    fn show_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>>;

    /// An input dialog for typing the location of a folder (the destination of a partial
    /// extraction, and so on). Opens the same dialog as [`show_input_dialog`], with subfolder
    /// completion (#2317) attached.
    ///
    /// The completion also expands the parent of a folder alias (#2706). **Only a caller that also
    /// passes the confirmed value through `dest_location_or_warn` (alias expansion) may use it** —
    /// otherwise the location shown as a candidate and the location written on confirmation
    /// disagree (#1461).
    ///
    /// The entry point is separate from the uses that type a name (rename, duplicate name, tab
    /// name) so that the completion is attached only to the input of a location. The default
    /// implementation delegates to [`show_input_dialog`], which has no completion (an
    /// implementation for tests has no completion, so the records also gather at the same entry
    /// point).
    ///
    /// [`show_input_dialog`]: Self::show_input_dialog
    #[allow(clippy::too_many_arguments)]
    fn show_folder_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        self.show_input_dialog(
            parent,
            title,
            initial_value,
            history,
            h_font,
            history_manager,
            registered_folder_manager,
        )
    }

    /// Name input for duplicating a single item (#2677). Opens the same dialog as
    /// [`show_input_dialog`] with one more row for the number of copies, and returns
    /// `(name, the string of the copies field)`. Interpreting the number is up to the caller
    /// (`parse_duplicate_count`).
    ///
    /// The default implementation delegates to [`show_input_dialog`], which has no such field, and
    /// returns `"1"` as the number of copies (so an implementation for tests behaves as the
    /// conventional single copy even if it has none of its own).
    ///
    /// [`show_input_dialog`]: Self::show_input_dialog
    #[allow(clippy::too_many_arguments)]
    fn show_duplicate_name_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .show_input_dialog(
                parent,
                title,
                initial_name,
                history,
                h_font,
                history_manager,
                registered_folder_manager,
            )?
            .map(|name| (name, "1".to_string())))
    }

    /// Shows the new-folder creation dialog (#1412 / #1483).
    ///
    /// It is a separate entry point from `show_input_dialog` so that the
    /// "Move the selected items into it" check box and Shift+Enter are attached **only to
    /// new-folder creation**. Adding them to the shared input dialog would leave room for the
    /// Enter of a rename or of an extraction destination to turn into something else through a
    /// modifier key.
    ///
    /// If `offer_move` is false the move check box is not shown, and the second element of the
    /// return value is always false. `move_initially_checked` is true when the dialog was opened
    /// from the dedicated command.
    ///
    /// The "Open the new folder after creating it" row (#1483) is **always shown**.
    /// `enter_initially_checked` is the previous choice (the setting
    /// `last_create_dir_enter_created`), and the third element of the return value is the check
    /// state at confirmation.
    #[allow(clippy::too_many_arguments)]
    fn show_create_dir_dialog(
        &self,
        parent: HWND,
        title: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>>;

    /// Shows the compress dialog (#866 / #1650 / #1454). Besides the input field for the archive
    /// name, it has a format combo, a compression level combo and a password field.
    ///
    /// Every field of the return value
    /// ([`CompressChoice`](crate::presentation::dialogs::file_operation_dialog::CompressChoice))
    /// is a **value that was on screen**. Reconciling a hand-typed extension with a disagreeing
    /// combo is done by the caller ([`ArchiveFormat::resolve_for_name`]). **The password never
    /// reaches the history.**
    #[allow(clippy::too_many_arguments)]
    fn show_compress_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_format: crate::domain::archive_format::ArchiveFormat,
        initial_level: crate::domain::archive_format::CompressionLevel,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CompressChoice>>;

    /// Shows the extraction destination dialog (#1364). It is the input field for the destination
    /// with one more row: the "Skip the top folder if the archive contains only one" check box
    /// (do not create that level if the archive holds nothing but a single folder).
    ///
    /// It is a separate entry point from `show_input_dialog` for the same reason as
    /// `show_create_dir_dialog`: the check box is attached **only to this use**.
    /// `initially_checked` is the previous choice (the setting `last_extract_skip_single_root`).
    /// The second element of the return value is the check state at confirmation.
    #[allow(clippy::too_many_arguments)]
    fn show_extract_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initially_checked: bool,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, bool)>>;

    /// Shows the destination input dialog for copy / move (#2017). It is the input field for the
    /// destination with one more row: a "Conflict" combo (the policy for a same-name conflict, for
    /// that one transfer only).
    ///
    /// It is a separate entry point from `show_input_dialog` for the same reason as
    /// `show_extract_dialog`: the combo is attached **only to this use**. `initial_policy` is the
    /// current value of the setting `[file_operations] unattended`. The second element of the
    /// return value is the policy that was selected at confirmation (`None` = ask).
    ///
    /// If `rename_from` is given, a "Name" row (#1473 copy / move under another name) is placed
    /// above the combo, and its initial value is that source name. `new_name` in the return value
    /// is the string of the name field at confirmation, or `None` if there is no such row (how an
    /// empty name or a name equal to the source is treated is the caller's rule).
    #[allow(clippy::too_many_arguments)]
    fn show_transfer_dest_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_policy: Option<crate::domain::job_ui::UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<
            crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
        >,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<
        Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
    >;

    /// Destination input for link creation (#1342). It comes with a "Type" combo and a "Store the
    /// target as a relative path (symbolic links only)" check. `None` is cancel.
    #[allow(clippy::too_many_arguments)]
    fn show_create_link_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_mode: crate::domain::link::LinkMode,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>>;

    /// Asks for the password of an encrypted archive (#1397 / #2177). `None` is abort (cancel or
    /// close).
    ///
    /// `archive_name` is the file name of the archive (not a path). `prompt` selects the wording
    /// ([`ArchivePasswordPrompt`](crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt)).
    /// **The input is not kept in the history**, so this is a separate entry point from
    /// `show_input_dialog`.
    fn show_archive_password_dialog(
        &self,
        parent: HWND,
        archive_name: &str,
        prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String>;

    /// Asks for the exclude patterns of copy / move with exclusion (#1406). `None` is abort (cancel
    /// or close).
    ///
    /// The edit part is an editable COMBOBOX — `history` is listed from the top and `initial` is
    /// the initial value. The return value is the string of the edit part as it is (not trimmed).
    /// Parsing ([`ExcludePatterns::parse`]) and saving to the history are done by the caller.
    ///
    /// [`ExcludePatterns::parse`]: crate::domain::exclude_patterns::ExcludePatterns::parse
    fn show_exclude_pattern_dialog(
        &self,
        parent: HWND,
        is_move: bool,
        initial: &str,
        history: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String>;

    /// Asks for the settings of the list export (#1366). `None` is abort (cancel or close).
    ///
    /// `request` is the description of the target fixed at the moment of the press (the count,
    /// whether there are folders, whether recursion is possible), and `initial` is the initial
    /// state.
    fn show_export_list_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
        initial: &crate::application::list_export::ExportOptions,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::list_export::ExportOptions>;

    /// Lets the user choose the output destination of the list export (#1366)
    /// (`IFileSaveDialog`). `None` is abort. The overwrite confirmation for an existing file is
    /// done inside it.
    fn choose_export_list_path(
        &self,
        parent: HWND,
        format: crate::application::list_export::ExportFormat,
    ) -> Option<std::path::PathBuf>;

    /// Shows the split dialog (#868). Besides the input field for the base name of the parts, it
    /// has an **editable** combo for the split size.
    ///
    /// `size_choices` are the display strings of the presets listed in the drop-down, passed with
    /// the translations of the notes already resolved (the domain does not depend on i18n here).
    ///
    /// The return value is a pair of "the entered base name" and "the string of the size field".
    /// It is returned as a string so that a preset that was selected and one that was typed by
    /// hand are interpreted by the same single parser. How a spelling that cannot be read is
    /// treated is up to the caller.
    #[allow(clippy::too_many_arguments)]
    fn show_split_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_size: &str,
        size_choices: &[String],
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>>;

    /// Creates a progress dialog (returns the single-file dialog when total_items == 1).
    ///
    /// `job_id` is used to identify the target job when the Cancel button is pressed.
    ///
    /// `slot` is the step of the cascade display (#2021). One progress dialog appears per job, so
    /// the second and later ones opened at the same time are shifted from the center of the parent
    /// toward the lower right by the number of steps (0 is the center). The caller decides the
    /// step — only `FileOperationController` knows the set of windows that are open.
    fn create_progress_dialog(
        &self,
        parent: HWND,
        total_items: usize,
        job_id: crate::application::job_manager::JobId,
        slot: usize,
    ) -> Box<dyn ProgressDialog>;

    /// Shows the rename dialog.
    fn show_rename_dialog(
        &self,
        parent: HWND,
        current_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>>;

    /// Shows the batch rename dialog (#935). If Execute is chosen, it returns the computed
    /// [`RenamePlan`](crate::application::batch_rename::RenamePlan); if a named preset (#1452) was
    /// saved or deleted, it returns the new list of them (the two are independent).
    ///
    /// `items` is a sequence of `(path, display name)`, and `fs` is used to detect conflicts with
    /// existing files. `presets` is the list of presets read from the settings.
    /// `metadata_resolver` is the reader for the values of the metadata tokens (#2573), used by the
    /// dialog's own worker.
    fn show_batch_rename_dialog(
        &self,
        parent: HWND,
        items: Vec<(std::path::PathBuf, String)>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        metadata_resolver: Option<
            std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        >,
    ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome;

    /// Shows the dialog for choosing the criteria of the folder comparison mark (#861).
    ///
    /// `other_path` is the display path of the comparison partner (the opposite pane), and
    /// `initial` is the initial value of the check boxes. On OK it returns the chosen criteria; on
    /// cancel, `None`.
    fn show_folder_compare_dialog(
        &self,
        parent: HWND,
        other_path: &str,
        initial: crate::application::folder_compare::CompareCriteria,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_compare::CompareCriteria>;

    /// Asks for the pre-scan options of the duplicate file search (how to search, and the
    /// filtering) (#1466).
    ///
    /// On OK it returns the chosen [`DuplicateOptions`](crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions);
    /// on cancel, `None`.
    fn show_duplicate_options_dialog(
        &self,
        parent: HWND,
        request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>;

    /// Shows the pre-execution preview of the folder sync (#940 / #1383).
    ///
    /// `request.scan` is the scanned difference (independent of the mode). If Execute is chosen,
    /// the [`SyncPlan`](crate::application::folder_sync::SyncPlan) being shown at that moment is
    /// returned as it is in `Execute`. Because the returned plan is executed as it is, "preview =
    /// what is executed" is preserved. If "Compare content (rescans)" is toggled it returns
    /// `Rescan`, and if the dialog is closed, `Cancel` (also `Cancel` when showing it fails).
    fn show_sync_preview_dialog(
        &self,
        parent: HWND,
        request: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewRequest<'_>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome;

    /// Shows the result of the file verification (#643).
    ///
    /// `entries` are the results already computed by `FileHashJob`, and the dialog only displays
    /// and checks them (it computes nothing inside, so it does not freeze). It only closes, so it
    /// has no return value.
    fn show_file_verify_dialog(
        &self,
        parent: HWND,
        entries: Vec<crate::application::file_hash::FileHashEntry>,
        signature_checked: bool,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    );

    /// Asks for the contents of the batch file creation (#2678). `None` is abort (cancel or
    /// close).
    fn show_bulk_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice>;

    /// Asks for the settings of the checksum file creation (#1391). `None` is abort (cancel or
    /// close).
    fn show_checksum_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice>;

    /// Shows the result of the verification against a checksum file (#1391). `outcome` is the
    /// result already fixed by `VerifyChecksumJob`, and the dialog only displays it. It only
    /// closes, so it has no return value.
    fn show_checksum_verify_dialog(
        &self,
        parent: HWND,
        outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    );

    /// Asks for the settings of the text character encoding / line ending conversion (#1369).
    /// `request` is the detection result of `AnalyzeTextJob`, and the dialog neither reads nor
    /// writes. `None` is abort.
    fn show_text_convert_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice>;

    /// Shows the preview of the automatic sorting into folders with similar names (#1368) and
    /// returns the confirmed sorting. The dialog does not transfer. `None` is abort.
    fn show_similar_sort_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice>;

    /// Shows the result of the duplicate file search (#879) and, if deletion is chosen, returns
    /// the targets as `(path, display name)`.
    ///
    /// `scan` is the result already determined by `DuplicateScanJob`, and the dialog only displays
    /// and selects (it neither reads nor deletes inside, so it does not freeze). Executing the
    /// deletion is handed by the caller to the existing delete route — so that the confirmation
    /// dialog, the Recycle Bin and Undo are not rebuilt here.
    fn show_duplicate_dialog(
        &self,
        parent: HWND,
        scan: crate::application::duplicate_finder::DuplicateScan,
        root_label: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<Vec<DeleteTarget>>;

    /// Shows the delete confirmation dialog (a simple message for one item, a custom dialog for
    /// several).
    ///
    /// `permanent` is whether this is a permanent deletion that bypasses the Recycle Bin (#862).
    /// To convey that the operation cannot be undone, a different wording from normal deletion is
    /// shown. `summary` is the heading of a conditional deletion (#2240). If it is `Some`, it is
    /// shown instead of the default heading.
    fn show_delete_confirm_dialog(
        &self,
        parent: HWND,
        items: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool;

    /// Shows the bookmark list dialog.
    /// action_label: the label of the execute button (if None, the default "Go")
    /// Return value: (the chosen item or None, whether there was a change). Only when
    /// `action_label` is `Some` (opened as a transfer destination) can [Browse Tree…]
    /// (`RegisteredFolderPick::Cascade`, #1359) be returned.
    fn show_registered_folder_dialog(
        &self,
        parent: HWND,
        manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        action_label: Option<String>,
    ) -> (
        Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
        bool,
    );

    /// Shows the overwrite confirmation dialog (for cross-FS copy / move).
    ///
    /// `conflict` is the material for comparing the copy source and the copy destination (#801).
    /// A field that could not be obtained is passed as `None`, and the dialog omits that row.
    fn show_overwrite_confirm_dialog(
        &self,
        parent: HWND,
        conflict: &crate::domain::job_ui::ConflictInfo,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
}

pub struct WindowsDialogService;

/// Shows a Yes/No `MessageBoxW` and returns true on Yes.
fn confirm_yes_no(
    parent: Option<HWND>,
    title: &str,
    message: &str,
    style: MESSAGEBOX_STYLE,
) -> bool {
    use crate::utils::windows::to_pcwstr;

    let title_w = to_pcwstr(title);
    let message_w = to_pcwstr(message);

    // SAFETY: The two wide strings are NUL-terminated and live for the duration of the call.
    unsafe {
        MessageBoxW(
            parent,
            PCWSTR(message_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
        ) == IDYES
    }
}

impl DialogService for WindowsDialogService {
    fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str) {
        crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
            parent.unwrap_or_default(),
            title,
            message,
        );
    }

    fn show_confirm_dialog(&self, parent: Option<HWND>, title: &str, message: &str) -> bool {
        confirm_yes_no(parent, title, message, MB_YESNO | MB_ICONQUESTION)
    }

    fn show_confirm_dialog_over_other_apps(
        &self,
        parent: Option<HWND>,
        title: &str,
        message: &str,
    ) -> bool {
        confirm_yes_no(
            parent,
            title,
            message,
            MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    }

    fn show_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show(title, initial_value, history, h_font)
    }

    fn show_folder_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // This is a destination dialog that also expands aliases on confirmation, so the
        // completion is aligned too (#2706).
        .with_location_aliases();
        dialog.show(title, initial_value, history, h_font)
    }

    fn show_duplicate_name_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_duplicate(title, initial_name, history, h_font)
    }

    fn show_create_dir_dialog(
        &self,
        parent: HWND,
        title: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_create_dir(
            title,
            history,
            h_font,
            offer_move,
            move_initially_checked,
            enter_initially_checked,
        )
    }

    fn show_compress_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_format: crate::domain::archive_format::ArchiveFormat,
        initial_level: crate::domain::archive_format::CompressionLevel,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CompressChoice>>
    {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_compress(
            title,
            initial_name,
            initial_format,
            initial_level,
            history,
            h_font,
        )
    }

    fn show_extract_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initially_checked: bool,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, bool)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // This is a destination dialog that also expands aliases on confirmation, so the
        // completion is aligned too (#2706).
        .with_location_aliases();
        dialog.show_extract(title, initial_value, initially_checked, history, h_font)
    }

    fn show_transfer_dest_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_policy: Option<crate::domain::job_ui::UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<
            crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
        >,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<
        Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
    > {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // This is a destination dialog that also expands aliases on confirmation, so the
        // completion is aligned too (#2706).
        .with_location_aliases();
        dialog.show_transfer_dest(
            title,
            initial_value,
            initial_policy,
            rename_from,
            initial_verify,
            history,
            h_font,
        )
    }

    fn show_create_link_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        initial_mode: crate::domain::link::LinkMode,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>>
    {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        )
        .with_path_completion(parent)
        // This is a destination dialog that also expands aliases on confirmation, so the
        // completion is aligned too (#2706).
        .with_location_aliases();
        dialog.show_create_link(title, initial_value, initial_mode, history, h_font)
    }

    fn show_archive_password_dialog(
        &self,
        parent: HWND,
        archive_name: &str,
        prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        crate::presentation::dialogs::archive_password_dialog::ArchivePasswordDialog::new(parent)
            .show(archive_name, prompt, h_font)
    }

    fn show_exclude_pattern_dialog(
        &self,
        parent: HWND,
        is_move: bool,
        initial: &str,
        history: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        crate::presentation::dialogs::exclude_pattern_dialog::ExcludePatternDialog::new(parent)
            .show(is_move, initial, history, h_font)
    }

    fn show_export_list_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
        initial: &crate::application::list_export::ExportOptions,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::list_export::ExportOptions> {
        crate::presentation::dialogs::export_list_dialog::ExportListDialog::new(parent)
            .show(request, initial, h_font)
    }

    fn choose_export_list_path(
        &self,
        parent: HWND,
        format: crate::application::list_export::ExportFormat,
    ) -> Option<std::path::PathBuf> {
        crate::presentation::dialogs::export_list_dialog::choose_export_path(parent, format)
    }

    fn show_split_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_name: &str,
        initial_size: &str,
        size_choices: &[String],
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_with_size(
            title,
            initial_name,
            initial_size,
            size_choices,
            history,
            h_font,
        )
    }

    fn create_progress_dialog(
        &self,
        parent: HWND,
        total_items: usize,
        job_id: crate::application::job_manager::JobId,
        slot: usize,
    ) -> Box<dyn ProgressDialog> {
        if total_items == 1 {
            Box::new(
                crate::presentation::dialogs::file_progress_dialog::SingleFileProgressDialog::new(
                    parent, job_id, slot,
                ),
            )
        } else {
            Box::new(
                crate::presentation::dialogs::file_progress_dialog::MultiFileProgressDialog::new(
                    parent, job_id, slot,
                ),
            )
        }
    }

    fn show_rename_dialog(
        &self,
        parent: HWND,
        current_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let title = crate::fl!("toolbar-rename");
        // Go through the rename-only entry point rather than the generic input dialog
        // (`show_input_dialog`) — so that the Assist button and `Alt+F/W/E` (#2676) are not shown
        // for inputs such as a duplicate name or a tab name.
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show_rename(&title, current_name, history, h_font)
    }

    fn show_batch_rename_dialog(
        &self,
        parent: HWND,
        items: Vec<(std::path::PathBuf, String)>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        metadata_resolver: Option<
            std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        >,
    ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
        crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialog::show(
            parent,
            items,
            fs,
            presets,
            h_font,
            metadata_resolver,
        )
    }

    fn show_folder_compare_dialog(
        &self,
        parent: HWND,
        other_path: &str,
        initial: crate::application::folder_compare::CompareCriteria,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_compare::CompareCriteria> {
        let dialog =
            crate::presentation::dialogs::folder_compare_dialog::FolderCompareDialog::new(parent);
        dialog
            .show(other_path, initial, h_font)
            .inspect_err(|e| log::error!("Failed to show the folder compare dialog: {e}"))
            .ok()
            .flatten()
    }

    fn show_duplicate_options_dialog(
        &self,
        parent: HWND,
        request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions> {
        crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsDialog::new(parent)
            .show(request, h_font)
            .inspect_err(|e| log::error!("Failed to show the duplicate search options dialog: {e}"))
            .ok()
            .flatten()
    }

    fn show_sync_preview_dialog(
        &self,
        parent: HWND,
        request: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewRequest<'_>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome {
        crate::presentation::dialogs::sync_preview_dialog::SyncPreviewDialog::new(parent)
            .show(request, h_font)
            .inspect_err(|e| log::error!("Failed to show the sync preview dialog: {e}"))
            .unwrap_or_default()
    }

    fn show_file_verify_dialog(
        &self,
        parent: HWND,
        entries: Vec<crate::application::file_hash::FileHashEntry>,
        signature_checked: bool,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        if let Err(e) = crate::presentation::dialogs::file_verify_dialog::FileVerifyDialog::new(
            parent,
        )
        .show(entries, signature_checked, h_font)
        {
            log::error!("Failed to show the file verification dialog: {e}");
        }
    }

    fn show_bulk_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice> {
        crate::presentation::dialogs::bulk_create_dialog::BulkCreateDialog::new(parent)
            .show(request, h_font)
    }

    fn show_checksum_create_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice> {
        crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateDialog::new(parent)
            .show(request, h_font)
    }

    fn show_text_convert_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice> {
        crate::presentation::dialogs::text_convert_dialog::TextConvertDialog::new(parent)
            .show(request, h_font)
    }

    fn show_similar_sort_dialog(
        &self,
        parent: HWND,
        request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice> {
        crate::presentation::dialogs::similar_sort_dialog::SimilarSortDialog::new(parent)
            .show(request, h_font)
    }

    fn show_checksum_verify_dialog(
        &self,
        parent: HWND,
        outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        if let Err(e) =
            crate::presentation::dialogs::checksum_verify_dialog::ChecksumVerifyDialog::new(parent)
                .show(outcome, h_font)
        {
            log::error!("Failed to show the checksum verification dialog: {e}");
        }
    }

    fn show_duplicate_dialog(
        &self,
        parent: HWND,
        scan: crate::application::duplicate_finder::DuplicateScan,
        root_label: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<Vec<DeleteTarget>> {
        crate::presentation::dialogs::duplicate_dialog::DuplicateDialog::new(parent)
            .show(scan, root_label, h_font)
            .inspect_err(|e| log::error!("Failed to show the duplicate files dialog: {e}"))
            .ok()
            .flatten()
    }

    fn show_delete_confirm_dialog(
        &self,
        parent: HWND,
        items: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool {
        if items.is_empty() {
            return false;
        }
        let dialog =
            crate::presentation::dialogs::delete_confirm_dialog::DeleteConfirmDialog::new(parent);
        dialog.show(items, h_font, permanent, summary)
    }

    fn show_registered_folder_dialog(
        &self,
        parent: HWND,
        manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        action_label: Option<String>,
    ) -> (
        Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
        bool,
    ) {
        let dialog =
            crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderDialog::new(
                parent,
            );
        dialog.show(manager, h_font, action_label)
    }

    fn show_overwrite_confirm_dialog(
        &self,
        parent: HWND,
        conflict: &crate::domain::job_ui::ConflictInfo,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
        let dialog =
            crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteConfirmDialog::new(
                parent,
            );
        dialog.show(conflict, h_font, show_all_buttons)
    }
}
