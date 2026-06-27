use std::io;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum AppError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("Permission denied: {0}")]
    PermissionDenied(String),

    #[error("Path not found: {0}")]
    PathNotFound(String),

    #[error("File already exists: {0}")]
    AlreadyExists(String),

    #[error("Authentication error: {0}")]
    AuthenticationError(String),
    #[error("Authentication cancelled")]
    AuthenticationCancelled,
    /// 認証に必要な資格情報（client_id / client_secret 等）が未登録。
    /// `0` は対象サービス名（例: "Google Drive"）。
    #[error("Credentials not configured: {0}")]
    CredentialsNotConfigured(String),
    #[error("Unauthorized: token is invalid or expired")]
    Unauthorized,

    #[error("Invalid path: {0}")]
    InvalidPath(String),

    #[error("Invalid file name: {0}")]
    InvalidFileName(String),

    #[error("Operation cancelled")]
    OperationCancelled,

    #[error("Archive error: {0}")]
    ArchiveError(String),

    #[error("Configuration error: {0}")]
    ConfigError(String),

    #[error("Unknown error: {0}")]
    Unknown(String),

    #[error("Internal error: {0}")]
    InternalError(String),

    #[error("SharePoint error: {0}")]
    SharePointError(String),
    #[error("OneDrive error: {0}")]
    OneDriveError(String),
    #[error("Google Drive error: {0}")]
    GoogleDriveError(String),
    #[error("Dropbox error: {0}")]
    DropboxError(String),
    #[error("Box error: {0}")]
    BoxError(String),
    #[error("Unsupported operation")]
    Unsupported,

    #[error("SMB connection error: {message}")]
    SmbConnectionError {
        message: String,
        win32_code: Option<u32>,
    },

    #[error("SMB authentication error: {server}")]
    SmbAuthError { server: String },

    #[error("SMB timeout: {server}")]
    SmbTimeout { server: String },
}

impl AppError {
    /// i18n メッセージキーを返します。
    pub fn message_key(&self) -> &'static str {
        match self {
            AppError::Io(_) => "error-io",
            AppError::PermissionDenied(_) => "error-permission-denied",
            AppError::PathNotFound(_) => "error-path-not-found",
            AppError::AlreadyExists(_) => "error-already-exists",
            AppError::AuthenticationError(_) => "error-authentication",
            AppError::AuthenticationCancelled => "error-authentication-cancelled",
            AppError::CredentialsNotConfigured(_) => "error-credentials-not-configured",
            AppError::Unauthorized => "error-authentication",
            AppError::InvalidPath(_) => "error-invalid-path",
            AppError::InvalidFileName(_) => "error-invalid-file-name",
            AppError::OperationCancelled => "error-operation-cancelled",
            AppError::ArchiveError(_) => "error-archive",
            AppError::ConfigError(_) => "error-config",
            AppError::Unknown(_) => "error-unknown",
            AppError::InternalError(_) => "error-internal",
            AppError::SharePointError(_) => "error-sharepoint",
            AppError::OneDriveError(_) => "error-onedrive",
            AppError::GoogleDriveError(_) => "error-google-drive",
            AppError::DropboxError(_) => "error-dropbox",
            AppError::BoxError(_) => "error-box",
            AppError::Unsupported => "error-unsupported",
            AppError::SmbConnectionError { .. } => "error-smb-connection",
            AppError::SmbAuthError { .. } => "error-smb-auth",
            AppError::SmbTimeout { .. } => "error-smb-timeout",
        }
    }
}
