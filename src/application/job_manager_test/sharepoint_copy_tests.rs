use super::super::cross_fs_copy_items;
use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, TokenStorage};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo};
use crate::domain::job_ui::ConflictResolver;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
use crate::tests::mocks::FixedChoiceDelegate;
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
            expires_at: Some(std::time::SystemTime::now() + std::time::Duration::from_secs(3600)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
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
            client_secret: None,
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

/// テスト用: 進捗 no-op・キャンセル無し・常に Overwrite で `cross_fs_copy_items` を呼ぶ。
fn run_sp_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, result) = cross_fs_copy_items(
        srcs,
        src_fs,
        dest_dir,
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
    );
    result
}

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
    let result = run_sp_copy(vec![src_file], src_fs, dest_dir, dest_fs);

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
    let result = run_sp_copy(vec![src_file], src_fs, dest_dir, dest_fs);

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
            mockito::Matcher::Regex(r"/drives/drive1/root:/dest.*/file\.txt:/content".to_string()),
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
    let result = run_sp_copy(vec![dir.path().join("subdir")], src_fs, dest_dir, dest_fs);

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
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, result) = cross_fs_copy_items(
        vec![src_file],
        src_fs,
        dest_dir,
        dest_fs,
        &no_op_progress,
        Some(&token),
        &mut conflict,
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
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, result) = cross_fs_copy_items(
        vec![src_file],
        src_fs,
        dest_dir,
        dest_fs,
        &callback,
        None,
        &mut conflict,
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
