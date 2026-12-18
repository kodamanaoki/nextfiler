//! Unit tests of [`client`](super) (mockito).
//!
//! What they check is **the encoding of URLs and queries, the assembly of headers (Authorization /
//! OTP)** and **the interpretation of responses** (the response shapes of Seafile that were
//! measured are reproduced with mocks).

use super::*;
use mockito::{Matcher, Server};
use std::time::UNIX_EPOCH;

fn mock_client(server: &Server, token: Option<&str>) -> SeafileClient {
    let url = url::Url::parse(&server.url()).unwrap();
    SeafileClient::new(
        SeafileEndpoint {
            host: url.host_str().unwrap().to_string(),
            port: url.port().unwrap(),
            secure: false,
        },
        token.map(str::to_string),
    )
    .unwrap()
}

// ─── Endpoints ────────────────────────────────────────────────────────

#[test]
fn test_origin_omits_default_port() {
    let ep = |host: &str, port, secure| SeafileEndpoint {
        host: host.to_string(),
        port,
        secure,
    };
    assert_eq!(ep("h.example", 443, true).origin(), "https://h.example");
    assert_eq!(ep("h.example", 80, false).origin(), "http://h.example");
    assert_eq!(
        ep("h.example", 8000, false).origin(),
        "http://h.example:8000"
    );
    // 443 for plain and 80 for TLS are not defaults, so they are written.
    assert_eq!(ep("h.example", 443, false).origin(), "http://h.example:443");
    assert_eq!(ep("::1", 8000, false).origin(), "http://[::1]:8000");
}

#[test]
fn test_default_port_by_scheme() {
    assert_eq!(SeafileEndpoint::default_port(true), 443);
    assert_eq!(SeafileEndpoint::default_port(false), 80);
}

// ─── Authentication ───────────────────────────────────────────────────

#[tokio::test]
async fn test_auth_token_returns_token() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("POST", "/api2/auth-token/")
        .match_body(Matcher::AllOf(vec![
            Matcher::Regex("username=alice%40example.com".to_string()),
            Matcher::Regex("password=p%26ss".to_string()),
        ]))
        .with_status(200)
        .with_body(r#"{"token":"0123456789abcdef"}"#)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    let outcome = client
        .auth_token("alice@example.com", "p&ss", None)
        .await
        .unwrap();
    assert_eq!(outcome, AuthTokenOutcome::Token("0123456789abcdef".into()));
    mock.assert_async().await;
}

/// 2FA enabled and no OTP: 400 + the response header `X-Seafile-OTP: required` (measurement).
/// The header name is case-insensitive.
#[tokio::test]
async fn test_auth_token_otp_required() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api2/auth-token/")
        .with_status(400)
        .with_header("X-Seafile-OTP", "required")
        .with_body(r#"{"non_field_errors":["Two factor auth token is missing."]}"#)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    let outcome = client.auth_token("a", "b", None).await.unwrap();
    assert_eq!(outcome, AuthTokenOutcome::OtpRequired);
}

/// A wrong password (measurement: 400, no header, only the body) is a rejection. If confused with
/// an OTP request, a wrong password would open the OTP field.
#[tokio::test]
async fn test_auth_token_bad_credentials() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api2/auth-token/")
        .with_status(400)
        .with_body(r#"{"non_field_errors":["Unable to login with provided credentials."]}"#)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    let outcome = client.auth_token("a", "bad", None).await.unwrap();
    assert_eq!(
        outcome,
        AuthTokenOutcome::Rejected("Unable to login with provided credentials.".into())
    );
}

/// A wrong OTP (live measurement: 400, **the `X-Seafile-OTP: required` header is attached**) is
/// also a rejection. If it were read as a "request" from the header alone although an OTP was
/// sent, a wrong code would merely reopen the field and the rejection message would not arrive.
#[tokio::test]
async fn test_auth_token_bad_otp_is_rejected_not_otp_required() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api2/auth-token/")
        .with_status(400)
        .with_header("X-Seafile-OTP", "required")
        .with_body(r#"{"non_field_errors":["Two factor auth token is invalid."]}"#)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    let outcome = client.auth_token("a", "b", Some("000000")).await.unwrap();
    assert!(matches!(outcome, AuthTokenOutcome::Rejected(m) if m.contains("invalid")));
}

/// The OTP is sent in the request header `X-SEAFILE-OTP`.
#[tokio::test]
async fn test_auth_token_sends_otp_header() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("POST", "/api2/auth-token/")
        .match_header("x-seafile-otp", "123456")
        .with_status(200)
        .with_body(r#"{"token":"t"}"#)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    client.auth_token("a", "b", Some("123456")).await.unwrap();
    mock.assert_async().await;
}

/// The header is not attached when no OTP is passed.
#[tokio::test]
async fn test_auth_token_without_otp_sends_no_otp_header() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("POST", "/api2/auth-token/")
        .match_header("x-seafile-otp", Matcher::Missing)
        .with_status(200)
        .with_body(r#"{"token":"t"}"#)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    client.auth_token("a", "b", None).await.unwrap();
    mock.assert_async().await;
}

#[tokio::test]
async fn test_auth_token_server_error_is_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api2/auth-token/")
        .with_status(500)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    let err = client.auth_token("a", "b", None).await.unwrap_err();
    assert!(matches!(err, AppError::Io(_)), "{err:?}");
}

// ─── Token header ─────────────────────────────────────────────────────

/// `Authorization: Token <token>` is attached to the APIs under the origin. Forgetting it gives 403.
#[tokio::test]
async fn test_api_requests_carry_token_header() {
    let mut server = Server::new_async().await;
    let ping = server
        .mock("GET", "/api2/auth/ping/")
        .match_header("authorization", "Token abc123")
        .with_status(200)
        .with_body(r#""pong""#)
        .create_async()
        .await;
    let repos = server
        .mock("GET", "/api2/repos/")
        .match_header("authorization", "Token abc123")
        .with_status(200)
        .with_body("[]")
        .create_async()
        .await;
    let mkdir = server
        .mock("POST", "/api/v2.1/repos/r1/dir/")
        .match_header("authorization", "Token abc123")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"obj_name":"d"}"#)
        .create_async()
        .await;
    let client = mock_client(&server, Some("abc123"));
    client.ping().await.unwrap();
    client.list_repos().await.unwrap();
    client.mkdir("r1", "/d").await.unwrap();
    ping.assert_async().await;
    repos.assert_async().await;
    mkdir.assert_async().await;
}

#[tokio::test]
async fn test_set_token_applies_to_later_requests() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("GET", "/api2/auth/ping/")
        .match_header("authorization", "Token later")
        .with_status(200)
        .with_body(r#""pong""#)
        .create_async()
        .await;
    let client = mock_client(&server, None);
    client.set_token("later".to_string());
    client.ping().await.unwrap();
    mock.assert_async().await;
}

/// An invalid token (measurement: 401 `{"detail":"Invalid token"}`) is an authentication error.
#[tokio::test]
async fn test_invalid_token_maps_to_authentication_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/auth/ping/")
        .with_status(401)
        .with_body(r#"{"detail":"Invalid token"}"#)
        .create_async()
        .await;
    let client = mock_client(&server, Some("bad"));
    let err = client.ping().await.unwrap_err();
    assert!(matches!(err, AppError::AuthenticationError(_)), "{err:?}");
}

#[tokio::test]
async fn test_retired_client_refuses_requests() {
    let server = Server::new_async().await;
    let client = mock_client(&server, Some("t"));
    client.retire();
    assert!(matches!(
        client.ping().await.unwrap_err(),
        AppError::FileSystemRetired(_)
    ));
    assert!(matches!(
        client.auth_token("a", "b", None).await.unwrap_err(),
        AppError::FileSystemRetired(_)
    ));
    assert!(client.link_request(Method::GET, "http://x/").is_err());
}

// ─── Libraries ────────────────────────────────────────────────────────

/// Measurement: the same id can be duplicated under different kinds. Duplicates are removed by id
/// and the one that appeared first is kept.
#[tokio::test]
async fn test_list_repos_dedups_by_id() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/repos/")
        .with_status(200)
        .with_body(
            r#"[
            {"type":"repo","id":"r1","name":"Mine","encrypted":false,"permission":"rw","size":10,"mtime":1700000000,"owner":"a"},
            {"type":"srepo","id":"r1","name":"Mine (shared)","encrypted":false,"permission":"r","size":10,"mtime":1700000000},
            {"type":"grepo","id":"r2","name":"Group","encrypted":true,"permission":"r","size":0,"mtime":1700000100}
        ]"#,
        )
        .create_async()
        .await;
    let repos = mock_client(&server, Some("t")).list_repos().await.unwrap();
    assert_eq!(repos.len(), 2);
    assert_eq!(repos[0].id, "r1");
    assert_eq!(repos[0].kind, "repo", "the one that appeared first is kept");
    assert_eq!(repos[0].name, "Mine");
    assert_eq!(repos[0].permission, "rw");
    assert_eq!(repos[0].size, 10);
    assert_eq!(
        repos[0].mtime,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );
    assert_eq!(repos[1].id, "r2");
    assert!(repos[1].encrypted);
    assert_eq!(repos[1].permission, "r");
}

/// Measurement: libraries with the same name are listed side by side. They are not folded by name;
/// if the ids differ they are kept as separate items.
#[tokio::test]
async fn test_list_repos_keeps_same_name_distinct_ids() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/repos/")
        .with_status(200)
        .with_body(
            r#"[
            {"type":"repo","id":"r1","name":"Docs","encrypted":false,"permission":"rw","size":0,"mtime":1},
            {"type":"srepo","id":"r2","name":"Docs","encrypted":false,"permission":"rw","size":0,"mtime":2}
        ]"#,
        )
        .create_async()
        .await;
    let repos = mock_client(&server, Some("t")).list_repos().await.unwrap();
    let ids: Vec<_> = repos.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["r1", "r2"]);
    assert!(repos.iter().all(|r| r.name == "Docs"));
}

#[tokio::test]
async fn test_repo_info_parses_encrypted() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/repos/r9/")
        .with_status(200)
        .with_body(r#"{"repo_id":"r9","repo_name":"Secret","encrypted":true,"permission":"rw"}"#)
        .create_async()
        .await;
    let repo = mock_client(&server, Some("t"))
        .repo_info("r9")
        .await
        .unwrap();
    assert_eq!(repo.id, "r9");
    assert_eq!(repo.name, "Secret");
    assert!(repo.encrypted);
}

#[tokio::test]
async fn test_repo_info_missing_is_path_not_found() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/repos/nope/")
        .with_status(404)
        .with_body(r#"{"error_msg":"Library nope not found."}"#)
        .create_async()
        .await;
    let err = mock_client(&server, Some("t"))
        .repo_info("nope")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

// ─── Lookup ───────────────────────────────────────────────────────────

#[tokio::test]
async fn test_list_dir_parses_files_and_dirs() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/repos/r1/dir/")
        .match_query(Matcher::UrlEncoded("p".into(), "/a".into()))
        .with_status(200)
        .with_body(
            r#"[
            {"type":"dir","name":"sub","id":"x","mtime":1700000000,"permission":"rw"},
            {"type":"file","name":"f.txt","id":"y","size":42,"mtime":1700000001,"permission":"r"},
            {"type":"weird","name":"skipped"}
        ]"#,
        )
        .create_async()
        .await;
    let items = mock_client(&server, Some("t"))
        .list_dir("r1", "/a")
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].kind, SeafileItemKind::Dir);
    assert_eq!(items[0].name, "sub");
    assert_eq!(items[0].size, None);
    assert_eq!(items[1].kind, SeafileItemKind::File);
    assert_eq!(items[1].size, Some(42));
    assert_eq!(items[1].permission, "r");
}

#[tokio::test]
async fn test_file_detail_parses_seconds_mtime() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/repos/r1/file/detail/")
        .match_query(Matcher::UrlEncoded("p".into(), "/a.txt".into()))
        .with_status(200)
        .with_body(r#"{"type":"file","name":"a.txt","size":5,"mtime":1700000000}"#)
        .create_async()
        .await;
    let d = mock_client(&server, Some("t"))
        .file_detail("r1", "/a.txt")
        .await
        .unwrap();
    assert_eq!(d.kind, SeafileItemKind::File);
    assert_eq!(d.size, Some(5));
    assert_eq!(
        d.mtime,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );
}

/// The `mtime` of `/api/v2.1/.../dir/detail/` is an ISO8601 string (measurement). The query name is
/// `path`.
#[tokio::test]
async fn test_dir_detail_parses_iso8601_mtime() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api/v2.1/repos/r1/dir/detail/")
        .match_query(Matcher::UrlEncoded("path".into(), "/d".into()))
        .with_status(200)
        .with_body(r#"{"name":"d","mtime":"2023-11-14T22:13:20+00:00","permission":"rw"}"#)
        .create_async()
        .await;
    let d = mock_client(&server, Some("t"))
        .dir_detail("r1", "/d")
        .await
        .unwrap();
    assert_eq!(d.kind, SeafileItemKind::Dir);
    assert_eq!(d.name, "d");
    assert_eq!(d.size, None);
    assert_eq!(
        d.mtime,
        Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
    );
}

#[test]
fn test_parse_mtime_variants() {
    let secs = |s: u64| Some(UNIX_EPOCH + Duration::from_secs(s));
    assert_eq!(parse_mtime(Some(&serde_json::json!(60))), secs(60));
    assert_eq!(
        parse_mtime(Some(&serde_json::json!("1970-01-01T09:01:00+09:00"))),
        secs(60)
    );
    assert_eq!(
        parse_mtime(Some(&serde_json::json!("1970-01-01T00:01:00"))),
        secs(60)
    );
    assert_eq!(parse_mtime(Some(&serde_json::json!("garbage"))), None);
    assert_eq!(parse_mtime(Some(&serde_json::json!(-5))), None);
    assert_eq!(parse_mtime(None), None);
}

/// An `mtime` a `SystemTime` cannot hold is no date, not a panic (#3415).
#[test]
fn mtime_past_system_time_is_no_date() {
    assert_eq!(
        parse_mtime(Some(&serde_json::json!(99999999999999u64))),
        None
    );
    assert_eq!(
        parse_mtime(Some(&serde_json::json!("+40000-01-01T00:00:00"))),
        None
    );
}

/// A name containing Japanese, whitespace, `& + # %` and `(1)` is not broken in the query.
/// Neglecting the encoding would cut everything after `#`, turn `&` into a separate argument and
/// turn `+` into a space, so it is pinned by the **decoded value** that the server receives.
#[tokio::test]
async fn test_query_path_is_percent_encoded() {
    let tricky = "/日本語 フォルダ/a&b+c#d%e (1).txt";
    let mut server = Server::new_async().await;
    let list = server
        .mock("GET", "/api2/repos/r1/dir/")
        .match_query(Matcher::UrlEncoded("p".into(), tricky.into()))
        .with_status(200)
        .with_body("[]")
        .create_async()
        .await;
    let detail = server
        .mock("GET", "/api/v2.1/repos/r1/dir/detail/")
        .match_query(Matcher::UrlEncoded("path".into(), tricky.into()))
        .with_status(200)
        .with_body(r#"{"name":"x"}"#)
        .create_async()
        .await;
    let mkdir = server
        .mock("POST", "/api/v2.1/repos/r1/dir/")
        .match_query(Matcher::UrlEncoded("p".into(), tricky.into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"x"}"#)
        .create_async()
        .await;
    let del = server
        .mock("DELETE", "/api/v2.1/repos/r1/file/")
        .match_query(Matcher::UrlEncoded("p".into(), tricky.into()))
        .with_status(200)
        .with_body(r#"{"success":true}"#)
        .create_async()
        .await;
    let dl = server
        .mock("GET", "/api2/repos/r1/file/")
        .match_query(Matcher::UrlEncoded("p".into(), tricky.into()))
        .with_status(200)
        .with_body(r#""http://h/seafhttp/files/t/x""#)
        .create_async()
        .await;
    let up = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::UrlEncoded("p".into(), tricky.into()))
        .with_status(200)
        .with_body(r#""http://h/seafhttp/upload-api/t""#)
        .create_async()
        .await;
    let client = mock_client(&server, Some("t"));
    client.list_dir("r1", tricky).await.unwrap();
    client.dir_detail("r1", tricky).await.unwrap();
    client.mkdir("r1", tricky).await.unwrap();
    client.delete_file("r1", tricky).await.unwrap();
    assert_eq!(
        client.download_link("r1", tricky).await.unwrap(),
        "http://h/seafhttp/files/t/x"
    );
    client.upload_link("r1", tricky).await.unwrap();
    for m in [list, detail, mkdir, del, dl, up] {
        m.assert_async().await;
    }
}

#[test]
fn test_enc_encodes_reserved_characters() {
    assert_eq!(enc("/a b"), "%2Fa%20b");
    assert_eq!(enc("a&b+c#d%e"), "a%26b%2Bc%23d%25e");
    assert_eq!(enc("(1)"), "%281%29");
    assert_eq!(enc("日"), "%E6%97%A5");
}

// ─── Create, rename and delete ────────────────────────────────────────

/// Measurement: if the same name exists it succeeds as `new (1)`. The actual name that came back is
/// returned as is.
#[tokio::test]
async fn test_mkdir_returns_server_obj_name() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("POST", "/api/v2.1/repos/r1/dir/")
        .match_query(Matcher::UrlEncoded("p".into(), "/a/x".into()))
        .match_body(Matcher::UrlEncoded("operation".into(), "mkdir".into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"x (1)","parent_dir":"/a"}"#)
        .create_async()
        .await;
    let name = mock_client(&server, Some("t"))
        .mkdir("r1", "/a/x")
        .await
        .unwrap();
    assert_eq!(name, "x (1)");
    mock.assert_async().await;
}

#[tokio::test]
async fn test_create_file_returns_server_obj_name() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("POST", "/api/v2.1/repos/r1/file/")
        .match_query(Matcher::UrlEncoded("p".into(), "/f.txt".into()))
        .match_body(Matcher::UrlEncoded("operation".into(), "create".into()))
        .with_status(200)
        .with_body(r#"{"obj_name":"f (1).txt","size":0}"#)
        .create_async()
        .await;
    let name = mock_client(&server, Some("t"))
        .create_file("r1", "/f.txt")
        .await
        .unwrap();
    assert_eq!(name, "f (1).txt");
    mock.assert_async().await;
}

#[tokio::test]
async fn test_mkdir_without_obj_name_is_an_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/v2.1/repos/r1/dir/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"success":true}"#)
        .create_async()
        .await;
    let err = mock_client(&server, Some("t"))
        .mkdir("r1", "/x")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Io(_)), "{err:?}");
}

#[tokio::test]
async fn test_rename_file_and_dir_use_their_own_endpoints() {
    let mut server = Server::new_async().await;
    let file = server
        .mock("POST", "/api/v2.1/repos/r1/file/")
        .match_query(Matcher::UrlEncoded("p".into(), "/a.txt".into()))
        .match_body(Matcher::AllOf(vec![
            Matcher::UrlEncoded("operation".into(), "rename".into()),
            Matcher::UrlEncoded("newname".into(), "b c.txt".into()),
        ]))
        .with_status(200)
        .with_body(r#"{"obj_name":"b c (2).txt"}"#)
        .create_async()
        .await;
    let dir = server
        .mock("POST", "/api/v2.1/repos/r1/dir/")
        .match_query(Matcher::UrlEncoded("p".into(), "/d".into()))
        .match_body(Matcher::AllOf(vec![
            Matcher::UrlEncoded("operation".into(), "rename".into()),
            Matcher::UrlEncoded("newname".into(), "e".into()),
        ]))
        .with_status(200)
        .with_body(r#"{"obj_name":"e"}"#)
        .create_async()
        .await;
    let client = mock_client(&server, Some("t"));
    assert_eq!(
        client.rename_file("r1", "/a.txt", "b c.txt").await.unwrap(),
        "b c (2).txt"
    );
    assert_eq!(client.rename_dir("r1", "/d", "e").await.unwrap(), "e");
    file.assert_async().await;
    dir.assert_async().await;
}

/// A new name containing `/` is 400 `name invalid.` (measurement) → it comes back as an invalid
/// name.
#[tokio::test]
async fn test_rename_with_slash_maps_to_invalid_file_name() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", "/api/v2.1/repos/r1/file/")
        .match_query(Matcher::Any)
        .with_status(400)
        .with_body(r#"{"error_msg":"name invalid."}"#)
        .create_async()
        .await;
    let err = mock_client(&server, Some("t"))
        .rename_file("r1", "/a", "x/y")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::InvalidFileName(_)), "{err:?}");
}

#[tokio::test]
async fn test_delete_dir_missing_is_path_not_found() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/api/v2.1/repos/r1/dir/")
        .match_query(Matcher::Any)
        .with_status(404)
        .with_body(r#"{"error_msg":"Folder /x/ not found."}"#)
        .create_async()
        .await;
    let err = mock_client(&server, Some("t"))
        .delete_dir("r1", "/x")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
}

#[tokio::test]
async fn test_delete_readonly_share_is_permission_denied() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("DELETE", "/api/v2.1/repos/r1/file/")
        .match_query(Matcher::Any)
        .with_status(403)
        .with_body(r#"{"error_msg":"Permission denied."}"#)
        .create_async()
        .await;
    let err = mock_client(&server, Some("t"))
        .delete_file("r1", "/x")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::PermissionDenied(_)), "{err:?}");
}

// ─── Copy and move ────────────────────────────────────────────────────

/// Measurement: on a conflict it lands as `sub (1)` and that name comes back as `obj_name`.
#[tokio::test]
async fn test_fileops_copy_returns_landed_name() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("POST", "/api2/repos/src/fileops/copy/")
        .match_query(Matcher::UrlEncoded("p".into(), "/from dir".into()))
        .match_body(Matcher::AllOf(vec![
            Matcher::UrlEncoded("file_names".into(), "sub".into()),
            Matcher::UrlEncoded("dst_repo".into(), "dst".into()),
            Matcher::UrlEncoded("dst_dir".into(), "/to".into()),
        ]))
        .with_status(200)
        .with_body(r#"[{"repo_id":"dst","parent_dir":"/to","obj_name":"sub (1)"}]"#)
        .create_async()
        .await;
    let landed = mock_client(&server, Some("t"))
        .fileops_copy("src", "/from dir", "sub", "dst", "/to")
        .await
        .unwrap();
    assert_eq!(landed, "sub (1)");
    mock.assert_async().await;
}

#[tokio::test]
async fn test_fileops_move_uses_move_endpoint() {
    let mut server = Server::new_async().await;
    let mock = server
        .mock("POST", "/api2/repos/src/fileops/move/")
        .match_query(Matcher::UrlEncoded("p".into(), "/".into()))
        .with_status(200)
        .with_body(r#"[{"obj_name":"a.txt"}]"#)
        .create_async()
        .await;
    let landed = mock_client(&server, Some("t"))
        .fileops_move("src", "/", "a.txt", "dst", "/")
        .await
        .unwrap();
    assert_eq!(landed, "a.txt");
    mock.assert_async().await;
}

/// `sync-batch-*` (a success comes back even if the source does not exist, and there is no landing
/// name either) is not used.
#[tokio::test]
async fn test_fileops_never_calls_sync_batch_endpoints() {
    let mut server = Server::new_async().await;
    let batch = server
        .mock("POST", Matcher::Regex("sync-batch".to_string()))
        .expect(0)
        .create_async()
        .await;
    let _ok = server
        .mock("POST", Matcher::Regex("fileops".to_string()))
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"[{"obj_name":"x"}]"#)
        .create_async()
        .await;
    let client = mock_client(&server, Some("t"));
    client.fileops_copy("a", "/", "x", "b", "/").await.unwrap();
    client.fileops_move("a", "/", "x", "b", "/").await.unwrap();
    batch.assert_async().await;
}

#[tokio::test]
async fn test_fileops_rejects_names_with_colon_without_calling_api() {
    let mut server = Server::new_async().await;
    let m = server
        .mock("POST", Matcher::Any)
        .expect(0)
        .create_async()
        .await;
    let err = mock_client(&server, Some("t"))
        .fileops_copy("a", "/", "x:y", "b", "/")
        .await
        .unwrap_err();
    match err {
        AppError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::Unsupported),
        other => panic!("expected Io(Unsupported), got {other:?}"),
    }
    m.assert_async().await;
}

#[tokio::test]
async fn test_fileops_without_obj_name_is_an_error() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("POST", Matcher::Regex("fileops".to_string()))
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body("[]")
        .create_async()
        .await;
    let err = mock_client(&server, Some("t"))
        .fileops_copy("a", "/", "x", "b", "/")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Io(_)), "{err:?}");
}

// ─── Links ────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_links_are_json_strings() {
    let mut server = Server::new_async().await;
    let _d = server
        .mock("GET", "/api2/repos/r1/file/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#""http://h/seafhttp/files/tok/a.txt""#)
        .create_async()
        .await;
    let _u = server
        .mock("GET", "/api2/repos/r1/upload-link/")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#""http://h/seafhttp/upload-api/tok""#)
        .create_async()
        .await;
    let client = mock_client(&server, Some("t"));
    assert_eq!(
        client.download_link("r1", "/a.txt").await.unwrap(),
        "http://h/seafhttp/files/tok/a.txt"
    );
    assert_eq!(
        client.upload_link("r1", "/").await.unwrap(),
        "http://h/seafhttp/upload-api/tok"
    );
}

#[tokio::test]
async fn test_redirect_is_surfaced_not_followed() {
    let mut server = Server::new_async().await;
    let _m = server
        .mock("GET", "/api2/auth/ping/")
        .with_status(301)
        .with_header("location", "https://elsewhere.invalid/api2/auth/ping/")
        .create_async()
        .await;
    let err = mock_client(&server, Some("t")).ping().await.unwrap_err();
    assert!(err.to_string().contains("301"), "{err}");
}
