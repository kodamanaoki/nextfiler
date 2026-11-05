//! Maps S3's HTTP status, error XML and reqwest errors to [`AppError`] (#407).
//!
//! Unlike WebDAV (#870), S3 puts **several meanings on the same status code** (a 403 is returned
//! not only for "no permission" but also for "the signature does not match" and "the time is
//! off"). So the `<Error><Code>` of the body is looked at first, and only when it is absent does
//! the mapping fall back to the status. This distinction helps in real-world troubleshooting — if
//! `SignatureDoesNotMatch` were simply shown as "Access denied", the user would suspect the
//! permission settings instead of the secret.

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::s3_filesystem::xml;
use reqwest::StatusCode;

/// Builds an [`AppError`] from the body and the status of a response.
///
/// `context` is a short string that says "what operation on which path" (for example
/// `"GET /my-bucket/a.txt"`). `body` is the response body (S3's error XML; it may be empty).
pub fn map_error_response(status: StatusCode, body: &str, context: &str) -> AppError {
    match xml::parse_error(body) {
        Some(error) => map_error_code(status, &error, context),
        // When the body is empty / not XML (an HTML error page from a proxy, etc.), decide by the
        // status.
        None => map_status(status, context),
    }
}

/// Maps `<Error><Code>` to an [`AppError`].
///
/// The decision is made by the **code name** because S3 groups failures of different kinds under
/// the same status. For an unknown code it falls back to the status while keeping the code and
/// the body in the message (so no information is lost even if an S3-compatible implementation
/// returns its own code).
fn map_error_code(status: StatusCode, error: &xml::S3ErrorBody, context: &str) -> AppError {
    let message = format!("{context}: {} ({})", error.message, error.code);
    match error.code.as_str() {
        // The credentials themselves are wrong / the signature is off. Do not mix this with a
        // permission problem.
        "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "InvalidSecurity" => {
            AppError::AuthenticationError(ErrorDetail::with_diagnostic(
                "error-detail-credentials-rejected",
                message,
            ))
        }
        // If the machine's clock is off, the request is rejected even when the signature is
        // correct. Unless we tell the user that the cause is not the credentials, they reissue the
        // key and repeat the same failure.
        "RequestTimeTooSkewed" => AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-s3-clock-skew",
            message,
        )),
        // If the region is wrong, the credential scope of the signature does not match.
        "AuthorizationHeaderMalformed" => AppError::AuthenticationError(
            ErrorDetail::with_diagnostic("error-detail-s3-wrong-region", message),
        ),
        "AccessDenied" | "AllAccessDisabled" => AppError::PermissionDenied(message),
        "NoSuchKey" | "NoSuchBucket" | "NoSuchUpload" => AppError::PathNotFound(message),
        "BucketAlreadyExists" | "BucketAlreadyOwnedByYou" => AppError::AlreadyExists(message),
        "InvalidBucketName" | "KeyTooLongError" | "InvalidObjectName" => {
            AppError::InvalidPath(message.into())
        }
        // The bucket is in another region. A mistake in specifying the endpoint.
        "PermanentRedirect" | "TemporaryRedirect" => AppError::Io(
            ErrorDetail::with_diagnostic("error-detail-s3-bucket-elsewhere", message)
                .into_io(std::io::ErrorKind::Other),
        ),
        _ => match status {
            StatusCode::UNAUTHORIZED => AppError::AuthenticationError(
                ErrorDetail::with_diagnostic("error-detail-credentials-rejected", message),
            ),
            StatusCode::FORBIDDEN => AppError::PermissionDenied(message),
            StatusCode::NOT_FOUND => AppError::PathNotFound(message),
            _ => AppError::Io(std::io::Error::other(message)),
        },
    }
}

/// Maps by the status alone when there is no error body.
pub fn map_status(status: StatusCode, context: &str) -> AppError {
    let message = format!("{context}: HTTP {status}");
    match status {
        // A 401 is rare with S3 (an invalid signature is a 403). It comes in setups with a proxy in
        // between.
        StatusCode::UNAUTHORIZED => AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-credentials-rejected",
            message,
        )),
        StatusCode::PROXY_AUTHENTICATION_REQUIRED => AppError::AuthenticationError(
            ErrorDetail::with_diagnostic("error-detail-proxy-auth-required", message),
        ),
        StatusCode::FORBIDDEN => AppError::PermissionDenied(message),
        StatusCode::NOT_FOUND | StatusCode::GONE => AppError::PathNotFound(message),
        StatusCode::CONFLICT => AppError::AlreadyExists(message),
        _ => AppError::Io(std::io::Error::other(message)),
    }
}

/// Maps a failure status to a [`std::io::Error`] (for the `Read` / `Write` contract).
///
/// The transfer streams implement [`std::io::Read`] / [`std::io::Write`], so they cannot return an
/// [`AppError`] as it is. It has the same role as WebDAV's `status_to_io_error`, and keeps only
/// the kind at a close [`ErrorKind`](std::io::ErrorKind).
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
/// [`std::io::ErrorKind`] of [`AppError::Io`] (the same policy as WebDAV's
/// `map_reqwest_error`).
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
