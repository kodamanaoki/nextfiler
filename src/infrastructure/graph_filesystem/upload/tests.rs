//! Tests of the Graph upload routes (`do_simple_put` / `create_upload_session` /
//! `background_simple_put_task`).
//!
//! The first 2 are regression tests for `Content-Length` (#1077). reqwest 0.13 / hyper 1.9
//! attach neither `Content-Length` nor `Transfer-Encoding: chunked` to a body of **length 0**.
//! Uploading a 0-byte file gets rejected with 411 Length Required by the front end of Graph
//! (IIS), so the length is set explicitly. The rest are tests of the transfer layer added in
//! #891.

use super::{background_simple_put_task, create_upload_session, do_simple_put};
use crate::domain::auth::ServiceType;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use mockito::{Matcher, Server};

// `Content-Length: 0` is sent even for a 0-byte file (an empty body).
// If the header is missing, the mock does not match and `do_simple_put` returns Err, i.e. the
// regression can be detected.
#[tokio::test]
async fn simple_put_sends_content_length_for_empty_body() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/upload")
        .match_header("authorization", "Bearer dummy_token")
        .match_header("content-length", "0")
        .with_status(201)
        .create_async()
        .await;

    // Calling `reqwest::Client::new()` directly panics because no rustls provider is registered
    // (due to the `rustls-no-provider` configuration). Always create it through `http_client`.
    let client = crate::infrastructure::http_client::new_client();
    let url = format!("{}/upload", server.url());
    do_simple_put(&client, "dummy_token", &url, Vec::new())
        .await
        .expect("uploading an empty file should succeed");

    _mock.assert_async().await;
}

// For a file with content the actual length is sent, and the explicit header is not doubled
// (if doubled, the value would be "5, 5" and match_header("5") would not match).
#[tokio::test]
async fn simple_put_sends_actual_length_for_non_empty_body() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/upload")
        .match_header("content-length", "5")
        .match_body(mockito::Matcher::Exact("hello".to_string()))
        .with_status(201)
        .create_async()
        .await;

    // Calling `reqwest::Client::new()` directly panics because no rustls provider is registered
    // (due to the `rustls-no-provider` configuration). Always create it through `http_client`.
    let client = crate::infrastructure::http_client::new_client();
    let url = format!("{}/upload", server.url());
    do_simple_put(&client, "dummy_token", &url, b"hello".to_vec())
        .await
        .expect("an ordinary upload should succeed");

    _mock.assert_async().await;
}

// ─── do_simple_put: error formatting on failure (#891) ────────────────────

// On failure the response body of the server goes into the error. With the status alone, it
// cannot be told whether the cause is exceeded capacity or insufficient permission, and neither
// the user nor the investigator is left with a clue.
#[tokio::test]
async fn simple_put_includes_response_body_in_error() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/upload")
        .with_status(507)
        .with_body("quotaLimitReached")
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let url = format!("{}/upload", server.url());
    let err = do_simple_put(&client, "dummy_token", &url, b"hello".to_vec())
        .await
        .expect_err("a non-2xx should be an error");

    assert!(
        err.to_string().contains("quotaLimitReached"),
        "the response body should be in the error: {}",
        err
    );
}

// ─── create_upload_session (#891) ─────────────────────────────────────────

// POSTs to the URL with `…:/content` rewritten to `…:/createUploadSession`, and returns the
// `uploadUrl` of the response. If the rewriting is wrong, the POST goes to the content URL.
#[tokio::test]
async fn create_upload_session_posts_to_rewritten_url() {
    let mut server = Server::new_async().await;

    let session = server
        .mock("POST", "/drives/d/root:/folder/a.txt:/createUploadSession")
        .match_header("authorization", "Bearer session_token")
        // The session is opened on the premise of overwriting (`replace` is specified explicitly
        // so that a write to an existing file is not rejected by the default `fail`).
        .match_body(Matcher::Json(serde_json::json!({
            "item": { "@microsoft.graph.conflictBehavior": "replace" }
        })))
        .with_status(200)
        .with_body(r#"{"uploadUrl": "https://upload.example.com/session/abc"}"#)
        .expect(1)
        .create_async()
        .await;
    let no_content_post = server
        .mock("POST", "/drives/d/root:/folder/a.txt:/content")
        .expect(0)
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let auth = auth_service_with_token("session_token", ServiceType::OneDriveBusiness);
    let content_url = format!("{}/drives/d/root:/folder/a.txt:/content", server.url());
    let upload_url = create_upload_session(&client, &auth, &content_url)
        .await
        .expect("creating the session should succeed");

    assert_eq!(upload_url, "https://upload.example.com/session/abc");
    session.assert_async().await;
    no_content_post.assert_async().await;
}

// If creating the session fails, the response body is included and it becomes an error.
#[tokio::test]
async fn create_upload_session_propagates_http_error() {
    let mut server = Server::new_async().await;

    let _session = server
        .mock("POST", "/drives/d/root:/a.txt:/createUploadSession")
        .with_status(403)
        .with_body("accessDenied")
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let auth = auth_service_with_token("session_token", ServiceType::OneDriveBusiness);
    let content_url = format!("{}/drives/d/root:/a.txt:/content", server.url());
    let err = create_upload_session(&client, &auth, &content_url)
        .await
        .expect_err("403 should be an error");

    assert!(
        err.to_string().contains("accessDenied"),
        "the response body should be in the error: {}",
        err
    );
}

// Even for a 200 it is an error if there is no `uploadUrl`. If an empty string were treated as the
// uploadUrl, the following chunk PUTs would keep going to an invalid URL.
#[tokio::test]
async fn create_upload_session_fails_when_upload_url_is_missing() {
    let mut server = Server::new_async().await;

    let _session = server
        .mock("POST", "/drives/d/root:/a.txt:/createUploadSession")
        .with_status(200)
        .with_body(r#"{"expirationDateTime": "2026-07-31T00:00:00Z"}"#)
        .create_async()
        .await;

    let client = crate::infrastructure::http_client::new_client();
    let auth = auth_service_with_token("session_token", ServiceType::OneDriveBusiness);
    let content_url = format!("{}/drives/d/root:/a.txt:/content", server.url());

    assert!(
        create_upload_session(&client, &auth, &content_url)
            .await
            .is_err(),
        "a response without uploadUrl should be an error"
    );
}

// ─── background_simple_put_task (#891) ────────────────────────────────────

// When the sending side is dropped without sending a value (an empty flush), it ends with Ok
// without issuing HTTP. If a PUT were issued here, every open_write → drop without a write would
// cost one round trip.
#[tokio::test]
async fn background_simple_put_task_skips_http_when_sender_is_dropped() {
    let mut server = Server::new_async().await;
    let no_put = server
        .mock("PUT", Matcher::Any)
        .expect(0)
        .create_async()
        .await;

    let (bytes_tx, bytes_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    drop(bytes_tx);

    background_simple_put_task(
        bytes_rx,
        result_tx,
        crate::infrastructure::http_client::new_client(),
        "dummy_token".to_string(),
        format!("{}/upload", server.url()),
    )
    .await;

    let result = result_rx
        .try_recv()
        .expect("the task should always return exactly one result");
    assert!(
        result.is_ok(),
        "an empty flush counts as success: {:?}",
        result.err()
    );
    no_put.assert_async().await;
}

// The received bytes are PUT as they are, and the result is returned.
#[tokio::test]
async fn background_simple_put_task_forwards_received_bytes() {
    let mut server = Server::new_async().await;
    let put = server
        .mock("PUT", "/upload")
        .match_header("authorization", "Bearer dummy_token")
        .match_body(Matcher::Exact("payload".to_string()))
        .with_status(201)
        .expect(1)
        .create_async()
        .await;

    let (bytes_tx, bytes_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    bytes_tx.send(b"payload".to_vec()).unwrap();

    background_simple_put_task(
        bytes_rx,
        result_tx,
        crate::infrastructure::http_client::new_client(),
        "dummy_token".to_string(),
        format!("{}/upload", server.url()),
    )
    .await;

    let result = result_rx
        .try_recv()
        .expect("the task should always return exactly one result");
    assert!(
        result.is_ok(),
        "the upload should succeed: {:?}",
        result.err()
    );
    put.assert_async().await;
}
