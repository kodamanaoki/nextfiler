//! ローカル → Google Drive のクロス FS コピーを `cross_fs_copy_items` 経由で検証する。
//!
//! 小ファイルは `uploadType=media`（simple upload）、大ファイルは resumable upload に
//! 切り替わること、resumable のチャンク応答 `308 Resume Incomplete` が正しく受理される
//! こと（#448）、事前キャンセルでアップロードが発火しないことを確認する。

use super::super::cross_fs_copy_items;
use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo};
use crate::domain::job_ui::ConflictResolver;
use crate::infrastructure::google_drive_filesystem::GoogleDriveFileSystem;
use crate::infrastructure::local_filesystem::LocalFileSystem;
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

fn create_gd_fs(base_url: &str) -> GoogleDriveFileSystem {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(DummyProvider),
        Arc::new(DummyStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            // BYO 方式では Google Drive のログインに client_secret が必須（is_ready() の前提）
            client_secret: Some("dummy_secret".to_string()),
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        },
    ));
    auth_service.start_login(None).unwrap();
    GoogleDriveFileSystem::new(auth_service).with_base_url(base_url)
}

fn no_op_progress(_: ProgressInfo) {}

/// 進捗 no-op・キャンセル無し・常に Overwrite で `cross_fs_copy_items` を呼ぶ。
fn run_gd_copy(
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

// ---- Test 1: 小ファイル（simple media PATCH 経路） ----

#[test]
fn test_cross_fs_copy_small_file_simple_media() {
    let mut server = mockito::Server::new();
    let base_url = server.url();

    // 競合判定: 既存なし
    let _resolve_mock = server
        .mock("GET", mockito::Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    // create_file: 実 id を払い出す
    let create_mock = server
        .mock("POST", "/files")
        .with_status(200)
        .with_body(r#"{"id":"NEW_FILE_ID","name":"hello.txt","mimeType":"text/plain"}"#)
        .create();
    // 小ファイルは uploadType=media の一括 PATCH
    let media_mock = server
        .mock(
            "PATCH",
            mockito::Matcher::Regex(r"^/upload/drive/v3/files/".to_string()),
        )
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadType".into(),
            "media".into(),
        ))
        .with_status(200)
        .with_body(r#"{"id":"NEW_FILE_ID"}"#)
        .create();

    let dir = tempfile::tempdir().unwrap();
    let src_file = dir.path().join("hello.txt");
    std::fs::write(&src_file, b"hello world").unwrap();

    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(create_gd_fs(&base_url));

    let dest_dir = PathBuf::from("PARENT_FOLDER_ID");
    let result = run_gd_copy(vec![src_file], src_fs, dest_dir, dest_fs);

    assert!(result.is_ok(), "small file copy failed: {:?}", result);
    create_mock.assert();
    media_mock.assert();
}

// ---- Test 2: 大ファイル（resumable upload 経路 / 308 受理） ----

#[test]
fn test_cross_fs_copy_large_file_resumable() {
    let mut server = mockito::Server::new();
    let base_url = server.url();
    let session_url = format!("{}/resumable-session", base_url);

    let _resolve_mock = server
        .mock("GET", mockito::Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    let create_mock = server
        .mock("POST", "/files")
        .with_status(200)
        .with_body(
            r#"{"id":"BIG_FILE_ID","name":"large.bin","mimeType":"application/octet-stream"}"#,
        )
        .create();
    // resumable セッション開始: Location ヘッダでセッション URI を返す
    let session_mock = server
        .mock(
            "PATCH",
            mockito::Matcher::Regex(r"^/upload/drive/v3/files/".to_string()),
        )
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadType".into(),
            "resumable".into(),
        ))
        .with_status(200)
        .with_header("Location", &session_url)
        .create();

    // 5 MiB ちょうど = SESSION_CHUNK_SIZE(1.25 MiB) × 4。total = 5242880。
    // 中間チャンクは 308 Resume Incomplete、最終チャンクは 200。Content-Range で出し分ける。
    // Graph 用ストラテジーを誤用すると 308 で失敗するため、308 受理の回帰防止になる。
    let chunk0 = server
        .mock("PUT", "/resumable-session")
        .match_header("content-range", "bytes 0-1310719/5242880")
        .with_status(308)
        .create();
    let chunk1 = server
        .mock("PUT", "/resumable-session")
        .match_header("content-range", "bytes 1310720-2621439/5242880")
        .with_status(308)
        .create();
    let chunk2 = server
        .mock("PUT", "/resumable-session")
        .match_header("content-range", "bytes 2621440-3932159/5242880")
        .with_status(308)
        .create();
    let chunk3 = server
        .mock("PUT", "/resumable-session")
        .match_header("content-range", "bytes 3932160-5242879/5242880")
        .with_status(200)
        .with_body(r#"{"id":"BIG_FILE_ID"}"#)
        .create();

    let dir = tempfile::tempdir().unwrap();
    let src_file = dir.path().join("large.bin");
    let data = vec![0u8; 5 * 1024 * 1024]; // 5 MiB > 4 MiB simple-upload limit
    std::fs::write(&src_file, &data).unwrap();

    let progress_log: Arc<Mutex<Vec<ProgressInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let log_clone = progress_log.clone();
    let callback = move |info: ProgressInfo| {
        log_clone.lock().unwrap().push(info);
    };

    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(create_gd_fs(&base_url));

    let dest_dir = PathBuf::from("PARENT_FOLDER_ID");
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

    assert!(result.is_ok(), "large file copy failed: {:?}", result);
    create_mock.assert();
    session_mock.assert();
    chunk0.assert();
    chunk1.assert();
    chunk2.assert();
    chunk3.assert();

    // 進捗が実アップロード進行に追従し、最終的に全バイト到達する。
    let logs = progress_log.lock().unwrap();
    assert!(logs.len() > 1, "expected multiple progress callbacks");
    let last = logs.last().unwrap();
    assert_eq!(
        last.processed_bytes,
        5 * 1024 * 1024,
        "final progress should reach full file size"
    );
}

// ---- Test 3: 事前キャンセルでアップロードが発火しない ----

#[test]
fn test_cross_fs_copy_cancellation_before_upload() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = mockito::Server::new();
    let base_url = server.url();

    // create も upload も呼ばれてはならない
    let create_mock = server
        .mock("POST", "/files")
        .with_status(200)
        .expect(0)
        .create();
    let media_mock = server
        .mock(
            "PATCH",
            mockito::Matcher::Regex(r"^/upload/drive/v3/files/".to_string()),
        )
        .with_status(200)
        .expect(0)
        .create();

    let dir = tempfile::tempdir().unwrap();
    let src_file = dir.path().join("cancel.txt");
    std::fs::write(&src_file, b"should not upload").unwrap();

    let token = AtomicBool::new(true); // 既にキャンセル済み

    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(create_gd_fs(&base_url));

    let dest_dir = PathBuf::from("PARENT_FOLDER_ID");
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
    create_mock.assert();
    media_mock.assert();

    token.store(false, Ordering::Relaxed);
}

// ---- 異常系の共通ヘルパー ----

/// `cross_fs_copy_items` を別スレッドで実行し、`secs` 以内に返らなければ panic する。
/// チャンクアップロード失敗時のデッドロック（#448 P1-1）を検出するためのガード。
fn run_gd_copy_with_timeout(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    secs: u64,
) -> Result<(), AppError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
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
        let _ = tx.send(result);
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(secs))
        .expect("copy hung — likely a deadlock when a chunk upload fails (#448 P1-1)");
    handle.join().unwrap();
    result
}

/// resumable コピーに必要な前段モック（競合判定なし→create→セッション開始）を登録する。
/// セッション URI は `{base_url}/resumable-session` を返す。
fn register_resumable_prelude(server: &mut mockito::Server, base_url: &str) {
    server
        .mock("GET", mockito::Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    server
        .mock("POST", "/files")
        .with_status(200)
        .with_body(
            r#"{"id":"BIG_FILE_ID","name":"large.bin","mimeType":"application/octet-stream"}"#,
        )
        .create();
    server
        .mock(
            "PATCH",
            mockito::Matcher::Regex(r"^/upload/drive/v3/files/".to_string()),
        )
        .match_query(mockito::Matcher::UrlEncoded(
            "uploadType".into(),
            "resumable".into(),
        ))
        .with_status(200)
        .with_header("Location", &format!("{}/resumable-session", base_url))
        .create();
}

// ---- Test 4: チャンク HTTP エラーでハングせず失敗が返る（#448 P1-1） ----

#[test]
fn test_cross_fs_copy_chunk_http_error_does_not_hang() {
    let mut server = mockito::Server::new();
    let base_url = server.url();
    register_resumable_prelude(&mut server, &base_url);
    // チャンク PUT が 4xx。修正前は write() が ACK 待ちのまま永久にハングしていた。
    let _chunk_mock = server
        .mock("PUT", "/resumable-session")
        .with_status(400)
        .with_body("bad request")
        .create();

    let dir = tempfile::tempdir().unwrap();
    let src_file = dir.path().join("large.bin");
    std::fs::write(&src_file, vec![0u8; 5 * 1024 * 1024]).unwrap();

    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(create_gd_fs(&base_url));

    let result = run_gd_copy_with_timeout(
        vec![src_file],
        src_fs,
        PathBuf::from("PARENT_FOLDER_ID"),
        dest_fs,
        15,
    );

    assert!(
        result.is_err(),
        "4xx チャンクアップロードはコピーを失敗させるべき: {:?}",
        result
    );
}

// ---- Test 5: 最終チャンクの 308 を未完了として失敗扱いする（#448 P1-2） ----

#[test]
fn test_cross_fs_copy_final_chunk_308_fails() {
    let mut server = mockito::Server::new();
    let base_url = server.url();
    register_resumable_prelude(&mut server, &base_url);
    // 全チャンクが 308 を返す。中間（offset+len < total）は継続成功だが、最終チャンク
    // （offset+len == total）の 308 は未完了を意味するため失敗にならねばならない。
    let _chunk_mock = server
        .mock("PUT", "/resumable-session")
        .with_status(308)
        .create();

    let dir = tempfile::tempdir().unwrap();
    let src_file = dir.path().join("large.bin");
    std::fs::write(&src_file, vec![0u8; 5 * 1024 * 1024]).unwrap();

    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(create_gd_fs(&base_url));

    let result = run_gd_copy_with_timeout(
        vec![src_file],
        src_fs,
        PathBuf::from("PARENT_FOLDER_ID"),
        dest_fs,
        15,
    );

    assert!(
        result.is_err(),
        "最終チャンクの 308 は未完了アップロードとして失敗にすべき: {:?}",
        result
    );
}
