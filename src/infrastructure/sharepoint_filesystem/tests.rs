use super::*;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, TokenStorage};
use mockito::Server;
use std::sync::Arc;

struct DummyProvider;
impl AuthTokenProvider for DummyProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: "dummy_token".to_string(),
            refresh_token: None,
            expires_at: Some(
                std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
            ),
            user_email: None,
            user_display_name: None,
        })
    }
    fn refresh(
        &self,
        _config: &AuthConfig,
        _refresh_token: &str,
    ) -> Result<AuthToken, AppError> {
        Err(AppError::AuthenticationError("Not supported".to_string()))
    }
}

struct DummyStorage;
impl TokenStorage for DummyStorage {
    fn save(&self, _token: &AuthToken) -> Result<(), AppError> {
        Ok(())
    }
    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        Ok(None)
    }
    fn clear(&self) -> Result<(), AppError> {
        Ok(())
    }
}

fn create_test_fs(url: &str) -> SharePointFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: crate::domain::auth::ServiceType::SharePoint,
        },
    ));
    auth_service.start_login(None).unwrap();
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
            mockito::Matcher::Regex(
                r"^/drives/drive1/root:/folder/file\.txt:/copy".to_string(),
            ),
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
    fs.copy_item_async(src, dest, Some("copied.txt"), None, None, 1, 0)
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
            mockito::Matcher::Regex(
                r"^/drives/drive1/root:/folder/file\.txt:/copy".to_string(),
            ),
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

    fs.copy_item_async(src, dest, Some("copied.txt"), Some(&cb), None, 1, 0)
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
    fs.move_item_async(src, dest).await.unwrap();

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

    fs.move_items(&[src1, src2], dest, None, Some(&cb), None)
        .unwrap();

    // Fix B により各ファイルの開始時(0%)と完了時の2回ずつ、合計4回呼ばれる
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
    let result = fs.move_items(&[src1, src2], dest, None, None, Some(&cancel));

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
        Err(AppError::SharePointError(msg)) => assert!(msg.contains("Internal Server Error")),
        _ => panic!("Expected SharePointError"),
    }
}

// -----------------------------------------------------------------------
// 未認証状態で list_directory を呼ぶと AuthenticationError が返る
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_unauthenticated() {
    // start_login を呼ばずに作成した FS はトークンを持たない
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        crate::domain::auth::AuthConfig {
            client_id: "dummy".to_string(),
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: crate::domain::auth::ServiceType::SharePoint,
        },
    ));
    // start_login を意図的に呼ばない
    let fs = SharePointFileSystem::new(auth_service).with_base_url("http://localhost:1");

    let res = fs.list_directory(Path::new("testsite|testdrive|folder"));
    assert!(res.is_err());
    assert!(
        matches!(res.unwrap_err(), AppError::AuthenticationError(_)),
        "unauthenticated list_directory should return AuthenticationError"
    );
}

// -----------------------------------------------------------------------
// list_directory: Graph API が 500 を返すとき SharePointError が返る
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
    let res = fs.list_directory(path);

    assert!(res.is_err());
    match res {
        Err(AppError::SharePointError(msg)) => {
            assert!(msg.contains("Graph API error"), "got: {}", msg)
        }
        _ => panic!("Expected SharePointError"),
    }
}

// -----------------------------------------------------------------------
// list_directory: Graph API が 401 を返すとき SharePointError が返る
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
    let res = fs.list_directory(path);

    assert!(res.is_err());
    assert!(matches!(res.unwrap_err(), AppError::SharePointError(_)));
}

// -----------------------------------------------------------------------
// rename: 正常系 (PATCH 200)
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
// rename: エラー系 (PATCH 500)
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
            assert!(msg.contains("Failed to rename"), "got: {}", msg)
        }
        _ => panic!("Expected SharePointError"),
    }
}

// -----------------------------------------------------------------------
// delete_items: 正常系 (DELETE 204)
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
    let _mock_delete = server
        .mock("DELETE", "/drives/drive1/root:/folder/file.txt")
        .with_status(204)
        .create();

    let fs = create_test_fs(&server.url());
    let res = fs
        .as_writable()
        .unwrap()
        .delete_items(&[path], None, None, None);

    assert!(res.is_ok());
    _mock_delete.assert();
}

// -----------------------------------------------------------------------
// delete_items: 非成功レスポンス (403) はサイレントに無視され Ok が返る
// -----------------------------------------------------------------------
#[test]
fn test_delete_items_async_non_success_is_silent() {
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
    // delete_items は HTTP 非成功をログに記録するだけで Ok を返す（現在の仕様）
    let res = fs
        .as_writable()
        .unwrap()
        .delete_items(&[path], None, None, None);

    assert!(
        res.is_ok(),
        "delete_items should silently swallow HTTP errors and return Ok"
    );
}
