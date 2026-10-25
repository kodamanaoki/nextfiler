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
    let res = collect_directory(&fs, path);

    assert!(res.is_err());
    match res {
        Err(AppError::SharePointError(msg)) => {
            assert!(msg.contains("Graph API error"), "got: {}", msg)
        }
        _ => panic!("Expected SharePointError"),
    }
}

// -----------------------------------------------------------------------
// list_directory: Graph API が 401 を返すとき、リフレッシュトークンがなければ
// force_refresh() が AuthenticationError を返す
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

    // list_directory_async が Unauthorized を返す
    // → 同期ラッパーが force_refresh() を試みる
    // → DummyProvider はリフレッシュトークンなしなので AuthenticationError
    assert!(res.is_err());
    assert!(
        matches!(res.unwrap_err(), AppError::AuthenticationError(_)),
        "401 + no refresh token should yield AuthenticationError"
    );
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
    // 鍵を取りに GET する（#2750）。sharepointIds が無いので recycleBin は引かない。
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
// recycleBin（beta）での Z（#2750）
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

/// SharePoint の削除も recycleBin の差分から鍵を作る（content_root は `/drives/drive1`）。
/// 落ちる条件: 業務用 OneDrive だけが鍵を作る実装、鍵の item_path が `site|drive|path` のまま
/// の実装（復元で元の場所を引けない）。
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
    // 元の親の場所は drive の webUrl と item_path（folder/file.txt）から組む。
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

/// SharePoint の復元は beta の restore を bin の id で呼ぶ（`items/{id}/restore` は 400）。
/// 落ちる条件: 従来の `items/{id}/restore` を呼ぶ実装、親の照合を `/drives/drive1` で引かない実装。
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
// list_directory: @odata.nextLink による2ページ分のページネーション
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

    // ".." (親) + 4ファイル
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
// list_directory: キャッシュヒット時に drive_id 解決 API を再呼び出しない
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_cache_hit() {
    let mut server = Server::new();
    let path = Path::new("testsite|testdrive|folder");

    let _mock_site = server
        .mock("GET", "/sites/testsite")
        .with_status(200)
        .with_body(r#"{"id": "site1"}"#)
        .expect(1) // 2回目はキャッシュを使うので呼ばれない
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
        .expect(2) // 2回の list_directory 呼び出し分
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
// list_directory: API が空リストを返したとき正常終了する
// -----------------------------------------------------------------------
#[test]
fn test_list_directory_empty() {
    let mut server = Server::new();
    // ライブラリルート（item_path = ""）を指定: ".." は追加されない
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

    assert_eq!(items.len(), 0, "空フォルダーは空 Vec を返すべき");
    _mock_children.assert();
}

// -----------------------------------------------------------------------
// list_directory: ページネーション途中でエラーが発生したとき Err が返る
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
        "ページネーション途中エラーは Err を返すべき"
    );
    match result {
        Err(AppError::SharePointError(msg)) => {
            assert!(msg.contains("Graph API error"), "got: {}", msg)
        }
        other => panic!("Expected SharePointError, got: {:?}", other),
    }
    _mock_page1.assert_async().await;
    _mock_page2.assert_async().await;
}

// -----------------------------------------------------------------------
// list_directory: 401 Unauthorized 後にトークンをリフレッシュしてリトライ成功
// -----------------------------------------------------------------------

/// 初期トークンは 1 時間有効（＝`needs_refresh()` は false）なので、送信前の自動リフレッシュ
/// は起きない。401 を受けた後の明示リフレッシュだけが `refreshed_token` に切り替える。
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

    // initial_token での要求 → 401
    let _mock_401 = server
        .mock("GET", "/drives/drive1/root:/folder:/children")
        .match_header("authorization", "Bearer initial_token")
        .with_status(401)
        .with_body("Unauthorized")
        .expect(1)
        .create();
    // refreshed_token での要求 → 200（list_directory の同期ラッパーがリフレッシュ後リトライ）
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
// delete_items: 非成功レスポンス (403) は Err で返る（#2713。以前はサイレントに Ok だった）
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
    // delete_items は HTTP 非成功を Err で返す（成功扱いにすると履歴に「消えた」と載る。#2713）
    let res = fs
        .as_writable()
        .unwrap()
        .delete_items(&[path], None, None, None, None);
    assert!(res.is_err(), "HTTP 403 must not be reported as success");
}

/// SharePoint / OneDrive の `DELETE driveItem` は recycle bin 行きのため、恒久削除は
/// 宣言しない（#862）。UI 側はこの宣言を見て通常削除へ倒す。
#[test]
fn test_does_not_declare_permanent_delete() {
    let fs = create_test_fs("http://localhost:1");
    assert!(!fs.supports_permanent_delete());
}

// -----------------------------------------------------------------------
// #1102: conflictBehavior は「上書きすると決めたとき」だけ付ける
//
// mockito のパス照合はクエリ文字列まで含めた完全一致なので、`:/copy` のモックは
// クエリが付いた瞬間に外れて 501 になる。＝クエリの有無をそのまま検証できる。
// -----------------------------------------------------------------------

/// site / drive 解決のモック（`expect_at_least(1)`）。copy 系は src と dest の 2 回
/// 解決するが、2 回目は provider 内キャッシュに当たる。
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

/// 複製は一意名解決済み＝衝突しないので `conflictBehavior` を付けない。付けると Graph が
/// `overwrite is not supported for folders.` でフォルダーの複製を必ず拒否する。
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

/// #2066: Graph の複製は中止の旗を**見ない**。旗が立っていても monitor URL を完了まで
/// 追い、`Ok` で返ること。
///
/// Graph のコピーはサーバー側で運ばれ、202 の後にこちらが打ち切れるのは監視だけ。旗で
/// `OperationCancelled` を返すと、サーバーでは進んでいるコピーが「中止」と記録され、遅れて
/// 現れる宛先が `DuplicateJob` の実績に載らず Undo できない（PR#2067 のレビュー P2）。
/// 旗を `copy_item_async` へ渡す実装では monitor の GET が 0 回で `Err` になり赤。
///
/// 同期の `#[test]`。`duplicate_item` は内部で `block_on_async` するので、`#[tokio::test]` の
/// ランタイム上から呼ぶと入れ子で止まる（実測: 10 分経っても返らなかった）。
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
        "旗が立っていても完走を待って Ok で返ること: {res:?}"
    );
    mock_monitor.assert();
}

/// コピーは宛先に同名が無ければ `conflictBehavior` を付けない。
#[test]
fn test_copy_items_without_conflict_omits_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // 宛先に同名は無い（404）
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

/// 宛先に同名があり、ユーザーが上書きを選んだときだけ `conflictBehavior=replace` を送る。
#[test]
fn test_copy_items_with_overwrite_sends_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // 宛先に同名がある → ConflictResolver が Overwrite を返す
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

/// 「両方残す」（#801）は `conflictBehavior=rename` を Graph に任せず、アプリ側で解決した
/// 一意名（`a~1.txt`）をボディの `name` に載せる。
///
/// Graph に任せると付く名前が経路によって変わってしまう（クロス FS コピーは
/// `application::unique_name` の規則で `a~1.txt` を作る）。加えて `conflictBehavior` 自体が
/// OneDrive Consumer では非対応（#1102）なので、そもそも当てにできない。
#[test]
fn test_copy_items_keep_both_sends_the_resolved_name() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/a.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // 宛先に同名がある → ConflictResolver が KeepBoth を返す
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id": "existing", "name": "a.txt", "size": 2, "file": {}, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#,
        )
        .create();
    // 比較材料のためコピー元も 1 度だけ取りに行く（#801）
    let _mock_source = server
        .mock("GET", "/drives/drive1/root:/folder/a.txt")
        .with_status(200)
        .with_body(
            r#"{"id": "source", "name": "a.txt", "size": 9, "file": {}, "lastModifiedDateTime": "2026-02-01T00:00:00Z"}"#,
        )
        .create();
    // 空いている名前を決めるために宛先フォルダーを 1 度だけ列挙する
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
    // `conflictBehavior` は付けない（上書きしないので Graph 既定の `fail` でよい）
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
        "既存を残したので上書き記録は立たない（Undo 対象から外さない）"
    );
}

/// 移動の「両方残す」も同じ。Graph の移動は項目の PATCH なので、`parentReference` と同じ
/// ボディに `name` を載せれば移動と改名が 1 往復で済む。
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

/// 集中複写 / 集中移動（#1479）の宛先名は、**衝突を見に行く先にも `name` にも同じ綴りで載る**。
///
/// 探す先を出所の名前のままにすると、置く名前とは別の項目の有無を尋ねることになり、宛先に
/// 既にある同名を見落とす。逆に `name` へ載せ忘れると、確認だけ畳んだ名前で行って実際は出所の
/// 名前で置くことになり、別フォルダーの同名ファイルが 1 つの宛先で衝突する——この機能が防ぐ
/// はずのものが起きる。**2 つの綴りが揃っていること**がここの主題。
///
/// `2024_a.txt` は宛先に無い（404）ので衝突解決は 1 度も走らない＝`name` に載る綴りは
/// 「両方残す」の別名ではなく、渡した宛先名そのものになる。
#[test]
fn test_copy_items_probes_and_places_under_the_given_dest_name() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/a.txt");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // **畳んだ名前で探す**。出所の名前（`a.txt`）で探す実装なら、この mock が 0 回になる。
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

/// 移動も同じ（#1479）。**コピーだけ直して移動を忘れる**のが対の動詞で最もありがちな落とし方。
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

/// 宛先の同名項目が**フォルダー**なら、上書きを選ばれても `replace` は使えない
/// （Graph の `replace` はファイル専用で、フォルダーの衝突は `fail` 扱いになる）。
/// 投げれば必ず失敗するので、手前で理由の分かるエラーにする。
#[test]
fn test_copy_items_folder_conflict_is_overwrite_unsupported() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // 宛先の同名項目はフォルダー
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
// #1102: ドライブ（ライブラリ）ルート自身の copy / move は手前で止める
//
// 通していた頃は複製先が `src.parent()` ＝ ライブラリを失った URL になり、
// 「ドライブ跨ぎ」と誤判定されて無関係なエラーが出ていた。
// -----------------------------------------------------------------------

#[test]
fn test_duplicate_drive_root_is_unsupported() {
    let mut server = Server::new();
    // item_path が空 ＝ ライブラリルート自身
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
// #1124: 移動も copy と同じ conflictBehavior 経路を通る
//
// 直す前は `move_items` の `ConflictResolution::Overwrite` アームが空で、上書きの選択が
// Graph へ一切伝わらず既定 `fail` のまま `nameAlreadyExists` になっていた。
//
// copy 側と同じく、mockito のパス照合はクエリ文字列まで含めた完全一致なので、
// `root:/{path}` の PATCH モックはクエリが付いた瞬間に外れて 501 になる。
// ＝クエリの有無をそのまま検証できる。
// -----------------------------------------------------------------------

/// 宛先に同名が無ければ `conflictBehavior` を付けない（Graph 既定の `fail` に委ねる）。
#[test]
fn test_move_items_without_conflict_omits_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // 宛先に同名は無い（404）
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

/// 宛先に同名があり、ユーザーが上書きを選んだときだけ `conflictBehavior=replace` を送る。
/// SharePoint / OneDrive for Business の実機で、これが付くと移動が成功し、付かないと
/// `nameAlreadyExists` になることを A/B で確認している（#1124）。
#[test]
fn test_move_items_with_overwrite_sends_conflict_behavior() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // 宛先に同名ファイルがある → ConflictResolver が Overwrite を返す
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

/// 宛先の同名項目が**フォルダー**なら、上書きを選ばれても `replace` は使えないので
/// PATCH を投げる前に `OverwriteUnsupported` で止める（copy と同一の判定）。
#[test]
fn test_move_items_folder_conflict_is_overwrite_unsupported() {
    let mut server = Server::new();
    let src = PathBuf::from("testsite|testdrive|folder/sub");
    let dest = Path::new("testsite|testdrive|folder2");

    let (_site, _drives) = register_drive_mocks(&mut server);
    // 宛先の同名項目はフォルダー
    let _mock_target = server
        .mock("GET", "/drives/drive1/root:/folder2/sub")
        .with_status(200)
        .with_body(r#"{"id": "existing", "name": "sub", "folder": {}, "size": 0, "lastModifiedDateTime": "2026-01-01T00:00:00Z"}"#)
        .create();
    // 宛先 id も引けるようにしておく。ガードを外すと PATCH まで到達する状態にして
    // はじめて `no_patch` が「投げる前に止めた」ことの証拠になる（無いと手前の
    // dest 解決で落ちるだけで、経路の違いを検出できない）。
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

// ─── サーバーサイド検索（#1301）──────────────────────────────────────────

/// **SharePoint の検索応答は `parentReference.path` を返さない**（実測 2026-08-08。`$select` で
/// 明示要求しても `driveType` / `driveId` / `id` / `siteId` しか入らない）。その場合は
/// `parentReference.id` から `/items/{id}` を 1 回引いて親の item_path を得る。
///
/// ここが動かないと、SharePoint の検索は**エラーにならず全件 0 件**になる（実際にそうなった）。
/// 解決を 1 回で済ませていること（同じ親のヒットが 2 件でも `/items/{id}` は 1 回）まで見る。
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
    // 検索応答は path を持たず、親 id だけを返す（実サービスと同じ形）。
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
    // 親の解決は 1 回だけ（2 件が同じ親なのでキャッシュが効く）。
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
    .expect("検索は成功するべき");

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
        "親 id から解決した item_path で結果パスを組むべき"
    );
}

/// **サーバーサイド検索の結果にも「場所」列が出る**（#1301 × #1303）。
///
/// 所在を決めるのは列挙する側という契約（`FileItem::relative_dir`）に従い、検索の実装が
/// 起点からの相対を載せる。ここが抜けると、走査では出ていた列がサーバーサイド検索に
/// 切り替わった瞬間に空欄になる——エラーにならないので気付きにくい。
///
/// 起点直下（`None`）・1 段下・起点の外、の 3 通りを並べる。1 つだけだと「常に親の名前を
/// 出す」実装でも緑になる。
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
    .expect("検索は成功するべき");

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
            // 起点直下は空欄。
            ("direct.txt".to_string(), None),
            // 起点から 2 段下。区切りはクラウドの `/`。
            ("nested.txt".to_string(), Some("2024/Q1".to_string())),
            // `Work` は `Workshop` の接頭辞。境界を見ずに切ると `shop` になる。
            ("outside.txt".to_string(), Some("Workshop".to_string())),
        ]
    );
}

/// **起点と応答の大小がずれても所在は相対化される**（#1301 のレビュー指摘）。
///
/// 起点はアドレス入力や保存済みパス由来、所在はサービスの canonical 表記由来なので、同じ
/// フォルダーでも大小が食い違う。SharePoint は `name_equivalence()` が `IgnoreCase` なので
/// 同じ場所として扱わなければならない。
///
/// 大小区別で比べていると、`work` 起点に対する `/Work/Sub` は「起点の外」と判定され、所在が
/// `Sub` ではなく `Work/Sub`、直下なら空欄ではなく `Work` になる。**表示は応答側の表記**
/// （`Sub`）で、比較用に畳んだキーを見せてはいけない。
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
    // 起点は小文字。応答は canonical な `Work`。
    fs.search(
        Path::new("testsite|testdrive|work"),
        &crate::domain::virtual_path::SearchQuery::new("txt"),
        &mut sink,
        None,
    )
    .expect("検索は成功するべき");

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

/// **何ページ目で 401 を受けても refresh して継続する**（#1301 のレビュー指摘）。
///
/// 一度は「1 件も流していないときだけ再試行」というガードを入れていたが、過剰だった。
/// 再試行は `next_link` が指す**そのページだけ**をやり直すので、既に流したページを取り直す
/// ことはなく重複しない。ガードがあると、長い検索の途中でトークンが切れた瞬間に refresh
/// されないまま失敗する。
///
/// **トークンでページを区別する**（同じ URL に 401 と 200 を積むと、どちらが使われたか
/// mockito の内部順序に依存する）。2 ページ目は refresh 後のトークンでしか 200 にならないので、
/// 結果が 2 件そろっていること自体が「refresh が効いた」証拠になる。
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
    // 1 ページ目は初期トークンで通り、次ページへのリンクを返す。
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
    // 2 ページ目は初期トークンだと 401。ここで打ち切ると a.txt しか出ない。
    let _page2_stale = server
        .mock("GET", "/page2")
        .match_header("authorization", "Bearer initial_token")
        .with_status(401)
        .with_body(r#"{"error": {"code": "InvalidAuthenticationToken"}}"#)
        .create();
    // refresh 後のトークンなら通る。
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
    .expect("2 ページ目の 401 は refresh して続けるべき");

    page2_fresh.assert();
    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["a.txt", "b.txt"],
        "1 ページ目を重複させず、2 ページ目も取り切るべき"
    );
}

/// **親解決の一時障害を「結果の欠落」に変えない**（#1301 のレビュー指摘）。
///
/// SharePoint はヒットごとにこの GET が要るため、トークン失効・通信障害・429/5xx まで
/// 「この項目だけ置き場所不明」に畳むと、**認証や API の障害が成功扱いの 0 件 / 部分結果に
/// 化ける**。404（本当に消えた親）だけを skip し、それ以外は `Err` で上げる。
///
/// 対照は下の [`search_drops_only_the_items_whose_parent_cannot_be_resolved`]（404 は落として続行）。
/// 両方を並べないと「全部 Err」「全部 skip」のどちらに倒しても片方が緑になる。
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
            "HTTP {status} は障害として上げるべき（0 件成功に化けさせない）"
        );
        assert!(
            sink.items.is_empty(),
            "HTTP {status}: 障害時に部分結果を出さない"
        );
    }
}

/// 親を解決できない項目だけを落とし、検索全体は続ける。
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
    .expect("解決できない項目があっても検索自体は成功するべき");

    let names: Vec<&str> = sink.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["ok.txt"]);
}

/// FS 境界のアイテムパスは **`/` 連結表記**（#1794）。
///
/// ドメイン側は「セグメント列が正」だが、Graph の API パス
/// （`/drives/{id}/root:/{item_path}:`）は `/` 区切りでセグメント列を受け取る口が無い。
/// そのため境界の 1 対（`join_sharepoint_item_path` / `split_sharepoint_item_path`）で
/// ここだけ均す——**均すのがここだけであること**を、実際の消費側 2 つで固定する。
///
/// `parse_drive_path` が Graph へ渡す値を作り、`build_result_path` が Graph の応答から
/// 子のパスを組む。両者が同じ URL へ戻らないと、一覧した項目が親と別の場所を指す。
#[test]
fn the_fs_boundary_joins_item_segments_with_slashes_and_round_trips() {
    let stored = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Dir/Q1.xlsx";

    let (site_url, library, item_path) = sharing::parse_drive_path(Path::new(stored));
    assert_eq!(site_url, "contoso.sharepoint.com/sites/Team");
    assert_eq!(library, "Shared Documents");
    assert_eq!(
        item_path, "Dir/Q1.xlsx",
        "Graph へ渡す item_path は `/` 連結でデコード済みであること"
    );

    // `build_result_path` と同じ組み立て（Ctx を作らずに同じ 2 関数を通す）。
    assert_eq!(
        VirtualPath::build_sharepoint_url(
            &site_url,
            &library,
            &VirtualPath::split_sharepoint_item_path(&item_path),
        ),
        stored,
        "境界で均した値を書き戻すと元の URL へ戻ること"
    );
}
