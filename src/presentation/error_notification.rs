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
            AppError::ArchiveError(m) => crate::fl!("error-archive-error", message = m.clone()),
            AppError::ConfigError(m) => crate::fl!("error-config-error", message = m.clone()),
            AppError::Unknown(m) => crate::fl!("error-unknown", message = m.clone()),
            AppError::OperationCancelled => crate::fl!("error-operation-cancelled"),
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
