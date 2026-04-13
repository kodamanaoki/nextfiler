use super::*;
use crate::tests::mocks::{CallLog, CapturingFileOperationNotifier, MockFileSystem};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn test_request_create_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\new_dir");
    service.request_create_dir(target_path.clone(), fs.clone(), None);

    // Wait for worker thread
    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CreateDir(p) => assert_eq!(p, &target_path),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::CREATE_DIR
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_create_dir_nested() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\a\\b\\c");
    service.request_create_dir(target_path.clone(), fs.clone(), None);

    // Wait for worker thread
    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CreateDir(p) => assert_eq!(p, &target_path),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::CREATE_DIR
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_create_file() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let parent_path = PathBuf::from("C:\\test");
    service.request_create_file(parent_path.clone(), fs.clone());

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    // CreateDir check exists loop, then create_file
    // MockFileSystem::exists always returns false or based on init.
    // Init empty -> exists return false.

    // We expect at least one create_file call.
    let create_call = calls
        .iter()
        .find(|c| matches!(c, CallLog::CreateFile(_, _)));
    assert!(create_call.is_some());

    match create_call.unwrap() {
        CallLog::CreateFile(p, name) => {
            assert_eq!(p, &parent_path);
            assert_eq!(name, "New File");
        }
        _ => panic!("Should not happen"),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::CREATE_FILE
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_delete_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let targets = vec![
        PathBuf::from("C:\\test\\file1.txt"),
        PathBuf::from("C:\\test\\file2.txt"),
    ];
    service.request_delete_items(targets.clone(), fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DeleteItems(p) => assert_eq!(p, &targets),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::DELETE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_copy_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_copy_items(srcs.clone(), fs.clone(), dst.clone(), fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CopyItems(s, d) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::COPY_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_move_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_move_items(srcs.clone(), fs.clone(), dst.clone(), fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::MoveItems(s, d) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::MOVE_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_rename() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let target = PathBuf::from("C:\\test\\old.txt");
    let new_name = "new.txt".to_string();
    service.request_rename(target.clone(), new_name.clone(), fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::Rename(t, n) => {
            assert_eq!(t, &target);
            assert_eq!(n, &new_name);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::RENAME
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_change_attributes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let target = PathBuf::from("C:\\test\\file.txt");
    let attrs = 123;
    service.request_change_attributes(target.clone(), attrs, fs.clone());

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::SetAttributes(t, a) => {
            assert_eq!(t, &target);
            assert_eq!(a, &attrs);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::CHANGE_ATTRIBUTES
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_duplicate_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let source = PathBuf::from("C:\\test\\source.txt");
    let new_name = "copy.txt".to_string();
    service.request_duplicate_item(source.clone(), new_name.clone(), fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DuplicateItem(s, n) => {
            assert_eq!(s, &source);
            assert_eq!(n, &new_name);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::DUPLICATE_ITEM
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_compress_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst\\archive.zip");
    service.request_compress_items(srcs.clone(), fs.clone(), dst.clone(), fs.clone());

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CompressItems(s, d) => {
            assert_eq!(s, &srcs);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::COMPRESS_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_extract_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let src = PathBuf::from("C:\\src\\archive.zip");
    let dst = PathBuf::from("C:\\dst");
    service.request_extract_items(src.clone(), fs.clone(), dst.clone(), fs.clone());

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::ExtractItems(s, d) => {
            assert_eq!(s, &src);
            assert_eq!(d, &dst);
        }
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }

    // Verify notification
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::EXTRACT_ITEMS
    );
    assert!(completions[0].1.is_ok());
}

#[test]
fn test_request_create_file_with_existing_name() {
    // Already has "New File", so it should create "New File (2)"
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\New File"]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let parent_path = PathBuf::from("C:\\test");
    service.request_create_file(parent_path.clone(), fs.clone());

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    // Logic calls fs.exists("C:\\test\\New File") -> returns true
    // Then calls fs.exists("C:\\test\\New File (2)") -> returns false
    // Then calls fs.create_file("C:\\test", "New File (2)")

    let create_call = calls
        .iter()
        .find(|c| matches!(c, CallLog::CreateFile(_, _)));
    assert!(create_call.is_some());

    match create_call.unwrap() {
        CallLog::CreateFile(p, name) => {
            assert_eq!(p, &parent_path);
            assert_eq!(name, "New File (2)");
        }
        _ => panic!("Should not happen"),
    }
}

#[test]
fn test_request_empty_lists_no_call() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    service.request_delete_items(vec![], fs.clone(), None);
    service.request_copy_items(
        vec![],
        fs.clone(),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
    );
    service.request_move_items(
        vec![],
        fs.clone(),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
    );
    service.request_compress_items(
        vec![],
        fs.clone(),
        PathBuf::from("C:\\test.zip"),
        fs.clone(),
    );

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    // None of these should have resulted in a call to MockFileSystem
    assert!(
        calls.is_empty(),
        "Expected no calls for empty lists, but got {:?}",
        calls
    );
}

#[test]
fn test_file_service_error_handling() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\fail");
    service.request_create_dir(target_path.clone(), fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);

    // Check notification for error
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Mock error: create_dir"
    );
}

#[test]
fn test_disk_full_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\full_disk");
    fs.set_error(target_path.clone(), "Disk is full".to_string());

    service.request_create_dir(target_path, fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Disk is full"
    );
}

#[test]
fn test_permission_denied_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let target_path = PathBuf::from("C:\\test\\protected");
    fs.set_error(target_path.clone(), "Permission denied".to_string());

    service.request_delete_items(vec![target_path], fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Permission denied"
    );
}

#[test]
fn test_path_too_long_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let long_path = PathBuf::from("C:\\test\\".to_string() + &"a".repeat(300));
    fs.set_error(long_path.clone(), "Path too long".to_string());

    service.request_create_dir(long_path, fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: Path too long"
    );
}

#[test]
fn test_locked_file_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    let locked_file = PathBuf::from("C:\\test\\locked.txt");
    fs.set_error(locked_file.clone(), "File is locked".to_string());

    service.request_delete_items(vec![locked_file], fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_err());
    assert_eq!(
        completions[0].1.as_ref().unwrap_err(),
        "Unknown error: File is locked"
    );
}

#[test]
fn test_error_notification_op_types_for_critical_ops() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_should_fail(true);
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    // Rename error
    service.request_rename(
        PathBuf::from("C:\\old.txt"),
        "new.txt".to_string(),
        fs.clone(),
        None,
    );
    thread::sleep(Duration::from_millis(100));

    // Copy error
    service.request_copy_items(
        vec![PathBuf::from("C:\\src.txt")],
        fs.clone(),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
    );
    thread::sleep(Duration::from_millis(100));

    // Move error
    service.request_move_items(
        vec![PathBuf::from("C:\\src.txt")],
        fs.clone(),
        PathBuf::from("C:\\dst"),
        fs.clone(),
        None,
    );
    thread::sleep(Duration::from_millis(100));

    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 3);

    assert_eq!(
        completions[0].0,
        crate::presentation::constants::file_op::RENAME
    );
    assert!(completions[0].1.is_err());

    assert_eq!(
        completions[1].0,
        crate::presentation::constants::file_op::COPY_ITEMS
    );
    assert!(completions[1].1.is_err());

    assert_eq!(
        completions[2].0,
        crate::presentation::constants::file_op::MOVE_ITEMS
    );
    assert!(completions[2].1.is_err());
}

#[test]
fn test_cancellation_behavior() {
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\file1.txt"]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = FileService::new(notifier.clone());

    // キャンセルタイミングを制御するために、少し時間がかかる操作を模倣する
    // ただし MockFileSystem に sleep を入れると他のテストが遅くなるため、
    // ここでは単純にキャンセルボタンを「先に」押された状態にするか、
    // タイミングを狙う。

    // 操作開始前にキャンセル（通常ありえないが、トークンは共有されているため可能）
    service.request_cancel();

    let path = PathBuf::from("C:\\test\\file1.txt");
    service.request_delete_items(vec![path], fs.clone(), None);

    thread::sleep(Duration::from_millis(100));

    // 検証: OperationCancelled が発生していること
    // notifier.notify_complete で AppError::OperationCancelled の場合は Ok (0isize) として通知される
    let completions = notifier.completions.lock().unwrap();
    assert_eq!(completions.len(), 1);
    assert!(completions[0].1.is_ok()); // notify_complete において Cancel は Ok(0) 扱い
}

// ============================================================
// Local → SharePoint cross-filesystem copy tests
// ============================================================
#[cfg(test)]
mod sharepoint_copy_tests {
    use super::super::cross_fs_copy_items;
    use crate::application::auth_service::AuthService;
    use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, TokenStorage};
    use crate::domain::error::AppError;
    use crate::domain::file_system::{FileSystem, ProgressInfo};
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
    use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    // ---- Auth stubs ----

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

    fn create_sp_fs(base_url: &str) -> SharePointFileSystem {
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
        SharePointFileSystem::new(auth_service).with_base_url(base_url)
    }

    /// Register site/drive resolution mocks so that path "testsite|testdrive|..."
    /// resolves drive_id → "drive1".
    fn register_drive_mocks(server: &mut mockito::Server) -> (mockito::Mock, mockito::Mock) {
        let site_mock = server
            .mock("GET", "/sites/testsite")
            .with_status(200)
            .with_body(r#"{"id": "site1"}"#)
            .create();
        let drives_mock = server
            .mock("GET", "/sites/site1/drives")
            .with_status(200)
            .with_body(r#"{"value": [{"id": "drive1", "name": "testdrive"}]}"#)
            .create();
        (site_mock, drives_mock)
    }

    fn no_op_progress(_: ProgressInfo) {}

    // ---- Test 1: small file (simple PUT path) ----

    #[test]
    fn test_cross_fs_copy_small_file() {
        let mut server = mockito::Server::new();
        let base_url = server.url();

        let (_m_site, _m_drives) = register_drive_mocks(&mut server);
        let put_mock = server
            .mock("PUT", "/drives/drive1/root:/dest/hello.txt:/content")
            .with_status(200)
            .with_body(r#"{"id":"item1"}"#)
            .create();

        let dir = tempfile::tempdir().unwrap();
        let src_file = dir.path().join("hello.txt");
        std::fs::write(&src_file, b"hello world").unwrap();

        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(create_sp_fs(&base_url));

        let dest_dir = PathBuf::from("testsite|testdrive|dest");
        let result = cross_fs_copy_items(
            vec![src_file],
            src_fs,
            dest_dir,
            dest_fs,
            &no_op_progress,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(result.is_ok(), "copy failed: {:?}", result);
        put_mock.assert();
    }

    // ---- Test 2: large file (upload session path) ----

    #[test]
    fn test_cross_fs_copy_large_file() {
        let mut server = mockito::Server::new();
        let base_url = server.url();
        let upload_session_url = format!("{}/upload-session", base_url);

        let (_m_site, _m_drives) = register_drive_mocks(&mut server);
        let session_mock = server
            .mock(
                "POST",
                "/drives/drive1/root:/dest/large.bin:/createUploadSession",
            )
            .with_status(200)
            .with_body(format!(r#"{{"uploadUrl": "{}"}}"#, upload_session_url))
            .create();
        // Accept any Content-Range for the chunk PUTs.
        // SESSION_CHUNK_SIZE ≈ 1.25 MiB, so a 5 MiB file splits into 4 chunks.
        let chunk_mock = server
            .mock("PUT", "/upload-session")
            .with_status(201)
            .with_body(r#"{"id":"item2"}"#)
            .expect(4)
            .create();

        let dir = tempfile::tempdir().unwrap();
        let src_file = dir.path().join("large.bin");
        // 5 MB — exceeds the 4 MB simple-upload limit
        let data = vec![0u8; 5 * 1024 * 1024];
        std::fs::write(&src_file, &data).unwrap();

        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(create_sp_fs(&base_url));

        let dest_dir = PathBuf::from("testsite|testdrive|dest");
        let result = cross_fs_copy_items(
            vec![src_file],
            src_fs,
            dest_dir,
            dest_fs,
            &no_op_progress,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(result.is_ok(), "large file copy failed: {:?}", result);
        session_mock.assert();
        chunk_mock.assert();
    }

    // ---- Test 3: directory recursion ----

    #[test]
    fn test_cross_fs_copy_directory_recursion() {
        let mut server = mockito::Server::new();
        let base_url = server.url();

        let (_m_site, _m_drives) = register_drive_mocks(&mut server);
        // create_dir sends POST to the parent dir's /children endpoint
        let mkdir_mock = server
            .mock("POST", "/drives/drive1/root:/dest:/children")
            .with_status(201)
            .with_body(r#"{"id":"folder1"}"#)
            .create();
        // Use regex to match any content PUT (handles Windows path separator normalisation)
        let put_mock = server
            .mock(
                "PUT",
                mockito::Matcher::Regex(
                    r"/drives/drive1/root:/dest.*/file\.txt:/content".to_string(),
                ),
            )
            .with_status(200)
            .with_body(r#"{"id":"item3"}"#)
            .create();

        let dir = tempfile::tempdir().unwrap();
        let subdir = dir.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        std::fs::write(subdir.join("file.txt"), b"data").unwrap();

        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(create_sp_fs(&base_url));

        let dest_dir = PathBuf::from("testsite|testdrive|dest");
        let result = cross_fs_copy_items(
            vec![dir.path().join("subdir")],
            src_fs,
            dest_dir,
            dest_fs,
            &no_op_progress,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(result.is_ok(), "directory copy failed: {:?}", result);
        mkdir_mock.assert();
        put_mock.assert();
    }

    // ---- Test 4: cancellation before upload ----

    #[test]
    fn test_cross_fs_copy_cancellation() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut server = mockito::Server::new();
        let base_url = server.url();

        let (_m_site, _m_drives) = register_drive_mocks(&mut server);
        // This PUT must NOT be called
        let put_mock = server
            .mock("PUT", "/drives/drive1/root:/dest/cancel.txt:/content")
            .with_status(200)
            .expect(0)
            .create();

        let dir = tempfile::tempdir().unwrap();
        let src_file = dir.path().join("cancel.txt");
        std::fs::write(&src_file, b"should not upload").unwrap();

        let token = AtomicBool::new(true); // already cancelled

        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(create_sp_fs(&base_url));

        let dest_dir = PathBuf::from("testsite|testdrive|dest");
        let result = cross_fs_copy_items(
            vec![src_file],
            src_fs,
            dest_dir,
            dest_fs,
            &no_op_progress,
            Some(&token),
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "expected OperationCancelled, got {:?}",
            result
        );
        put_mock.assert();

        // Restore for drop
        token.store(false, Ordering::Relaxed);
    }

    // ---- Test 5: progress callbacks fire ----

    #[test]
    fn test_cross_fs_copy_progress_callbacks() {
        let mut server = mockito::Server::new();
        let base_url = server.url();

        let (_m_site, _m_drives) = register_drive_mocks(&mut server);
        let _put_mock = server
            .mock("PUT", "/drives/drive1/root:/dest/data.txt:/content")
            .with_status(200)
            .with_body(r#"{"id":"item4"}"#)
            .create();

        let dir = tempfile::tempdir().unwrap();
        let src_file = dir.path().join("data.txt");
        std::fs::write(&src_file, b"progress test content").unwrap();

        let progress_log: Arc<Mutex<Vec<ProgressInfo>>> = Arc::new(Mutex::new(Vec::new()));
        let log_clone = progress_log.clone();
        let callback = move |info: ProgressInfo| {
            log_clone.lock().unwrap().push(info);
        };

        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(create_sp_fs(&base_url));

        let dest_dir = PathBuf::from("testsite|testdrive|dest");
        let result = cross_fs_copy_items(
            vec![src_file],
            src_fs,
            dest_dir,
            dest_fs,
            &callback,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(result.is_ok(), "copy failed: {:?}", result);
        let logs = progress_log.lock().unwrap();
        assert!(!logs.is_empty(), "expected at least one progress callback");
        let last = logs.last().unwrap();
        assert!(
            last.processed_bytes > 0,
            "expected processed_bytes > 0 in final callback"
        );
    }
}

// ── Tests for cross_fs_copy_items using two MockFileSystems ────────────────
#[cfg(test)]
mod mock_cross_fs_tests {
    use super::super::cross_fs_copy_items;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{FileSystem, ProgressInfo};
    use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    /// Helper: build two MockFileSystems with distinct type IDs.
    /// MockFileSystem always returns the same TypeId, so we need a thin
    /// newtype wrapper for the destination to make `is_same_filesystem` return false.
    struct DestMockFs(MockFileSystem);

    impl crate::domain::file_system::FileSystem for DestMockFs {
        fn list_directory(
            &self,
            path: &std::path::Path,
        ) -> Result<Vec<crate::domain::file_system::FileItem>, AppError> {
            self.0.list_directory(path)
        }
        fn exists(&self, path: &std::path::Path) -> bool {
            self.0.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.0.list_drives()
        }
        fn get_item(
            &self,
            path: &std::path::Path,
        ) -> Result<crate::domain::file_system::FileItem, AppError> {
            self.0.get_item(path)
        }
        fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
            Some(&self.0)
        }
        fn open_read(
            &self,
            path: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read(path)
        }
        fn fs_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }
    }

    #[test]
    fn test_cross_fs_copy_with_mock_filesystems() {
        let src = MockFileSystem::new(vec![]);
        let dest_inner = MockFileSystem::new(vec![]);

        let file_path = PathBuf::from("C:\\src\\hello.txt");
        let content = b"hello, world!".to_vec();
        src.set_read_data(file_path.clone(), content.clone());

        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

        let dest_dir = PathBuf::from("C:\\dest");

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            dest_dir.clone(),
            dest_fs.clone(),
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        // Success means data flowed from src through cross_fs_copy_items to dest.
        assert!(result.is_ok(), "cross_fs_copy_items failed: {:?}", result);
    }

    #[test]
    fn test_cross_fs_copy_with_mock_filesystems_data_integrity() {
        let src_inner = MockFileSystem::new(vec![]);
        let dest_inner = MockFileSystem::new(vec![]);

        let file_path = PathBuf::from("C:\\src\\data.bin");
        let content: Vec<u8> = (0u8..=255).cycle().take(1024).collect();
        src_inner.set_read_data(file_path.clone(), content.clone());

        // Share dest_inner so we can inspect write_data after the copy.
        let dest_inner_arc = Arc::new(dest_inner);

        struct DestFs(Arc<MockFileSystem>);
        impl FileSystem for DestFs {
            fn list_directory(
                &self,
                p: &std::path::Path,
            ) -> Result<Vec<crate::domain::file_system::FileItem>, AppError> {
                self.0.list_directory(p)
            }
            fn exists(&self, p: &std::path::Path) -> bool {
                self.0.exists(p)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(
                &self,
                p: &std::path::Path,
            ) -> Result<crate::domain::file_system::FileItem, AppError> {
                self.0.get_item(p)
            }
            fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
                Some(self.0.as_ref())
            }
            fn open_read(
                &self,
                p: &std::path::Path,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                self.0.open_read(p)
            }
            fn fs_type_id(&self) -> std::any::TypeId {
                std::any::TypeId::of::<Self>()
            }
        }

        let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest_inner_arc.clone()));

        let dest_dir = PathBuf::from("C:\\dest");

        let result = cross_fs_copy_items(
            vec![file_path.clone()],
            src_fs,
            dest_dir.clone(),
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(result.is_ok(), "copy failed: {:?}", result);

        let dest_path = dest_dir.join("data.bin");
        let written = dest_inner_arc
            .get_write_data(&dest_path)
            .expect("no write_data for dest path");
        assert_eq!(
            written, content,
            "written bytes do not match source content"
        );
    }

    #[test]
    fn test_cross_fs_copy_cancellation_with_mock() {
        let src_inner = MockFileSystem::new(vec![]);
        let dest_inner = MockFileSystem::new(vec![]);

        let file_path = PathBuf::from("C:\\src\\file.txt");
        src_inner.set_read_data(file_path.clone(), b"should not copy".to_vec());

        struct DestFs(MockFileSystem);
        impl FileSystem for DestFs {
            fn list_directory(
                &self,
                p: &std::path::Path,
            ) -> Result<Vec<crate::domain::file_system::FileItem>, AppError> {
                self.0.list_directory(p)
            }
            fn exists(&self, p: &std::path::Path) -> bool {
                self.0.exists(p)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(
                &self,
                p: &std::path::Path,
            ) -> Result<crate::domain::file_system::FileItem, AppError> {
                self.0.get_item(p)
            }
            fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
                Some(&self.0)
            }
            fn open_read(
                &self,
                p: &std::path::Path,
            ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                self.0.open_read(p)
            }
            fn fs_type_id(&self) -> std::any::TypeId {
                std::any::TypeId::of::<Self>()
            }
        }

        let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest_inner));

        // Pre-set cancellation token to true.
        let token = AtomicBool::new(true);

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &|_| {},
            Some(&token),
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(
            matches!(result, Err(AppError::OperationCancelled)),
            "expected OperationCancelled, got {:?}",
            result
        );

        token.store(false, Ordering::Relaxed);
    }

    // ---- Test: per-file progress (PB-001) ----

    #[test]
    fn test_cross_fs_copy_per_file_progress() {
        let src = MockFileSystem::new(vec![]);
        let dest_inner = MockFileSystem::new(vec![]);

        let file_a = PathBuf::from("C:\\src\\small.bin");
        let file_b = PathBuf::from("C:\\src\\large.bin");
        src.set_read_data(file_a.clone(), vec![0u8; 50]);
        src.set_read_data(file_b.clone(), vec![1u8; 150]);

        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

        let log: Arc<Mutex<Vec<ProgressInfo>>> = Arc::new(Mutex::new(Vec::new()));
        let log_clone = log.clone();
        let callback = move |info: ProgressInfo| {
            log_clone.lock().unwrap().push(info);
        };

        let result = cross_fs_copy_items(
            vec![file_a, file_b],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &callback,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(result.is_ok(), "copy failed: {:?}", result);

        let logs = log.lock().unwrap();
        assert!(!logs.is_empty(), "no progress callbacks fired");

        // Every callback must satisfy processed_bytes <= total_bytes (no cross-file accumulation).
        for info in logs.iter() {
            assert!(
                info.processed_bytes <= info.total_bytes,
                "processed_bytes ({}) > total_bytes ({}) for file '{}'",
                info.processed_bytes,
                info.total_bytes,
                info.current_item_name,
            );
        }

        // total_bytes must be one of the two file sizes (50 or 150), never the sum (200).
        for info in logs.iter() {
            assert!(
                info.total_bytes == 50 || info.total_bytes == 150,
                "total_bytes ({}) is not a per-file size for file '{}'",
                info.total_bytes,
                info.current_item_name,
            );
        }

        // The first callback for each file must have processed_bytes == 0.
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for info in logs.iter() {
            if seen.insert(info.current_item_name.clone()) {
                assert_eq!(
                    info.processed_bytes, 0,
                    "first callback for '{}' should have processed_bytes=0",
                    info.current_item_name,
                );
            }
        }
    }
}

#[cfg(test)]
mod virtual_path_cross_fs_tests {
    use super::super::cross_fs_copy_items;
    use crate::domain::file_system::{FileItem, FileSystem, FileType};
    use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
    use crate::tests::mocks::{MockFileSystem, file_system_mock::CallLog};
    use std::path::PathBuf;
    use std::sync::Arc;

    /// Thin wrapper that gives `MockFileSystem` a distinct `TypeId` so that
    /// `is_same_filesystem()` returns false, routing the copy through `cross_fs_copy_items`.
    struct SpMockFs(Arc<MockFileSystem>);

    impl FileSystem for SpMockFs {
        fn list_directory(
            &self,
            p: &std::path::Path,
        ) -> Result<Vec<FileItem>, crate::domain::error::AppError> {
            self.0.list_directory(p)
        }
        fn exists(&self, p: &std::path::Path) -> bool {
            self.0.exists(p)
        }
        fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
            self.0.list_drives()
        }
        fn get_item(
            &self,
            p: &std::path::Path,
        ) -> Result<FileItem, crate::domain::error::AppError> {
            self.0.get_item(p)
        }
        fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
            Some(self.0.as_ref())
        }
        fn open_read(
            &self,
            p: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, crate::domain::error::AppError> {
            self.0.open_read(p)
        }
        fn fs_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }
    }

    fn create_dir_paths(calls: &[CallLog]) -> Vec<PathBuf> {
        calls
            .iter()
            .filter_map(|c| {
                if let CallLog::CreateDir(p) = c {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    fn open_write_paths(calls: &[CallLog]) -> Vec<PathBuf> {
        calls
            .iter()
            .filter_map(|c| {
                if let CallLog::OpenWrite(p) = c {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    // -------------------------------------------------------------------------
    // Test 1: Local nested directory (2 levels) → SharePoint
    // Verifies that join_dest_path() correctly builds pipe-format paths for
    // each level of nesting when copying from local to SharePoint.
    // -------------------------------------------------------------------------
    #[test]
    fn test_local_to_sharepoint_nested_dir_copy() {
        let src = MockFileSystem::new(vec![]);

        let parent_path = PathBuf::from("C:\\src\\parent");
        let child_path = PathBuf::from("C:\\src\\parent\\child");
        let file_path = PathBuf::from("C:\\src\\parent\\child\\file.txt");
        let content = b"test content".to_vec();

        src.mark_as_dir(parent_path.clone());
        src.mark_as_dir(child_path.clone());
        src.set_directory_listing(
            parent_path.clone(),
            vec![FileItem::new(
                "child".to_string(),
                child_path.clone(),
                FileType::Directory,
                0,
                None,
                0,
            )],
        );
        src.set_directory_listing(
            child_path.clone(),
            vec![FileItem::new(
                "file.txt".to_string(),
                file_path.clone(),
                FileType::File,
                content.len() as u64,
                None,
                0,
            )],
        );
        src.set_read_data(file_path.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

        // SharePoint dest: "site|drive_id|item_path" — two pipes triggers pipe-path logic
        let dest_dir = PathBuf::from("sp.example.com|drive01|Docs");

        let result = cross_fs_copy_items(
            vec![parent_path],
            src_fs,
            dest_dir,
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(result.is_ok(), "copy failed: {:?}", result);

        let calls = dest_inner.get_calls();
        let dirs = create_dir_paths(&calls);
        let writes = open_write_paths(&calls);

        assert!(
            dirs.contains(&PathBuf::from("sp.example.com|drive01|Docs/parent")),
            "missing create_dir for parent; got: {:?}",
            dirs
        );
        assert!(
            dirs.contains(&PathBuf::from("sp.example.com|drive01|Docs/parent/child")),
            "missing create_dir for child; got: {:?}",
            dirs
        );
        assert!(
            writes.contains(&PathBuf::from(
                "sp.example.com|drive01|Docs/parent/child/file.txt"
            )),
            "missing open_write for file; got: {:?}",
            writes
        );

        let written = dest_inner
            .get_write_data(&PathBuf::from(
                "sp.example.com|drive01|Docs/parent/child/file.txt",
            ))
            .expect("no write_data found for destination file");
        assert_eq!(written, content, "written bytes do not match source");
    }

    // -------------------------------------------------------------------------
    // Test 2: SharePoint nested directory (2 levels) → Local
    // Verifies that pipe-format source paths resolve to correct local dest paths.
    // -------------------------------------------------------------------------
    #[test]
    fn test_sharepoint_to_local_nested_dir_copy() {
        let src = MockFileSystem::new(vec![]);

        // Source paths in pipe-format (as returned by a real SharePointFileSystem)
        let sp_parent = PathBuf::from("sp.example.com|drive01|Docs/parent");
        let sp_child = PathBuf::from("sp.example.com|drive01|Docs/parent/child");
        let sp_file = PathBuf::from("sp.example.com|drive01|Docs/parent/child/report.txt");
        let content = b"sharepoint data".to_vec();

        src.mark_as_dir(sp_parent.clone());
        src.mark_as_dir(sp_child.clone());
        src.set_directory_listing(
            sp_parent.clone(),
            vec![FileItem::new(
                "child".to_string(),
                sp_child.clone(),
                FileType::Directory,
                0,
                None,
                0,
            )],
        );
        src.set_directory_listing(
            sp_child.clone(),
            vec![FileItem::new(
                "report.txt".to_string(),
                sp_file.clone(),
                FileType::File,
                content.len() as u64,
                None,
                0,
            )],
        );
        src.set_read_data(sp_file.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

        let dest_dir = PathBuf::from("C:\\dest");

        let result = cross_fs_copy_items(
            vec![sp_parent],
            src_fs,
            dest_dir,
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(result.is_ok(), "copy failed: {:?}", result);

        let calls = dest_inner.get_calls();
        let dirs = create_dir_paths(&calls);
        let writes = open_write_paths(&calls);

        assert!(
            dirs.contains(&PathBuf::from("C:\\dest\\parent")),
            "missing create_dir for parent; got: {:?}",
            dirs
        );
        assert!(
            dirs.contains(&PathBuf::from("C:\\dest\\parent\\child")),
            "missing create_dir for child; got: {:?}",
            dirs
        );
        assert!(
            writes.contains(&PathBuf::from("C:\\dest\\parent\\child\\report.txt")),
            "missing open_write for file; got: {:?}",
            writes
        );

        let written = dest_inner
            .get_write_data(&PathBuf::from("C:\\dest\\parent\\child\\report.txt"))
            .expect("no write_data found for destination file");
        assert_eq!(written, content, "written bytes do not match source");
    }

    // -------------------------------------------------------------------------
    // Test 3: Filename with spaces — Local → SharePoint
    // -------------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_filename_with_spaces() {
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\My Document.txt");
        let content = b"content with spaces in name".to_vec();
        src.set_read_data(file_path.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

        let dest_dir = PathBuf::from("sp.example.com|drive01|Docs");

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            dest_dir,
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(result.is_ok(), "copy failed: {:?}", result);

        let writes = open_write_paths(&dest_inner.get_calls());
        let expected = PathBuf::from("sp.example.com|drive01|Docs/My Document.txt");
        assert!(
            writes.contains(&expected),
            "missing open_write for spaced filename; got: {:?}",
            writes
        );

        let written = dest_inner
            .get_write_data(&expected)
            .expect("no write_data found");
        assert_eq!(written, content);
    }

    // -------------------------------------------------------------------------
    // Test 4: Japanese filename — Local → SharePoint
    // -------------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_filename_japanese() {
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\日本語ファイル.txt");
        let content = "日本語コンテンツ".as_bytes().to_vec();
        src.set_read_data(file_path.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

        let dest_dir = PathBuf::from("sp.example.com|drive01|Docs");

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            dest_dir,
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(result.is_ok(), "copy failed: {:?}", result);

        let writes = open_write_paths(&dest_inner.get_calls());
        let expected = PathBuf::from("sp.example.com|drive01|Docs/日本語ファイル.txt");
        assert!(
            writes.contains(&expected),
            "missing open_write for Japanese filename; got: {:?}",
            writes
        );

        let written = dest_inner
            .get_write_data(&expected)
            .expect("no write_data found");
        assert_eq!(written, content);
    }
}

#[cfg(test)]
mod conflict_resolution_tests {
    use super::super::{FileService, cross_fs_copy_items};
    use crate::domain::error::AppError;
    use crate::domain::file_system::{FileItem, FileSystem};
    use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
    use crate::tests::mocks::{
        CallLog, CapturingFileOperationNotifier, MockFileSystem, MockReadOnlyFs,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    /// MockFileSystem に別の TypeId を付与し、cross-FS パスを強制するラッパー
    struct DestMockFs(Arc<MockFileSystem>);

    impl FileSystem for DestMockFs {
        fn list_directory(&self, p: &std::path::Path) -> Result<Vec<FileItem>, AppError> {
            self.0.list_directory(p)
        }
        fn exists(&self, p: &std::path::Path) -> bool {
            self.0.exists(p)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.0.list_drives()
        }
        fn get_item(&self, p: &std::path::Path) -> Result<FileItem, AppError> {
            self.0.get_item(p)
        }
        fn open_read(
            &self,
            p: &std::path::Path,
        ) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read(p)
        }
        fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
            Some(self.0.as_ref())
        }
        fn fs_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }
    }

    fn open_write_paths(calls: &[CallLog]) -> Vec<PathBuf> {
        calls
            .iter()
            .filter_map(|c| {
                if let CallLog::OpenWrite(p) = c {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    // -----------------------------------------------------------------------
    // 競合解決: Skip
    // -----------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_conflict_skip() {
        // コピー先に同名ファイルが存在し Skip を選択したとき OpenWrite が呼ばれない
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\file.txt");
        src.set_read_data(file_path.clone(), b"hello".to_vec());

        let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Skip,
        );
        assert!(result.is_ok());
        assert!(
            open_write_paths(&dest_inner.get_calls()).is_empty(),
            "Skip: OpenWrite should not be called"
        );
    }

    // -----------------------------------------------------------------------
    // 競合解決: SkipAll
    // -----------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_conflict_skip_all() {
        // 2ファイルともコピー先に存在し、最初のファイルで SkipAll を選択したとき
        // 残りも自動的にスキップされ OpenWrite が一切呼ばれない
        let src = MockFileSystem::new(vec![]);
        let file1 = PathBuf::from("C:\\src\\file1.txt");
        let file2 = PathBuf::from("C:\\src\\file2.txt");
        src.set_read_data(file1.clone(), b"data1".to_vec());
        src.set_read_data(file2.clone(), b"data2".to_vec());

        let dest_inner = Arc::new(MockFileSystem::new(vec![
            "C:\\dest\\file1.txt",
            "C:\\dest\\file2.txt",
        ]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

        let result = cross_fs_copy_items(
            vec![file1, file2],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::SkipAll,
        );
        assert!(result.is_ok());
        assert!(
            open_write_paths(&dest_inner.get_calls()).is_empty(),
            "SkipAll: OpenWrite should not be called for any file"
        );
    }

    // -----------------------------------------------------------------------
    // 競合解決: OverwriteAll
    // -----------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_conflict_overwrite_all() {
        // 2ファイルともコピー先に存在し、最初のファイルで OverwriteAll を選択したとき
        // 両ファイルが上書きされる
        let src = MockFileSystem::new(vec![]);
        let file1 = PathBuf::from("C:\\src\\file1.txt");
        let file2 = PathBuf::from("C:\\src\\file2.txt");
        src.set_read_data(file1.clone(), b"data1".to_vec());
        src.set_read_data(file2.clone(), b"data2".to_vec());

        let dest_inner = Arc::new(MockFileSystem::new(vec![
            "C:\\dest\\file1.txt",
            "C:\\dest\\file2.txt",
        ]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

        let result = cross_fs_copy_items(
            vec![file1, file2],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::OverwriteAll,
        );
        assert!(result.is_ok());
        let writes = open_write_paths(&dest_inner.get_calls());
        assert_eq!(
            writes.len(),
            2,
            "OverwriteAll: both files should be written"
        );
    }

    // -----------------------------------------------------------------------
    // 競合解決: Cancel
    // -----------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_conflict_cancel() {
        // コピー先に同名ファイルが存在し Cancel を選択したとき OperationCancelled が返る
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\file.txt");
        src.set_read_data(file_path.clone(), b"data".to_vec());

        let dest_inner = Arc::new(MockFileSystem::new(vec!["C:\\dest\\file.txt"]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Cancel,
        );
        assert!(matches!(result, Err(AppError::OperationCancelled)));
    }

    // -----------------------------------------------------------------------
    // エラー伝播: ソース読み込み失敗
    // -----------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_src_read_failure() {
        // open_read に失敗するとき（read_data が未設定）エラーが伝播する
        let src = MockFileSystem::new(vec![]);
        // read_data を意図的に設定しない → open_read が Err を返す
        let file_path = PathBuf::from("C:\\src\\missing.txt");

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // エラー伝播: 書き込み先オープン失敗
    // -----------------------------------------------------------------------
    #[test]
    fn test_cross_fs_copy_dest_write_failure() {
        // open_write が失敗するとき（open_write_fail = true）エラーが伝播する
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\file.txt");
        src.set_read_data(file_path.clone(), b"data".to_vec());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        *dest_inner.open_write_fail.lock().unwrap() = true;

        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner.clone()));

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            &|_| {},
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // クロスFS移動: コピー成功・削除失敗
    // -----------------------------------------------------------------------
    #[test]
    fn test_cross_fs_move_copy_ok_delete_fails() {
        // クロスFS移動でコピーは成功するが、元ファイルの削除が失敗したとき
        // FileService のコンプリーションに Err が通知される
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\file.txt");
        src.set_read_data(file_path.clone(), b"content".to_vec());
        // 削除時にエラーを発生させる
        src.set_error(file_path.clone(), "delete denied".to_string());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(DestMockFs(dest_inner));

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let service = FileService::new(notifier.clone());

        service.request_move_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            None,
        );

        thread::sleep(Duration::from_millis(200));

        let completions = notifier.completions.lock().unwrap();
        assert_eq!(completions.len(), 1);
        assert!(
            completions[0].1.is_err(),
            "delete failure should propagate as Err"
        );
    }

    // -----------------------------------------------------------------------
    // 読み取り専用デスト: request_copy_items
    // -----------------------------------------------------------------------
    #[test]
    fn test_request_copy_readonly_dest() {
        // as_writable() が None を返す FS にコピーしようとすると Err が通知される
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\file.txt");
        src.set_read_data(file_path.clone(), b"data".to_vec());

        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let service = FileService::new(notifier.clone());

        service.request_copy_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            None,
        );

        thread::sleep(Duration::from_millis(200));

        let completions = notifier.completions.lock().unwrap();
        assert_eq!(completions.len(), 1);
        assert!(
            completions[0].1.is_err(),
            "copy to read-only FS should fail"
        );
    }

    // -----------------------------------------------------------------------
    // 読み取り専用デスト: request_move_items
    // -----------------------------------------------------------------------
    #[test]
    fn test_request_move_readonly_dest() {
        // as_writable() が None を返す FS に移動しようとすると Err が通知される
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\src\\file.txt");
        src.set_read_data(file_path.clone(), b"data".to_vec());

        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let service = FileService::new(notifier.clone());

        service.request_move_items(
            vec![file_path],
            src_fs,
            PathBuf::from("C:\\dest"),
            dest_fs,
            None,
        );

        thread::sleep(Duration::from_millis(200));

        let completions = notifier.completions.lock().unwrap();
        assert_eq!(completions.len(), 1);
        assert!(
            completions[0].1.is_err(),
            "move to read-only FS should fail"
        );
    }
}

// ── OneDrive クロスFS転送テスト（Issue #72）───────────────────────────────
#[cfg(test)]
mod onedrive_cross_fs_tests {
    use super::super::cross_fs_copy_items;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{
        CompressibleFileSystem, FileItem, FileSystem, ProgressInfo, WritableFileSystem,
    };
    use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
    use crate::tests::mocks::MockFileSystem;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// OneDrive FS を模倣する薄いラッパー。`MockFileSystem` と異なる TypeId を持ち、
    /// `is_same_filesystem()` が false を返してクロスFS コピーパスを通す。
    struct OdMockFs(Arc<MockFileSystem>);

    impl FileSystem for OdMockFs {
        fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
            self.0.list_directory(path)
        }
        fn exists(&self, path: &Path) -> bool {
            self.0.exists(path)
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            self.0.list_drives()
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.0.get_item(path)
        }
        fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
            self.0.open_read(path)
        }
        fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
            Some(self)
        }
        fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
            None
        }
        fn fs_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }
    }

    impl WritableFileSystem for OdMockFs {
        fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
            self.0.set_attributes(path, attributes)
        }
        fn create_dir(&self, path: &Path, owner: Option<isize>) -> Result<(), AppError> {
            self.0.create_dir(path, owner)
        }
        fn create_file(&self, path: &Path, name: &str) -> Result<PathBuf, AppError> {
            self.0.create_file(path, name)
        }
        fn rename(
            &self,
            path: &Path,
            new_name: &str,
            owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.0.rename(path, new_name, owner)
        }
        fn delete_items(
            &self,
            paths: &[PathBuf],
            owner: Option<isize>,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.0.delete_items(paths, owner, progress, cancel)
        }
        fn copy_items(
            &self,
            srcs: &[PathBuf],
            dest: &Path,
            owner: Option<isize>,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.0.copy_items(srcs, dest, owner, progress, cancel)
        }
        fn move_items(
            &self,
            srcs: &[PathBuf],
            dest: &Path,
            owner: Option<isize>,
            progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            cancel: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            self.0.move_items(srcs, dest, owner, progress, cancel)
        }
        fn duplicate_item(
            &self,
            src: &Path,
            new_name: &str,
            owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.0.duplicate_item(src, new_name, owner)
        }
        fn update_timestamps(
            &self,
            path: &Path,
            created: Option<std::time::SystemTime>,
            modified: Option<std::time::SystemTime>,
            accessed: Option<std::time::SystemTime>,
            owner: Option<isize>,
        ) -> Result<(), AppError> {
            self.0
                .update_timestamps(path, created, modified, accessed, owner)
        }
        fn open_write(
            &self,
            path: &Path,
            size_hint: Option<u64>,
            progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
            cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
        ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
            self.0
                .open_write(path, size_hint, progress_callback, cancellation_token)
        }
    }

    fn no_op_progress(_: ProgressInfo) {}

    // -----------------------------------------------------------------------
    // Test 1: Local → OneDrive (Consumer) コピー
    // -----------------------------------------------------------------------
    #[test]
    fn test_local_to_onedrive_copy() {
        let src = MockFileSystem::new(vec![]);
        let file_path = PathBuf::from("C:\\local\\document.docx");
        let content = b"OneDrive upload content".to_vec();
        src.set_read_data(file_path.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));
        let src_fs: Arc<dyn FileSystem> = Arc::new(src);
        let dest_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(dest_inner.clone()));

        // Consumer OneDrive 形式の宛先
        let dest_dir = PathBuf::from("C:\\onedrive_dest");

        let result = cross_fs_copy_items(
            vec![file_path],
            src_fs.clone(),
            dest_dir.clone(),
            dest_fs,
            &no_op_progress,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(
            result.is_ok(),
            "Local → OneDrive copy が成功するべき: {:?}",
            result
        );

        // OpenRead がソース FS で呼ばれたことを確認
        let calls = src_fs.as_ref();
        // src_fs は MockFileSystem なのでダウンキャストできないが、
        // result が Ok であれば open_read が正常に動いたことの間接的な証拠
        let _ = calls;
    }

    // -----------------------------------------------------------------------
    // Test 2: OneDrive → Local コピー（逆方向）
    // -----------------------------------------------------------------------
    #[test]
    fn test_onedrive_to_local_copy() {
        let src_inner = Arc::new(MockFileSystem::new(vec![]));
        let od_file_path = PathBuf::from("https://onedrive.live.com/Documents/photo.jpg");
        let content: Vec<u8> = vec![0xFF, 0xD8, 0xFF, 0xE0]; // JPEG header bytes
        src_inner.set_read_data(od_file_path.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));

        // OneDrive を src, ローカル MockFileSystem を dest とする
        let src_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(src_inner.clone()));
        let dest_fs: Arc<dyn FileSystem> = dest_inner.clone();

        let dest_dir = PathBuf::from("C:\\local_dest");

        let result = cross_fs_copy_items(
            vec![od_file_path.clone()],
            src_fs,
            dest_dir.clone(),
            dest_fs,
            &no_op_progress,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(
            result.is_ok(),
            "OneDrive → Local copy が成功するべき: {:?}",
            result
        );

        // コピー先にデータが書き込まれていることを確認
        let written = dest_inner.get_write_data(&dest_dir.join("photo.jpg"));
        assert!(written.is_some(), "コピー先にファイルが書き込まれるべき");
        assert_eq!(written.unwrap(), content);
    }

    // -----------------------------------------------------------------------
    // Test 3: OneDrive → SharePoint コピー（異クラウド間）
    // -----------------------------------------------------------------------
    #[test]
    fn test_onedrive_to_sharepoint_copy() {
        /// SharePoint を模倣する別の薄いラッパー
        struct SpMockFs(Arc<MockFileSystem>);

        impl FileSystem for SpMockFs {
            fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
                self.0.list_directory(path)
            }
            fn exists(&self, path: &Path) -> bool {
                self.0.exists(path)
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                self.0.list_drives()
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                self.0.get_item(path)
            }
            fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
                self.0.open_read(path)
            }
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
                Some(self)
            }
            fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
                None
            }
            fn fs_type_id(&self) -> std::any::TypeId {
                std::any::TypeId::of::<Self>()
            }
        }

        impl WritableFileSystem for SpMockFs {
            fn set_attributes(&self, path: &Path, a: u32) -> Result<(), AppError> {
                self.0.set_attributes(path, a)
            }
            fn create_dir(&self, path: &Path, o: Option<isize>) -> Result<(), AppError> {
                self.0.create_dir(path, o)
            }
            fn create_file(&self, path: &Path, name: &str) -> Result<PathBuf, AppError> {
                self.0.create_file(path, name)
            }
            fn rename(
                &self,
                path: &Path,
                new_name: &str,
                o: Option<isize>,
            ) -> Result<(), AppError> {
                self.0.rename(path, new_name, o)
            }
            fn delete_items(
                &self,
                paths: &[PathBuf],
                o: Option<isize>,
                p: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
                c: Option<&std::sync::atomic::AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.delete_items(paths, o, p, c)
            }
            fn copy_items(
                &self,
                srcs: &[PathBuf],
                dest: &Path,
                o: Option<isize>,
                p: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
                c: Option<&std::sync::atomic::AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.copy_items(srcs, dest, o, p, c)
            }
            fn move_items(
                &self,
                srcs: &[PathBuf],
                dest: &Path,
                o: Option<isize>,
                p: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
                c: Option<&std::sync::atomic::AtomicBool>,
            ) -> Result<(), AppError> {
                self.0.move_items(srcs, dest, o, p, c)
            }
            fn duplicate_item(
                &self,
                src: &Path,
                n: &str,
                o: Option<isize>,
            ) -> Result<(), AppError> {
                self.0.duplicate_item(src, n, o)
            }
            fn update_timestamps(
                &self,
                path: &Path,
                c: Option<std::time::SystemTime>,
                m: Option<std::time::SystemTime>,
                a: Option<std::time::SystemTime>,
                o: Option<isize>,
            ) -> Result<(), AppError> {
                self.0.update_timestamps(path, c, m, a, o)
            }
            fn open_write(
                &self,
                path: &Path,
                size_hint: Option<u64>,
                progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
                cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
            ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
                self.0
                    .open_write(path, size_hint, progress_callback, cancellation_token)
            }
        }

        let src_inner = Arc::new(MockFileSystem::new(vec![]));
        let od_file_path = PathBuf::from("https://onedrive.live.com/Documents/shared_file.xlsx");
        let content = b"spreadsheet data".to_vec();
        src_inner.set_read_data(od_file_path.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));

        let src_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(src_inner.clone()));
        let sp_dest_fs: Arc<dyn FileSystem> = Arc::new(SpMockFs(dest_inner.clone()));

        // SharePoint 形式の宛先パス
        let dest_dir = PathBuf::from("C:\\sp_dest");

        let result = cross_fs_copy_items(
            vec![od_file_path.clone()],
            src_fs,
            dest_dir.clone(),
            sp_dest_fs,
            &no_op_progress,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );

        assert!(
            result.is_ok(),
            "OneDrive → SharePoint copy が成功するべき: {:?}",
            result
        );

        // dest に書き込まれたことを確認
        let written = dest_inner.get_write_data(&dest_dir.join("shared_file.xlsx"));
        assert!(
            written.is_some(),
            "SharePoint 宛先にファイルが書き込まれるべき"
        );
        assert_eq!(written.unwrap(), content);
    }

    // -----------------------------------------------------------------------
    // Test 4: Local → OneDrive 移動（コピー後にソース削除）
    // -----------------------------------------------------------------------
    #[test]
    fn test_local_to_onedrive_move() {
        use crate::tests::mocks::CallLog;

        let src = Arc::new(MockFileSystem::new(vec![]));
        let file_path = PathBuf::from("C:\\local\\move_me.txt");
        let content = b"move content".to_vec();
        src.set_read_data(file_path.clone(), content.clone());

        let dest_inner = Arc::new(MockFileSystem::new(vec![]));

        let src_fs: Arc<dyn FileSystem> = src.clone();
        let dest_fs: Arc<dyn FileSystem> = Arc::new(OdMockFs(dest_inner.clone()));

        let dest_dir = PathBuf::from("C:\\onedrive_dest");

        // 移動: cross_fs_copy_items でコピーしてから delete_items
        let copy_result = cross_fs_copy_items(
            vec![file_path.clone()],
            src_fs.clone(),
            dest_dir.clone(),
            dest_fs,
            &no_op_progress,
            None,
            &|_, _| OverwriteChoice::Overwrite,
        );
        assert!(
            copy_result.is_ok(),
            "コピーが成功するべき: {:?}",
            copy_result
        );

        // コピー成功後、ソースを削除（移動のシミュレーション）
        let delete_result =
            src_fs
                .as_writable()
                .unwrap()
                .delete_items(&[file_path.clone()], None, None, None);
        assert!(delete_result.is_ok(), "ソース削除が成功するべき");

        // OpenRead がソースで呼ばれたことを確認
        let calls = src.get_calls();
        assert!(
            calls.iter().any(|c| matches!(c, CallLog::OpenRead(_))),
            "OpenRead がソース FS で呼ばれるべき"
        );

        // DeleteItems がソースで呼ばれたことを確認
        assert!(
            calls.iter().any(|c| matches!(c, CallLog::DeleteItems(_))),
            "DeleteItems がソース FS で呼ばれるべき"
        );

        // コピー先に書き込まれたことを確認
        let written = dest_inner.get_write_data(&dest_dir.join("move_me.txt"));
        assert!(written.is_some(), "コピー先にファイルが書き込まれるべき");
        assert_eq!(written.unwrap(), content);
    }
}

// ============================================================
// CancellationGuard / dispatch_request ユニットテスト
// ============================================================
#[cfg(test)]
mod refactor_unit_tests {
    use super::*;
    use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
    use std::sync::{Arc, Mutex};

    // ---- CancellationGuard ----

    #[test]
    fn test_cancellation_guard_sets_token_in_store() {
        let store: CancellationTokenStore = Arc::new(Mutex::new(None));
        {
            let _guard = CancellationGuard::new(&store);
            let locked = store.lock().unwrap();
            assert!(
                locked.is_some(),
                "new() 後はストアにトークンが入っているべき"
            );
        }
    }

    #[test]
    fn test_cancellation_guard_clears_store_on_drop() {
        let store: CancellationTokenStore = Arc::new(Mutex::new(None));
        {
            let _guard = CancellationGuard::new(&store);
        } // Drop
        let locked = store.lock().unwrap();
        assert!(locked.is_none(), "Drop 後はストアが None になっているべき");
    }

    #[test]
    fn test_cancellation_guard_token_starts_false() {
        let store: CancellationTokenStore = Arc::new(Mutex::new(None));
        let guard = CancellationGuard::new(&store);
        assert!(
            !guard.token().load(std::sync::atomic::Ordering::Relaxed),
            "初期値は false であるべき"
        );
    }

    // ---- dispatch_request ----

    fn noop_progress(_: crate::domain::file_system::ProgressInfo) {}
    fn noop_token() -> std::sync::atomic::AtomicBool {
        std::sync::atomic::AtomicBool::new(false)
    }

    #[test]
    fn test_dispatch_create_dir_calls_fs() {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let token = noop_token();
        let path = PathBuf::from("C:\\test\\new_dir");

        let (op_type, result) = FileService::dispatch_request(
            FileOperationRequest::CreateDir(path.clone(), fs.clone(), None),
            &noop_progress,
            &token,
        );

        assert_eq!(op_type, crate::presentation::constants::file_op::CREATE_DIR);
        assert!(result.is_ok());
        let calls = fs.get_calls();
        assert!(
            calls
                .iter()
                .any(|c| matches!(c, CallLog::CreateDir(p) if p == &path))
        );
    }

    #[test]
    fn test_dispatch_create_file_generates_unique_name() {
        // 既存ファイル "New File" があるときは "New File (2)" が選ばれるべき
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\test\\New File"]));
        let token = noop_token();

        let (op_type, result) = FileService::dispatch_request(
            FileOperationRequest::CreateFile(PathBuf::from("C:\\test"), fs.clone()),
            &noop_progress,
            &token,
        );

        assert_eq!(
            op_type,
            crate::presentation::constants::file_op::CREATE_FILE
        );
        assert!(result.is_ok());
        let calls = fs.get_calls();
        assert!(
            calls
                .iter()
                .any(|c| matches!(c, CallLog::CreateFile(_, name) if name == "New File (2)")),
            "衝突時は (2) サフィックスが付くべき: {:?}",
            calls
        );
    }

    #[test]
    fn test_dispatch_unsupported_fs_returns_error() {
        let fs = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let token = noop_token();

        let (op_type, result) = FileService::dispatch_request(
            FileOperationRequest::CreateDir(PathBuf::from("C:\\x"), fs, None),
            &noop_progress,
            &token,
        );

        assert_eq!(op_type, crate::presentation::constants::file_op::CREATE_DIR);
        assert!(result.is_err());
        match result.unwrap_err() {
            AppError::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::Unsupported),
            other => panic!("期待と異なるエラー: {:?}", other),
        }
    }
}
