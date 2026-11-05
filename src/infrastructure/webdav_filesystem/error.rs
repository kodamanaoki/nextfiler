//! Maps WebDAV HTTP statuses and reqwest errors to [`AppError`] (#870).
//!
//! WebDAV is an HTTP extension (RFC 4918), so failures are mostly expressed by the status code.
//! Unlike the FTP inference from the reply text (`classify_550`), the code alone settles the kind
//! in many cases.

use crate::domain::error::{AppError, ErrorDetail};
use reqwest::{Response, StatusCode};

/// Extracts the `Location` header of a response (for the diagnostic message of a 3xx).
///
/// `None` if there is no header or it cannot be read as ASCII. It is only additional information,
/// so it is silently omitted when it cannot be obtained ([`redirect_message`] falls to the text
/// without a destination).
pub fn location_header(response: &Response) -> Option<&str> {
    response
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()
}

/// Maps a failure status to [`AppError`].
///
/// `context` is a short string saying "which operation on which path", and is included in the
/// message (e.g. `"PROPFIND /dav/docs"`). `location` is the `Location` header of a 3xx response
/// (`None` for a caller that does not have one).
pub fn map_status(status: StatusCode, location: Option<&str>, context: &str) -> AppError {
    // A 304 has no destination and does not mean "redirected", so it gets the ordinary text (this
    // client sends no conditional requests, so it does not actually arrive, but this keeps it from
    // misleading if it ever does).
    if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
        // Redirects are not followed automatically, so they reach the client. It is not
        // necessarily a mistake in the path (an http->https upgrade, etc.), so the kind stays Io
        // and the catalog sentence carries the hint for telling the causes apart.
        return AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-webdav-redirected",
                redirect_message(status, location, context),
            )
            .into_io(std::io::ErrorKind::Other),
        );
    }
    let message = format!("{context}: HTTP {status}");
    match status {
        // 401/407: authentication required / proxy authentication. Wrong credentials are typical.
        StatusCode::UNAUTHORIZED => AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-credentials-rejected",
            message,
        )),
        StatusCode::PROXY_AUTHENTICATION_REQUIRED => AppError::AuthenticationError(
            ErrorDetail::with_diagnostic("error-detail-proxy-auth-required", message),
        ),
        // 403: authentication passed but there is no permission.
        StatusCode::FORBIDDEN => AppError::PermissionDenied(message),
        // 404/410: the target does not exist.
        StatusCode::NOT_FOUND | StatusCode::GONE => AppError::PathNotFound(message),
        // 405: MKCOL was called on an existing collection, etc. (RFC 4918 9.3.1).
        StatusCode::METHOD_NOT_ALLOWED => AppError::AlreadyExists(message),
        // 409: an intermediate collection is missing (the parent directory has not been created).
        // Treated as an invalid path.
        StatusCode::CONFLICT => AppError::InvalidPath(message.into()),
        // 412: the destination of COPY/MOVE already exists with Overwrite:F.
        StatusCode::PRECONDITION_FAILED => AppError::AlreadyExists(message),
        // 423: already LOCKed (locking is outside the scope of this Issue, but locks of other
        // clients can be encountered).
        StatusCode::LOCKED => AppError::PermissionDenied(message),
        // 507: insufficient storage.
        StatusCode::INSUFFICIENT_STORAGE => AppError::Io(std::io::Error::other(message)),
        // Any other status (3xx is handled above).
        _ => AppError::Io(std::io::Error::other(message)),
    }
}

/// Builds the technical token for a 3xx response.
///
/// In the design that does not follow redirects automatically (see the module documentation of
/// [`WebDavClient`]), a 3xx surfaces as a failure as it is. The hint about the typical causes is
/// the catalog sentence `error-detail-webdav-redirected`; this token adds the context, the status
/// and the destination (`Location`) when there is one. Knowing the destination tells on the spot
/// whether it is "a missing trailing `/` on a collection" or "a wrong base URL / scheme (an
/// http->https upgrade, etc.)".
///
/// [`WebDavClient`]: crate::infrastructure::webdav_filesystem::client::WebDavClient
fn redirect_message(status: StatusCode, location: Option<&str>, context: &str) -> String {
    let destination = match location {
        Some(loc) => format!(" -> {loc}"),
        None => String::new(),
    };
    format!("{context}: HTTP {status}{destination}")
}

/// Maps a failure status to [`std::io::Error`] (for the `Read` / `Write` contract).
///
/// The transfer streams implement [`std::io::Read`] / [`std::io::Write`], so they cannot return
/// [`AppError`] as it is. The wording travels as a detail ([`AppError::to_io_error`]), so it is
/// still translated at display time.
///
/// The kind is also lowered to the nearest [`ErrorKind`](std::io::ErrorKind), so that even if a
/// higher layer folds it into `AppError::Io`, at least the distinction between permission and
/// absence is kept.
///
/// `location` is the `Location` header of a 3xx ([`location_header`]), as in [`map_status`].
pub fn status_to_io_error(
    status: StatusCode,
    location: Option<&str>,
    context: &str,
) -> std::io::Error {
    use std::io::ErrorKind;
    let kind = match status {
        StatusCode::UNAUTHORIZED
        | StatusCode::PROXY_AUTHENTICATION_REQUIRED
        | StatusCode::FORBIDDEN
        | StatusCode::LOCKED => ErrorKind::PermissionDenied,
        StatusCode::NOT_FOUND | StatusCode::GONE => ErrorKind::NotFound,
        _ => ErrorKind::Other,
    };
    map_status(status, location, context).to_io_error(kind)
}

/// Maps a reqwest error to [`AppError`].
///
/// A dropped connection or a timeout is returned keeping the disconnect-type
/// [`std::io::ErrorKind`] of [`AppError::Io`], so that the retry decision of the upper layer (the
/// same criterion as `is_disconnect_io_error`) can take effect.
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
    // A TLS handshake failure (including a certificate TOFU rejection) is made explicit as an
    // authentication kind. reqwest sometimes classifies a TLS error as neither builder nor
    // request, so it is judged from the message (best-effort; even a misjudgment only changes the
    // error kind, i.e. the displayed wording).
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("certificate") || lower.contains("tls") || lower.contains("handshake") {
        return AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-tls-failed",
            format!("{context}: {text}"),
        ));
    }
    AppError::Io(std::io::Error::other(format!("{context}: {text}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_401_is_authentication_error() {
        assert!(matches!(
            map_status(StatusCode::UNAUTHORIZED, None, "PROPFIND /"),
            AppError::AuthenticationError(_)
        ));
    }

    #[test]
    fn test_403_is_permission_denied() {
        assert!(matches!(
            map_status(StatusCode::FORBIDDEN, None, "PUT /a"),
            AppError::PermissionDenied(_)
        ));
    }

    #[test]
    fn test_404_and_410_are_path_not_found() {
        assert!(matches!(
            map_status(StatusCode::NOT_FOUND, None, "GET /a"),
            AppError::PathNotFound(_)
        ));
        assert!(matches!(
            map_status(StatusCode::GONE, None, "GET /a"),
            AppError::PathNotFound(_)
        ));
    }

    #[test]
    fn test_405_and_412_are_already_exists() {
        // MKCOL on an existing one; COPY/MOVE with Overwrite:F onto an existing destination.
        assert!(matches!(
            map_status(StatusCode::METHOD_NOT_ALLOWED, None, "MKCOL /d"),
            AppError::AlreadyExists(_)
        ));
        assert!(matches!(
            map_status(StatusCode::PRECONDITION_FAILED, None, "MOVE /a"),
            AppError::AlreadyExists(_)
        ));
    }

    #[test]
    fn test_409_is_invalid_path() {
        // A missing intermediate collection (there is no parent).
        assert!(matches!(
            map_status(StatusCode::CONFLICT, None, "MKCOL /a/b"),
            AppError::InvalidPath(_)
        ));
    }

    #[test]
    fn test_423_locked_is_permission_denied() {
        assert!(matches!(
            map_status(StatusCode::LOCKED, None, "DELETE /a"),
            AppError::PermissionDenied(_)
        ));
    }

    #[test]
    fn test_context_is_included_in_message() {
        let err = map_status(StatusCode::NOT_FOUND, None, "PROPFIND /dav/docs");
        let text = format!("{err:?}");
        assert!(text.contains("PROPFIND /dav/docs"), "got {text}");
    }

    /// A 3xx does not end as a bare "HTTP 301" but comes with a hint about the cause (#962).
    #[test]
    fn test_redirect_message_carries_diagnostic_hint() {
        for status in [
            StatusCode::MULTIPLE_CHOICES,
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::SEE_OTHER,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            let err = map_status(status, None, "DELETE /dav/docs");
            let text = err.to_string();
            let hint = ErrorDetail::key("error-detail-webdav-redirected").to_string();
            assert!(text.contains(&hint), "{status}: got {text}");
            assert!(text.contains("DELETE /dav/docs"), "{status}: got {text}");
        }
    }

    /// A proxy that wants authentication is not a problem of this connection's sign-in information,
    /// so it does not tell the user to check that (#2975).
    ///
    /// Fails when: 407 goes back to the sentence of a rejected credential.
    #[test]
    fn proxy_authentication_has_its_own_sentence() {
        let expected = ErrorDetail::with_diagnostic(
            "error-detail-proxy-auth-required",
            "GET /a: HTTP 407 Proxy Authentication Required",
        );
        let err = map_status(StatusCode::PROXY_AUTHENTICATION_REQUIRED, None, "GET /a");
        assert!(
            matches!(&err, AppError::AuthenticationError(detail) if *detail == expected),
            "got {err:?}"
        );
    }

    /// The redirect stays an `Io` of kind `Other`, and its payload is the catalog sentence with the
    /// context and the destination as the technical token.
    #[test]
    fn webdav_redirect_keeps_io_and_says_what_to_check() {
        let err = map_status(
            StatusCode::MOVED_PERMANENTLY,
            Some("https://nas.local/dav/docs/"),
            "DELETE /dav/docs",
        );
        assert!(
            matches!(&err, AppError::Io(e) if e.kind() == std::io::ErrorKind::Other),
            "got {err:?}"
        );
        let expected_key = ErrorDetail::key("error-detail-webdav-redirected").to_string();
        let args = err.message_args();
        let Some((_, ErrorDetail::Localized { key, args })) = args.first() else {
            panic!("the payload must be a Localized detail: {args:?}");
        };
        assert_eq!(ErrorDetail::key(key).to_string(), expected_key);
        let detail = args
            .iter()
            .find(|(name, _)| *name == "detail")
            .map(|(_, d)| d.to_string())
            .expect("the detail argument");
        assert!(detail.contains("DELETE /dav/docs"), "got {detail}");
        assert!(
            detail.contains("https://nas.local/dav/docs/"),
            "got {detail}"
        );
    }

    #[test]
    fn test_redirect_message_includes_location_when_present() {
        let err = map_status(
            StatusCode::MOVED_PERMANENTLY,
            Some("https://nas.local/dav/docs/"),
            "DELETE /dav/docs",
        );
        let text = err.to_string();
        // Knowing the destination tells on the spot whether it is the "trailing `/`" or the
        // "scheme / base URL".
        assert!(text.contains("https://nas.local/dav/docs/"), "got {text}");
    }

    #[test]
    fn test_not_modified_is_not_described_as_a_redirect() {
        // A 3xx, but with no destination. "Check the trailing /" would be an unrelated hint.
        let text = map_status(StatusCode::NOT_MODIFIED, None, "GET /a").to_string();
        let hint = ErrorDetail::key("error-detail-webdav-redirected").to_string();
        assert!(!text.contains(&hint), "got {text}");
    }

    #[test]
    fn test_redirect_is_io_error_not_path_error() {
        // There are also cases such as an http→https upgrade, so it is not assumed to be an
        // invalid path (InvalidPath).
        assert!(matches!(
            map_status(StatusCode::MOVED_PERMANENTLY, None, "PUT /a"),
            AppError::Io(_)
        ));
    }

    #[test]
    fn test_redirect_reaches_transfer_streams_too() {
        // A trailing-`/` retry does not work for GET / PUT (the target is a file), so the same
        // hint must appear on the `Read` / `Write` contract side too.
        let err = status_to_io_error(
            StatusCode::MOVED_PERMANENTLY,
            Some("https://nas.local/dav/a.txt"),
            "GET /dav/a.txt",
        );
        let text = err.to_string();
        let hint = ErrorDetail::key("error-detail-webdav-redirected").to_string();
        assert!(text.contains(&hint), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    #[test]
    fn test_status_to_io_error_uses_display_not_debug() {
        // With `{:?}` (Debug) the type name leaks, as in `AuthenticationError("...")`.
        // It carries the wording of the original error, in the `key [name=value]` form for logs.
        let err = status_to_io_error(StatusCode::UNAUTHORIZED, None, "GET /a");
        let text = err.to_string();
        let original_key = AppError::AuthenticationError("".into()).message_key();
        assert!(
            text.starts_with(original_key),
            "must carry the wording of the original error: {text}"
        );
        assert!(
            !text.contains("AuthenticationError("),
            "the Debug notation must not be mixed in: {text}"
        );
        assert!(
            text.contains("GET /a"),
            "the context must be included: {text}"
        );
    }

    #[test]
    fn test_status_to_io_error_preserves_kind() {
        use std::io::ErrorKind;
        // Even if a higher layer folds it into AppError::Io, the distinction between permission
        // and absence is kept in the ErrorKind.
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::LOCKED,
        ] {
            assert_eq!(
                status_to_io_error(status, None, "PUT /a").kind(),
                ErrorKind::PermissionDenied,
                "{status} is PermissionDenied"
            );
        }
        for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
            assert_eq!(
                status_to_io_error(status, None, "GET /a").kind(),
                ErrorKind::NotFound,
                "{status} is NotFound"
            );
        }
        assert_eq!(
            status_to_io_error(StatusCode::INSUFFICIENT_STORAGE, None, "PUT /a").kind(),
            ErrorKind::Other
        );
    }

    #[test]
    fn test_unmapped_status_falls_back_to_io() {
        assert!(matches!(
            map_status(StatusCode::INTERNAL_SERVER_ERROR, None, "GET /a"),
            AppError::Io(_)
        ));
        assert!(matches!(
            map_status(StatusCode::INSUFFICIENT_STORAGE, None, "PUT /a"),
            AppError::Io(_)
        ));
    }
}
