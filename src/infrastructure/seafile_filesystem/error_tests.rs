//! Unit tests of [`error`](super).
//!
//! The key point is that "**the kind is decided by the status and the body is carried as the
//! detail**". Even among 400s, only `name invalid.` is distinguished as an invalid name.

use super::*;
use crate::domain::error::IoDetail;

#[test]
fn test_extract_message_from_each_body_shape() {
    assert_eq!(
        extract_message(r#"{"error_msg":"Library x not found."}"#).as_deref(),
        Some("Library x not found.")
    );
    assert_eq!(
        extract_message(r#"{"detail":"Invalid token"}"#).as_deref(),
        Some("Invalid token")
    );
    assert_eq!(
        extract_message(r#"{"non_field_errors":["Unable to login with provided credentials."]}"#)
            .as_deref(),
        Some("Unable to login with provided credentials.")
    );
    assert_eq!(
        extract_message(r#"{"non_field_errors":["a","b"]}"#).as_deref(),
        Some("a; b")
    );
}

#[test]
fn test_extract_message_ignores_non_json_and_empty() {
    assert_eq!(extract_message(""), None);
    assert_eq!(extract_message("<html>502 Bad Gateway</html>"), None);
    assert_eq!(extract_message(r#"{"other":1}"#), None);
    assert_eq!(extract_message(r#"["x"]"#), None);
}

#[test]
fn test_401_is_authentication() {
    let err = map_error_response(
        StatusCode::UNAUTHORIZED,
        r#"{"detail":"Invalid token"}"#,
        "GET /api2/repos/",
    );
    assert!(matches!(err, AppError::AuthenticationError(_)), "{err:?}");
    assert!(err.to_string().contains("Invalid token"), "{err}");
}

#[test]
fn test_403_is_permission_denied() {
    let err = map_error_response(
        StatusCode::FORBIDDEN,
        r#"{"error_msg":"Permission denied."}"#,
        "DELETE /x",
    );
    assert!(matches!(err, AppError::PermissionDenied(_)), "{err:?}");
}

#[test]
fn test_404_is_path_not_found_and_keeps_detail() {
    let err = map_error_response(
        StatusCode::NOT_FOUND,
        r#"{"error_msg":"Folder /x/ not found."}"#,
        "GET /dir",
    );
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    assert!(err.to_string().contains("Folder /x/ not found."), "{err}");
}

#[test]
fn test_400_name_invalid_is_invalid_file_name() {
    let err = map_error_response(
        StatusCode::BAD_REQUEST,
        r#"{"error_msg":"name invalid."}"#,
        "POST /file",
    );
    assert!(matches!(err, AppError::InvalidFileName(_)), "{err:?}");
}

#[test]
fn test_other_400_is_plain_io_not_invalid_file_name() {
    let err = map_error_response(
        StatusCode::BAD_REQUEST,
        r#"{"error_msg":"path invalid."}"#,
        "GET /dir/detail",
    );
    assert!(matches!(err, AppError::Io(_)), "{err:?}");
    assert!(err.to_string().contains("path invalid."), "{err}");
}

#[test]
fn test_443_mentions_quota() {
    let status = StatusCode::from_u16(443).unwrap();
    let err = map_error_response(status, "", "POST upload");
    match err {
        AppError::Io(e) => assert!(e.to_string().contains("quota"), "{e}"),
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn seafile_quota_and_rejected_credentials_use_catalog_sentences() {
    let quota = map_error_response(StatusCode::from_u16(443).unwrap(), "", "POST upload");
    let AppError::Io(e) = quota else {
        panic!("expected Io");
    };
    assert_eq!(e.kind(), std::io::ErrorKind::Other);
    let inner = e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<IoDetail>())
        .expect("the quota error carries an IoDetail");
    let ErrorDetail::Localized { key, args } = &inner.0 else {
        panic!("expected a localized detail");
    };
    let expected_key = ErrorDetail::key("error-detail-seafile-quota").to_string();
    assert_eq!(*key, expected_key);
    assert!(
        args.iter()
            .any(|(name, value)| *name == "detail" && value.to_string().contains("POST upload")),
        "{args:?}"
    );

    let rejected = map_error_response(StatusCode::UNAUTHORIZED, "", "GET /x");
    let AppError::AuthenticationError(ErrorDetail::Localized { key, .. }) = rejected else {
        panic!("expected AuthenticationError(Localized)");
    };
    let expected_key = ErrorDetail::key("error-detail-credentials-rejected").to_string();
    assert_eq!(key, expected_key);
}

#[test]
fn test_5xx_is_io_with_status_and_body() {
    let err = map_error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        r#"{"error_msg":"Internal Server Error"}"#,
        "POST copy",
    );
    match err {
        AppError::Io(e) => {
            let text = e.to_string();
            assert!(text.contains("500"), "{text}");
            assert!(text.contains("Internal Server Error"), "{text}");
        }
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn test_to_io_error_keeps_kind() {
    let e = to_io_error(StatusCode::NOT_FOUND, "", "GET");
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    let e = to_io_error(StatusCode::FORBIDDEN, "", "GET");
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
    let e = to_io_error(StatusCode::BAD_GATEWAY, "", "GET");
    assert_eq!(e.kind(), std::io::ErrorKind::Other);
}
