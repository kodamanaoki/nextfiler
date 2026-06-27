use crate::domain::error::AppError;
use crate::presentation::dialogs::service::DialogService;
use windows::Win32::Foundation::HWND;

/// UI へのエラー通知を担当するプレゼンター
pub struct ErrorPresenter;

impl ErrorPresenter {
    /// エラーダイアログを表示する
    pub fn show_error(
        dialog_service: &dyn DialogService,
        parent: Option<HWND>,
        title: &str,
        error: &AppError,
    ) {
        let message = match error {
            AppError::Io(e) => crate::fl!("error-io", message = e.to_string()),
            AppError::PermissionDenied(p) => {
                crate::fl!("error-permission-denied", message = p.clone())
            }
            AppError::PathNotFound(p) => crate::fl!("error-path-not-found", message = p.clone()),
            AppError::AlreadyExists(p) => crate::fl!("error-already-exists", message = p.clone()),
            AppError::InvalidPath(p) => crate::fl!("error-invalid-path", message = p.clone()),
            AppError::InvalidFileName(n) => crate::fl!("error-invalid-file-name", name = n.clone()),
            AppError::ArchiveError(m) => crate::fl!("error-archive", message = m.clone()),
            AppError::ConfigError(m) => crate::fl!("error-config", message = m.clone()),
            AppError::Unknown(m) => crate::fl!("error-unknown", message = m.clone()),
            AppError::InternalError(m) => crate::fl!("error-internal", message = m.clone()),
            AppError::SharePointError(m) => crate::fl!("error-sharepoint", message = m.clone()),
            AppError::OneDriveError(m) => crate::fl!("error-onedrive", message = m.clone()),
            AppError::GoogleDriveError(m) => crate::fl!("error-google-drive", message = m.clone()),
            AppError::DropboxError(m) => crate::fl!("error-dropbox", message = m.clone()),
            AppError::BoxError(m) => crate::fl!("error-box", message = m.clone()),
            AppError::AuthenticationError(m) => {
                crate::fl!("error-authentication", message = m.clone())
            }
            AppError::AuthenticationCancelled => crate::fl!("error-authentication-cancelled"),
            AppError::CredentialsNotConfigured(service) => {
                crate::fl!(
                    "error-credentials-not-configured",
                    service = service.clone()
                )
            }
            AppError::Unauthorized => {
                crate::fl!("error-authentication", message = "Unauthorized".to_string())
            }
            AppError::OperationCancelled => crate::fl!("error-operation-cancelled"),
            AppError::Unsupported => crate::fl!("error-unsupported"),
            AppError::SmbConnectionError { message, .. } => {
                crate::fl!("error-smb-connection", message = message.clone())
            }
            AppError::SmbAuthError { server } => {
                crate::fl!("error-smb-auth", server = server.clone())
            }
            AppError::SmbTimeout { server } => {
                crate::fl!("error-smb-timeout", server = server.clone())
            }
        };

        dialog_service.show_error_message(parent, title, &message);
    }

    /// エラーダイアログを表示する（タイトルも自動生成）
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
    use std::sync::{Arc, Mutex, Once};

    static INIT: Once = Once::new();

    fn setup() {
        INIT.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });
    }

    #[derive(Clone, Copy, Debug)]
    // Send + Sync を実装するためのラッパー型。フィールドは保持用で読み取り不要。
    struct SendSyncHWND(#[allow(dead_code)] Option<HWND>);
    unsafe impl Send for SendSyncHWND {}
    unsafe impl Sync for SendSyncHWND {}

    type ErrorCall = (SendSyncHWND, String, String);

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
        fn reveal(&self) {}
        fn close(&mut self) {}
    }
    unsafe impl Send for MockProgressDialog {}
    unsafe impl Sync for MockProgressDialog {}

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
        fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str) {
            *self.last_error.lock().unwrap() =
                Some((SendSyncHWND(parent), title.to_string(), message.to_string()));
        }

        fn show_confirm_dialog(&self, _parent: Option<HWND>, _title: &str, _message: &str) -> bool {
            false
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

        fn create_progress_dialog(
            &self,
            _parent: HWND,
            _total_items: usize,
            _job_id: crate::application::job_manager::JobId,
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

        fn show_delete_confirm_dialog(
            &self,
            _parent: HWND,
            _items: &[String],
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> bool {
            false
        }

        fn show_overwrite_confirm_dialog(
            &self,
            _parent: HWND,
            _file_name: &str,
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
        ) -> (Option<String>, bool) {
            (None, false)
        }
    }

    #[test]
    fn test_show_error_with_default_title() {
        setup();
        let (service, last_error) = MockDialogService::new();
        let error = AppError::PathNotFound("C:\\test".to_string());

        ErrorPresenter::show_error_with_default_title(&service, None, &error);

        let (_, title, message) = last_error.lock().unwrap().clone().unwrap();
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
            (AppError::InvalidPath("invalid".to_string()), "invalid"),
            (AppError::InvalidFileName("badname".to_string()), "badname"),
            (AppError::ArchiveError("archive".to_string()), "archive"),
            (AppError::ConfigError("config".to_string()), "config"),
            (AppError::Unknown("unknown".to_string()), "unknown"),
            (
                AppError::SharePointError("sharepoint".to_string()),
                "sharepoint",
            ),
            (
                AppError::AuthenticationError("auth failed".to_string()),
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
            let (_, _, message) = last_error.lock().unwrap().clone().unwrap();
            assert!(
                message.contains(expected_snippet),
                "Failed for error: {:?}",
                error
            );
        }
    }
}
