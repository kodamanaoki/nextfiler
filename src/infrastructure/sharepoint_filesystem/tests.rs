use super::*;
use crate::domain::auth::ServiceType;
use crate::domain::file_system::{
    FileSystem, SearchableFileSystem, WritableFileSystem, collect_directory,
};
use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
use crate::tests::mocks::cloud_auth_mock::{
    auth_service_logged_out, auth_service_refreshing, auth_service_with_token,
};
use mockito::Server;

fn create_test_fs(url: &str) -> SharePointFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::SharePoint);
    SharePointFileSystem::new(auth_service).with_base_url(url)
}

#[tokio::test]
async fn test_exists_async_found() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let _mock_item = server.mock("GET", "/drives/drive1/root:/folder/file.txt")
        .with_status(200)
        .with_body(r#"{"id": "item1", "name": "file.txt", "size": 1024, "lastModifiedDateTime": "2026-03-08T12:00:00Z"}"#)
        .create_async().await;

    let fs = create_test_fs(&server.url());
    let exists = fs.exists_async(path).await.unwrap();

    assert!(exists);
    _mock_site.assert_async().await;
    _mock_drives.assert_async().await;
    _mock_item.assert_async().await;
}

#[tokio::test]
async fn test_exists_async_not_found() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let _mock_item = server
        .mock("GET", "/drives/drive1/root:/folder/file.txt")
        .with_status(404)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let exists = fs.exists_async(path).await.unwrap();

    assert!(!exists);
    _mock_site.assert_async().await;
    _mock_drives.assert_async().await;
    _mock_item.assert_async().await;
}

#[tokio::test]
async fn test_get_item_async() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let _mock_item = server.mock("GET", "/drives/drive1/root:/folder/file.txt")
        .with_status(200)
        .with_body(r#"{"id": "item1", "name": "file.txt", "size": 1024, "lastModifiedDateTime": "2026-03-08T12:00:00Z"}"#)
        .create_async().await;

    let fs = create_test_fs(&server.url());
    let item = fs.get_item_async(path).await.unwrap();

    assert_eq!(item.name, "file.txt");
    assert_eq!(item.size, 1024);
    assert!(!item.is_dir());
}

#[tokio::test]
async fn test_create_dir_async() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let _mock_create = server
        .mock("POST", "/drives/drive1/root:/folder:/children")
        .match_body(mockito::Matcher::Json(serde_json::json!({
            "name": "newdir",
            "folder": {},
            "@microsoft.graph.conflictBehavior": "fail"
        })))
        .with_status(201)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.create_dir_async(path, "newdir").await.unwrap();

    _mock_create.assert_async().await;
}

#[tokio::test]
async fn test_create_file_async() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let _mock_create = server
        .mock("PUT", "/drives/drive1/root:/folder/newfile.txt:/content")
        .match_query(mockito::Matcher::UrlEncoded(
            "@microsoft.graph.conflictBehavior".into(),
            "fail".into(),
        ))
        .with_status(201)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let created_path = fs.create_file_async(path, "newfile.txt").await.unwrap();

    assert_eq!(
        created_path.to_string_lossy(),
        "https://testsite/testdrive/folder/newfile.txt"
    );
    _mock_create.assert_async().await;
}

#[tokio::test]
async fn test_copy_item_async() {
    let mut server = Server::new_async().await;
    let src = Path::new("testsite|testdrive|folder/file.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .expect_at_least(1)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .expect_at_least(1)
        .create_async()
        .await;

    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create_async()
        .await;

    let _mock_copy = server
        .mock(
            "POST",
            mockito::Matcher::Regex(r"^/drives/drive1/root:/folder/file\.txt:/copy".to_string()),
        )
        .match_body(mockito::Matcher::Json(serde_json::json!({
            "parentReference": {
                "driveId": "drive1",
                "id": "folder2_id"
            },
            "name": "copied.txt"
        })))
        .with_status(202)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.copy_item_async(src, dest, Some("copied.txt"), None, None, 1, 0, false)
        .await
        .unwrap();

    _mock_copy.assert_async().await;
    _mock_dest_id.assert_async().await;
}

#[tokio::test]
async fn test_copy_item_async_polling() {
    let mut server = Server::new_async().await;
    let src = Path::new("testsite|testdrive|folder/file.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .expect_at_least(1)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .expect_at_least(1)
        .create_async()
        .await;

    let monitor_url = format!("{}/monitor", server.url());

    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create_async()
        .await;

    let _mock_copy = server
        .mock(
            "POST",
            mockito::Matcher::Regex(r"^/drives/drive1/root:/folder/file\.txt:/copy".to_string()),
        )
        .with_status(202)
        .with_header("Location", &monitor_url)
        .create_async()
        .await;

    let _mock_monitor = server
        .mock("GET", "/monitor")
        .with_status(200)
        .with_body(r#"{"status": "completed", "percentageComplete": 100.0}"#)
        .expect(1)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());

    let progress_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let progress_called_clone = progress_called.clone();

    let cb = move |info: crate::domain::file_system::ProgressInfo| {
        if info.processed_bytes == 100 {
            progress_called_clone.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };

    fs.copy_item_async(src, dest, Some("copied.txt"), Some(&cb), None, 1, 0, false)
        .await
        .unwrap();

    _mock_copy.assert_async().await;
    _mock_dest_id.assert_async().await;
    _mock_monitor.assert_async().await;
    assert!(progress_called.load(std::sync::atomic::Ordering::Relaxed));
}

#[tokio::test]
async fn test_move_item_async() {
    let mut server = Server::new_async().await;
    let src = Path::new("testsite|testdrive|folder/file.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .expect_at_least(1)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .expect_at_least(1)
        .create_async()
        .await;

    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create_async()
        .await;

    let _mock_move = server
        .mock("PATCH", "/drives/drive1/root:/folder/file.txt")
        .match_body(mockito::Matcher::Json(serde_json::json!({
            "parentReference": {
                "driveId": "drive1",
                "id": "folder2_id"
            }
        })))
        .with_status(200)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    fs.move_item_async(src, dest, None, false).await.unwrap();

    _mock_move.assert_async().await;
    _mock_dest_id.assert_async().await;
}

#[test]
fn test_move_items_progress_callback() {
    let mut server = Server::new();
    let src1 = PathBuf::from("testsite|testdrive|folder/file1.txt");
    let src2 = PathBuf::from("testsite|testdrive|folder/file2.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .expect_at_least(1)
        .create();

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .expect_at_least(1)
        .create();

    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .expect_at_least(1)
        .create();

    let _mock_move1 = server
        .mock("PATCH", "/drives/drive1/root:/folder/file1.txt")
        .with_status(200)
        .expect(1)
        .create();

    let _mock_move2 = server
        .mock("PATCH", "/drives/drive1/root:/folder/file2.txt")
        .with_status(200)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());

    let call_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let call_count_clone = call_count.clone();

    let cb = move |_info: crate::domain::file_system::ProgressInfo| {
        call_count_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    };

    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, true);
    fs.move_items(
        &[src1, src2],
        None,
        None,
        dest,
        None,
        &mut conflict,
        Some(&cb),
        None,
    )
    .unwrap();

    // With Fix B it is called twice per file, at the start (0%) and at the completion, 4 times in
    // total
    assert_eq!(call_count.load(std::sync::atomic::Ordering::Relaxed), 4);
    _mock_move1.assert();
    _mock_move2.assert();
}

#[test]
fn test_move_items_cancellation() {
    let server = Server::new();
    let src1 = PathBuf::from("testsite|testdrive|folder/file1.txt");
    let src2 = PathBuf::from("testsite|testdrive|folder/file2.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    // No mocks needed — cancellation fires before any HTTP call

    let fs = create_test_fs(&server.url());

    let cancel = std::sync::atomic::AtomicBool::new(true);
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, true);
    let result = fs.move_items(
        &[src1, src2],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        Some(&cancel),
    );

    assert!(
        matches!(
            result,
            Err(crate::domain::error::AppError::OperationCancelled)
        ),
        "Expected OperationCancelled, got: {:?}",
        result
    );
}

#[tokio::test]
async fn test_error_handling_500() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;

    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let _mock_item = server
        .mock("GET", "/drives/drive1/root:/folder/file.txt")
        .with_status(500)
        .with_body("Internal Server Error")
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let res = fs.get_item_async(path).await;

    assert!(res.is_err());
    match res {
        Err(AppError::SharePointError(msg)) => {
            assert!(msg.to_string().contains("Internal Server Error"))
        }
        _ => panic!("Expected SharePointError"),
    }
}

// -----------------------------------------------------------------------
// Calling list_directory in an unauthenticated state returns an AuthenticationError
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_unauthenticated() {
    // An FS created without calling start_login has no token
    let auth_service = auth_service_logged_out(ServiceType::SharePoint);
    let fs = SharePointFileSystem::new(auth_service).with_base_url("http://localhost:1");

    let res = collect_directory(&fs, Path::new("testsite|testdrive|folder"));
    assert!(res.is_err());
    assert!(
        matches!(res.unwrap_err(), AppError::AuthenticationError(_)),
        "unauthenticated list_directory should return AuthenticationError"
    );
}

// -----------------------------------------------------------------------
// list_directory: when the Graph API returns 500, a SharePointError is returned
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_500() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _mock_list = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .with_status(500)
        .with_body("Internal Server Error")
        .create();

    let fs = create_test_fs(&server.url());
    let res = collect_directory(&fs, path);

    assert!(res.is_err());
    match res {
        Err(AppError::SharePointError(msg)) => {
            let text = msg.to_string();
            assert!(
                text.contains(
                    &ErrorDetail::key("error-detail-server-operation-failed").to_string()
                ),
                "got: {}",
                msg
            );
            assert!(text.contains("list children"), "got: {}", msg)
        }
        _ => panic!("Expected SharePointError"),
    }
}

// -----------------------------------------------------------------------
// list_directory: when the Graph API returns 401 and there is no refresh token,
// force_refresh() returns an AuthenticationError
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_401() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _mock_list = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .with_status(401)
        .with_body("Unauthorized")
        .create();

    let fs = create_test_fs(&server.url());
    let res = collect_directory(&fs, path);

    // list_directory_async returns Unauthorized
    // → the synchronous wrapper tries force_refresh()
    // → DummyProvider has no refresh token, so AuthenticationError
    assert!(res.is_err());
    assert!(
        matches!(res.unwrap_err(), AppError::AuthenticationError(_)),
        "401 + no refresh token should yield AuthenticationError"
    );
}

/// **A 401 for a token without a refresh token drops the session that sent it, once** (#3187):
/// the listing hands `force_refresh` the token its request carried, which is the session's, so
/// the session is over — dropped and announced, rather than left "connected" while every
/// operation fails.
#[test]
fn list_directory_401_without_refresh_token_drops_the_session_once() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder");
    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _mock_list = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer dummy_token")
        .with_status(401)
        .with_body("Unauthorized")
        .create();
    let auth = auth_service_with_token("dummy_token", ServiceType::SharePoint);
    let losses = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&losses);
    auth.set_session_lost_listener(Box::new(move |_| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    let fs = SharePointFileSystem::new(std::sync::Arc::clone(&auth)).with_base_url(&server.url());

    assert!(collect_directory(&fs, path).is_err());
    assert!(collect_directory(&fs, path).is_err());

    assert!(!auth.is_authenticated().unwrap());
    assert_eq!(losses.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// -----------------------------------------------------------------------
// rename: normal case (PATCH 200)
// -----------------------------------------------------------------------
#[test]
fn test_rename_async_success() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _mock_patch = server
        .mock("PATCH", "/drives/drive1/root:/folder/file.txt")
        .with_status(200)
        .with_body(r#"{"id": "item1", "name": "renamed.txt"}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let res = fs.as_writable().unwrap().rename(path, "renamed.txt", None);

    assert!(res.is_ok());
    _mock_patch.assert();
}

// -----------------------------------------------------------------------
// rename: error case (PATCH 500)
// -----------------------------------------------------------------------
#[test]
fn test_rename_async_error() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _mock_patch = server
        .mock("PATCH", "/drives/drive1/root:/folder/file.txt")
        .with_status(500)
        .with_body("Server Error")
        .create();

    let fs = create_test_fs(&server.url());
    let res = fs.as_writable().unwrap().rename(path, "renamed.txt", None);

    assert!(res.is_err());
    match res {
        Err(AppError::SharePointError(msg)) => {
            let text = msg.to_string();
            assert!(
                text.contains(
                    &ErrorDetail::key("error-detail-server-operation-failed").to_string()
                ),
                "got: {}",
                msg
            );
            assert!(text.contains("rename"), "got: {}", msg)
        }
        _ => panic!("Expected SharePointError"),
    }
}

// -----------------------------------------------------------------------
// delete_items: normal case (DELETE 204)
// -----------------------------------------------------------------------
#[test]
fn test_delete_items_async_success() {
    let mut server = Server::new();
    let path = PathBuf::from("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    // A GET is made to obtain the key (#2750). There are no sharepointIds, so the recycleBin is
    // not fetched.
    let _mock_get = server
        .mock("GET", "/drives/drive1/root:/folder/file.txt")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"I1","parentReference":{"id":"P1"}}"#)
        .create();
    let _mock_delete = server
        .mock("DELETE", "/drives/drive1/root:/folder/file.txt")
        .with_status(204)
        .create();

    let fs = create_test_fs(&server.url());
    let res = fs
        .as_writable()
        .unwrap()
        .delete_items(&[path], None, None, None, None);

    assert!(res.is_ok());
    _mock_delete.assert();
}

// -----------------------------------------------------------------------
// Z through the recycleBin (beta) (#2750)
// -----------------------------------------------------------------------
const BIN_LIST_PATH: &str = "/beta/sites/host.sharepoint.com,SID,WID/recycleBin/items";
const BIN_RESTORE_PATH: &str = "/beta/sites/host.sharepoint.com,SID,WID/recycleBin/items/restore";
const SP_KEY: &str = "I1|P1|folder/file.txt|host.sharepoint.com,SID,WID|R1";

fn mock_sp_site_and_drive(server: &mut Server) -> (mockito::Mock, mockito::Mock) {
    let m1 = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let m2 = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    (m1, m2)
}

/// A SharePoint deletion also builds its key from the difference of the recycleBin (the
/// content_root is `/drives/drive1`). Fails against: an implementation in which only Business
/// OneDrive builds a key, or one in which the item_path of the key stays `site|drive|path` (the
/// original location cannot be looked up on restore).
#[test]
fn sharepoint_delete_records_recycle_bin_key() {
    let mut server = Server::new();
    let _resolve = mock_sp_site_and_drive(&mut server);
    let _get = server
        .mock("GET", "/drives/drive1/root:/folder/file.txt")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(
            r#"{"id":"I1","name":"file.txt","parentReference":{"id":"P1"},
"sharepointIds":{"siteUrl":"https://host.sharepoint.com/sites/S","siteId":"SID","webId":"WID"},
"webUrl":"https://host.sharepoint.com/sites/S/Shared%20Documents/folder/file.txt"}"#,
        )
        .create();
    // The original parent's location is built from the drive's webUrl and the item_path
    // (folder/file.txt).
    let _drive = server
        .mock("GET", "/drives/drive1")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(r#"{"webUrl":"https://host.sharepoint.com/sites/S/Shared%20Documents"}"#)
        .create();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&calls);
    let _list = server
        .mock("GET", BIN_LIST_PATH)
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body_from_request(move |_| {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                br#"{"value":[{"id":"X","deletedFromLocation":"sites/S/Shared Documents/folder"}]}"#
                    .to_vec()
            } else {
                br#"{"value":[{"id":"X","deletedFromLocation":"sites/S/Shared Documents/folder"},{"id":"R1","deletedFromLocation":"sites/S/Shared Documents/folder"}]}"#
                    .to_vec()
            }
        })
        .create();
    let del = server
        .mock("DELETE", "/drives/drive1/root:/folder/file.txt")
        .with_status(204)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.delete_items_partial(
        &[PathBuf::from("testsite|testdrive|folder/file.txt")],
        None,
        None,
        None,
        None,
    );
    result.expect("delete");
    del.assert();
    assert_eq!(outcome.trashed.len(), 1);
    assert_eq!(outcome.trashed[0].trash, PathBuf::from(SP_KEY));
}

/// A SharePoint restore calls the beta restore with the id of the bin (`items/{id}/restore` is
/// 400). Fails against: an implementation that calls the former `items/{id}/restore`, or one that
/// does not look up the parent check through `/drives/drive1`.
#[test]
fn sharepoint_restore_posts_beta_restore() {
    let mut server = Server::new();
    let _resolve = mock_sp_site_and_drive(&mut server);
    let _origin = server
        .mock("GET", "/drives/drive1/root:/folder/file.txt")
        .match_query(mockito::Matcher::Any)
        .with_status(404)
        .with_body(r#"{"error":{"code":"itemNotFound"}}"#)
        .create();
    let _parent = server
        .mock("GET", "/drives/drive1/root:/folder")
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(r#"{"id":"P1"}"#)
        .create();
    let _has = server
        .mock("GET", BIN_LIST_PATH)
        .match_query(mockito::Matcher::Any)
        .with_status(200)
        .with_body(r#"{"value":[{"id":"R1"}]}"#)
        .expect(1)
        .create();
    let legacy = server
        .mock("POST", "/drives/drive1/items/I1/restore")
        .with_status(200)
        .expect(0)
        .create();
    let restore = server
        .mock("POST", BIN_RESTORE_PATH)
        .match_body(mockito::Matcher::Json(serde_json::json!({"ids": ["R1"]})))
        .with_status(207)
        .with_body(r#"{"value":[{"id":"R1"}]}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let (outcome, result) = fs.restore_trashed(
        &[crate::domain::file_system::TrashedItem {
            src: PathBuf::from("testsite|testdrive|folder/file.txt"),
            trash: PathBuf::from(SP_KEY),
        }],
        None,
        None,
        None,
    );
    result.expect("restore");
    restore.assert();
    legacy.assert();
    assert_eq!(outcome.restored, vec![PathBuf::from(SP_KEY)]);
}

// -----------------------------------------------------------------------
// list_directory: pagination over 2 pages through @odata.nextLink
// -----------------------------------------------------------------------
#[tokio::test]
async fn test_list_directory_pagination() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let next_link = format!(
        "{}/drives/drive1/root:/folder:/children?$skiptoken=page2",
        server.url()
    );
    let page1_body = format!(
        r#"{{"value":[{{"name":"file1.txt","size":100,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}},{{"name":"file2.txt","size":200,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}}],"@odata.nextLink":"{}"}}"#,
        next_link
    );
    let _mock_page1 = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .with_status(200)
        .with_body(page1_body)
        .create_async()
        .await;
    let _mock_page2 = server
        .mock("GET", "/drives/drive1/root:/folder:/children?$skiptoken=page2")
        .with_status(200)
        .with_body(r#"{"value":[{"name":"file3.txt","size":300,"lastModifiedDateTime":"2026-01-01T00:00:00Z"},{"name":"file4.txt","size":400,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}]}"#)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let items = fs.list_directory_async(path).await.unwrap();

    // ".." (parent) + 4 files
    assert_eq!(items.len(), 5);
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"file1.txt"));
    assert!(names.contains(&"file2.txt"));
    assert!(names.contains(&"file3.txt"));
    assert!(names.contains(&"file4.txt"));
    _mock_page1.assert_async().await;
    _mock_page2.assert_async().await;
}

// -----------------------------------------------------------------------
// list_directory: on a cache hit the drive_id resolution API is not called again
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_cache_hit() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .expect(1) // the second time uses the cache, so it is not called
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .expect(1)
        .create();
    let _mock_children = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .with_status(200)
        .with_body(r#"{"value":[{"name":"file1.txt","size":100,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}]}"#)
        .expect(2) // for the 2 calls of list_directory
        .create();

    let fs = create_test_fs(&server.url());

    let items1 = collect_directory(&fs, path).unwrap();
    let items2 = collect_directory(&fs, path).unwrap();

    assert_eq!(items1.len(), 2); // ".." + file1.txt
    assert_eq!(items2.len(), 2);
    _mock_site.assert();
    _mock_drives.assert();
    _mock_children.assert();
}

// -----------------------------------------------------------------------
// list_directory: when the API returns an empty list it ends normally
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_empty() {
    let mut server = Server::new();
    // Specify the library root (item_path = ""): ".." is not added
    let path = Path::new("testsite|testdrive|");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _mock_children = server
        .mock("GET", "/drives/drive1/root/children")
        .with_status(200)
        .with_body(r#"{"value":[]}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let items = collect_directory(&fs, path).unwrap();

    assert_eq!(items.len(), 0, "an empty folder should return an empty Vec");
    _mock_children.assert();
}

// -----------------------------------------------------------------------
// list_directory: when an error occurs midway through pagination, Err is returned
// -----------------------------------------------------------------------
#[tokio::test]
async fn test_list_directory_pagination_error() {
    let mut server = Server::new_async().await;
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;

    let next_link = format!(
        "{}/drives/drive1/root:/folder:/children?$skiptoken=page2",
        server.url()
    );
    let page1_body = format!(
        r#"{{"value":[{{"name":"file1.txt","size":100,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}}],"@odata.nextLink":"{}"}}"#,
        next_link
    );
    let _mock_page1 = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .with_status(200)
        .with_body(page1_body)
        .create_async()
        .await;
    let _mock_page2 = server
        .mock(
            "GET",
            "/drives/drive1/root:/folder:/children?$skiptoken=page2",
        )
        .with_status(500)
        .with_body("Internal Server Error")
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let result = fs.list_directory_async(path).await;

    assert!(
        result.is_err(),
        "an error midway through pagination should return Err"
    );
    match result {
        Err(AppError::SharePointError(msg)) => {
            let text = msg.to_string();
            assert!(
                text.contains(
                    &ErrorDetail::key("error-detail-server-operation-failed").to_string()
                ),
                "got: {}",
                msg
            );
            assert!(text.contains("list children"), "got: {}", msg)
        }
        other => panic!("Expected SharePointError, got: {:?}", other),
    }
    _mock_page1.assert_async().await;
    _mock_page2.assert_async().await;
}

// -----------------------------------------------------------------------
// list_directory: after a 401 Unauthorized, the token is refreshed and the retry succeeds
// -----------------------------------------------------------------------

/// The initial token is valid for 1 hour (i.e. `needs_refresh()` is false), so no automatic
/// refresh happens before sending. Only the explicit refresh after receiving a 401 switches to
/// `refreshed_token`.
fn create_test_fs_refreshable(url: &str) -> SharePointFileSystem {
    let auth_service = auth_service_refreshing(
        "initial_token",
        std::time::Duration::from_secs(3600),
        "refreshed_token",
        ServiceType::SharePoint,
    );
    SharePointFileSystem::new(auth_service).with_base_url(url)
}

#[test]
fn test_list_directory_401_with_refresh() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();

    // The request with initial_token → 401
    let _mock_401 = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer initial_token")
        .with_status(401)
        .with_body("Unauthorized")
        .expect(1)
        .create();
    // The request with refreshed_token → 200 (the synchronous wrapper of list_directory retries
    // after the refresh)
    let _mock_200 = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body(r#"{"value":[{"name":"file1.txt","size":100,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}]}"#)
        .expect(1)
        .create();

    let fs = create_test_fs_refreshable(&server.url());
    let items = collect_directory(&fs, path).unwrap();

    // ".." + file1.txt
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].name, "file1.txt");
    _mock_401.assert();
    _mock_200.assert();
}

// -----------------------------------------------------------------------
// delete_items: a non-success response (403) is returned as Err (#2713; it used to be a silent Ok)
// -----------------------------------------------------------------------
#[test]
fn test_delete_items_async_non_success_is_reported() {
    let mut server = Server::new();
    let path = PathBuf::from("testsite|testdrive|folder/file.txt");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _mock_drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _mock_delete = server
        .mock("DELETE", "/drives/drive1/root:/folder/file.txt")
        .with_status(403)
        .with_body("Forbidden")
        .create();

    let fs = create_test_fs(&server.url());
    // delete_items returns an HTTP non-success as Err (if treated as success, the history would
    // record it as "deleted". #2713)
    let res = fs
        .as_writable()
        .unwrap()
        .delete_items(&[path], None, None, None, None);
    assert!(res.is_err(), "HTTP 403 must not be reported as success");
}

/// The `DELETE driveItem` of SharePoint / OneDrive goes to the recycle bin, so permanent deletion
/// is not declared (#862). The UI side looks at this declaration and falls back to an ordinary
/// deletion.
#[test]
fn test_does_not_declare_permanent_delete() {
    let fs = create_test_fs("http://localhost:1");
    assert!(!fs.supports_permanent_delete());
}

// -----------------------------------------------------------------------
// #1102: conflictBehavior is attached only "when it has been decided to overwrite"
//
// The path matching of mockito is an exact match including the query string, so the mock of
// `:/copy` stops matching the moment a query is attached and gives 501. That is, the presence of
// the query can be verified directly.
// -----------------------------------------------------------------------

/// The mock for site / drive resolution (`expect_at_least(1)`). The copy family resolves twice,
/// for src and dest, but the second time hits the cache inside the provider.
fn register_drive_mocks(server: &mut Server) -> (mockito::Mock, mockito::Mock) {
    let site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .expect_at_least(1)
        .create();
    let drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .expect_at_least(1)
        .create();
    (site, drives)
}

/// A duplicate has its unique name already resolved, i.e. it does not conflict, so
/// `conflictBehavior` is not attached. If attached, Graph always rejects the duplication of a
/// folder with `overwrite is not supported for folders.`.
#[test]
fn test_duplicate_item_omits_conflict_behavior() {
    let mut server = Server::new();
    let src = Path::new("testsite|testdrive|folder/sub");

    let (_site, _drives) = register_drive_mocks(&mut server);
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder")
        .with_status(200)
        .with_body(r#"{"id": "folder_id"}"#)
        .create();
    let mock_copy = server
        .mock("POST", "/drives/drive1/root:/folder/sub:/copy")
        .match_body(mockito::Matcher::Json(serde_json::json!({
            "parentReference": { "driveId": "drive1", "id": "folder_id" },
            "name": "sub~1"
        })))
        .with_status(202)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let res = fs.as_writable().unwrap().duplicate_item(
        src,
        Path::new("testsite|testdrive|folder"),
        "sub~1",
        None,
        None,
    );

    assert!(res.1.is_ok(), "duplicate failed: {:?}", res);
    mock_copy.assert();
}

/// #2066: A Graph duplication **does not look at** the cancel flag. Even if the flag is set, it
/// follows the monitor URL to completion and returns `Ok`.
///
/// A Graph copy is carried out on the server side, and all that can be cut off from here after
/// the 202 is the monitoring. If `OperationCancelled` were returned because of the flag, the copy
/// that is progressing on the server would be recorded as "canceled", and the destination that
/// shows up late would not be listed in the results of `DuplicateJob` and could not be undone
/// (review P2 of PR#2067). An implementation that passes the flag to `copy_item_async` makes
/// the GET of the monitor 0 times and gives `Err`, which turns the test red.
///
/// A synchronous `#[test]`. `duplicate_item` uses `block_on_async` internally, so calling it from
/// the runtime of a `#[tokio::test]` stops through nesting (measurement: it did not return even
/// after 10 minutes).
#[test]
fn duplicate_item_ignores_the_cancel_flag_and_waits_for_the_server() {
    use std::sync::atomic::AtomicBool;

    let mut server = Server::new();
    let src = Path::new("testsite|testdrive|folder/sub");
    let monitor_url = format!("{}/monitor", server.url());

    let (_site, _drives) = register_drive_mocks(&mut server);
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder")
        .with_status(200)
        .with_body(r#"{"id": "folder_id"}"#)
        .create();
    let _mock_copy = server
        .mock("POST", "/drives/drive1/root:/folder/sub:/copy")
        .with_status(202)
        .with_header("Location", &monitor_url)
        .create();
    let mock_monitor = server
        .mock("GET", "/monitor")
        .with_status(200)
        .with_body(r#"{"status": "completed", "percentageComplete": 100.0}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let cancel = AtomicBool::new(true);
    let res = fs.as_writable().unwrap().duplicate_item(
        src,
        Path::new("testsite|testdrive|folder"),
        "sub~1",
        None,
        Some(&cancel),
    );

    assert!(
        res.1.is_ok(),
        "even with the flag set, it should wait for completion and return Ok: {res:?}"
    );
    mock_monitor.assert();
}

/// A copy does not attach `conflictBehavior` if there is no item of the same name at the
/// destination.
#[test]
fn test_copy_items_without_conflict_omits_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // There is no item of the same name at the destination (404)
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/sub")
        .with_status(404)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let mock_copy = server
        .mock("POST", "/drives/drive1/root:/folder/sub:/copy")
        .with_status(202)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().copy_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "copy failed: {:?}", res);
    mock_copy.assert();
}

/// `conflictBehavior=replace` is sent only when the same name exists at the destination and the
/// user chose to overwrite.
#[test]
fn test_copy_items_with_overwrite_sends_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // The same name exists at the destination → ConflictResolver returns Overwrite
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/sub")
        .with_status(200)
        .with_body(r#"{"id": "existing", "name": "sub", "size": 0, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let mock_copy = server
        .mock(
            "POST",
            "/drives/drive1/root:/folder/sub:/copy?@microsoft.graph.conflictBehavior=replace",
        )
        .with_status(202)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().copy_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "copy failed: {:?}", res);
    mock_copy.assert();
}

/// "Keep both" (#801) does not leave `conflictBehavior=rename` to Graph, and puts the unique
/// name (`a~1.txt`) resolved on the app side into the `name` of the body.
///
/// If left to Graph, the name that gets attached would change depending on the route (a cross-FS
/// copy creates `a~1.txt` by the rule of `application::unique_name`). In addition,
/// `conflictBehavior` itself is not supported on OneDrive Consumer (#1102), so it cannot be
/// relied on in the first place.
#[test]
fn test_copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/a.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // The same name exists at the destination → ConflictResolver returns KeepBoth
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id": "existing", "name": "a.txt", "size": 2, "file": {}, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#,
        )
        .create();
    // For the comparison material, the copy source is also fetched just once (#801)
    let _mock_source = server
        .mock("GET", "/drives/drive1/root:/folder/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id": "source", "name": "a.txt", "size": 9, "file": {}, "lastModifiedDateTime": "2026-02-01T00:00:00Z"}"#,
        )
        .create();
    // The destination folder is enumerated just once to decide a free name
    let _mock_children = server
        .mock("GET", "/drives/drive1/root:/folder2:/children")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "existing", "name": "a.txt", "size": 2, "file": {}, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}]}"#)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    // `conflictBehavior` is not attached (nothing is overwritten, so the Graph default `fail` is
    // fine)
    let mock_copy = server
        .mock("POST", "/drives/drive1/root:/folder/a.txt:/copy")
        .match_body(mockito::Matcher::PartialJson(serde_json::json!({
            "name": "a~1.txt"
        })))
        .with_status(202)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().copy_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "copy failed: {:?}", res);
    mock_copy.assert();
    assert!(
        !conflict.overwrote(),
        "the existing item was kept, so no overwrite record is raised (it is not excluded from Undo)"
    );
}

/// The same goes for "Keep both" on a move. A Graph move is a PATCH of the item, so if `name` is
/// put in the same body as `parentReference`, the move and the rename finish in one round trip.
#[test]
fn test_move_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/a.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id": "existing", "name": "a.txt", "size": 2, "file": {}, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#,
        )
        .create();
    let _mock_source = server
        .mock("GET", "/drives/drive1/root:/folder/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id": "source", "name": "a.txt", "size": 9, "file": {}, "lastModifiedDateTime": "2026-02-01T00:00:00Z"}"#,
        )
        .create();
    let _mock_children = server
        .mock("GET", "/drives/drive1/root:/folder2:/children")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "existing", "name": "a.txt", "size": 2, "file": {}, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}]}"#)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let mock_move = server
        .mock("PATCH", "/drives/drive1/root:/folder/a.txt")
        .match_body(mockito::Matcher::PartialJson(serde_json::json!({
            "name": "a~1.txt"
        })))
        .with_status(200)
        .with_body(r#"{"id": "moved"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::KeepBoth);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().move_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "move failed: {:?}", res);
    mock_move.assert();
}

/// The destination name of a flatten copy / flatten move (#1479) **goes with the same spelling
/// both to the place where the conflict is looked up and to `name`**.
///
/// If the lookup were left at the source's name, we would be asking about the existence of an
/// item other than the one to be placed, and would overlook a same-named item already at the
/// destination. Conversely, if it is forgotten to put into `name`, the check goes with the
/// folded name but the item is actually placed under the source's name, so files of the same
/// name from different folders collide at a single destination — the very thing this feature is
/// supposed to prevent happens. **That the two spellings agree** is the subject here.
///
/// `2024_a.txt` is not at the destination (404), so conflict resolution never runs, i.e. the
/// spelling that goes into `name` is not the alias of "Keep both" but the given destination name
/// itself.
#[test]
fn test_copy_items_probes_and_places_under_the_given_dest_name() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/a.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // **Look up by the folded name**. An implementation that looks up by the source's name
    // (`a.txt`) would make this mock 0 calls.
    let probe = server
        .mock("GET", "/drives/drive1/root:/folder2/2024_a.txt")
        .with_status(404)
        .expect(1)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let mock_copy = server
        .mock("POST", "/drives/drive1/root:/folder/a.txt:/copy")
        .match_body(mockito::Matcher::PartialJson(serde_json::json!({
            "name": "2024_a.txt"
        })))
        .with_status(202)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let res = fs.as_writable().unwrap().copy_items(
        &[src],
        None,
        Some(&[Some("2024_a.txt".to_string())]),
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "copy failed: {:?}", res);
    probe.assert();
    mock_copy.assert();
}

/// The same goes for move (#1479). **Fixing only the copy and forgetting the move** is the most
/// common way of getting a pair of verbs wrong.
#[test]
fn test_move_items_probes_and_places_under_the_given_dest_name() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/a.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    let probe = server
        .mock("GET", "/drives/drive1/root:/folder2/2024_a.txt")
        .with_status(404)
        .expect(1)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let mock_move = server
        .mock("PATCH", "/drives/drive1/root:/folder/a.txt")
        .match_body(mockito::Matcher::PartialJson(serde_json::json!({
            "name": "2024_a.txt"
        })))
        .with_status(200)
        .with_body(r#"{"id": "moved"}"#)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let res = fs.as_writable().unwrap().move_items(
        &[src],
        None,
        Some(&[Some("2024_a.txt".to_string())]),
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "move failed: {:?}", res);
    probe.assert();
    mock_move.assert();
}

/// If the item of the same name at the destination is a **folder**, `replace` cannot be used even
/// when overwriting is chosen (the Graph `replace` is for files only, and a conflict on a folder
/// is treated as `fail`). Sending it would always fail, so it is turned into an error whose
/// reason is understandable, earlier.
#[test]
fn test_copy_items_folder_conflict_is_overwrite_unsupported() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // The item of the same name at the destination is a folder
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/sub")
        .with_status(200)
        .with_body(r#"{"id": "existing", "name": "sub", "folder": {}, "size": 0, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#)
        .create();
    let no_copy = server
        .mock("POST", mockito::Matcher::Regex(r"/copy".to_string()))
        .with_status(202)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().copy_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    match res {
        Err(AppError::OverwriteUnsupported(name)) => assert_eq!(name, "sub"),
        other => panic!("expected OverwriteUnsupported, got {:?}", other),
    }
    no_copy.assert();
}

// -----------------------------------------------------------------------
// #1102: copy / move of the drive (library) root itself is stopped earlier
//
// When it was let through, the duplicate's destination became `src.parent()`, i.e. a URL that had
// lost its library, and it was misjudged as "cross-drive" and an unrelated error came out.
// -----------------------------------------------------------------------

#[test]
fn test_duplicate_drive_root_is_unsupported() {
    let mut server = Server::new();
    // item_path is empty, i.e. the library root itself
    let src = Path::new("testsite|testdrive|");

    let (_site, _drives) = register_drive_mocks(&mut server);
    let no_copy = server
        .mock("POST", mockito::Matcher::Regex(r"/copy".to_string()))
        .with_status(202)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let res = fs.as_writable().unwrap().duplicate_item(
        src,
        Path::new("testsite|testdrive|"),
        "testdrive~1",
        None,
        None,
    );

    assert!(
        matches!(res.1, Err(AppError::Unsupported)),
        "expected Unsupported, got {:?}",
        res
    );
    no_copy.assert();
}

#[tokio::test]
async fn test_move_drive_root_is_unsupported() {
    let mut server = Server::new_async().await;
    let src = Path::new("testsite|testdrive|");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    let no_patch = server
        .mock("PATCH", mockito::Matcher::Any)
        .with_status(200)
        .expect(0)
        .create_async()
        .await;

    let fs = create_test_fs(&server.url());
    let res = fs.move_item_async(src, dest, None, false).await;

    assert!(
        matches!(res, Err(AppError::Unsupported)),
        "expected Unsupported, got {:?}",
        res
    );
    no_patch.assert_async().await;
}

// -----------------------------------------------------------------------
// #1124: move goes through the same conflictBehavior route as copy
//
// Before the fix, the `ConflictResolution::Overwrite` arm of `move_items` was empty, so the
// choice to overwrite never reached Graph at all and it stayed at the default `fail`, giving
// `nameAlreadyExists`.
//
// As on the copy side, the path matching of mockito is an exact match including the query string,
// so the PATCH mock of `root:/{path}` stops matching the moment a query is attached and gives 501.
// That is, the presence of the query can be verified directly.
// -----------------------------------------------------------------------

/// `conflictBehavior` is not attached if there is no item of the same name at the destination
/// (left to the Graph default `fail`).
#[test]
fn test_move_items_without_conflict_omits_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // There is no item of the same name at the destination (404)
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/sub")
        .with_status(404)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let mock_move = server
        .mock("PATCH", "/drives/drive1/root:/folder/sub")
        .with_status(200)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().move_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "move failed: {:?}", res);
    mock_move.assert();
}

/// `conflictBehavior=replace` is sent only when the same name exists at the destination and the
/// user chose to overwrite. On a real SharePoint / OneDrive for Business, it has been confirmed
/// by an A/B test that the move succeeds when this is attached and gives `nameAlreadyExists`
/// when it is not (#1124).
#[test]
fn test_move_items_with_overwrite_sends_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // A file of the same name exists at the destination → ConflictResolver returns Overwrite
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/sub")
        .with_status(200)
        .with_body(r#"{"id": "existing", "name": "sub", "size": 0, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#)
        .create();
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let mock_move = server
        .mock(
            "PATCH",
            "/drives/drive1/root:/folder/sub?@microsoft.graph.conflictBehavior=replace",
        )
        .with_status(200)
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().move_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    assert!(res.is_ok(), "move failed: {:?}", res);
    mock_move.assert();
}

/// If the item of the same name at the destination is a **folder**, `replace` cannot be used even
/// when overwriting is chosen, so it is stopped with `OverwriteUnsupported` before the PATCH is
/// sent (the same determination as copy).
#[test]
fn test_move_items_folder_conflict_is_overwrite_unsupported() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // The item of the same name at the destination is a folder
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/sub")
        .with_status(200)
        .with_body(r#"{"id": "existing", "name": "sub", "folder": {}, "size": 0, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#)
        .create();
    // The destination id is also made resolvable. Only when the state is such that, with the
    // guard removed, it would reach the PATCH does `no_patch` become evidence that it "stopped
    // before sending" (without it, the test would merely fail at the earlier dest resolution and
    // could not detect the difference in route).
    let _mock_dest_id = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create();
    let no_patch = server
        .mock("PATCH", mockito::Matcher::Any)
        .with_status(200)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let ui =
        crate::tests::mocks::FixedChoiceDelegate(crate::domain::job_ui::OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let res = fs.as_writable().unwrap().move_items(
        &[src],
        None,
        None,
        dest,
        None,
        &mut conflict,
        None,
        None,
    );

    match res {
        Err(AppError::OverwriteUnsupported(name)) => assert_eq!(name, "sub"),
        other => panic!("expected OverwriteUnsupported, got {:?}", other),
    }
    no_patch.assert();
}

// ─── Server-side search (#1301) ───────────────────────────────────────────

/// **The search response of SharePoint does not return `parentReference.path`** (measured
/// 2026-08-08. Even when explicitly requested with `$select`, only `driveType` / `driveId` / `id`
/// / `siteId` are included). In that case `/items/{id}` is fetched once from `parentReference.id`
/// to obtain the parent's item_path.
///
/// If this does not work, a SharePoint search **gives 0 items without raising an error** (that is
/// actually what happened). It also checks that the resolution is finished with a single round
/// trip (even with 2 hits for the same parent, `/items/{id}` is fetched once).
#[test]
fn search_resolves_parent_paths_by_id_and_caches_them() {
    let mut server = Server::new();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    // The search response has no path and returns only the parent id (the same form as the real
    // service).
    let _search = server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/drives/drive1/root/search".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"value": [
                 {"id": "1", "name": "a.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"driveId": "drive1", "id": "PARENT"}},
                 {"id": "2", "name": "b.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"driveId": "drive1", "id": "PARENT"}}
               ]}"#,
        )
        .create();
    // The parent is resolved only once (the 2 hits have the same parent, so the cache works).
    let parent = server
        .mock("GET", "/drives/drive1/items/PARENT")
        .with_status(200)
        .with_body(
            r#"{"id": "PARENT", "name": "Sub", "size": 0,
                "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                "parentReference": {"path": "/drives/drive1/root:/Work"}}"#,
        )
        .expect(1)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.search(
        Path::new("testsite|testdrive|"),
        &crate::domain::virtual_path::SearchQuery::new("a"),
        &mut sink,
        None,
    )
    .expect("the search should succeed");

    parent.assert();
    let paths: Vec<String> = sink
        .items
        .iter()
        .map(|i| i.path.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        paths,
        vec![
            "https://testsite/testdrive/Work/Sub/a.txt".to_string(),
            "https://testsite/testdrive/Work/Sub/b.txt".to_string(),
        ],
        "the result path should be built with the item_path resolved from the parent id"
    );
}

/// **The "Location" column also appears for the results of a server-side search** (#1301 ×
/// #1303).
///
/// Following the contract that the enumerating side decides the location
/// (`FileItem::relative_dir`), the search implementation puts in the path relative to the origin.
/// If this is missing, the column that appeared with the traversal becomes blank the moment it
/// switches to the server-side search — and since it raises no error, it is hard to notice.
///
/// Three cases are lined up: directly under the origin (`None`), one level down, and outside the
/// origin. With only one, an implementation that "always shows the parent's name" would also
/// turn green.
#[test]
fn search_results_carry_their_location_relative_to_the_base() {
    let mut server = Server::new();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _search = server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/drives/drive1/root:/Work:/search".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"value": [
                 {"id": "1", "name": "direct.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"path": "/drives/drive1/root:/Work"}},
                 {"id": "2", "name": "nested.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"path": "/drives/drive1/root:/Work/2024/Q1"}},
                 {"id": "3", "name": "outside.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"path": "/drives/drive1/root:/Workshop"}}
               ]}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.search(
        Path::new("testsite|testdrive|Work"),
        &crate::domain::virtual_path::SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .expect("the search should succeed");

    let rows: Vec<(String, Option<String>)> = sink
        .items
        .iter()
        .map(|i| {
            (
                i.name.clone(),
                i.relative_dir.as_ref().map(|r| r.display().to_string()),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            // Directly under the origin is blank.
            ("direct.txt".to_string(), None),
            // Two levels down from the origin. The separator is the cloud's `/`.
            ("nested.txt".to_string(), Some("2024/Q1".to_string())),
            // `Work` is a prefix of `Workshop`. Cutting without looking at the boundary would give
            // `shop`.
            ("outside.txt".to_string(), Some("Workshop".to_string())),
        ]
    );
}

/// **The location is made relative even if the letter case of the origin and the response
/// differ** (pointed out in the review of #1301).
///
/// The origin comes from address input or a saved path, and the location from the service's
/// canonical spelling, so even for the same folder the letter case can differ. SharePoint's
/// `name_equivalence()` is `IgnoreCase`, so it must be treated as the same place.
///
/// If compared case-sensitively, `/Work/Sub` against an origin of `work` would be judged to be
/// "outside the origin", and the location would be `Work/Sub` instead of `Sub`, and for directly
/// underneath `Work` instead of blank. **The display uses the response side's spelling** (`Sub`),
/// and the key folded for comparison must not be shown.
#[test]
fn search_locations_ignore_case_differences_between_base_and_response() {
    let mut server = Server::new();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _search = server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/drives/drive1/root:/work:/search".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"value": [
                 {"id": "1", "name": "direct.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"path": "/drives/drive1/root:/Work"}},
                 {"id": "2", "name": "nested.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"path": "/drives/drive1/root:/Work/Sub"}}
               ]}"#,
        )
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    // The origin is lowercase. The response has the canonical `Work`.
    fs.search(
        Path::new("testsite|testdrive|work"),
        &crate::domain::virtual_path::SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .expect("the search should succeed");

    let rows: Vec<(String, Option<String>)> = sink
        .items
        .iter()
        .map(|i| {
            (
                i.name.clone(),
                i.relative_dir.as_ref().map(|r| r.display().to_string()),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("direct.txt".to_string(), None),
            ("nested.txt".to_string(), Some("Sub".to_string())),
        ]
    );
}

/// **No matter which page the 401 arrives on, it refreshes and continues** (pointed out in the
/// review of #1301).
///
/// A guard "retry only when not a single item has been streamed yet" was once introduced, but it
/// was excessive. The retry redoes **only the page that `next_link` points at**, so pages that
/// were already streamed are not fetched again and there are no duplicates. With the guard, the
/// search would fail without a refresh at the moment the token expires in the middle of a long
/// search.
///
/// **The pages are told apart by token** (if a 401 and a 200 were stacked on the same URL, which
/// one is used would depend on the internal order of mockito). The second page returns 200 only
/// with the token after the refresh, so the fact that both results are present is itself evidence
/// that "the refresh took effect".
#[test]
fn search_refreshes_and_continues_when_a_later_page_is_unauthorized() {
    let mut server = Server::new();
    let base = server.url();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    // The first page passes with the initial token and returns a link to the next page.
    let _page1 = server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/drives/drive1/root/search".to_string()),
        )
        .match_header("authorization", "Bearer initial_token")
        .with_status(200)
        .with_body(format!(
            r#"{{"value": [
                 {{"id": "1", "name": "a.txt", "size": 1,
                   "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                   "parentReference": {{"path": "/drives/drive1/root:/Work"}}}}
               ], "@odata.nextLink": "{base}/page2"}}"#
        ))
        .create();
    // The second page gives 401 with the initial token. If cut off here, only a.txt comes out.
    let _page2_stale = server
        .mock("GET", "/page2")
        .match_header("authorization", "Bearer initial_token")
        .with_status(401)
        .with_body(r#"{"error": {"code": "InvalidAuthenticationToken"}}"#)
        .create();
    // It passes with the token after the refresh.
    let page2_fresh = server
        .mock("GET", "/page2")
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body(
            r#"{"value": [
                 {"id": "2", "name": "b.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"path": "/drives/drive1/root:/Work"}}
               ]}"#,
        )
        .expect(1)
        .create();

    let auth = auth_service_refreshing(
        "initial_token",
        std::time::Duration::from_secs(3600),
        "refreshed_token",
        ServiceType::SharePoint,
    );
    let fs = SharePointFileSystem::new(auth).with_base_url(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.search(
        Path::new("testsite|testdrive|"),
        &crate::domain::virtual_path::SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .expect("a 401 on the second page should refresh and continue");

    page2_fresh.assert();
    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["a.txt", "b.txt"],
        "it should not duplicate the first page and should fetch the second page to the end"
    );
}

/// **A transient failure of parent resolution is not turned into a "missing result"** (pointed
/// out in the review of #1301).
///
/// On SharePoint this GET is needed for every hit, so if even token expiry, a communication
/// failure and 429/5xx were folded into "only this item has an unknown location", **an
/// authentication or API failure would turn into 0 items / partial results treated as success**.
/// Only a 404 (a parent that is truly gone) is skipped, and everything else is raised as `Err`.
///
/// The counterpart is [`search_drops_only_the_items_whose_parent_cannot_be_resolved`] below (a
/// 404 is dropped and the search continues). Unless both are lined up, one of them turns green
/// whichever way it leans, "all Err" or "all skip".
#[test]
fn search_surfaces_transient_parent_resolution_failures() {
    for status in [401, 429, 503] {
        let mut server = Server::new();
        let _site = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let _drives = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        let _search = server
            .mock(
                "GET",
                mockito::Matcher::Regex(r"^/drives/drive1/root/search".to_string()),
            )
            .with_status(200)
            .with_body(
                r#"{"value": [
                     {"id": "1", "name": "a.txt", "size": 1,
                      "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                      "parentReference": {"driveId": "drive1", "id": "PARENT"}}
                   ]}"#,
            )
            .create();
        let _parent = server
            .mock("GET", "/drives/drive1/items/PARENT")
            .with_status(status)
            .with_body(r#"{"error": {"code": "transient"}}"#)
            .create();

        let fs = create_test_fs(&server.url());
        let mut sink = crate::domain::file_system::VecSink::default();
        let result = fs.search(
            Path::new("testsite|testdrive|"),
            &crate::domain::virtual_path::SearchQuery::new("a"),
            &mut sink,
            None,
        );

        assert!(
            result.is_err(),
            "HTTP {status} should be raised as a failure (not turned into a 0-item success)"
        );
        assert!(
            sink.items.is_empty(),
            "HTTP {status}: no partial results should be produced on a failure"
        );
    }
}

/// Only the items whose parent cannot be resolved are dropped, and the search as a whole
/// continues.
#[test]
fn search_drops_only_the_items_whose_parent_cannot_be_resolved() {
    let mut server = Server::new();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _search = server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/drives/drive1/root/search".to_string()),
        )
        .with_status(200)
        .with_body(
            r#"{"value": [
                 {"id": "1", "name": "gone.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"driveId": "drive1", "id": "MISSING"}},
                 {"id": "2", "name": "ok.txt", "size": 1,
                  "lastModifiedDateTime": "2026-01-02T03:04:05Z",
                  "parentReference": {"path": "/drives/drive1/root:/Work"}}
               ]}"#,
        )
        .create();
    let _missing = server
        .mock("GET", "/drives/drive1/items/MISSING")
        .with_status(404)
        .with_body(r#"{"error": {"code": "itemNotFound"}}"#)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.search(
        Path::new("testsite|testdrive|"),
        &crate::domain::virtual_path::SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .expect("the search itself should succeed even if there are unresolvable items");

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["ok.txt"]);
}

/// The item path at the FS boundary is **the `/`-joined notation** (#1794).
///
/// On the domain side "the list of segments is the source of truth", but Graph's API path
/// (`/drives/{id}/root:/{item_path}:`) has no slot that accepts a list of segments, only
/// `/`-separated text. So the pair at the boundary (`join_sharepoint_item_path` /
/// `split_sharepoint_item_path`) flattens it only here — **that this is the only place it is
/// flattened** is pinned with the 2 actual consumers.
///
/// `parse_drive_path` builds the value passed to Graph, and `build_result_path` builds the path
/// of a child from a Graph response. Unless the two return to the same URL, a listed item points
/// at a different place from its parent.
#[test]
fn the_fs_boundary_joins_item_segments_with_slashes_and_round_trips() {
    let stored = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/Q1.xlsx";

    let (site_url, library, item_path) = sharing::parse_drive_path(Path::new(stored));
    assert_eq!(site_url, "contoso.sharepoint.com/sites/Team");
    assert_eq!(library, "Shared Documents");
    assert_eq!(
        item_path, "Dir/Q1.xlsx",
        "the item_path passed to Graph should be `/`-joined and already decoded"
    );

    // The same construction as `build_result_path` (the same 2 functions are used without
    // building a Ctx).
    assert_eq!(
        VirtualPath::build_sharepoint_url(
            &site_url,
            &library,
            &VirtualPath::split_sharepoint_item_path(&item_path),
        ),
        stored,
        "writing back the value flattened at the boundary should return to the original URL"
    );
}

// -----------------------------------------------------------------------
// list_directory: cancellation (#3474)
// -----------------------------------------------------------------------

/// A cancellation while the 401 is on its way ends the listing there: the token is not refreshed
/// and the listing is not sent again.
#[test]
fn list_directory_cancelled_during_a_401_does_not_refresh_or_retry() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = Server::new();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let refused = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer initial_token")
        .with_status(401)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            b"Unauthorized".to_vec()
        })
        .expect(1)
        .create();
    let retried = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .expect(0)
        .create();

    let fs = create_test_fs_refreshable(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    let result = fs.list_directory(
        Path::new("testsite|testdrive|folder"),
        &mut sink,
        Some(&cancel),
    );

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert_eq!(fs.get_token().unwrap(), "initial_token", "no refresh");
    refused.assert();
    retried.assert();
}

/// A cancellation while a sharing link is resolved: its children are not requested.
#[test]
fn sharing_link_cancelled_while_it_is_resolved_requests_no_children() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = Server::new();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let item = server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/shares/[^/]+/driveItem$".to_string()),
        )
        .with_status(200)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            br#"{"webUrl": "https://contoso.sharepoint.com/sites/s/Shared%20Documents/F"}"#.to_vec()
        })
        .expect(1)
        .create();
    let children = server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/shares/[^/]+/driveItem/children$".to_string()),
        )
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .expect(0)
        .create();

    let fs = create_test_fs(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    let result = fs.list_directory(
        Path::new("https://contoso.sharepoint.com/:f:/s/s/abc"),
        &mut sink,
        Some(&cancel),
    );

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    item.assert();
    children.assert();
}

/// The listing sent again after a 401 stops at a page boundary too.
#[test]
fn list_directory_cancelled_during_the_retry_requests_no_second_page() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = Server::new();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create();
    let _refused = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer initial_token")
        .with_status(401)
        .create();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let page = format!(
        r#"{{"value": [], "@odata.nextLink": "{}/page2"}}"#,
        server.url()
    );
    let retried = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            page.clone().into_bytes()
        })
        .expect(1)
        .create();
    let second = server
        .mock("GET", "/page2")
        .with_status(200)
        .with_body(r#"{"value": []}"#)
        .expect(0)
        .create();

    let fs = create_test_fs_refreshable(&server.url());
    let result = fs.list_directory(
        Path::new("testsite|testdrive|folder"),
        &mut crate::domain::file_system::VecSink::default(),
        Some(&cancel),
    );

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    retried.assert();
    second.assert();
}

// -----------------------------------------------------------------------
// Sharing link: every page, and a 401 (#3482)
// -----------------------------------------------------------------------

const SHARING_LINK: &str = "https://contoso.sharepoint.com/:f:/s/s/abc";

/// The requests of listing [`SHARING_LINK`] and their replies: the shared item and its children in
/// two pages.
fn sharing_link_replies(server: &Server) -> [(mockito::Matcher, String); 3] {
    let file = |name: &str| {
        format!(
            r#"{{"name": "{name}", "size": 1, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}}"#
        )
    };
    [
        (
            mockito::Matcher::Regex(r"^/shares/[^/]+/driveItem$".to_string()),
            r#"{"webUrl": "https://contoso.sharepoint.com/sites/s/Shared%20Documents/F"}"#
                .to_string(),
        ),
        (
            mockito::Matcher::Regex(r"^/shares/[^/]+/driveItem/children$".to_string()),
            format!(
                r#"{{"value": [{}], "@odata.nextLink": "{}/page2"}}"#,
                file("a.txt"),
                server.url()
            ),
        ),
        (
            mockito::Matcher::Exact("/page2".to_string()),
            format!(r#"{{"value": [{}]}}"#, file("b.txt")),
        ),
    ]
}

fn names(items: &[FileItem]) -> Vec<&str> {
    items.iter().map(|item| item.name.as_str()).collect()
}

/// The items after the first page are listed too, and every request carries the access token.
#[test]
fn sharing_link_lists_every_page() {
    let mut server = Server::new();
    let mocks = sharing_link_replies(&server).map(|(path, body)| {
        server
            .mock("GET", path)
            .match_header("authorization", "Bearer initial_token")
            .with_status(200)
            .with_body(body)
            .expect(1)
            .create()
    });

    let fs = create_test_fs_refreshable(&server.url());
    let items = collect_directory(&fs, Path::new(SHARING_LINK)).unwrap();

    assert_eq!(names(&items), ["..", "a.txt", "b.txt"]);
    for mock in mocks {
        mock.assert();
    }
}

/// A cancellation during the first page requests no second.
#[test]
fn sharing_link_cancelled_during_the_first_page_requests_no_second() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = Server::new();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut index = 0;
    let mocks = sharing_link_replies(&server).map(|(path, body)| {
        let pressed = cancel.clone();
        let at = index;
        index += 1;
        server
            .mock("GET", path)
            .with_status(200)
            .with_body_from_request(move |_| {
                if at == 1 {
                    pressed.store(true, Ordering::Relaxed);
                }
                body.clone().into_bytes()
            })
            .expect(usize::from(at <= 1))
            .create()
    });

    let fs = create_test_fs(&server.url());
    let mut sink = crate::domain::file_system::VecSink::default();
    let result = fs.list_directory(Path::new(SHARING_LINK), &mut sink, Some(&cancel));

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(sink.items.is_empty());
    for mock in mocks {
        mock.assert();
    }
}

/// A 401 for the shared item or for either page of its children: the token is refreshed, and the
/// listing is sent again from the start with the new one, so no item is listed twice.
#[test]
fn sharing_link_refused_with_a_401_is_listed_again_with_a_refreshed_token() {
    for refused_at in 0..3 {
        let mut server = Server::new();
        let mut mocks = Vec::new();
        for (index, (path, body)) in sharing_link_replies(&server).into_iter().enumerate() {
            let refused = index == refused_at;
            mocks.push(
                server
                    .mock("GET", path.clone())
                    .match_header("authorization", "Bearer initial_token")
                    .with_status(if refused { 401 } else { 200 })
                    .with_body(if refused { "Unauthorized" } else { &body })
                    .expect(usize::from(index <= refused_at))
                    .create(),
            );
            mocks.push(
                server
                    .mock("GET", path)
                    .match_header("authorization", "Bearer refreshed_token")
                    .with_status(200)
                    .with_body(&body)
                    .expect(1)
                    .create(),
            );
        }

        let fs = create_test_fs_refreshable(&server.url());
        let items = collect_directory(&fs, Path::new(SHARING_LINK))
            .unwrap_or_else(|e| panic!("refused at {refused_at}: {e:?}"));

        assert_eq!(names(&items), ["..", "a.txt", "b.txt"], "{refused_at}");
        for mock in mocks {
            mock.assert();
        }
    }
}

// -----------------------------------------------------------------------
// The URL of a request stays out of the error (#3486)
// -----------------------------------------------------------------------

/// The monitor URL of a copy is requested without the token, so it must not reach the message.
#[tokio::test]
async fn a_failed_copy_monitor_does_not_put_its_url_in_the_error() {
    use crate::infrastructure::http_client::test_servers::{Reply, serve};

    let monitor = serve(Reply::Raw(Vec::new())).await;
    let mut server = Server::new_async().await;
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create_async()
        .await;
    let _drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(200)
        .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
        .create_async()
        .await;
    let _dest = server
        .mock("GET", "/drives/drive1/root:/folder2")
        .with_status(200)
        .with_body(r#"{"id": "folder2_id"}"#)
        .create_async()
        .await;
    let _copy = server
        .mock("POST", mockito::Matcher::Regex(r"/copy".to_string()))
        .with_status(202)
        .with_header("Location", &format!("{monitor}/m?sig=not-a-real-signature"))
        .create_async()
        .await;

    let error = create_test_fs(&server.url())
        .copy_item_async(
            Path::new("testsite|testdrive|folder/file.txt"),
            Path::new("testsite|testdrive|folder2"),
            Some("copied.txt"),
            None,
            None,
            1,
            0,
            false,
        )
        .await
        .unwrap_err();
    let text = error.to_string();
    assert!(!text.contains("not-a-real-signature"), "{text}");
    assert!(!text.contains(&monitor), "{text}");
    assert!(text.contains("connection closed"), "{text}");
}

/// The request for a sharing link carries the link in base64url.
#[test]
fn a_failed_sharing_link_listing_does_not_put_the_link_in_the_error() {
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::serve_blocking;

    let (_rt, base) = serve_blocking(Reply::Raw(Vec::new()));
    let mut sink = crate::domain::file_system::VecSink::default();
    let error = create_test_fs(&base)
        .list_directory(
            Path::new("https://contoso.sharepoint.com/:f:/s/s/abc"),
            &mut sink,
            None,
        )
        .unwrap_err();
    let text = error.to_string();
    assert!(!text.contains("/shares/"), "{text}");
    assert!(!text.contains(&base), "{text}");
    assert!(text.contains("connection closed"), "{text}");
}

// -----------------------------------------------------------------------
// A refusal while the site and the drive are resolved (#3488)
// -----------------------------------------------------------------------

const SITE_AND_DRIVES: [(&str, &str); 2] = [
    ("/sites/testsite", r#"{"id": "site1"}"#),
    (
        "/sites/site1/drives",
        r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#,
    ),
];

const ONE_FILE: &str =
    r#"{"value":[{"name":"a.txt","size":1,"lastModifiedDateTime":"2026-01-01T00:00:00Z"}]}"#;

/// The requests that resolve the library: the one at `refused_at` answers the initial token with a
/// 401, and everything answers the refreshed one. Each is expected exactly as often as one refresh
/// and one retry of the resolution send it.
fn resolution_refused_once(server: &mut Server, refused_at: usize) -> Vec<mockito::Mock> {
    let mut mocks = Vec::new();
    for (index, (path, body)) in SITE_AND_DRIVES.into_iter().enumerate() {
        let refused = index == refused_at;
        mocks.push(
            server
                .mock("GET", path)
                .match_header("authorization", "Bearer initial_token")
                .with_status(if refused { 401 } else { 200 })
                .with_body(if refused { "Unauthorized" } else { body })
                .expect(usize::from(index <= refused_at))
                .create(),
        );
        mocks.push(
            server
                .mock("GET", path)
                .match_header("authorization", "Bearer refreshed_token")
                .with_status(200)
                .with_body(body)
                .expect(1)
                .create(),
        );
    }
    mocks
}

/// The request at `refused_at` answers every token with a 401 and is expected twice: once with the
/// initial token and once with the refreshed one.
fn resolution_always_refused(server: &mut Server, refused_at: usize) -> Vec<mockito::Mock> {
    SITE_AND_DRIVES
        .into_iter()
        .enumerate()
        .map(|(index, (path, body))| {
            let refused = index == refused_at;
            server
                .mock("GET", path)
                .with_status(if refused { 401 } else { 200 })
                .with_body(if refused { "Unauthorized" } else { body })
                .expect(if index <= refused_at { 2 } else { 0 })
                .create()
        })
        .collect()
}

/// A request of the operation itself, sent once and with the refreshed token.
fn sent_once_refreshed(server: &mut Server, method: &str, path: &str, body: &str) -> mockito::Mock {
    server
        .mock(method, path)
        .match_header("authorization", "Bearer refreshed_token")
        .with_status(200)
        .with_body(body)
        .expect(1)
        .create()
}

fn search_txt(fs: &SharePointFileSystem) -> Result<Vec<FileItem>, AppError> {
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.search(
        Path::new("testsite|testdrive|"),
        &crate::domain::virtual_path::SearchQuery::new("txt"),
        &mut sink,
        None,
    )?;
    Ok(sink.items)
}

#[test]
fn listing_refreshes_after_a_401_while_the_library_is_resolved() {
    for refused_at in 0..2 {
        let mut server = Server::new();
        let mut mocks = resolution_refused_once(&mut server, refused_at);
        mocks.push(sent_once_refreshed(
            &mut server,
            "GET",
            "/drives/drive1/root:/folder:/children",
            ONE_FILE,
        ));

        let fs = create_test_fs_refreshable(&server.url());
        let items = collect_directory(&fs, Path::new("testsite|testdrive|folder"))
            .unwrap_or_else(|e| panic!("refused at {refused_at}: {e:?}"));

        assert_eq!(names(&items), ["..", "a.txt"], "{refused_at}");
        for mock in mocks {
            mock.assert();
        }
    }
}

#[test]
fn search_refreshes_after_a_401_while_the_library_is_resolved() {
    for refused_at in 0..2 {
        let mut server = Server::new();
        let mut mocks = resolution_refused_once(&mut server, refused_at);
        mocks.push(
            server
                .mock(
                    "GET",
                    mockito::Matcher::Regex(r"^/drives/drive1/root/search".to_string()),
                )
                .match_header("authorization", "Bearer refreshed_token")
                .with_status(200)
                .with_body(
                    r#"{"value": [{"name": "a.txt", "size": 1,
                        "lastModifiedDateTime": "2026-01-01T00:00:00Z",
                        "parentReference": {"path": "/drives/drive1/root:/Work"}}]}"#,
                )
                .expect(1)
                .create(),
        );

        let items = search_txt(&create_test_fs_refreshable(&server.url()))
            .unwrap_or_else(|e| panic!("refused at {refused_at}: {e:?}"));

        assert_eq!(names(&items), ["a.txt"], "{refused_at}");
        for mock in mocks {
            mock.assert();
        }
    }
}

/// The other operations have no retry of their own: the resolution refreshes and is sent again, and
/// the operation then carries the refreshed token. For a deletion this needs the token to be read
/// after the resolution of each item: one read before the first item is the refused one.
#[test]
fn other_operations_refresh_after_a_401_while_the_library_is_resolved() {
    const FILE: &str = "/drives/drive1/root:/folder/file.txt";
    let path = PathBuf::from("testsite|testdrive|folder/file.txt");
    for refused_at in 0..2 {
        let mut server = Server::new();
        let mut mocks = resolution_refused_once(&mut server, refused_at);
        mocks.push(sent_once_refreshed(&mut server, "PATCH", FILE, "{}"));
        create_test_fs_refreshable(&server.url())
            .rename(&path, "renamed.txt", None)
            .unwrap_or_else(|e| panic!("rename, refused at {refused_at}: {e:?}"));
        for mock in mocks {
            mock.assert();
        }

        let mut server = Server::new();
        let mut mocks = resolution_refused_once(&mut server, refused_at);
        mocks.push(
            server
                .mock("GET", FILE)
                .match_query(mockito::Matcher::Any)
                .match_header("authorization", "Bearer refreshed_token")
                .with_status(200)
                .with_body(r#"{"id": "item1", "name": "file.txt"}"#)
                .expect(1)
                .create(),
        );
        mocks.push(sent_once_refreshed(&mut server, "DELETE", FILE, ""));
        create_test_fs_refreshable(&server.url())
            .delete_items_partial(std::slice::from_ref(&path), None, None, None, None)
            .1
            .unwrap_or_else(|e| panic!("delete, refused at {refused_at}: {e:?}"));
        for mock in mocks {
            mock.assert();
        }
    }
}

/// The restore of a deletion reads its token after the resolution of each item too.
#[test]
fn restore_refreshes_after_a_401_while_the_library_is_resolved() {
    let mut server = Server::new();
    let mut mocks = resolution_refused_once(&mut server, 0);
    // The item is already back at its place, so nothing else is requested.
    mocks.push(
        server
            .mock("GET", "/drives/drive1/root:/folder/file.txt")
            .match_query(mockito::Matcher::Any)
            .match_header("authorization", "Bearer refreshed_token")
            .with_status(200)
            .with_body(r#"{"id": "item1"}"#)
            .expect(1)
            .create(),
    );

    let (outcome, result) = create_test_fs_refreshable(&server.url()).restore_trashed(
        &[crate::domain::file_system::TrashedItem {
            src: PathBuf::from("testsite|testdrive|folder/file.txt"),
            trash: PathBuf::from("item1|parent1|folder/file.txt"),
        }],
        None,
        None,
        None,
    );

    result.unwrap();
    assert_eq!(outcome.restored.len(), 1);
    for mock in mocks {
        mock.assert();
    }
}

/// A second 401 stops the restore: the items after it would each refresh the token for nothing.
#[test]
fn a_second_401_while_the_library_is_resolved_stops_the_restore() {
    let mut server = Server::new();
    // Twice for the first item, never for the second.
    let mocks = resolution_always_refused(&mut server, 0);
    let item = |name: &str| crate::domain::file_system::TrashedItem {
        src: PathBuf::from(format!("testsite|testdrive|folder/{name}")),
        trash: PathBuf::from(format!("{name}|parent1|folder/{name}")),
    };

    let (outcome, result) = create_test_fs_refreshable(&server.url()).restore_trashed(
        &[item("a.txt"), item("b.txt")],
        None,
        None,
        None,
    );

    assert!(matches!(result, Err(AppError::Unauthorized)), "{result:?}");
    assert!(outcome.restored.is_empty() && outcome.gone.is_empty());
    for mock in mocks {
        mock.assert();
    }
}

/// A second 401 ends the operation as [`AppError::Unauthorized`]: no third attempt, and the
/// operation itself is not sent (the server has no reply for it).
#[test]
fn a_second_401_while_the_library_is_resolved_is_not_retried() {
    type Operation = fn(&SharePointFileSystem) -> Result<(), AppError>;
    let operations: [(&str, Operation); 4] = [
        ("list", |fs| {
            collect_directory(fs, Path::new("testsite|testdrive|folder")).map(|_| ())
        }),
        ("search", |fs| search_txt(fs).map(|_| ())),
        ("get", |fs| {
            fs.get_item(Path::new("testsite|testdrive|folder"))
                .map(|_| ())
        }),
        ("rename", |fs| {
            fs.rename(Path::new("testsite|testdrive|folder"), "renamed", None)
        }),
    ];
    for (name, run) in operations {
        for refused_at in 0..2 {
            let mut server = Server::new();
            let mocks = resolution_always_refused(&mut server, refused_at);

            let result = run(&create_test_fs_refreshable(&server.url()));

            assert!(
                matches!(result, Err(AppError::Unauthorized)),
                "{name}, refused at {refused_at}: {result:?}"
            );
            for mock in mocks {
                mock.assert();
            }
        }
    }
}

/// Any other refusal shows the server's reply and does not refresh.
#[test]
fn a_403_for_the_drives_shows_the_reply_of_the_server() {
    let mut server = Server::new();
    let _site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .create();
    let drives = server
        .mock("GET", "/sites/site1/drives")
        .with_status(403)
        .with_body(r#"{"error": {"code": "accessDenied"}}"#)
        .expect(1)
        .create();

    let fs = create_test_fs_refreshable(&server.url());
    let error = collect_directory(&fs, Path::new("testsite|testdrive|folder")).unwrap_err();

    assert!(matches!(error, AppError::SharePointError(_)), "{error:?}");
    assert!(error.to_string().contains("accessDenied"), "{error}");
    assert_eq!(fs.get_token().unwrap(), "initial_token", "no refresh");
    drives.assert();
}

/// An `AuthService` whose sign-ins hand out `tokens` in order, none of which can be renewed. The
/// first one is signed in.
fn auth_service_signing_in_as(
    tokens: &'static [&'static str],
) -> std::sync::Arc<crate::application::auth_service::AuthService> {
    use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, RefreshError};
    use crate::tests::mocks::cloud_auth_mock::{StaticTokenProvider, auth_service_with_provider};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct InOrder(&'static [&'static str], AtomicUsize);
    impl AuthTokenProvider for InOrder {
        fn login(&self, config: &AuthConfig, parent: Option<isize>) -> Result<AuthToken, AppError> {
            let token = self.0[self.1.fetch_add(1, Ordering::SeqCst)];
            StaticTokenProvider::new(token).login(config, parent)
        }
        fn refresh(&self, config: &AuthConfig, token: &str) -> Result<AuthToken, RefreshError> {
            StaticTokenProvider::new("unused").refresh(config, token)
        }
    }
    auth_service_with_provider(
        std::sync::Arc::new(InOrder(tokens, AtomicUsize::new(0))),
        ServiceType::SharePoint,
    )
}

/// A new sign-in that lands while the refused request is on its way stays: `force_refresh` is told
/// the token the request carried, not the one held by then (the rule of #3187).
#[test]
fn a_sign_in_during_the_401_of_the_resolution_is_kept() {
    type Operation = fn(&SharePointFileSystem) -> Result<(), AppError>;
    let operations: [(&str, Operation); 2] = [
        ("list", |fs| {
            collect_directory(fs, Path::new("testsite|testdrive|")).map(|_| ())
        }),
        ("get", |fs| {
            fs.get_item(Path::new("testsite|testdrive|")).map(|_| ())
        }),
    ];
    for (name, run) in operations {
        let mut server = Server::new();
        // Neither token can be renewed: a refusal of the held one would drop the session.
        let auth = auth_service_signing_in_as(&["first_token", "second_token"]);
        let signing_in = std::sync::Arc::clone(&auth);
        let refused = server
            .mock("GET", "/sites/testsite")
            .match_header("authorization", "Bearer first_token")
            .with_status(401)
            .with_body_from_request(move |_| {
                signing_in.start_login(None).unwrap();
                b"Unauthorized".to_vec()
            })
            .expect(1)
            .create();
        let _resolved = SITE_AND_DRIVES.map(|(path, body)| {
            server
                .mock("GET", path)
                .match_header("authorization", "Bearer second_token")
                .with_status(200)
                .with_body(body)
                .create()
        });
        let _children = server
            .mock("GET", "/drives/drive1/root/children")
            .with_status(200)
            .with_body(ONE_FILE)
            .create();
        let _item = server
            .mock("GET", "/drives/drive1/root")
            .with_status(200)
            .with_body(
                r#"{"name":"root","size":0,"folder":{},"lastModifiedDateTime":"2026-01-01T00:00:00Z"}"#,
            )
            .create();

        let fs =
            SharePointFileSystem::new(std::sync::Arc::clone(&auth)).with_base_url(&server.url());
        run(&fs).unwrap_or_else(|e| panic!("{name}: {e:?}"));

        assert_eq!(auth.get_access_token().unwrap(), "second_token", "{name}");
        refused.assert();
    }
}

/// A cancellation during the 401 of the resolution ends the listing there.
#[test]
fn listing_cancelled_during_a_401_of_the_resolution_does_not_refresh() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = Server::new();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let pressed = cancel.clone();
    let site = server
        .mock("GET", "/sites/testsite")
        .with_status(401)
        .with_body_from_request(move |_| {
            pressed.store(true, Ordering::Relaxed);
            b"Unauthorized".to_vec()
        })
        .expect(1)
        .create();

    let fs = create_test_fs_refreshable(&server.url());
    let result = fs.list_directory(
        Path::new("testsite|testdrive|folder"),
        &mut crate::domain::file_system::VecSink::default(),
        Some(&cancel),
    );

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert_eq!(fs.get_token().unwrap(), "initial_token", "no refresh");
    site.assert();
}

/// A cancellation during a request of a search ends it there, whatever the reply: no refresh after a
/// 401 of the resolution, and no result handed on, of the first attempt or of the retry.
#[test]
fn search_cancelled_during_a_request_neither_refreshes_nor_hands_results_on() {
    use std::sync::atomic::{AtomicBool, Ordering};

    const HITS: &str = r#"{"value": [{"name": "a.txt", "size": 1,
        "lastModifiedDateTime": "2026-01-01T00:00:00Z",
        "parentReference": {"path": "/drives/drive1/root:/Work"}}]}"#;
    // (the status of the site for the initial token, whether the site is where it is canceled, the
    // token held in the end)
    for (site_status, at_site, token) in [
        (401, true, "initial_token"),
        (200, false, "initial_token"),
        (401, false, "refreshed_token"),
    ] {
        let mut server = Server::new();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let [(site, site_body), (drives, drives_body)] = SITE_AND_DRIVES;
        let pressed = cancel.clone();
        let _site = server
            .mock("GET", site)
            .match_header("authorization", "Bearer initial_token")
            .with_status(site_status)
            .with_body_from_request(move |_| {
                if at_site {
                    pressed.store(true, Ordering::Relaxed);
                }
                site_body.as_bytes().to_vec()
            })
            .create();
        let _site_refreshed = server
            .mock("GET", site)
            .match_header("authorization", "Bearer refreshed_token")
            .with_status(200)
            .with_body(site_body)
            .create();
        let _drives = server
            .mock("GET", drives)
            .with_status(200)
            .with_body(drives_body)
            .create();
        let pressed = cancel.clone();
        let search = server
            .mock(
                "GET",
                mockito::Matcher::Regex(r"^/drives/drive1/root/search".to_string()),
            )
            .with_status(200)
            .with_body_from_request(move |_| {
                pressed.store(true, Ordering::Relaxed);
                HITS.as_bytes().to_vec()
            })
            .expect(usize::from(!at_site))
            .create();

        let fs = create_test_fs_refreshable(&server.url());
        let mut sink = crate::domain::file_system::VecSink::default();
        let result = fs.search(
            Path::new("testsite|testdrive|"),
            &crate::domain::virtual_path::SearchQuery::new("txt"),
            &mut sink,
            Some(&cancel),
        );

        let case = format!("site {site_status}, canceled at the site: {at_site}");
        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "{case}: {result:?}"
        );
        assert!(sink.items.is_empty(), "{case}");
        assert_eq!(fs.get_token().unwrap(), token, "{case}");
        search.assert();
    }
}
