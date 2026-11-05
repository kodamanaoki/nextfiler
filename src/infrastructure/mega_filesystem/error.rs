//! Maps the negative API codes of MEGA, HTTP statuses and reqwest errors to [`AppError`] (#2536).
//!
//! MEGA's `cs` returns HTTP 200 even on failure, and a negative number in the body (such as `-9`)
//! tells success or failure. For an error of the whole request the body is a single negative
//! number; for an error of an individual command, an element of the response array is a negative
//! number. The meaning of the codes follows the SDK's `include/mega/types.h` (`ErrorCodes`).
//!
//! The mapping policy (the kind is **decided by the code**; the wording can change with the server's
//! version, so it is not carried):
//!
//! | Code | Meaning | Mapping |
//! | --- | --- | --- |
//! | -6 | ETOOMANY | In `sc`, "`sn` is too old" = fetch again from `f` (`ActionFetch::Resync`; #2757). Otherwise `MegaError` |
//! | -9 | ENOENT | `PathNotFound` |
//! | -11 | EACCESS | `PermissionDenied` |
//! | -12 | EEXIST | `AlreadyExists` |
//! | -15 | ESID | `Unauthorized` (a new sign-in is needed) |
//! | -17 / -24 / -29 | Capacity and transfer quotas | `MegaError` (the kind of quota is distinguished by the wording) |
//! | -14 | EKEY (cryptographic inconsistency) | `MegaError` |
//! | -16 | EBLOCKED | `MegaError` |
//! | Others | — | `MegaError("<code name>")` |

use crate::domain::error::{AppError, ErrorDetail};
use reqwest::StatusCode;

/// A single negative code returned by MEGA's API. A type for the caller to tell a failure of an
/// individual command apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MegaApiError(pub i64);

pub const API_EINTERNAL: i64 = -1;
pub const API_EARGS: i64 = -2;
pub const API_EAGAIN: i64 = -3;
pub const API_ERATELIMIT: i64 = -4;
pub const API_ETOOMANY: i64 = -6;
pub const API_ENOENT: i64 = -9;
pub const API_EACCESS: i64 = -11;
pub const API_EEXIST: i64 = -12;
pub const API_EKEY: i64 = -14;
pub const API_ESID: i64 = -15;
pub const API_EBLOCKED: i64 = -16;
pub const API_EOVERQUOTA: i64 = -17;
pub const API_EGOINGOVERQUOTA: i64 = -24;
pub const API_EMFAREQUIRED: i64 = -26;
pub const API_EPAYWALL: i64 = -29;

impl MegaApiError {
    pub fn is(self, code: i64) -> bool {
        self.0 == code
    }

    /// The name in the SDK's `ErrorCodes` (an unknown code gives `API_E?`).
    pub fn name(self) -> &'static str {
        code_name(self.0)
    }

    /// Maps it to [`AppError`]. `context` is a short string saying "which operation" (for example
    /// `"f"`).
    pub fn into_app_error(self, context: &str) -> AppError {
        map_api_error(self.0, context)
    }
}

/// The code name (the SDK's `API_E*`).
pub fn code_name(code: i64) -> &'static str {
    match code {
        0 => "API_OK",
        -1 => "API_EINTERNAL",
        -2 => "API_EARGS",
        -3 => "API_EAGAIN",
        -4 => "API_ERATELIMIT",
        -5 => "API_EFAILED",
        -6 => "API_ETOOMANY",
        -7 => "API_ERANGE",
        -8 => "API_EEXPIRED",
        -9 => "API_ENOENT",
        -10 => "API_ECIRCULAR",
        -11 => "API_EACCESS",
        -12 => "API_EEXIST",
        -13 => "API_EINCOMPLETE",
        -14 => "API_EKEY",
        -15 => "API_ESID",
        -16 => "API_EBLOCKED",
        -17 => "API_EOVERQUOTA",
        -18 => "API_ETEMPUNAVAIL",
        -19 => "API_ETOOMANYCONNECTIONS",
        -20 => "API_EWRITE",
        -21 => "API_EREAD",
        -22 => "API_EAPPKEY",
        -23 => "API_ESSL",
        -24 => "API_EGOINGOVERQUOTA",
        -25 => "API_EROLLEDBACK",
        -26 => "API_EMFAREQUIRED",
        -27 => "API_EMASTERONLY",
        -28 => "API_EBUSINESSPASTDUE",
        -29 => "API_EPAYWALL",
        -30 => "API_ESUBUSERKEYMISSING",
        _ => "API_E?",
    }
}

/// Maps a negative API code to [`AppError`].
pub fn map_api_error(code: i64, context: &str) -> AppError {
    let message = format!("{context}: {} ({code})", code_name(code));
    match code {
        API_ENOENT => AppError::PathNotFound(message),
        API_EACCESS => AppError::PermissionDenied(message),
        API_EEXIST => AppError::AlreadyExists(message),
        API_ESID => AppError::Unauthorized,
        API_EOVERQUOTA | API_EGOINGOVERQUOTA | API_EPAYWALL => AppError::MegaError(
            ErrorDetail::with_diagnostic("error-detail-mega-storage-quota", message),
        ),
        API_EKEY => AppError::MegaError(ErrorDetail::with_diagnostic(
            "error-detail-mega-integrity",
            message,
        )),
        API_EBLOCKED => AppError::MegaError(ErrorDetail::with_diagnostic(
            "error-detail-mega-blocked",
            message,
        )),
        _ => AppError::MegaError(message.into()),
    }
}

/// The transfer quota is exceeded (`e: -17` + `tl` of `g`, HTTP 509 + `X-MEGA-Time-Left` of a data
/// transfer). If `time_left_secs` is known it goes into the wording (because the condition clears
/// if one waits).
pub fn transfer_quota_error(context: &str, time_left_secs: Option<u64>) -> AppError {
    match time_left_secs {
        Some(secs) => AppError::MegaError(ErrorDetail::key_with(
            "error-detail-mega-transfer-quota-wait",
            vec![
                ("seconds", secs.to_string()),
                ("detail", context.to_string()),
            ],
        )),
        None => AppError::MegaError(ErrorDetail::with_diagnostic(
            "error-detail-mega-transfer-quota",
            context,
        )),
    }
}

/// Maps the HTTP failure status of a data transfer (download / upload).
///
/// 509 is the transfer quota being exceeded (`time_left_secs` is `X-MEGA-Time-Left`). 404/410 are
/// `PathNotFound` as an expired link, 403 is `PermissionDenied`, and anything else is `MegaError`.
pub fn map_http_status(status: StatusCode, time_left_secs: Option<u64>, context: &str) -> AppError {
    let message = format!("{context}: HTTP {status}");
    match status.as_u16() {
        509 => transfer_quota_error(context, time_left_secs),
        404 | 410 => AppError::PathNotFound(message),
        403 => AppError::PermissionDenied(message),
        _ => AppError::MegaError(ErrorDetail::with_diagnostic(
            "error-detail-server-operation-failed",
            message,
        )),
    }
}

/// Maps a reqwest error to [`AppError`].
///
/// A dropped connection or a timeout is returned keeping the disconnection-type
/// [`std::io::ErrorKind`] of [`AppError::Io`] (the same policy as Seafile / S3 / WebDAV). **The URL
/// carries the session ID and the upload token, so it is dropped with `without_url`**.
pub fn map_reqwest_error(error: reqwest::Error, context: &str) -> AppError {
    use std::io::ErrorKind;
    let error = error.without_url();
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
