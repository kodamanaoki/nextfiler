//! Tests of `error`. They pin the mapping table (the kind is **decided by the code**) one entry at
//! a time.

use super::*;

#[test]
fn api_codes_map_to_the_documented_kinds() {
    assert!(matches!(
        map_api_error(-9, "f"),
        AppError::PathNotFound(m) if m.contains("API_ENOENT")
    ));
    assert!(matches!(
        map_api_error(-11, "f"),
        AppError::PermissionDenied(_)
    ));
    assert!(matches!(
        map_api_error(-12, "p"),
        AppError::AlreadyExists(_)
    ));
    // An expired session needs a new sign-in.
    assert!(matches!(map_api_error(-15, "f"), AppError::Unauthorized));
    let quota = ErrorDetail::key("error-detail-mega-storage-quota").to_string();
    for code in [-17, -24, -29] {
        assert!(
            matches!(map_api_error(code, "p"), AppError::MegaError(m) if m.to_string().contains(&quota)),
            "{code}"
        );
    }
    let integrity = ErrorDetail::key("error-detail-mega-integrity").to_string();
    assert!(matches!(
        map_api_error(-14, "g"),
        AppError::MegaError(m) if m.to_string().contains(&integrity)
    ));
    let blocked = ErrorDetail::key("error-detail-mega-blocked").to_string();
    assert!(matches!(
        map_api_error(-16, "us"),
        AppError::MegaError(m) if m.to_string().contains(&blocked)
    ));
    // A code that is known but has no dedicated mapping carries the code name.
    assert!(matches!(
        map_api_error(-18, "g"),
        AppError::MegaError(m) if m.to_string().contains("API_ETEMPUNAVAIL") && m.to_string().contains("-18")
    ));
    // Even an unknown code gives a MegaError without panicking.
    assert!(matches!(
        map_api_error(-999, "g"),
        AppError::MegaError(m) if m.to_string().contains("API_E?")
    ));
}

#[test]
fn api_error_wrapper_exposes_name_and_mapping() {
    let e = MegaApiError(-9);
    assert!(e.is(API_ENOENT));
    assert_eq!(e.name(), "API_ENOENT");
    assert!(matches!(e.into_app_error("a"), AppError::PathNotFound(_)));
}

#[test]
fn transfer_quota_message_carries_time_left() {
    let wait = ErrorDetail::key("error-detail-mega-transfer-quota-wait").to_string();
    let plain = ErrorDetail::key("error-detail-mega-transfer-quota").to_string();
    let with = transfer_quota_error("g", Some(1800));
    assert!(
        matches!(&with, AppError::MegaError(m) if m.to_string().contains(&wait) && m.to_string().contains("seconds=1800"))
    );
    let without = transfer_quota_error("g", None);
    assert!(
        matches!(&without, AppError::MegaError(m) if m.to_string().contains(&plain) && !m.to_string().contains(&wait))
    );
}

#[test]
fn transfer_quota_carries_the_wait_in_its_arguments() {
    // The wait and the context travel as arguments of the key, not as text in a sentence.
    let AppError::MegaError(detail) = transfer_quota_error("g", Some(1800)) else {
        panic!("expected MegaError");
    };
    assert_eq!(
        detail,
        ErrorDetail::key_with(
            "error-detail-mega-transfer-quota-wait",
            vec![("seconds", "1800".to_string()), ("detail", "g".to_string())],
        )
    );
    let AppError::MegaError(detail) = transfer_quota_error("g", None) else {
        panic!("expected MegaError");
    };
    let expected = ErrorDetail::with_diagnostic("error-detail-mega-transfer-quota", "g");
    assert_eq!(detail, expected);
}

#[test]
fn http_statuses_map_to_the_documented_kinds() {
    let map = |code: u16, left| map_http_status(StatusCode::from_u16(code).unwrap(), left, "GET");
    assert!(
        matches!(map(509, Some(30)), AppError::MegaError(m) if m.to_string().contains(&ErrorDetail::key("error-detail-mega-transfer-quota-wait").to_string()) && m.to_string().contains("seconds=30"))
    );
    assert!(matches!(map(404, None), AppError::PathNotFound(_)));
    assert!(matches!(map(410, None), AppError::PathNotFound(_)));
    assert!(matches!(map(403, None), AppError::PermissionDenied(_)));
    assert!(matches!(map(500, None), AppError::MegaError(m) if m.to_string().contains("500")));
}

#[tokio::test]
async fn reqwest_connect_error_keeps_kind_and_drops_the_url() {
    // Make it fail by connecting to a closed port. The URL (which may contain the session ID) does
    // not appear in the message.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let client = crate::infrastructure::http_client::new_client();
    let err = client
        .get(format!("http://127.0.0.1:{port}/secret-token"))
        .send()
        .await
        .unwrap_err();
    let mapped = map_reqwest_error(err, "GET");
    match mapped {
        AppError::Io(e) => {
            assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused);
            assert!(!e.to_string().contains("secret-token"), "{e}");
        }
        other => panic!("expected Io: {other:?}"),
    }
}
