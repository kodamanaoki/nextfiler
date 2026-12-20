//! Tests of the common Graph API utilities (#891).
//!
//! The basic forms of `build_graph_url` (root / ordinary path / Business) are pinned by
//! `onedrive_filesystem/tests.rs`, so to avoid duplication this file only adds
//! **the handling of encoding and of empty segments**.

use super::*;
use mockito::Server;

// ─── encode_item_path_for_api ─────────────────────────────────────────────

// The `/` that separates segments is left unencoded. If the whole path were passed to
// `urlencoding::encode` it would become `%2F`, which Graph treats as part of a single name, and
// that always gives a 404.
#[test]
fn encode_item_path_keeps_separators() {
    assert_eq!(
        encode_item_path_for_api("folder/sub/a.txt"),
        "folder/sub/a.txt"
    );
}

// Spaces and non-ASCII characters are percent-encoded.
#[test]
fn encode_item_path_escapes_spaces_and_non_ascii() {
    assert_eq!(encode_item_path_for_api("my folder"), "my%20folder");
    assert_eq!(
        encode_item_path_for_api("資料/Book.xlsx"),
        "%E8%B3%87%E6%96%99/Book.xlsx"
    );
}

// Symbols that have a meaning in a URL are also escaped inside a segment (what follows `#` is not
// dropped).
#[test]
fn encode_item_path_escapes_url_delimiters() {
    assert_eq!(encode_item_path_for_api("a#b?c.txt"), "a%23b%3Fc.txt");
}

#[test]
fn encode_item_path_of_empty_string_is_empty() {
    assert_eq!(encode_item_path_for_api(""), "");
}

// ─── build_graph_url ──────────────────────────────────────────────────────

// Empty segments produced by consecutive slashes or a trailing slash are dropped. If kept, they
// would give a URL like `https://host//Documents`.
#[test]
fn build_graph_url_skips_empty_segments() {
    assert_eq!(
        build_graph_url("https://host", "//Documents//a.txt/"),
        "https://host/Documents/a.txt"
    );
}

// A trailing slash on the prefix side is not doubled either.
#[test]
fn build_graph_url_trims_trailing_slash_of_prefix() {
    assert_eq!(
        build_graph_url("https://host/", "a.txt"),
        "https://host/a.txt"
    );
}

// The item path side is percent-encoded too (the contract is to return an RFC 3986-compliant
// URL).
#[test]
fn build_graph_url_percent_encodes_segments() {
    assert_eq!(
        build_graph_url("https://host", "my folder/資料.txt"),
        "https://host/my%20folder/%E8%B3%87%E6%96%99.txt"
    );
}

// ─── check_graph_response ─────────────────────────────────────────────────

// On success the response is passed through as is (a following `.json()` must be readable).
#[tokio::test]
async fn check_graph_response_passes_success_through() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("GET", "/item")
        .with_status(200)
        .with_body(r#"{"id":"abc"}"#)
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let response = client
        .get(format!("{}/item", server.url()))
        .send()
        .await
        .unwrap();
    let passed = check_graph_response(response, "get item", AppError::OneDriveError)
        .await
        .expect("2xx should be passed through");

    let json: serde_json::Value = passed.json().await.unwrap();
    assert_eq!(
        json["id"], "abc",
        "the body should be handed over unconsumed"
    );
}

// On an error the operation name and the body go into the diagnostic, and the error is returned
// in the variant the caller specified.
#[tokio::test]
async fn check_graph_response_wraps_error_body_with_context() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("GET", "/item")
        .with_status(404)
        .with_body("itemNotFound")
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let response = client
        .get(format!("{}/item", server.url()))
        .send()
        .await
        .unwrap();
    let err = check_graph_response(response, "resolve item id", AppError::SharePointError)
        .await
        .expect_err("404 should be an error");

    match err {
        AppError::SharePointError(msg) => {
            let expected = ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                "resolve item id: itemNotFound",
            )
            .to_string();
            assert_eq!(msg.to_string(), expected);
        }
        other => panic!(
            "should return in the variant make_err specified: {:?}",
            other
        ),
    }
}

// The error is the shared catalog key; the operation name and the response body stay in the
// diagnostic so that a bug report is still useful.
#[tokio::test]
async fn check_graph_response_keeps_the_body_in_the_diagnostic() {
    let mut server = Server::new_async().await;
    let _mock = server
        .mock("GET", "/item")
        .with_status(403)
        .with_body("accessDenied-body")
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let response = client
        .get(format!("{}/item", server.url()))
        .send()
        .await
        .unwrap();
    let err = check_graph_response(response, "copy item", AppError::OneDriveError)
        .await
        .expect_err("403 should be an error");

    match err {
        AppError::OneDriveError(detail) => {
            let text = detail.to_string();
            assert!(
                text.contains(
                    &ErrorDetail::key("error-detail-server-operation-failed").to_string()
                ),
                "the shared key is lost: {text}"
            );
            assert!(
                text.contains("copy item"),
                "the operation name is lost: {text}"
            );
            assert!(
                text.contains("accessDenied-body"),
                "the response body is lost: {text}"
            );
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}

// ─── driveItem date and time (#1748) ────────────────────────────────────────────

/// `createdDateTime` is restored from JSON and interpreted **separately** from
/// `lastModifiedDateTime`.
///
/// An implementation that mixes the two up (`created := last_modified`) would turn green on a
/// response that reports the same time, because the values coincide. The fixture deliberately
/// uses different times.
#[test]
fn graph_item_parses_created_and_modified_independently() {
    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"memo.txt","size":7,
             "lastModifiedDateTime":"2026-01-02T03:04:05Z",
             "createdDateTime":"2025-11-05T09:02:03Z"}"#,
    )
    .expect("driveItem should be restorable");

    let created = gi
        .created_time()
        .expect("the creation time should be interpretable");
    let modified = gi
        .last_modified_time()
        .expect("the modification time should be interpretable");
    assert_eq!(
        created,
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_333_323)
    );
    assert_eq!(
        modified,
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_767_323_045)
    );
    assert_ne!(
        created, modified,
        "the creation time and modification time should be resolved separately"
    );
}

/// Deserialization succeeds even for a response that does not return `createdDateTime`, and the
/// creation time becomes `None`.
///
/// The response of an upload or a copy returns only the minimal fields. If it were required here,
/// routes unrelated to the creation time would break wholesale.
#[test]
fn graph_item_without_created_date_time_deserializes_to_none() {
    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-02T03:04:05Z"}"#,
    )
    .expect("should be restorable even without createdDateTime");

    assert_eq!(gi.created_time(), None);
    assert!(gi.last_modified_time().is_some());
}

/// A date-time string that cannot be interpreted gives `None` (the whole item is not discarded).
#[test]
fn graph_item_rejects_unparsable_created_date_time() {
    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-02T03:04:05Z",
             "createdDateTime":"not a date"}"#,
    )
    .expect("the restoration itself should succeed");

    assert_eq!(gi.created_time(), None);
}

/// A date before 1601, which a `SystemTime` cannot hold, is no date; it used to panic and fail the
/// whole listing of the folder (#3448). The first date that fits is kept.
#[test]
fn graph_item_with_a_date_before_1601_has_no_date() {
    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"a.txt","size":1,"lastModifiedDateTime":"0001-01-01T00:00:00Z",
             "createdDateTime":"1600-12-31T23:59:59Z"}"#,
    )
    .expect("the restoration itself should succeed");
    assert_eq!(gi.last_modified_time(), None);
    assert_eq!(gi.created_time(), None);

    let gi: GraphItem = serde_json::from_str(
        r#"{"name":"a.txt","size":1,"lastModifiedDateTime":"1601-01-01T00:00:00Z"}"#,
    )
    .expect("the restoration itself should succeed");
    assert!(gi.last_modified_time().is_some());
}
