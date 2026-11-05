//! Unit tests of [`error`](super).
//!
//! The point is whether "**the same 403 with different causes**" is preserved as a kind. S3
//! returns a 403 for insufficient permission, a signature mismatch and clock skew alike, so
//! collapsing by the status alone makes troubleshooting impossible.

use super::*;

fn error_xml(code: &str, message: &str) -> String {
    format!("<Error><Code>{code}</Code><Message>{message}</Message></Error>")
}

/// A signature mismatch is an **authentication error** (not a permission error).
/// If it were collapsed into `PermissionDenied`, the user would suspect the IAM policy instead of
/// the secret.
#[test]
fn test_signature_mismatch_is_authentication_not_permission() {
    let body = error_xml(
        "SignatureDoesNotMatch",
        "The request signature we calculated does not match",
    );
    let err = map_error_response(StatusCode::FORBIDDEN, &body, "GET /b/k");
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "expected AuthenticationError, got {err:?}"
    );
}

/// Insufficient permission is `PermissionDenied`.
#[test]
fn test_access_denied_is_permission() {
    let body = error_xml("AccessDenied", "Access Denied");
    let err = map_error_response(StatusCode::FORBIDDEN, &body, "GET /b/k");
    assert!(matches!(err, AppError::PermissionDenied(_)), "got {err:?}");
}

/// Clock skew is not a credentials problem, so the message says so.
#[test]
fn test_clock_skew_mentions_the_clock() {
    let body = error_xml(
        "RequestTimeTooSkewed",
        "The difference between the request time and the current time is too large",
    );
    let err = map_error_response(StatusCode::FORBIDDEN, &body, "GET /b/k");
    let text = err.to_string();
    assert!(
        matches!(err, AppError::AuthenticationError(_)),
        "got {err:?}"
    );
    assert!(
        text.contains("clock"),
        "message should point at the clock: {text}"
    );
}

/// A wrong region is an error in the endpoint settings. The cause is put into the text.
#[test]
fn test_wrong_region_mentions_region() {
    let body = error_xml(
        "AuthorizationHeaderMalformed",
        "The authorization header is malformed; the region 'us-east-1' is wrong",
    );
    let err = map_error_response(StatusCode::BAD_REQUEST, &body, "GET /b");
    assert!(err.to_string().contains("region"), "got {err}");
}

#[test]
fn test_no_such_key_is_path_not_found() {
    let body = error_xml("NoSuchKey", "The specified key does not exist.");
    let err = map_error_response(StatusCode::NOT_FOUND, &body, "HEAD /b/k");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

#[test]
fn test_no_such_bucket_is_path_not_found() {
    let body = error_xml("NoSuchBucket", "The specified bucket does not exist");
    let err = map_error_response(StatusCode::NOT_FOUND, &body, "GET /b");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

/// Guidance for when the bucket is in another region.
#[test]
fn test_permanent_redirect_points_at_endpoint() {
    let body = error_xml(
        "PermanentRedirect",
        "The bucket you are attempting to access must be addressed using the specified endpoint",
    );
    let err = map_error_response(StatusCode::MOVED_PERMANENTLY, &body, "GET /b");
    let text = err.to_string();
    let expected = ErrorDetail::key("error-detail-s3-bucket-elsewhere").to_string();
    assert!(text.contains(&expected), "got {text}");
    assert!(
        matches!(&err, AppError::Io(e) if e.kind() == std::io::ErrorKind::Other),
        "got {err:?}"
    );
}

/// The failures that come with a next step use their catalog sentence, not a literal.
#[test]
fn s3_auth_failures_use_catalog_sentences() {
    let cases = [
        ("RequestTimeTooSkewed", "error-detail-s3-clock-skew"),
        (
            "AuthorizationHeaderMalformed",
            "error-detail-s3-wrong-region",
        ),
        ("SignatureDoesNotMatch", "error-detail-credentials-rejected"),
    ];
    for (code, key) in cases {
        let body = error_xml(code, "rejected");
        let err = map_error_response(StatusCode::FORBIDDEN, &body, "GET /b/k");
        let AppError::AuthenticationError(detail) = &err else {
            panic!("{code}: expected AuthenticationError, got {err:?}");
        };
        let ErrorDetail::Localized { key: got, .. } = detail else {
            panic!("{code}: payload must be Localized, got {detail:?}");
        };
        assert_eq!(*got, key, "{code}");
    }
}

/// Even an unknown code falls back to the status, while the code and the body are kept.
#[test]
fn test_unknown_code_falls_back_to_status_but_keeps_the_code() {
    let body = error_xml("SomeVendorSpecificCode", "vendor said no");
    let err = map_error_response(StatusCode::FORBIDDEN, &body, "GET /b/k");
    let text = err.to_string();
    assert!(matches!(err, AppError::PermissionDenied(_)), "got {err:?}");
    assert!(text.contains("SomeVendorSpecificCode"), "got {text}");
    assert!(text.contains("vendor said no"), "got {text}");
}

/// When the body is not XML (an HTML page from a proxy, etc.), the decision rests on the status
/// alone.
#[test]
fn test_non_xml_body_falls_back_to_status() {
    let err = map_error_response(
        StatusCode::NOT_FOUND,
        "<html><body>404 Not Found</body></html>",
        "GET /b/k",
    );
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
}

#[test]
fn test_empty_body_falls_back_to_status() {
    // HEAD returns no body. The kind must be decided by the status alone.
    let err = map_error_response(StatusCode::NOT_FOUND, "", "HEAD /b/k");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    let err = map_error_response(StatusCode::FORBIDDEN, "", "HEAD /b/k");
    assert!(matches!(err, AppError::PermissionDenied(_)), "got {err:?}");
}

/// Under the `Read`/`Write` contract the kind is lowered to an `ErrorKind` (so that absence and
/// permission are kept even if it is crushed at a higher level).
#[test]
fn test_to_io_error_preserves_kind() {
    use std::io::ErrorKind;
    let body = error_xml("NoSuchKey", "missing");
    assert_eq!(
        to_io_error(StatusCode::NOT_FOUND, &body, "GET /b/k").kind(),
        ErrorKind::NotFound
    );
    let body = error_xml("AccessDenied", "nope");
    assert_eq!(
        to_io_error(StatusCode::FORBIDDEN, &body, "GET /b/k").kind(),
        ErrorKind::PermissionDenied
    );
    // A signature mismatch also goes to the permission-type kind (the caller of `Read` does not
    // distinguish the two).
    let body = error_xml("SignatureDoesNotMatch", "nope");
    assert_eq!(
        to_io_error(StatusCode::FORBIDDEN, &body, "GET /b/k").kind(),
        ErrorKind::PermissionDenied
    );
}

/// The message keeps the context of the operation (what was done to which path).
#[test]
fn test_context_is_kept_in_message() {
    let body = error_xml("NoSuchKey", "missing");
    let err = map_error_response(StatusCode::NOT_FOUND, &body, "GET /my-bucket/reports/a.txt");
    assert!(
        err.to_string().contains("/my-bucket/reports/a.txt"),
        "got {err}"
    );
}
