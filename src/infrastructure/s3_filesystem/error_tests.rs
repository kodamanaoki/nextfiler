//! [`error`](super) の単体テスト。
//!
//! 要点は「**同じ 403 でも原因が違う**」を種別として保てているか。S3 は権限不足も
//! 署名不一致も時計ずれも 403 で返すため、ステータスだけで畳むと切り分けができない。

use super::*;

fn error_xml(code: &str, message: &str) -> String {
    format!("<Error><Code>{code}</Code><Message>{message}</Message></Error>")
}

/// 署名不一致は**認証エラー**（権限エラーではない）。
/// `PermissionDenied` に畳むと、ユーザーはシークレットではなく IAM ポリシーを疑う。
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

/// 権限不足は `PermissionDenied`。
#[test]
fn test_access_denied_is_permission() {
    let body = error_xml("AccessDenied", "Access Denied");
    let err = map_error_response(StatusCode::FORBIDDEN, &body, "GET /b/k");
    assert!(matches!(err, AppError::PermissionDenied(_)), "got {err:?}");
}

/// 時計ずれは資格情報の問題ではないので、その旨をメッセージに出す。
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

/// リージョン違いはエンドポイント設定の誤り。原因を文面に載せる。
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

/// バケットが別リージョンにある場合の誘導。
#[test]
fn test_permanent_redirect_points_at_endpoint() {
    let body = error_xml(
        "PermanentRedirect",
        "The bucket you are attempting to access must be addressed using the specified endpoint",
    );
    let err = map_error_response(StatusCode::MOVED_PERMANENTLY, &body, "GET /b");
    let text = err.to_string();
    assert!(text.contains("endpoint"), "got {text}");
}

/// 未知のコードでもステータスへフォールバックし、コードと本文は保持する。
#[test]
fn test_unknown_code_falls_back_to_status_but_keeps_the_code() {
    let body = error_xml("SomeVendorSpecificCode", "vendor said no");
    let err = map_error_response(StatusCode::FORBIDDEN, &body, "GET /b/k");
    let text = err.to_string();
    assert!(matches!(err, AppError::PermissionDenied(_)), "got {err:?}");
    assert!(text.contains("SomeVendorSpecificCode"), "got {text}");
    assert!(text.contains("vendor said no"), "got {text}");
}

/// 本文が XML でない（プロキシの HTML ページ等）ときはステータスだけで判断する。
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
    // HEAD は本文を返さない。ステータスだけで種別が決まること。
    let err = map_error_response(StatusCode::NOT_FOUND, "", "HEAD /b/k");
    assert!(matches!(err, AppError::PathNotFound(_)), "got {err:?}");
    let err = map_error_response(StatusCode::FORBIDDEN, "", "HEAD /b/k");
    assert!(matches!(err, AppError::PermissionDenied(_)), "got {err:?}");
}

/// `Read`/`Write` 契約では種別を `ErrorKind` へ落とす（上位で潰れても不在・権限は保つ）。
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
    // 署名不一致も権限系の kind へ（`Read` の呼び出し側は両者を区別しない）。
    let body = error_xml("SignatureDoesNotMatch", "nope");
    assert_eq!(
        to_io_error(StatusCode::FORBIDDEN, &body, "GET /b/k").kind(),
        ErrorKind::PermissionDenied
    );
}

/// メッセージには操作の文脈（どのパスへの何か）が残ること。
#[test]
fn test_context_is_kept_in_message() {
    let body = error_xml("NoSuchKey", "missing");
    let err = map_error_response(StatusCode::NOT_FOUND, &body, "GET /my-bucket/reports/a.txt");
    assert!(
        err.to_string().contains("/my-bucket/reports/a.txt"),
        "got {err}"
    );
}
