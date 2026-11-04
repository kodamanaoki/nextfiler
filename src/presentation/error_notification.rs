use crate::domain::error::{AppError, ErrorDetail, ErrorSeverity};
use crate::presentation::components::toast_notification::{ToastManager, ToastOptions};
use crate::presentation::dialogs::service::DialogService;
use windows::Win32::Foundation::HWND;

/// The presenter in charge of error notifications to the UI
pub struct ErrorPresenter;

impl ErrorPresenter {
    /// Converts an `AppError` into a localized message.
    /// The mapping variant → (key, arguments) takes `AppError::message_key()` /
    /// `message_args()` as its only source and is not enumerated again here.
    ///
    /// It is public because presentations other than dialogs and toasts (showing the cause in a
    /// placeholder inside a view, #897) use the same wording.
    pub fn localize(error: &AppError) -> String {
        Self::localize_parts(error.message_key(), &error.message_args())
    }

    /// Resolves a message key and arguments **in the current locale** (#1652).
    ///
    /// Consumers that cannot hold the `AppError` itself — [`ViewPlaceholder`] requires
    /// `Clone + PartialEq`, which `AppError` cannot satisfy because it contains an `io::Error` —
    /// call this on every draw and thereby follow the locale. The point is to resolve **on every
    /// display**; carrying the resulting string around would stop it following a language switch.
    ///
    /// [`ViewPlaceholder`]: crate::presentation::itemviews::item_list_view::ViewPlaceholder
    pub fn localize_parts(key: &str, args: &[(&'static str, ErrorDetail)]) -> String {
        let resolved: Vec<(&str, String)> = args
            .iter()
            .map(|(name, detail)| (*name, Self::localize_detail(detail)))
            .collect();
        crate::infrastructure::i18n::tr_args(key, &resolved)
    }

    /// Resolves a detail text in the current locale. `Raw` comes from the OS or outside and cannot
    /// be translated, so it is left as is. If an argument holds a nested detail text (the wording
    /// of a wrapped error, #2363), that is resolved in the same locale too.
    pub fn localize_detail(detail: &ErrorDetail) -> String {
        match detail {
            ErrorDetail::Raw(text) => text.clone(),
            ErrorDetail::Localized { key, args } => Self::localize_parts(key, args),
        }
    }

    /// Notifies by choosing the notification route (toast / modal dialog) based on severity.
    ///
    /// - `Notice` (cancellation etc.): an info toast.
    /// - `Recoverable` (retry under another name, unsupported, etc.): an error toast.
    /// - `Blocking` (cannot continue): a modal dialog.
    /// - `None` (a notification without an `AppError`): always a modal dialog.
    ///
    /// Even on the toast route, if `toast_manager` is not set, it falls back to a dialog without
    /// dropping the notification. `title` is used only on the dialog route.
    ///
    /// **It takes the resolved wording and the severity, not an `AppError`.** `AppError` contains
    /// an `io::Error`, so it is neither `Clone` nor `Send` and cannot be posted in
    /// [`AppMessage::NotifyUser`] (#1957). Both the poster and the receiver reduce it to this shape
    /// before coming here — a separate version that takes an `AppError` would make **two ways of
    /// choosing the route**.
    ///
    /// [`AppMessage::NotifyUser`]: crate::presentation::windows::main_window::app_message::AppMessage::NotifyUser
    pub fn notify_parts(
        dialog_service: &dyn DialogService,
        toast_manager: Option<&mut ToastManager>,
        parent: Option<HWND>,
        title: &str,
        message: &str,
        severity: Option<ErrorSeverity>,
    ) {
        if Self::routes_to_toast(severity, toast_manager.is_some())
            && let Some(toast) = toast_manager
        {
            let options = match severity {
                Some(ErrorSeverity::Notice) => ToastOptions::info(message.to_string()),
                _ => ToastOptions::error(message.to_string()),
            };
            toast.show(options);
            return;
        }
        dialog_service.show_error_message(parent, title, message);
    }

    /// Whether this notification is shown as a toast (i.e. does not run a modal loop, #1957).
    ///
    /// Used by the branch of [`notify_parts`](Self::notify_parts) and by the delivery target of the
    /// post to decide "whether the borrow must be closed". **If the check were written in 2 places,
    /// fixing only one would make the delivery target open a modal while still holding the
    /// borrow**, so the predicate is factored out here.
    pub fn routes_to_toast(severity: Option<ErrorSeverity>, has_toast_manager: bool) -> bool {
        has_toast_manager
            && matches!(
                severity,
                Some(ErrorSeverity::Notice | ErrorSeverity::Recoverable)
            )
    }

    /// **Posts** a notification made while `WindowState` is borrowed (#1957).
    ///
    /// `MessageBoxW` also makes the OS deliver an already posted `AppMessage` to the `wnd_proc` of
    /// the same thread, so calling `notify` while holding `&mut WindowState` makes the re-entered
    /// `wnd_proc` create from `GWLP_USERDATA` a `&mut WindowState` that overlaps with the
    /// exclusive reference. This function **does not take `state` as an argument** — once it did,
    /// the caller would keep holding it and could not close it (the module comment of
    /// `popup_host`).
    ///
    /// It posts even for a severity that ends in a toast so that the sender need not know "which
    /// one it will be now" (whether there is a `toast_manager` cannot be known without looking at
    /// `WindowState`). A toast appearing one message late does no real harm.
    pub fn post_notify(window: HWND, title: &str, error: &AppError) {
        Self::post_notification(window, title, Self::localize(error), Some(error.severity()));
    }

    /// Posts a notification without an `AppError` (#1957). Always shown as a modal.
    pub fn post_message(window: HWND, title: &str, message: &str) {
        Self::post_notification(window, title, message.to_string(), None);
    }

    fn post_notification(
        window: HWND,
        title: &str,
        message: String,
        severity: Option<ErrorSeverity>,
    ) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, UserNotification, post_app_message,
        };
        post_app_message(
            window,
            AppMessage::NotifyUser(UserNotification {
                title: title.to_string(),
                message,
                severity,
            }),
        );
    }

    /// Shows an error dialog (always modal, regardless of severity).
    pub fn show_error(
        dialog_service: &dyn DialogService,
        parent: Option<HWND>,
        title: &str,
        error: &AppError,
    ) {
        let message = Self::localize(error);
        dialog_service.show_error_message(parent, title, &message);
    }

    /// Shows an error dialog (the title is also generated automatically)
    pub fn show_error_with_default_title(
        dialog_service: &dyn DialogService,
        parent: Option<HWND>,
        error: &AppError,
    ) {
        let title = crate::fl!("error-title-default");
        Self::show_error(dialog_service, parent, &title, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::service::ProgressDialog;
    use std::sync::{Arc, Mutex};

    fn setup() {
        crate::tests::i18n::init_i18n();
    }

    /// The `(title, message)` the mock records.
    ///
    /// The parent `HWND` is not recorded (#2044). No test reads it, and `HWND` is a raw pointer, so
    /// holding it would need an `unsafe impl` to satisfy `DialogService: Send + Sync`. Do not put
    /// an `unsafe` that only silences the check there for a value nobody reads.
    type ErrorCall = (String, String);

    struct MockProgressDialog;
    impl ProgressDialog for MockProgressDialog {
        fn show(
            &mut self,
            _title: &str,
            _operation: &str,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        fn set_progress(&self, _info: &crate::domain::file_system::ProgressInfo) {}
        fn set_operation_label(&self, _text: &str) {}
        fn set_rate(&self, _text: &str) {}
        fn reveal(&self) {}
        fn close(&mut self) {}
    }

    struct MockDialogService {
        last_error: Arc<Mutex<Option<ErrorCall>>>,
    }

    impl MockDialogService {
        fn new() -> (Self, Arc<Mutex<Option<ErrorCall>>>) {
            let last_error = Arc::new(Mutex::new(None));
            (
                Self {
                    last_error: last_error.clone(),
                },
                last_error,
            )
        }
    }

    impl DialogService for MockDialogService {
        fn show_error_message(&self, _parent: Option<HWND>, title: &str, message: &str) {
            *self.last_error.lock().unwrap() = Some((title.to_string(), message.to_string()));
        }

        fn show_confirm_dialog(&self, _parent: Option<HWND>, _title: &str, _message: &str) -> bool {
            false
        }

        fn show_file_verify_dialog(
            &self,
            _parent: HWND,
            _entries: Vec<crate::application::file_hash::FileHashEntry>,
            _signature_checked: bool,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) {
        }

        fn show_bulk_create_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice> {
            None
        }

        fn show_checksum_create_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice>
        {
            None
        }

        fn show_text_convert_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice> {
            None
        }

        fn show_similar_sort_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice> {
            None
        }

        fn show_checksum_verify_dialog(
            &self,
            _parent: HWND,
            _outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) {
        }

        fn show_duplicate_dialog(
            &self,
            _parent: HWND,
            _scan: crate::application::duplicate_finder::DuplicateScan,
            _root_label: &str,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<Vec<crate::presentation::dialogs::duplicate_dialog::DeleteTarget>> {
            None
        }

        fn show_input_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<String>> {
            Ok(None)
        }

        fn show_create_dir_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
            _offer_move: bool,
            _move_initially_checked: bool,
            _enter_initially_checked: bool,
        ) -> anyhow::Result<Option<(String, bool, bool)>> {
            Ok(None)
        }

        fn show_compress_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_name: &str,
            _initial_format: crate::domain::archive_format::ArchiveFormat,
            _initial_level: crate::domain::archive_format::CompressionLevel,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<
            Option<crate::presentation::dialogs::file_operation_dialog::CompressChoice>,
        > {
            Ok(None)
        }

        fn show_extract_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _initially_checked: bool,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<(String, bool)>> {
            Ok(None)
        }

        fn show_transfer_dest_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _initial_policy: Option<crate::domain::job_ui::UnattendedPolicy>,
            _rename_from: Option<&str>,
            _initial_verify: Option<
                crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
            >,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<
            Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
        > {
            Ok(None)
        }

        fn show_exclude_pattern_dialog(
            &self,
            _parent: HWND,
            _is_move: bool,
            _initial: &str,
            _history: &[String],
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<String> {
            None
        }

        fn show_export_list_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
            _initial: &crate::application::list_export::ExportOptions,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::application::list_export::ExportOptions> {
            None
        }

        fn choose_export_list_path(
            &self,
            _parent: HWND,
            _format: crate::application::list_export::ExportFormat,
        ) -> Option<std::path::PathBuf> {
            None
        }

        fn show_create_link_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _initial_mode: crate::domain::link::LinkMode,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<
            Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>,
        > {
            Ok(None)
        }

        fn show_archive_password_dialog(
            &self,
            _parent: HWND,
            _archive_name: &str,
            _prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<String> {
            None
        }

        fn show_split_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_name: &str,
            _initial_size: &str,
            _size_choices: &[String],
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<(String, String)>> {
            Ok(None)
        }

        fn create_progress_dialog(
            &self,
            _parent: HWND,
            _total_items: usize,
            _job_id: crate::application::job_manager::JobId,
            _slot: usize,
        ) -> Box<dyn ProgressDialog> {
            Box::new(MockProgressDialog)
        }

        fn show_rename_dialog(
            &self,
            _parent: HWND,
            _current_name: &str,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<String>> {
            Ok(None)
        }

        fn show_batch_rename_dialog(
            &self,
            _parent: HWND,
            _items: Vec<(std::path::PathBuf, String)>,
            _fs: std::sync::Arc<dyn crate::domain::FileSystem>,
            _presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _metadata_resolver: Option<
                std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
            >,
        ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
            Default::default()
        }

        fn show_folder_compare_dialog(
            &self,
            _parent: HWND,
            _other_path: &str,
            _initial: crate::application::folder_compare::CompareCriteria,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::application::folder_compare::CompareCriteria> {
            None
        }

        fn show_duplicate_options_dialog(
            &self,
            _parent: HWND,
            _request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>
        {
            None
        }

        fn show_sync_preview_dialog(
            &self,
            _parent: HWND,
            _request: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewRequest<'_>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome {
            Default::default()
        }

        fn show_delete_confirm_dialog(
            &self,
            _parent: HWND,
            _items: &[String],
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _permanent: bool,
            _summary: Option<&str>,
        ) -> bool {
            false
        }

        fn show_overwrite_confirm_dialog(
            &self,
            _parent: HWND,
            _conflict: &crate::domain::job_ui::ConflictInfo,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _show_all_buttons: bool,
        ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
            crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice::Overwrite
        }

        fn show_registered_folder_dialog(
            &self,
            _parent: HWND,
            _manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _action_label: Option<String>,
        ) -> (
            Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
            bool,
        ) {
            (None, false)
        }
    }

    /// Even if a translatable text is nested in the `cause` of a wrapper type, it is resolved in
    /// the same locale down to the innermost (#2363). Previously the `Display` for logs
    /// (`Authentication error: error-detail-not-signed-in`) was inserted.
    #[test]
    fn localize_resolves_nested_detail() {
        setup();
        let inner = AppError::AuthenticationError(ErrorDetail::key("error-detail-not-signed-in"));
        let resolved_inner = ErrorPresenter::localize(&inner);
        let log_inner = inner.to_string();
        let wrapped = AppError::TextNotConverted {
            names: "a.txt".into(),
            cause: Arc::new(inner),
            mixed: false,
        };

        let message = ErrorPresenter::localize(&wrapped);
        assert!(
            message.contains(&resolved_inner),
            "the nested cause is not resolved: {message}"
        );
        assert!(
            !message.contains(&log_inner) && !message.contains("error-detail-"),
            "the wording for logs (a raw key) appears: {message}"
        );
    }

    #[test]
    fn test_show_error_with_default_title() {
        setup();
        let (service, last_error) = MockDialogService::new();
        let error = AppError::PathNotFound("C:\\test".to_string());

        ErrorPresenter::show_error_with_default_title(&service, None, &error);

        let (title, message) = last_error.lock().unwrap().clone().unwrap();
        // Title should be the default one
        assert_eq!(title, crate::fl!("error-title-default"));
        // Message should contain the path
        assert!(message.contains("C:\\test"));
    }

    #[test]
    fn test_show_error_mapping() {
        setup();
        let (service, last_error) = MockDialogService::new();

        let test_cases: Vec<(AppError, &str)> = vec![
            (
                AppError::Io(std::io::Error::other("test io error")),
                "test io error",
            ),
            (AppError::PermissionDenied("denied".to_string()), "denied"),
            (AppError::PathNotFound("notfound".to_string()), "notfound"),
            (AppError::AlreadyExists("exists".to_string()), "exists"),
            (
                AppError::InvalidPath("invalid".to_string().into()),
                "invalid",
            ),
            (
                AppError::InvalidFileName("badname".to_string().into()),
                "badname",
            ),
            (
                AppError::ArchiveError("archive".to_string().into()),
                "archive",
            ),
            (AppError::ConfigError("config".to_string().into()), "config"),
            (AppError::Unknown("unknown".to_string().into()), "unknown"),
            (
                AppError::SharePointError("sharepoint".to_string().into()),
                "sharepoint",
            ),
            (
                AppError::AuthenticationError("auth failed".to_string().into()),
                "auth failed",
            ),
            (AppError::AuthenticationCancelled, ""),
            (
                AppError::OperationCancelled,
                "", // No dynamic content for cancelled
            ),
        ];

        for (error, expected_snippet) in test_cases {
            ErrorPresenter::show_error(&service, None, "Title", &error);
            let (_, message) = last_error.lock().unwrap().clone().unwrap();
            assert!(
                message.contains(expected_snippet),
                "Failed for error: {:?}",
                error
            );
        }
    }

    /// Pins the route decision (toast or modal) directly (#1957).
    ///
    /// This predicate is consulted by **both** [`ErrorPresenter::notify_parts`] and the delivery
    /// target of the post (segment 1 of `app_messages::notify_user`). The delivery target closes
    /// the borrow and goes to the modal only when this returns false, so **if it were inverted it
    /// would open `MessageBoxW` while still holding the borrow** —
    /// `tests/modal_dialog_borrow_test.rs` looks only at function signatures, so it would not
    /// catch that.
    ///
    /// It cannot be measured end to end (through `notify_parts`) because the test `WindowState` has
    /// `toast_manager: None` fixed (the only place that sets it is one spot in `main_window.rs`).
    /// **No test passes through the branch that goes to the toast**, so the predicate is examined
    /// directly.
    #[test]
    fn routes_to_toast_only_for_non_blocking_with_a_toast_manager() {
        for severity in [ErrorSeverity::Notice, ErrorSeverity::Recoverable] {
            assert!(
                ErrorPresenter::routes_to_toast(Some(severity), true),
                "{severity:?} is shown as a toast"
            );
            assert!(
                !ErrorPresenter::routes_to_toast(Some(severity), false),
                "even {severity:?} falls to a dialog without a `ToastManager`"
            );
        }
        assert!(
            !ErrorPresenter::routes_to_toast(Some(ErrorSeverity::Blocking), true),
            "a blocking error is not passed off as a toast"
        );
        assert!(
            !ErrorPresenter::routes_to_toast(None, true),
            "a notification without a severity (from a raw `show_error_message`) is always modal"
        );
    }

    /// Calls `notify_parts` with the same reduction as the poster (`localize` + `severity`).
    fn notify(service: &dyn DialogService, title: &str, error: &AppError) {
        ErrorPresenter::notify_parts(
            service,
            None,
            None,
            title,
            &ErrorPresenter::localize(error),
            Some(error.severity()),
        );
    }

    #[test]
    fn notify_routes_blocking_to_dialog() {
        setup();
        let (service, last_error) = MockDialogService::new();
        // Blocking and toast_manager not set → to the dialog.
        notify(
            &service,
            "Title",
            &AppError::PathNotFound("C:\\x".to_string()),
        );
        let (title, message) = last_error.lock().unwrap().clone().unwrap();
        assert_eq!(title, "Title");
        assert!(message.contains("C:\\x"));
    }

    #[test]
    fn notify_falls_back_to_dialog_when_no_toast_manager() {
        setup();
        let (service, last_error) = MockDialogService::new();
        // Even for Recoverable, if toast_manager is not set it falls back to the dialog without
        // dropping the notification.
        notify(
            &service,
            "Title",
            &AppError::AlreadyExists("dup".to_string()),
        );
        let (_, message) = last_error.lock().unwrap().clone().unwrap();
        assert!(message.contains("dup"));
    }
}
