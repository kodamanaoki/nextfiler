//! Maps Seafile's HTTP statuses, error bodies and reqwest errors to [`AppError`] (#2537).
//!
//! The shape of Seafile's error body differs by route (all measured).
//!
//! - `{"error_msg": "Library <id> not found."}` — a general API error
//! - `{"detail": "Invalid token"}` — an error of the authentication layer (Django REST framework)
//! - `{"non_field_errors": ["Unable to login with provided credentials."]}` — a sign-in failure
//!
//! The message taken from the body is carried as the detail, but **the kind is decided by the
//! status** (because the wording can change with the server's version and language setting). The
//! only exception is the 400 `name invalid.` (for example the name contains `/`), where the body is
//! the only thing that can say "the name is bad" within the same 400.

use crate::domain::error::{AppError, ErrorDetail};
use reqwest::StatusCode;

/// The status Seafile uses for exceeding the quota (not a standard HTTP status).
const STATUS_STORAGE_QUOTA_EXCEEDED: u16 = 443;

/// Extracts the error message from the response body. `None` if it cannot be extracted.
///
/// For JSON, in the order `error_msg` → `detail` → `non_field_errors` (an array is joined with
/// `;`). A body that is not JSON (an HTML error page of a proxy, etc.) is not carried.
pub fn extract_message(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    let object = value.as_object()?;
    for key in ["error_msg", "detail", "error"] {
        if let Some(text) = object.get(key).and_then(|v| v.as_str())
            && !text.is_empty()
        {
            return Some(text.to_string());
        }
    }
    let list = object.get("non_field_errors")?.as_array()?;
    let joined = list
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    (!joined.is_empty()).then_some(joined)
}

/// Builds an [`AppError`] from the status and body of a response.
///
/// `context` is a short string that says "which operation" (for example `"GET /api2/repos/"`).
pub fn map_error_response(status: StatusCode, body: &str, context: &str) -> AppError {
    let detail = extract_message(body);
    let message = match &detail {
        Some(text) => format!("{context}: HTTP {status}: {text}"),
        None => format!("{context}: HTTP {status}"),
    };
    match status.as_u16() {
        401 => AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-credentials-rejected",
            message,
        )),
        407 => AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-proxy-auth-required",
            message,
        )),
        403 => AppError::PermissionDenied(message),
        404 | 410 => AppError::PathNotFound(message),
        400 if detail
            .as_deref()
            .is_some_and(|d| d.to_ascii_lowercase().contains("name invalid")) =>
        {
            AppError::InvalidFileName(message.into())
        }
        STATUS_STORAGE_QUOTA_EXCEEDED => AppError::Io(
            ErrorDetail::with_diagnostic("error-detail-seafile-quota", message)
                .into_io(std::io::ErrorKind::Other),
        ),
        _ => AppError::Io(std::io::Error::other(message)),
    }
}

/// Maps a failure status to a [`std::io::Error`] (for the `Read` / `Write` contract).
///
/// Only the kind is kept as a close [`ErrorKind`](std::io::ErrorKind).
pub fn to_io_error(status: StatusCode, body: &str, context: &str) -> std::io::Error {
    use std::io::ErrorKind;
    let app_error = map_error_response(status, body, context);
    let kind = match &app_error {
        AppError::PermissionDenied(_) | AppError::AuthenticationError(_) => {
            ErrorKind::PermissionDenied
        }
        AppError::PathNotFound(_) => ErrorKind::NotFound,
        AppError::AlreadyExists(_) => ErrorKind::AlreadyExists,
        _ => ErrorKind::Other,
    };
    app_error.to_io_error(kind)
}

/// Maps a reqwest error to an [`AppError`].
///
/// A dropped connection or a timeout is returned keeping the disconnection-type
/// [`std::io::ErrorKind`] of [`AppError::Io`] (the same policy as S3 / WebDAV).
pub fn map_reqwest_error(error: reqwest::Error, context: &str) -> AppError {
    use std::io::ErrorKind;
    if error.is_timeout() {
        return AppError::Io(std::io::Error::new(
            ErrorKind::TimedOut,
            format!("{context}: {error}"),
        ));
    }
    if error.is_connect() {
        return AppError::Io(std::io::Error::new(
            ErrorKind::ConnectionRefused,
            format!("{context}: {error}"),
        ));
    }
    AppError::Io(std::io::Error::other(format!("{context}: {error}")))
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
