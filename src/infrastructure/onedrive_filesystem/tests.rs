use super::*;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType};
use crate::domain::file_system::{FileSystem, WebOpenableFileSystem, WritableFileSystem};
use crate::domain::fs_boundary_path::join_child;
use crate::infrastructure::graph_api_utils;
use crate::tests::mocks::cloud_auth_mock::{
    auth_service_refreshing, auth_service_with_provider, auth_service_with_token,
};
use mockito::{Matcher, Server};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

#[test]
fn test_parse_consumer_onedrive_root() {
    let path = PathBuf::from("https://onedrive.live.com");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_consumer_onedrive_subfolder() {
    let path = PathBuf::from("https://onedrive.live.com/Documents/folder");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "Documents/folder");
}

#[test]
fn test_parse_consumer_onedrive_with_personal_user_id() {
    // The personal/{user_id}/{path} form expanded from the browser's ?id=
    let path = PathBuf::from("https://onedrive.live.com/personal/351b05e83ae50a44/Documents/Temp");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    // personal/{user_id} is a drive container and is excluded, so only Documents/Temp becomes the
    // item_path
    assert_eq!(item_path, "Documents/Temp");
}

#[test]
fn test_parse_consumer_onedrive_personal_root() {
    // Only personal/{user_id} (no item) → the drive root
    let path = PathBuf::from("https://onedrive.live.com/personal/351b05e83ae50a44");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://onedrive.live.com");
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_root() {
    let path = PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com"
    );
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_library_root() {
    // The case of only the library root (the Documents folder)
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    // "Documents" corresponds to the drive root, so it is included in url_prefix and item_path is
    // empty
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "");
}

#[test]
fn test_parse_business_onedrive_subfolder() {
    let path = PathBuf::from(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder",
    );
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    // "Documents" corresponds to the drive root, so it is included in url_prefix and excluded from
    // item_path
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "folder");
}

#[test]
fn test_parse_business_onedrive_nested_subfolder() {
    // The case of a nested subfolder
    let path = PathBuf::from(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder/sub",
    );
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(
        prefix,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents"
    );
    assert_eq!(item_path, "folder/sub");
}

#[test]
fn test_build_onedrive_url_empty_path() {
    let url = graph_api_utils::build_graph_url("https://onedrive.live.com", "");
    assert_eq!(url, "https://onedrive.live.com");
}

#[test]
fn test_build_onedrive_url_with_path() {
    let url = graph_api_utils::build_graph_url("https://onedrive.live.com", "Documents/folder");
    assert_eq!(url, "https://onedrive.live.com/Documents/folder");
}

#[test]
fn test_build_onedrive_url_business() {
    let url = graph_api_utils::build_graph_url(
        "https://contoso-my.sharepoint.com/personal/user_contoso_com",
        "Documents/report.xlsx",
    );
    assert_eq!(
        url,
        "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx"
    );
}

#[test]
fn test_parse_business_portal_url_my() {
    // The browser's portal URL (https://tenant-my.sharepoint.com/my) is treated as the root
    let path = PathBuf::from("https://contoso-my.sharepoint.com/my");
    let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
    assert_eq!(prefix, "https://contoso-my.sharepoint.com");
    assert_eq!(item_path, "");
}

// ─── Stubs for the tests ──────────────────────────────────────────────────

fn create_test_fs(url: &str, drive_type: OneDriveType) -> OneDriveFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::OneDrivePersonal);
    OneDriveFileSystem::new(auth_service, drive_type).with_base_url(url)
}

// ─── Consumer endpoint tests ──────────────────────────────────────────────

// Listing the root of Consumer OneDrive calls /me/drive/root/children, and the paths of the
// returned items are in the onedrive.live.com domain
#[tokio::test]
async fn test_list_directory_consumer_root() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "Documents",
                        "size": 0,
                        "folder": {},
                        "lastModifiedDateTime": "2026-01-01T00:00:00Z",
                        "webUrl": "https://onedrive.live.com/Documents"
                    },
                    {
                        "name": "photo.jpg",
                        "size": 2048,
                        "lastModifiedDateTime": "2026-02-01T00:00:00Z",
                        "webUrl": "https://onedrive.live.com/photo.jpg"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let items = fs.list_directory_async(&path).await.unwrap();

    // It is the root, so there is no ".."
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "Documents");
    assert!(items[0].is_dir(), "with a folder field → Directory");
    assert!(
        items[0]
            .path
            .to_string_lossy()
            .contains("onedrive.live.com"),
        "the path of a Consumer item is in the onedrive.live.com domain: {:?}",
        items[0].path
    );
    assert_eq!(items[1].name, "photo.jpg");
    assert!(!items[1].is_dir(), "without a folder field → File");
    _mock.assert_async().await;
}

// ─── Business endpoint tests ──────────────────────────────────────────────

// Listing a subfolder of Business OneDrive calls /me/drive/root:/path:/children, and the paths
// of the returned items are in the sharepoint.com domain
#[tokio::test]
async fn test_list_directory_business_subfolder() {
    let mut server = Server::new_async().await;

    // The result of parse_onedrive_path: url_prefix = ".../Documents", item_path = "work"
    // → API URL: /me/drive/root:/work:/children
    let _mock = server
        .mock("GET", "/me/drive/root:/work:/children")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "report.xlsx",
                        "size": 4096,
                        "lastModifiedDateTime": "2026-03-01T00:00:00Z",
                        "webUrl": "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/work/report.xlsx"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let path =
        PathBuf::from("https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/work");
    let items = fs.list_directory_async(&path).await.unwrap();

    // ".." + report.xlsx
    assert_eq!(items.len(), 2, "parent directory entry + 1 file");
    assert_eq!(items[0].name, "..");
    assert_eq!(items[1].name, "report.xlsx");
    assert!(
        items[1]
            .path
            .to_string_lossy()
            .contains("contoso-my.sharepoint.com"),
        "the path of a Business item is in the sharepoint.com domain: {:?}",
        items[1].path
    );
    _mock.assert_async().await;
}

// ─── Automatic token refresh test ─────────────────────────────────────────

/// Sets the expiry of the initial token to 5 minutes from now so that `needs_refresh()` becomes
/// true. This makes the automatic refresh run before the first HTTP send, and the request goes
/// out with `refreshed_token`.
fn create_test_fs_refreshable(url: &str) -> OneDriveFileSystem {
    let auth_service = auth_service_refreshing(
        "initial_token",
        Duration::from_secs(300),
        "refreshed_token",
        ServiceType::OneDrivePersonal,
    );
    OneDriveFileSystem::new(auth_service, OneDriveType::Personal).with_base_url(url)
}

// When the access token is close to expiring (needs_refresh=true), the AuthService refreshes
// automatically and the HTTP request is made with the new token
#[tokio::test]
async fn test_list_directory_auto_token_refresh() {
    let mut server = Server::new_async().await;

    // It is not called with the token close to expiring (initial_token), but with the token
    // after the refresh
    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .create_async()
        .await;

    let fs = create_test_fs_refreshable(&server.url());
    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(
        result.is_ok(),
        "it should succeed with the token after the refresh"
    );
    _mock.assert_async().await;
}

// ─── No refresh token → authentication error test ─────────────────────────

struct NoRefreshTokenProvider;
impl AuthTokenProvider for NoRefreshTokenProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "expiring_token".to_string(),
            refresh_token: None, // no refresh token
            // Already expired: one that has not is handed out until it does (#3162).
            expires_at: Some(SystemTime::now() - Duration::from_secs(1)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(
        &self,
        _config: &AuthConfig,
        _refresh_token: &str,
    ) -> Result<AuthToken, crate::domain::auth::RefreshError> {
        unreachable!("it should not be called because refresh_token is None")
    }
}

// When the token has expired and no refresh token exists, an AuthenticationError is returned
#[tokio::test]
async fn test_list_directory_no_refresh_token_returns_auth_error() {
    let auth_service = auth_service_with_provider(
        Arc::new(NoRefreshTokenProvider),
        ServiceType::OneDrivePersonal,
    );
    let fs = OneDriveFileSystem::new(auth_service, OneDriveType::Personal)
        .with_base_url("http://localhost:1");

    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_err());
    match result {
        Err(AppError::AuthenticationError(msg)) => {
            assert!(!msg.to_string().is_empty(), "an error message should exist");
        }
        other => panic!("expected AuthenticationError but got: {:?}", other),
    }
}

// ─── Item type conversion test ────────────────────────────────────────────

// With a folder field → Directory, without → File, and with only a package field (OneNote, etc.)
// → treated as a File because there is no folder
#[tokio::test]
async fn test_list_directory_item_type_conversion() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "MyFolder",
                        "size": 0,
                        "folder": {"childCount": 3},
                        "lastModifiedDateTime": "2026-01-01T00:00:00Z"
                    },
                    {
                        "name": "document.docx",
                        "size": 1024,
                        "lastModifiedDateTime": "2026-01-02T00:00:00Z"
                    },
                    {
                        "name": "Notebook.one",
                        "size": 0,
                        "package": {"type": "oneNote"},
                        "lastModifiedDateTime": "2026-01-03T00:00:00Z"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let items = fs.list_directory_async(&path).await.unwrap();

    assert_eq!(items.len(), 3);

    assert_eq!(items[0].name, "MyFolder");
    assert!(items[0].is_dir(), "with a folder field → Directory");

    assert_eq!(items[1].name, "document.docx");
    assert!(!items[1].is_dir(), "without a folder field → File");

    // Only package and no folder field → treated as a File in the current implementation
    assert_eq!(items[2].name, "Notebook.one");
    assert!(
        !items[2].is_dir(),
        "only package → treated as a File because there is no folder field (the behavior of the current implementation)"
    );

    _mock.assert_async().await;
}

// ─── Creation time (#1748) ────────────────────────────────────────────────

/// The listing puts `createdDateTime` into `FileItem::created`, resolved **separately from the
/// modification time**.
///
/// `$select` is not attached, so it is returned as a default property of the driveItem. The
/// fixture makes the creation time ≠ the modification time — with equal values, a mix-up
/// `created := last_modified` would turn green because the values coincide.
#[tokio::test]
async fn list_directory_supplies_created_time_separately_from_modified() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(200)
        .with_body(
            r#"{
                "value": [
                    {
                        "name": "document.docx",
                        "size": 1024,
                        "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                        "createdDateTime": "2025-11-05T09:02:03Z"
                    },
                    {
                        "name": "legacy.txt",
                        "size": 1,
                        "lastModifiedDateTime": "2026-01-02T03:04:05Z"
                    }
                ]
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let items = fs
        .list_directory_async(&PathBuf::from("https://onedrive.live.com"))
        .await
        .unwrap();

    assert_eq!(
        items[0].created,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_762_333_323)),
        "createdDateTime should be carried as the creation time"
    );
    assert_eq!(
        items[0].last_modified,
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_323_045)),
        "the modification time is lastModifiedDateTime as before"
    );
    assert_ne!(
        items[0].created, items[0].last_modified,
        "the creation time and modification time should be resolved separately"
    );
    assert_eq!(
        items[1].created, None,
        "an item that does not return createdDateTime stays None (the column is `----`)"
    );

    _mock.assert_async().await;
}

// ─── 429 rate limit test ──────────────────────────────────────────────────

// A 429 Too Many Requests response returns an error
// (the current implementation does not yet implement an automatic retry that honors Retry-After)
#[tokio::test]
async fn test_list_directory_429_returns_error() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("GET", "/me/drive/root/children")
        .with_status(429)
        .with_header("Retry-After", "60")
        .with_body("Too Many Requests")
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com");
    let result = fs.list_directory_async(&path).await;

    assert!(result.is_err(), "429 should return an error");
    match result {
        Err(AppError::OneDriveError(msg)) => {
            let text = msg.to_string();
            assert!(
                text.contains(
                    &ErrorDetail::key("error-detail-server-operation-failed").to_string()
                ),
                "the error should carry the shared key: {}",
                msg
            );
            assert!(
                text.contains("list children"),
                "the error should name the operation: {}",
                msg
            );
        }
        other => panic!("expected OneDriveError but got: {:?}", other),
    }
    _mock.assert_async().await;
}

// ─── Creating a new file (#1077) ──────────────────────────────────────────

// The PUT that creates an empty file carries `Content-Length: 0`.
//
// reqwest 0.13 / hyper 1.9 attach neither `Content-Length` nor `Transfer-Encoding: chunked` to a
// body of length 0, so unless it is set explicitly the front end of Graph (IIS) rejects it with
// 411 Length Required and creating a new file always fails (#1077).
// If the header is missing, the mock does not match and `assert_async()` fails, i.e. the
// regression can be detected.
//
// `create_file_async` is the generic body of `GraphFileSystem`, so this verification covers both
// OneDrive and SharePoint.
#[tokio::test]
async fn test_create_file_sends_content_length_zero() {
    let mut server = Server::new_async().await;

    let _mock = server
        .mock("PUT", "/me/drive/root:/Documents/New%20File:/content")
        .match_query(mockito::Matcher::UrlEncoded(
            "@microsoft.graph.conflictBehavior".into(),
            "fail".into(),
        ))
        .match_header("authorization", "Bearer dummy_token")
        .match_header("content-length", "0")
        .with_status(201)
        .with_body(
            r#"{
                "name": "New File",
                "size": 0,
                "lastModifiedDateTime": "2026-07-28T00:00:00Z",
                "webUrl": "https://onedrive.live.com/Documents/New File"
            }"#,
        )
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let parent = PathBuf::from("https://onedrive.live.com/Documents");
    let created = fs.create_file_async(&parent, "New File").await.unwrap();

    assert_eq!(
        created,
        PathBuf::from("https://onedrive.live.com/Documents/New%20File"),
        "it should return the path of the created item"
    );
    _mock.assert_async().await;
}

/// #2627: the `conflictBehavior=fail` of the content PUT gives 409 `nameAlreadyExists` even for
/// Personal (measured 2026-10-13). Even for a Personal where `supports_conflict_behavior` is
/// false, `create_file` attaches fail and maps the 409 to `AlreadyExists` (this fails against a
/// regression where it stops attaching it by looking at the declaration).
#[tokio::test]
async fn create_file_on_personal_maps_name_already_exists() {
    let mut server = Server::new_async().await;

    let mock = server
        .mock("PUT", "/me/drive/root:/Documents/New%20File:/content")
        .match_query(mockito::Matcher::UrlEncoded(
            "@microsoft.graph.conflictBehavior".into(),
            "fail".into(),
        ))
        .match_header("content-length", "0")
        .with_status(409)
        .with_body(r#"{"error":{"code":"nameAlreadyExists","message":"The specified item name already exists."}}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let parent = PathBuf::from("https://onedrive.live.com/Documents");
    let err = fs.create_file_async(&parent, "New File").await.unwrap_err();

    assert!(matches!(err, AppError::AlreadyExists(_)), "got {err:?}");
    mock.assert_async().await;
}

// ─── Directly under a location with a query (#1804) ───────────────────────

/// A URL with a query for a OneDrive Personal site. `?role=personal` is a suffix of the
/// location and is neither a name nor a segment (#1795). The same form appears for a sharing
/// link (`?e=…`).
const QUERY_BEARING_DIR: &str =
    "https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal";

/// The existence check of an item directly underneath looks at **that item** (#1804).
///
/// When `join_child` appended the child after the query, then from the viewpoint of `url::Url`
/// `role=personal/New File` was entirely the value of the query, so the child vanished from the
/// item_path and the URL of **the destination folder itself** was sent to Graph. Since the
/// folder exists and is a directory:
///
/// - The overwrite check of copy / move (#1102) is decided by the state of the parent folder,
///   not of the actual destination file.
/// - The unique-name resolution of a new creation (`resolve_unique_name`) answers **"already
///   exists" for every candidate** of `New File`, `New File (2)`, …. That loop has no upper
///   limit, so it spins forever, costing one round trip to Graph per iteration.
///
/// The point is that a mock for the folder itself is placed with `expect(0)` — it measures not
/// only "whether the URL of the child was hit" but **"whether the folder was looked at"**.
///
/// Both consumers are put through it. `get_item_async` is the entry point that copy / move call
/// for the overwrite check (the result of `join_child(dest, &item_name)` is passed in as it is),
/// and `exists_async` is where `unique_name::name_exists` finally lands. Both go through the
/// same `resolve_context`, but **they are measured separately so that it can be said which one
/// was broken**.
#[tokio::test]
async fn existence_check_under_a_query_bearing_dir_looks_at_the_child() {
    let mut server = Server::new_async().await;

    let mock_child = server
        .mock("GET", "/me/drive/root:/My%20Work/New%20File")
        .with_status(404)
        .expect(2)
        .create_async()
        .await;
    // The URL that is hit when the child vanishes (the folder itself). The point is to return a
    // **complete response as an existing directory** — with a deficient JSON, even if it were
    // broken it would become an `Err` through "deserialization failure", and it would turn green
    // without being distinguishable from "looking at the child".
    let mock_dir = server
        .mock("GET", "/me/drive/root:/My%20Work")
        .with_status(200)
        .with_body(
            r#"{
                "id": "dir1",
                "name": "My Work",
                "size": 0,
                "lastModifiedDateTime": "2026-08-01T00:00:00Z",
                "folder": {"childCount": 0}
            }"#,
        )
        .expect(0)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let target = join_child(Path::new(QUERY_BEARING_DIR), "New File");

    // The overwrite check of copy / move (#1102) is decided by this return value. If it looks at
    // the folder itself, "an existing directory" is returned and the judgment is made regardless
    // of whether the destination file exists.
    assert!(
        fs.get_item_async(&target).await.is_err(),
        "the item information of a non-existent child was obtained (it is looking at the destination folder itself): {target:?}"
    );
    // Where the unique-name resolution (`unique_name::name_exists`) finally lands.
    assert!(
        !fs.exists_async(&target).await.unwrap(),
        "a non-existent child is answered as \"exists\" (it is looking at the destination folder itself): {target:?}"
    );
    mock_child.assert_async().await;
    mock_dir.assert_async().await;
}

/// Like `exists_async`, `try_exists` maps a 404 to "definitely does not exist" (#2139).
///
/// `try_exists` / `exists` are synchronous methods that use `block_on_async` internally, so
/// calling them directly on the current-thread runtime of `#[tokio::test]` blocks the driver.
/// Write them as a synchronous test + a synchronous `Server::new()` (see the comment near
/// `test_personal_document_url_uses_docs_live_net` in this file).
#[test]
fn try_exists_reports_404_as_false() {
    let mut server = Server::new();
    let mock = server
        .mock("GET", "/me/drive/root:/a.txt")
        .with_status(404)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    assert!(
        !fs.try_exists(Path::new("https://onedrive.live.com/a.txt"))
            .unwrap()
    );
    mock.assert();
}

/// A failure other than 404 is raised as an `Err` as it is, and `exists` folds it into `false`
/// (#2139).
#[test]
fn try_exists_propagates_a_500_and_exists_folds_it() {
    let mut server = Server::new();
    let mock = server
        .mock("GET", "/me/drive/root:/a.txt")
        .with_status(500)
        .with_body("internal server error")
        .expect(2)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let result = fs.try_exists(Path::new("https://onedrive.live.com/a.txt"));
    assert!(result.is_err(), "{result:?}");
    assert!(!fs.exists(Path::new("https://onedrive.live.com/a.txt")));
    mock.assert();
}

/// Creating a folder directly under a location with a query creates it **under that folder**
/// (#1804 / #1855).
///
/// `create_dir` receives the parent and the name **already separated** (#1855), so the splitting
/// back by `split_child` no longer happens. The reason this test is kept anyway is to pin that
/// a parent carrying a query is passed as it is to `resolve_context` — if this goes back through
/// a plain `Path`, `?role=personal` gets mixed into the item path and Graph looks at a different
/// place (for the sharing link of #1793, even the token is dropped).
///
/// What is measured is not the spelling but **where the actual item ends up**, i.e. the URL of
/// the POST and the `name` in the body. As for the return value, it is also checked that it is
/// built by the same rule as `join_child` (the child goes **before** the query).
///
/// `create_dir` is a synchronous method that uses `block_on_async` internally, so calling it
/// directly on a current-thread runtime blocks the driver. As in production, run it from
/// `spawn_blocking`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_dir_under_a_query_bearing_dir_targets_that_dir() {
    let mut server = Server::new_async().await;

    let mock_create = server
        .mock("POST", "/me/drive/root:/My%20Work:/children")
        .match_body(mockito::Matcher::Json(serde_json::json!({
            "name": "NewFolder",
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail"
        })))
        .with_status(201)
        .create_async()
        .await;

    let url = server.url();
    let created = tokio::task::spawn_blocking(move || {
        let fs = create_test_fs(&url, OneDriveType::Business);
        WritableFileSystem::create_dir(&fs, Path::new(QUERY_BEARING_DIR), "NewFolder", None)
    })
    .await
    .expect("blocking task should not panic")
    .expect("create_dir should succeed");

    assert_eq!(
        created,
        join_child(Path::new(QUERY_BEARING_DIR), "NewFolder"),
        "the path of the created item (the `created` of Undo) is built by the rule of `join_child`, i.e. the child goes before the query"
    );
    mock_create.assert_async().await;
}

// ─── URL for external opening (#857 / #858) ───────────────────────────────

// The URL for external opening of Business is **the item path itself** (the direct link of the
// document) without an API round trip. The same URL is fine for both Office and the browser.
//
// The Graph `webUrl` field is not used. Depending on the tenant settings it can return a web
// viewer URL such as `…/_layouts/15/Doc.aspx?sourcedoc={GUID}&…`, and the Office URI
// (`ofe|u|`) accepts only a direct link, so it could not be opened on a real machine.
#[test]
fn test_business_urls_are_the_item_path_itself() {
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Business);
    let url = "https://contoso-my.sharepoint.com/personal/user/Documents/work/report.xlsx";
    assert_eq!(fs.document_url(&PathBuf::from(url)).unwrap(), url);
    assert_eq!(fs.browser_url(&PathBuf::from(url)).unwrap(), url);
}

// A path that is not http(s) cannot be used for external opening, so it becomes an error
// (embedding an empty string or an internal representation in an Office URI would cause an
// inexplicable launch failure).
#[test]
fn test_business_urls_reject_non_http_path() {
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Business);
    for p in ["", r"C:\tmp\a.xlsx", "onedrive-root://"] {
        assert!(
            fs.document_url(&PathBuf::from(p)).is_err(),
            "{p} is not a web URL"
        );
        assert!(
            fs.browser_url(&PathBuf::from(p)).is_err(),
            "{p} is not a web URL"
        );
    }
}

// Business's item path is an actual SharePoint URL, so it declares the external-open capability
// (#857). If this is None, executing (Enter / double click) does nothing.
#[test]
fn test_business_declares_web_openable_capability() {
    use crate::domain::FileSystem;
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Business);
    assert!(fs.as_web_openable().is_some());
    assert!(
        fs.as_shell_actionable().is_none(),
        "it cannot be executed directly by the OS shell, so it should stay None"
    );
}

// ─── The direct link of a Personal OneDrive (#858) ────────────────────────

// The CID is aligned to the **lowercase hexadecimal** confirmed on a real machine. If it comes
// from an item ID, it arrives uppercase with a suffix like `155619F8C0A76AC3!123`, so everything
// from `!` onward is dropped and it is lowercased. Anything that is not hexadecimal (the drive
// ID of Business, etc.) is not a CID and is rejected.
#[test]
fn test_normalize_cid() {
    assert_eq!(
        normalize_cid("155619F8C0A76AC3!123").as_deref(),
        Some("155619f8c0a76ac3")
    );
    assert_eq!(
        normalize_cid("155619f8c0a76ac3").as_deref(),
        Some("155619f8c0a76ac3")
    );
    // The drive ID of Business. If it were only cut at `!`, "b" would pass as hexadecimal, so
    // this pins that it is also rejected by length.
    assert_eq!(normalize_cid("b!x-9Zk2QWEQ").as_deref(), None);
    assert_eq!(normalize_cid("").as_deref(), None);
}

// The fallback route for when the `id` of `/me/drive` cannot be read as a CID.
#[test]
fn test_cid_from_web_url() {
    assert_eq!(
        cid_from_web_url("https://onedrive.live.com/?cid=155619F8C0A76AC3").as_deref(),
        Some("155619f8c0a76ac3")
    );
    assert_eq!(
        cid_from_web_url("https://onedrive.live.com/").as_deref(),
        None
    );
}

// The Office direct link of a Personal OneDrive is `https://d.docs.live.net/{CID}/{item_path}`.
//
// The path part is built with the same `build_graph_url` as the item path, so a non-ASCII folder
// name matches byte for byte the URL that Excel's "Copy Path" returns (`ドキュメント` →
// `%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88`).
// Note: `document_url` / `browser_url` are synchronous methods that use `block_on_async`
// internally, so calling them inside a `#[tokio::test]` hangs through double driving of the
// runtime. Write them as a synchronous test + a synchronous `Server::new()`.
#[test]
fn test_personal_document_url_uses_docs_live_net() {
    let mut server = Server::new();
    let drive = server
        .mock("GET", "/me/drive")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":"155619f8c0a76ac3","webUrl":"https://onedrive.live.com/?cid=155619f8c0a76ac3"}"#)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let url = fs
        .document_url(&PathBuf::from(
            "https://onedrive.live.com/%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88/Book.xlsx",
        ))
        .unwrap();

    assert_eq!(
        url,
        "https://d.docs.live.net/155619f8c0a76ac3/%E3%83%89%E3%82%AD%E3%83%A5%E3%83%A1%E3%83%B3%E3%83%88/Book.xlsx"
    );
    drive.assert();
}

// The CID does not change while signed in, so from the second time on `/me/drive` is not hit
// again. If it made a round trip on every execution, the UI thread would be made to wait every
// time.
#[test]
fn test_personal_cid_is_cached_across_calls() {
    let mut server = Server::new();
    let drive = server
        .mock("GET", "/me/drive")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":"155619f8c0a76ac3"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let path = PathBuf::from("https://onedrive.live.com/Documents/Book.xlsx");
    let first = fs.document_url(&path).unwrap();
    let second = fs.document_url(&path).unwrap();

    assert_eq!(first, second);
    drive.assert();
}

// If the `id` of `/me/drive` cannot be read as a CID, the `cid=` of the `webUrl` in the same
// response is used.
#[test]
fn test_personal_cid_falls_back_to_web_url() {
    let mut server = Server::new();
    let drive = server
        .mock("GET", "/me/drive")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{"id":"b!not-a-cid","webUrl":"https://onedrive.live.com/?cid=155619F8C0A76AC3"}"#,
        )
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let url = fs
        .document_url(&PathBuf::from("https://onedrive.live.com/Book.xlsx"))
        .unwrap();

    assert_eq!(url, "https://d.docs.live.net/155619f8c0a76ac3/Book.xlsx");
    drive.assert();
}

// The drive root itself has no document to open. It is rejected before going to fetch the CID.
#[test]
fn test_personal_document_url_rejects_drive_root() {
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Personal);
    assert!(
        fs.document_url(&PathBuf::from("https://onedrive.live.com"))
            .is_err()
    );
}

// For the browser, the Graph `webUrl` (the actual URL) is used. The direct link of
// `d.docs.live.net` asks for authentication when opened in a browser, so it cannot be reused.
#[test]
fn test_personal_browser_url_uses_graph_web_url() {
    let mut server = Server::new();
    let item = server
        .mock("GET", "/me/drive/root:/Documents/Book.xlsx")
        .match_query(mockito::Matcher::UrlEncoded(
            "select".into(),
            "id,webUrl".into(),
        ))
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(
            r#"{"id":"155619F8C0A76AC3!123","webUrl":"https://onedrive.live.com/?cid=155619f8c0a76ac3&id=155619F8C0A76AC3%21123"}"#,
        )
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let url = fs
        .browser_url(&PathBuf::from(
            "https://onedrive.live.com/Documents/Book.xlsx",
        ))
        .unwrap();

    assert_eq!(
        url,
        "https://onedrive.live.com/?cid=155619f8c0a76ac3&id=155619F8C0A76AC3%21123"
    );
    item.assert();
}

// A Personal OneDrive declares the capability too (#858).
//
// In #857 the item path `https://onedrive.live.com/{path}` was only an internal locator, so the
// whole capability was kept undeclared and executing did nothing. #858 prepared the direct link
// of `d.docs.live.net` from the CID and, for the browser, the Graph `webUrl`, so the guard is
// removed.
#[test]
fn test_personal_declares_web_openable_capability() {
    use crate::domain::FileSystem;
    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Personal);
    assert!(fs.as_web_openable().is_some());
}

/// A rename to a name that exists is refused by the service, and the refusal reaches the user as an
/// error (#3483). The new name goes in the body as it was typed, and the item is looked up by the
/// decoded path.
///
/// Fails when: a 409 is taken for success, or the path of the item is encoded twice.
#[test]
fn a_rename_to_an_existing_name_reports_the_refusal() {
    use crate::domain::FileSystem;

    for drive_type in [OneDriveType::Personal, OneDriveType::Business] {
        let mut server = Server::new();
        let patch = server
            .mock("PATCH", "/me/drive/root:/Docs/a%20b.txt")
            .match_body(mockito::Matcher::Json(
                serde_json::json!({ "name": "my%20file #1.txt" }),
            ))
            .with_status(409)
            .with_body(r#"{"error":{"code":"nameAlreadyExists","message":"exists"}}"#)
            .create();
        let path = match drive_type {
            OneDriveType::Personal => "https://onedrive.live.com/Docs/a%20b.txt",
            OneDriveType::Business => {
                "https://contoso-my.sharepoint.com/personal/u/Documents/Docs/a%20b.txt"
            }
        };
        let fs = create_test_fs(&server.url(), drive_type);
        let result = fs
            .as_writable()
            .unwrap()
            .rename(Path::new(path), "my%20file #1.txt", None);
        let error = result.expect_err("the refusal is an error");
        assert!(
            format!("{error:?}").contains("nameAlreadyExists"),
            "{error:?}"
        );
        patch.assert();
    }
}

// -----------------------------------------------------------------------
// #1102: `@microsoft.graph.conflictBehavior` is not supported on OneDrive Consumer
//
// The Graph documentation states explicitly "The conflictBehavior parameter isn't supported for
// OneDrive Consumer.". There is no point in passing `replace` even when overwriting is chosen,
// and sending it would give `nameAlreadyExists`, so it is turned into an error whose reason is
// understandable, earlier.
// -----------------------------------------------------------------------

#[test]
fn test_personal_does_not_support_conflict_behavior() {
    assert!(!OneDriveProvider::new(OneDriveType::Personal).supports_conflict_behavior());
    assert!(OneDriveProvider::new(OneDriveType::Business).supports_conflict_behavior());
}

#[test]
fn test_personal_overwrite_copy_is_unsupported() {
    use crate::domain::FileSystem;
    use crate::domain::error::AppError;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let mut server = Server::new();
    let src = PathBuf::from("https://onedrive.live.com/Documents/a.txt");
    let dest = PathBuf::from("https://onedrive.live.com/Backup");

    // A file of the same name exists at the destination (not a folder, so the only reason it
    // is rejected is that it is Personal)
    let _target = server
        .mock("GET", "/me/drive/root:/Backup/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id":"existing","name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}"#,
        )
        .create();
    let no_copy = server
        .mock("POST", mockito::Matcher::Regex(r"/copy".to_string()))
        .with_status(202)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().copy_items(
        &[src],
        None,
        None,
        &dest,
        None,
        &mut conflict,
        None,
        None,
    );

    match res {
        Err(AppError::OverwriteUnsupported(name)) => assert_eq!(name, "a.txt"),
        other => panic!("expected OverwriteUnsupported, got {:?}", other),
    }
    no_copy.assert();
}

/// A move goes through the same determination (#1124). On a Personal OneDrive
/// `conflictBehavior` itself cannot be used, so even when overwriting is chosen it is stopped
/// before the PATCH is sent.
#[test]
fn test_personal_overwrite_move_is_unsupported() {
    use crate::domain::FileSystem;
    use crate::domain::error::AppError;
    use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};

    let mut server = Server::new();
    let src = PathBuf::from("https://onedrive.live.com/Documents/a.txt");
    let dest = PathBuf::from("https://onedrive.live.com/Backup");

    // A file of the same name exists at the destination (not a folder, so the only reason it
    // is rejected is that it is Personal)
    let _target = server
        .mock("GET", "/me/drive/root:/Backup/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id":"existing","name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}"#,
        )
        .create();
    // The destination id is also made resolvable (only when the state is such that, with the
    // guard removed, it would reach the PATCH does `no_patch` become evidence).
    let _dest_id = server
        .mock("GET", "/me/drive/root:/Backup")
        .with_status(200)
        .with_body(r#"{"id":"backup_id"}"#)
        .create();
    let no_patch = server
        .mock("PATCH", mockito::Matcher::Any)
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let ui = crate::tests::mocks::FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().move_items(
        &[src],
        None,
        None,
        &dest,
        None,
        &mut conflict,
        None,
        None,
    );

    match res {
        Err(AppError::OverwriteUnsupported(name)) => assert_eq!(name, "a.txt"),
        other => panic!("expected OverwriteUnsupported, got {:?}", other),
    }
    no_patch.assert();
}

// ─── The capability boundary of server-side search (#1301) ────────────────

/// **A search with a sharing link as the origin is not taken on.**
///
/// The enumeration of a sharing link (`1drv.ms` / `/:f:/g/`) is resolved by the separate route
/// `list_sharing_url`, and `resolve_context` cannot resolve these URLs to a site/drive. If it
/// were taken on, the enumeration would open but only the search would give an error. If it is
/// left to the traversal, the resolution on the enumeration side takes effect as it is.
#[test]
fn search_capability_declines_sharing_link_bases() {
    use crate::domain::file_system::SearchableFileSystem;
    use crate::domain::virtual_path::SearchQuery;

    let fs = create_test_fs("https://graph.microsoft.com/v1.0", OneDriveType::Personal);
    let q = SearchQuery::new("report");
    assert!(
        fs.supports_search(Path::new("https://onedrive.live.com/Documents/Work"), &q),
        "an ordinary folder origin should be taken on"
    );
    assert!(
        !fs.supports_search(Path::new("https://1drv.ms/f/c/abc123"), &q),
        "a Personal short sharing link should not be taken on"
    );
    assert!(
        !fs.supports_search(
            Path::new("https://contoso-my.sharepoint.com/:f:/g/personal/u/AbC"),
            &q
        ),
        "a Business sharing link should not be taken on either"
    );
    assert!(
        fs.supports_search(
            Path::new("https://onedrive.live.com/Documents/1drv.ms/Sub"),
            &q
        ),
        "a folder named `1drv.ms` is not a short sharing link (PR #1814 review P2)"
    );
}

/// **The sharing link determination at the FS boundary points at the same spellings as the
/// domain** (PR #1814 review P2).
///
/// This predicate dispatches `list_directory` to the `/shares/{id}` route and also decides
/// `resolve_canonical_path` and `supports_search`. If it disagrees with the domain's
/// [`VirtualPath::is_sharepoint_sharing_url`], the FS throws a URL that the domain reads as an
/// "ordinary item" at the API as a sharing link — `1drv.ms` is a spelling that can actually exist
/// as an item name, so with a substring test that mismatch would occur.
///
/// **It pins directly that the two agree** (this test is what fails when only one of them is
/// fixed).
#[test]
fn the_fs_sharing_url_predicate_agrees_with_the_domain_one() {
    use crate::domain::virtual_path::VirtualPath;

    for (url, expected) in [
        ("https://1drv.ms/f/c/abc123", true),
        (
            "https://contoso-my.sharepoint.com/:f:/g/personal/u/AbC?e=z",
            true,
        ),
        // A folder named `1drv.ms` / a query value is not a sharing link.
        ("https://onedrive.live.com/Documents/1drv.ms/Sub", false),
        ("https://onedrive.live.com/Documents/Sub?src=1drv.ms", false),
        ("https://onedrive.live.com/Documents/Work", false),
    ] {
        assert_eq!(
            super::is_sharing_url_impl(url),
            expected,
            "the determination at the FS boundary: {url}"
        );
        assert_eq!(
            VirtualPath::is_sharepoint_sharing_url(url),
            expected,
            "the determination of the domain (it must agree with the FS): {url}"
        );
    }
}

// ─── Deletion failures and restoring from the trash (#2713) ───────────────

fn od_path(rel: &str) -> PathBuf {
    PathBuf::from(format!("https://onedrive.live.com/{rel}"))
}

fn mock_id_get(server: &mut Server, item: &str, id: Option<&str>, expect: usize) -> mockito::Mock {
    let m = server
        .mock("GET", format!("/me/drive/root:/{item}").as_str())
        .match_query(Matcher::Any)
        .expect(expect);
    match id {
        Some(id) => m
            .with_status(200)
            .with_body(format!(r#"{{"id":"{id}"}}"#))
            .create(),
        None => m
            .with_status(404)
            .with_body(r#"{"error":{"code":"itemNotFound"}}"#)
            .create(),
    }
}

/// The key returned by a Personal deletion (`{id}|{id of the original parent}|{item_path at the
/// time of deletion}`).
const KEY_A: &str = "ID1|ROOT|a.txt";

/// The original parent (the drive root `ROOT`) is at the original location (the root).
fn mock_root_live(server: &mut Server) -> mockito::Mock {
    server
        .mock("GET", "/me/drive/root")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ROOT"}"#)
        .create()
}

fn restore_item(
    fs: &OneDriveFileSystem,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[crate::domain::file_system::TrashedItem {
            src: od_path("a.txt"),
            trash: PathBuf::from(KEY_A),
        }],
        None,
        None,
        None,
    )
}

/// A non-success of DELETE is not treated as success. Fails against: the old implementation that
/// only logs the failure and returns `Ok`.
#[test]
fn delete_failure_is_reported() {
    let mut server = Server::new();
    let _d = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(403)
        .with_body(r#"{"error":{"code":"accessDenied"}}"#)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    assert!(
        fs.delete_items(&[od_path("a.txt")], None, None, None, None)
            .is_err()
    );
    let (outcome, result) = fs.delete_items_partial(&[od_path("a.txt")], None, None, None, None);
    assert!(result.is_err());
    assert!(outcome.deleted.is_empty());
}

#[test]
fn delete_stops_at_first_failure_keeps_progress() {
    let mut server = Server::new();
    let _a = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .create();
    let _b = server
        .mock("DELETE", "/me/drive/root:/b.txt")
        .with_status(500)
        .create();
    let c = server
        .mock("DELETE", "/me/drive/root:/c.txt")
        .with_status(204)
        .expect(0)
        .create();
    // Business also does a GET to obtain the key (#2750). There are no sharepointIds, so the
    // recycleBin is not fetched.
    let _g = server
        .mock(
            "GET",
            Matcher::Regex(r"^/me/drive/root:/[abc]\.txt$".to_string()),
        )
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ID1","parentReference":{"id":"ROOT"}}"#)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let paths = [od_path("a.txt"), od_path("b.txt"), od_path("c.txt")];
    let (outcome, result) = fs.delete_items_partial(&paths, None, None, None, None);
    assert!(result.is_err());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    c.assert();
}

#[test]
fn personal_delete_returns_id_keys() {
    let mut server = Server::new();
    // The key also carries the id of the original parent (to tell a child whose parent is not yet
    // restored by id rather than by the parent's path).
    let _g = server
        .mock("GET", "/me/drive/root:/a.txt")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ID1","parentReference":{"id":"ROOT"}}"#)
        .expect(1)
        .create();
    let d = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let trashed = fs
        .delete_items(&[od_path("a.txt")], None, None, None, None)
        .expect("delete");
    d.assert();
    assert_eq!(
        trashed,
        vec![crate::domain::file_system::TrashedItem {
            src: od_path("a.txt"),
            trash: PathBuf::from(KEY_A),
        }]
    );
}

/// When Business cannot build the site (there are no `sharepointIds`), the recycleBin is not
/// fetched, and the deletion succeeds with no material (#2750). Fails against: an implementation
/// that fails the deletion because the key cannot be built, or that returns a 3-field key and
/// records it as if it could be restored with `items/{id}/restore` (400 for Business).
#[test]
fn business_delete_without_site_ids_has_no_material() {
    let mut server = Server::new();
    let g = server
        .mock("GET", "/me/drive/root:/a.txt")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ID1","parentReference":{"id":"ROOT"}}"#)
        .expect(1)
        .create();
    let d = server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let (outcome, result) = fs.delete_items_partial(&[od_path("a.txt")], None, None, None, None);
    result.expect("delete");
    g.assert();
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// If a different item is at the original location, restore is not called (calling it would
/// rename the existing one to `a(1).txt`).
#[test]
fn restore_conflict_other_item_does_not_call_restore() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("OTHER"), 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    r.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

#[test]
fn restore_same_id_already_live_is_ok_without_restore() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("ID1"), 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    result.expect("already restored");
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}

#[test]
fn restore_calls_restore_when_origin_missing() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    result.expect("restore");
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}

/// If the original parent (the drive root) is at the original location and it is still 404, the
/// item is gone from the trash too (gone).
#[test]
fn restore_404_is_gone() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(404)
        .create();
    let _root = mock_root_live(&mut server);
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from(KEY_A)]);
}

fn restore_with_origin(
    fs: &OneDriveFileSystem,
    src: &str,
    key: &str,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    fs.restore_trashed(
        &[crate::domain::file_system::TrashedItem {
            src: PathBuf::from(src),
            trash: PathBuf::from(key),
        }],
        None,
        None,
        None,
    )
}

/// An original path of the `items/{id}` form (an item opened via viewid) cannot be resolved once
/// it is gone, but the original location is checked with the item_path at the time of deletion
/// that was left in the key, and then restore is reached. The resolution of `items/ID1` is not
/// called. Fails against: an implementation that stops at resolving the original path (`Z` gets
/// stuck on the same error every time).
#[test]
fn restore_with_item_id_origin_checks_via_key_path() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let resolve = server
        .mock("GET", "/me/drive/items/ID1")
        .with_status(404)
        .expect(0)
        .create();
    let g = mock_id_get(&mut server, "a.txt", None, 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_with_origin(&fs, "https://onedrive.live.com/items/ID1", KEY_A);
    result.expect("restore");
    resolve.assert();
    g.assert();
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}

/// The conflict check is not skipped even for an original path of the `items/{id}` form (P2 of
/// PR#2752). If a different item is at the original location, restore is not called. Fails
/// against: an implementation that skips the check for an original path of this form (the
/// existing item gets renamed).
#[test]
fn restore_with_item_id_origin_still_detects_conflict() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("OTHER"), 1);
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .expect(0)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_with_origin(&fs, "https://onedrive.live.com/items/ID1", KEY_A);
    r.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

const KEY_SUB_A: &str = "ID1|SUB|sub/a.txt";

/// Restores the child `sub/a.txt` under the original parent `SUB`. The id of the item at the
/// **old path** of the parent (`root:/sub`) is decided by `at_parent_path`, and whether the
/// original parent `SUB` is alive by `parent_live`.
///
/// restore is addressed to a path: after the original parent has moved it is 404, and if a
/// different folder of the same name is at the old path it goes back into that with 200
/// (measured 2026-10-24, #2775). So restore is called only when the original parent is at the
/// old path, and here it is made to return 404 (gone from the trash too). In the other cases
/// `items/SUB` is used to tell "not restored yet" from "moved", and in neither is restore
/// called (`expect(0)`).
fn restore_child(
    at_parent_path: Option<&str>,
    parent_live: bool,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    restore_child_answering(at_parent_path, parent_live, 404)
}

/// [`restore_child`] with the response of restore set to `restore_status` (it is called only when
/// the original parent is at the old path).
fn restore_child_answering(
    at_parent_path: Option<&str>,
    parent_live: bool,
    restore_status: usize,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    let mut server = Server::new();
    let in_place = at_parent_path == Some("SUB");
    let _g = mock_id_get(&mut server, "sub/a.txt", None, 1);
    let restore = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(restore_status)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(usize::from(in_place))
        .create();
    let by_path = mock_id_get(&mut server, "sub", at_parent_path, 1);
    let parent = server
        .mock("GET", "/me/drive/items/SUB")
        .match_query(Matcher::Any)
        .expect(usize::from(!in_place));
    let parent = if parent_live {
        parent
            .with_status(200)
            .with_body(r#"{"id":"SUB"}"#)
            .create()
    } else {
        parent
            .with_status(404)
            .with_body(r#"{"error":{"code":"itemNotFound"}}"#)
            .create()
    };
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let out = restore_with_origin(&fs, "https://onedrive.live.com/sub/a.txt", KEY_SUB_A);
    parent.assert();
    by_path.assert();
    restore.assert();
    out
}

/// Whether the record was kept without calling restore (it is in neither `gone` nor
/// `restored`). Returns the error giving the reason it was kept.
fn assert_kept(
    (outcome, result): (
        crate::domain::file_system::TrashRestoreOutcome,
        Result<(), AppError>,
    ),
) -> AppError {
    assert!(outcome.gone.is_empty() && outcome.restored.is_empty());
    let err = result.expect_err("must not restore");
    assert!(!matches!(err, AppError::PathNotFound(_)), "{err:?}");
    err
}

/// A child whose original parent has not been restored yet is kept in the record without calling
/// restore (P2 of PR#2752). Fails against: an implementation that calls restore and makes the 404
/// a `PathNotFound` (gone), or one that calls it at all.
#[test]
fn restore_404_with_parent_missing_is_not_gone() {
    assert_kept(restore_child(None, false));
}

/// Even in the case where the restore of the original parent stopped because of a conflict with a
/// different folder of the same name (a different folder `OTHER` is at the parent's path, but the
/// original parent `SUB` is still in the trash), the child is neither discarded nor put back into
/// the different folder (the P2 of PR#2752 pointed out again; in the measurement, calling restore
/// put the child back into a different `sub` with 200). Fails against: an implementation that
/// reads "the parent has been restored" from something merely existing at the parent's **path**,
/// or one that calls restore.
#[test]
fn restore_404_with_same_named_other_parent_is_not_gone() {
    assert_kept(restore_child(Some("OTHER"), false));
}

/// If the original parent is at the old path, the child is restored with restore (`items/SUB` is
/// not fetched). Fails against: an implementation that, for example by inverting the match with
/// the old path, stops even children whose parent is at the original location (`Z` has no effect
/// at all).
#[test]
fn restore_with_parent_in_place_restores_child() {
    let (outcome, result) = restore_child_answering(Some("SUB"), true, 200);
    result.expect("restore");
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_SUB_A)]);
}

/// If the original parent is alive and at the old path and it is still 404, the item is gone from
/// the trash too (gone).
#[test]
fn restore_404_with_parent_live_is_gone() {
    let (outcome, result) = restore_child(Some("SUB"), true);
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from(KEY_SUB_A)]);
}

/// If the original parent was moved or renamed after the deletion (alive but not at the old
/// path), the record is kept without calling restore (#2775). restore is addressed to a path and
/// gives 404, and if the parent is put back to its original place it is restored with 200
/// (measured). Fails against: an implementation that looks only at whether the id of the parent
/// is alive, calls restore, makes the 404 gone, and discards the record (`Z` never works
/// again).
#[test]
fn restore_with_parent_moved_keeps_record() {
    let err = assert_kept(restore_child(None, true));
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.to_string().contains("moved")),
        "{err:?}"
    );
}

/// If the original parent was moved and a different folder `OTHER` of the same name is at the old
/// path, the child is not put back into it (#2775). In the measurement, restore put it back into
/// the different folder with 200. Fails against: an implementation that looks only at whether the
/// id of the parent is alive and calls restore.
#[test]
fn restore_with_other_folder_at_parent_path_keeps_record() {
    let err = assert_kept(restore_child(Some("OTHER"), true));
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.to_string().contains("moved")),
        "{err:?}"
    );
}

#[test]
fn supports_trash_restore_for_personal_and_business() {
    let url = "http://localhost";
    assert!(create_test_fs(url, OneDriveType::Personal).supports_trash_restore());
    assert!(create_test_fs(url, OneDriveType::Business).supports_trash_restore());
}

// ─── Z through the recycleBin (beta) of Business OneDrive (#2750) ─────────

const BIN_LIST_PATH: &str = "/beta/sites/host.sharepoint.com,SID,WID/recycleBin/items";
const BIN_RESTORE_PATH: &str = "/beta/sites/host.sharepoint.com,SID,WID/recycleBin/items/restore";
/// The key returned by a Business deletion (`{id}|{parent id}|{item_path}|{site}|{recycleBin id}`).
const KEY_BIN: &str = "ID1|ROOT|a.txt|host.sharepoint.com,SID,WID|R1";
const ITEM_LOCATION: &str = "personal/u/Documents";

fn bin_list(entries: &[(&str, &str)]) -> String {
    let values: Vec<String> = entries
        .iter()
        .map(|(id, loc)| format!(r#"{{"id":"{id}","deletedFromLocation":"{loc}"}}"#))
        .collect();
    format!(r#"{{"value":[{}]}}"#, values.join(","))
}

/// A mock that answers the n-th (0-based) request for the recycleBin listing with `body(n)`, and
/// a counter of the number of requests. The listings before and after are told apart with a
/// single mock by answering differently according to the count.
fn mock_bin_list_by_call(
    server: &mut Server,
    body: impl Fn(usize) -> String + Send + Sync + 'static,
) -> (mockito::Mock, Arc<std::sync::atomic::AtomicUsize>) {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let m = server
        .mock("GET", BIN_LIST_PATH)
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body_from_request(move |_| {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            body(n).into_bytes()
        })
        .create();
    (m, calls)
}

/// The GET before a deletion (with `sharepointIds` and `webUrl`).
fn mock_business_item_get(server: &mut Server) -> mockito::Mock {
    server
        .mock("GET", "/me/drive/root:/a.txt")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(
            r#"{"id":"ID1","name":"a.txt","parentReference":{"id":"ROOT"},
"sharepointIds":{"siteUrl":"https://host.sharepoint.com/personal/u","siteId":"SID","webId":"WID"},
"webUrl":"https://host.sharepoint.com/personal/u/Documents/a.txt"}"#,
        )
        .create()
}

/// The webUrl of the drive from which the original parent's location is built (if `status` is not
/// 200, the fetch fails). a.txt is directly under the root, so the location is
/// `personal/u/Documents` ([`ITEM_LOCATION`]).
fn mock_business_drive(server: &mut Server, status: usize) -> mockito::Mock {
    server
        .mock("GET", "/me/drive")
        .match_query(Matcher::Any)
        .with_status(status)
        .with_body(r#"{"webUrl":"https://host.sharepoint.com/personal/u/Documents"}"#)
        .create()
}

fn mock_business_delete(server: &mut Server) -> mockito::Mock {
    server
        .mock("DELETE", "/me/drive/root:/a.txt")
        .with_status(204)
        .expect(1)
        .create()
}

fn delete_a(
    server: &Server,
) -> (
    crate::domain::file_system::DeleteOutcome,
    Result<(), AppError>,
) {
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    fs.delete_items_partial(&[od_path("a.txt")], None, None, None, None)
}

/// The difference between the listings before and after the deletion becomes the id of the
/// recycleBin. Fails against: an implementation that does not take the difference and picks the
/// first of the later listing (the X that was there before the deletion), or one with a different
/// field order of the key or a different way of building the site.
#[test]
fn business_delete_records_recycle_bin_key() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[("X", ITEM_LOCATION)])
        } else {
            bin_list(&[("X", ITEM_LOCATION), ("R1", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert_eq!(outcome.trashed.len(), 1);
    assert_eq!(outcome.trashed[0].trash, PathBuf::from(KEY_BIN));
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// If there is no new row in the later listing, there is no material (it is fetched 5 times in
/// total: 1 before + 4 after). Fails against: an implementation that builds a key although there
/// is no new row, or one that does not fetch again (in the measurement, it can be delayed until it
/// is listed).
#[test]
fn business_delete_without_new_bin_entry_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, calls) = mock_bin_list_by_call(&mut server, |_| bin_list(&[("X", ITEM_LOCATION)]));
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 5);
}

/// If there are 2 new rows, the one whose `deletedFromLocation` matches the original parent's
/// location built from the webUrl is taken. Fails against: an implementation that takes the
/// first, or one that does not narrow down and gives no material.
#[test]
fn business_delete_two_new_entries_narrow_by_location() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[])
        } else {
            bin_list(&[("R0", "personal/u/Other"), ("R1", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert_eq!(outcome.trashed.len(), 1);
    assert_eq!(outcome.trashed[0].trash, PathBuf::from(KEY_BIN));
}

/// If the 2 new rows are at the same location, it cannot be narrowed to one, so there is no
/// material (the deletion succeeds). Fails against: an implementation that picks one of them
/// although it is ambiguous (it would restore a different item).
#[test]
fn business_delete_two_new_entries_same_location_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[])
        } else {
            bin_list(&[("R1", ITEM_LOCATION), ("R2", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// Even if the earlier listing fails, the deletion is performed, with success and no material.
/// Fails against: an implementation that stops the deletion because of a beta failure, or one
/// that swallows the failure and builds a key.
#[test]
fn business_delete_bin_list_failure_still_deletes() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let list = server
        .mock("GET", BIN_LIST_PATH)
        .match_query(Matcher::Any)
        .with_status(500)
        .with_body(r#"{"error":{"code":"generalException"}}"#)
        .expect(1)
        .create();
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    list.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// The nextLink of the listing is followed. The first page is empty and X is on the second page,
/// and the same after the deletion. Fails against: an implementation that does not follow the
/// pages (it fails to note X beforehand and mistakes X for a new row in the later listing).
#[test]
fn business_delete_follows_bin_next_link() {
    let mut server = Server::new();
    let next = format!("{}{BIN_LIST_PATH}?page=2", server.url());
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, move |n| {
        if n % 2 == 0 {
            format!(r#"{{"value":[],"@odata.nextLink":"{next}"}}"#)
        } else {
            bin_list(&[("X", ITEM_LOCATION)])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// Even if there is one new row, it is not taken if the location differs (on a shared site
/// another person's item of the same name is not made the key). It does not appear even after
/// fetching again, so there is no material and the listing is fetched 5 times in total. Fails
/// against: the old implementation that takes one row without looking at the location.
#[test]
fn business_delete_single_new_entry_at_other_location_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 200);
    let d = mock_business_delete(&mut server);
    let (_l, calls) = mock_bin_list_by_call(&mut server, |n| {
        if n == 0 {
            bin_list(&[])
        } else {
            bin_list(&[("R9", "personal/u/Other")])
        }
    });
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 5);
}

/// If the webUrl of the drive cannot be obtained, the location cannot be built and there is no
/// material (the deletion succeeds and DELETE is called once). Fails against: an implementation
/// that builds a key from the difference alone without a location, or one that stops the
/// deletion because of the drive failure.
#[test]
fn business_delete_drive_web_url_failure_has_no_material() {
    let mut server = Server::new();
    let _g = mock_business_item_get(&mut server);
    let _drive = mock_business_drive(&mut server, 500);
    let d = mock_business_delete(&mut server);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, |_| bin_list(&[("R1", ITEM_LOCATION)]));
    let (outcome, result) = delete_a(&server);
    result.expect("delete");
    d.assert();
    assert!(outcome.trashed.is_empty());
    assert_eq!(outcome.deleted, vec![od_path("a.txt")]);
}

/// The existence check follows the nextLink. Even if the first page is empty and R1 is on the
/// second page, it is treated as existing and proceeds to restore. Fails against: an
/// implementation that looks only at the first page and reads an item that exists as "absent"
/// (gone).
#[test]
fn business_restore_finds_bin_item_on_second_page() {
    let mut server = Server::new();
    let next = format!("{}{BIN_LIST_PATH}?page=2", server.url());
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let (_l, _calls) = mock_bin_list_by_call(&mut server, move |n| {
        if n == 0 {
            format!(r#"{{"value":[],"@odata.nextLink":"{next}"}}"#)
        } else {
            bin_list(&[("R1", ITEM_LOCATION)])
        }
    });
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 1);
    let (outcome, result) = restore_bin(&server);
    result.expect("restore");
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_BIN)]);
    assert!(outcome.gone.is_empty());
}

/// The listing mock for when the bin item is `bin_has` (empty if `None`).
fn mock_bin_filter(server: &mut Server, bin_has: Option<&str>) -> mockito::Mock {
    let body = match bin_has {
        Some(id) => bin_list(&[(id, ITEM_LOCATION)]),
        None => bin_list(&[]),
    };
    server
        .mock("GET", BIN_LIST_PATH)
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(body)
        .expect(1)
        .create()
}

fn mock_bin_restore(
    server: &mut Server,
    status: usize,
    body: &str,
    expect: usize,
) -> mockito::Mock {
    server
        .mock("POST", BIN_RESTORE_PATH)
        .match_body(Matcher::Json(serde_json::json!({"ids": ["R1"]})))
        .with_status(status)
        .with_body(body)
        .expect(expect)
        .create()
}

fn restore_bin(
    server: &Server,
) -> (
    crate::domain::file_system::TrashRestoreOutcome,
    Result<(), AppError>,
) {
    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    restore_with_origin(&fs, "https://onedrive.live.com/a.txt", KEY_BIN)
}

/// If the original location is free, the item is in the bin, and the parent is at the original
/// location too, the beta restore is called once with the id of the bin. Fails against: an
/// implementation that calls `items/{id}/restore` (400 for Business), or one that sends the id of
/// the driveItem.
#[test]
fn business_restore_posts_beta_restore_with_bin_id() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 1);
    let (outcome, result) = restore_bin(&server);
    result.expect("restore");
    has.assert();
    r.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_BIN)]);
    assert!(outcome.gone.is_empty());
}

/// If a different item is at the original location, restore is not called. Fails against: an
/// implementation that skips the conflict check (the existing item gets renamed).
#[test]
fn business_restore_conflict_does_not_call_restore() {
    let mut server = Server::new();
    let _g = mock_id_get(&mut server, "a.txt", Some("OTHER"), 1);
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 0);
    let (outcome, result) = restore_bin(&server);
    r.assert();
    assert!(matches!(result, Err(AppError::AlreadyExists(n)) if n == "a.txt"));
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
}

/// If the filter of the bin is empty, the item is gone from the trash (gone). restore is not
/// called (an id that does not exist makes the whole request a 400). Fails against: an
/// implementation that calls restore without checking, or one that makes empty an error instead
/// of gone.
#[test]
fn business_restore_absent_from_bin_is_gone() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let has = mock_bin_filter(&mut server, None);
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 0);
    let (outcome, result) = restore_bin(&server);
    has.assert();
    r.assert();
    assert!(matches!(result, Err(AppError::PathNotFound(_))));
    assert_eq!(outcome.gone, vec![PathBuf::from(KEY_BIN)]);
    assert!(outcome.restored.is_empty());
}

/// If a different item is at the parent's path, restore is not called and the record is kept
/// (restore is addressed to the path at the time of deletion). Fails against: an implementation
/// that skips the parent check (the item goes back into a different folder), or one that makes it
/// gone and discards the record.
#[test]
fn business_restore_parent_moved_keeps_record() {
    let mut server = Server::new();
    let _root = server
        .mock("GET", "/me/drive/root")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"OTHER"}"#)
        .create();
    let _parent = server
        .mock("GET", "/me/drive/items/ROOT")
        .match_query(Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"ROOT"}"#)
        .create();
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(&mut server, 207, r#"{"value":[{"id":"R1"}]}"#, 0);
    let err = assert_kept(restore_bin(&server));
    r.assert();
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.to_string().contains("moved")),
        "{err:?}"
    );
}

/// The `value[0].error` of a 207 is a per-item failure and becomes an error (neither gone nor
/// restored). Fails against: an implementation that reads 207 as success (the record vanishes
/// although nothing was restored), or one that falls to gone.
#[test]
fn business_restore_item_error_in_207_is_error_not_gone() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(
        &mut server,
        207,
        r#"{"value":[{"error":{"message":"Unsupported extension property type from backend."}}]}"#,
        1,
    );
    let err = assert_kept(restore_bin(&server));
    r.assert();
    assert!(
        matches!(&err, AppError::OneDriveError(m) if m.to_string().contains("Unsupported extension")),
        "{err:?}"
    );
}

/// A 400 is an error (neither gone nor success). Fails against: an implementation that reads 400
/// as success or gone.
#[test]
fn business_restore_400_is_error() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let _has = mock_bin_filter(&mut server, Some("R1"));
    let r = mock_bin_restore(
        &mut server,
        400,
        r#"{"error":{"code":"badArgument","message":"bad"}}"#,
        1,
    );
    assert_kept(restore_bin(&server));
    r.assert();
}

/// The restore of Personal stays `items/{id}/restore` rather than beta (the route of #2750 is for
/// Business only). Fails against: an implementation that sends even Personal down the recycleBin
/// route.
#[test]
fn personal_restore_still_uses_items_restore() {
    let mut server = Server::new();
    let _root = mock_root_live(&mut server);
    let _g = mock_id_get(&mut server, "a.txt", None, 1);
    let beta = server
        .mock("POST", BIN_RESTORE_PATH)
        .with_status(207)
        .expect(0)
        .create();
    let r = server
        .mock("POST", "/me/drive/items/ID1/restore")
        .with_status(200)
        .with_body(r#"{"id":"ID1"}"#)
        .expect(1)
        .create();
    let fs = create_test_fs(&server.url(), OneDriveType::Personal);
    let (outcome, result) = restore_item(&fs);
    result.expect("restore");
    r.assert();
    beta.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(KEY_A)]);
}

// ─── Sharing link: cancellation (#3474) ───────────────────────────────────

/// Lists the sharing link `url`, whose children come in two pages, and cancels while request
/// `cancel_at` (0: the shared item, 1: the first page) is answered. The requests after that one must
/// not be sent.
fn assert_sharing_link_stops_after(url: &str, cancel_at: usize) {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = Server::new();
    let share = format!("/shares/{}/driveItem", encode_sharing_url(url));
    let replies = [
        (
            share.clone(),
            r#"{"id": "I1", "webUrl": "https://contoso-my.sharepoint.com/personal/u/Documents/Shared"}"#
                .to_string(),
        ),
        (
            format!("{share}/children"),
            format!(
                r#"{{"value": [{{"name": "a.txt", "size": 1, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}}], "@odata.nextLink": "{}/page2"}}"#,
                server.url()
            ),
        ),
        ("/page2".to_string(), r#"{"value": []}"#.to_string()),
    ];
    let cancel = Arc::new(AtomicBool::new(false));
    let mocks: Vec<_> = replies
        .into_iter()
        .enumerate()
        .map(|(index, (path, body))| {
            let pressed = cancel.clone();
            server
                .mock("GET", path.as_str())
                .with_status(200)
                .with_body_from_request(move |_| {
                    if index == cancel_at {
                        pressed.store(true, Ordering::Relaxed);
                    }
                    body.clone().into_bytes()
                })
                .expect(usize::from(index <= cancel_at))
                .create()
        })
        .collect();
    // Where a `1drv.ms` link is resolved further and its children are asked for.
    let by_id = server
        .mock("GET", Matcher::Regex(r"^/me/drive/items/".to_string()))
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url(), OneDriveType::Business);
    let mut sink = crate::domain::file_system::VecSink::default();
    let result = fs.list_directory(Path::new(url), &mut sink, Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(sink.items.is_empty());
    for mock in mocks {
        mock.assert();
    }
    by_id.assert();
}

#[test]
fn sharing_link_cancelled_while_it_is_resolved_requests_no_children() {
    assert_sharing_link_stops_after("https://1drv.ms/f/c/abc", 0);
}

#[test]
fn sharing_link_cancelled_during_the_first_page_requests_no_second() {
    assert_sharing_link_stops_after("https://contoso-my.sharepoint.com/:f:/g/personal/u/abc", 1);
}
