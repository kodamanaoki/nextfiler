//! Verifies a local → Google Drive cross-FS copy via `cross_fs_copy_items`.
//!
//! Checks that small files use `uploadType=media` (simple upload) and large files switch to
//! resumable upload, that the resumable chunk response `308 Resume Incomplete` is accepted
//! correctly (#448), and that no upload fires when cancelled beforehand.

use super::super::cross_fs_copy_items;
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::infrastructure::google_drive_filesystem::GoogleDriveFileSystem;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::mocks::FixedChoiceDelegate;
use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn create_gd_fs(base_url: &str) -> GoogleDriveFileSystem {
    let auth_service = auth_service_with_token("dummy_token", ServiceType::GoogleDrive);
    GoogleDriveFileSystem::new(auth_service).with_base_url(base_url)
}

fn no_op_progress(_: ProgressInfo) {}

/// Calls `cross_fs_copy_items` with no-op progress, no cancellation, and always Overwrite.
fn run_gd_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

// ---- Test 1: small file (simple media PATCH route) ----

#[test]
fn test_cross_fs_copy_small_file_simple_media() {
    let mut server = mockito::Server::new();
    let base_url = server.url();

    // Conflict check: nothing existing
    let _resolve_mock = server
        .mock("GET", mockito::Matcher::Regex(r"^/files".to_string()))
        .with_status(200)
        .with_body(r#"{"files":[]}"#)
        .create();
    // create_file: issues a real id
    let create_mock = server
        .mock("POST", "/files")
        .with_status(200)
        .with_body(r#"{"id":"NEW_FILE_ID","name":"hello.txt","mimeType":"text/plain"}"#)
        .create();
    // A small file is a single-shot PATCH with uploadType=media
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

// ---- Test 2: large file (resumable upload route / 308 accepted) ----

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
    // Start of the resumable session: returns the session URI in the Location header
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

    // Exactly 5 MiB = SESSION_CHUNK_SIZE(1.25 MiB) × 4. total = 5242880.
    // Intermediate chunks get 308 Resume Incomplete, the final chunk gets 200. They are told apart
    // by Content-Range. Misusing the Graph strategy would fail on 308, so this guards against a
    // regression in accepting 308.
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
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![src_file],
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &callback,
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_ok(), "large file copy failed: {:?}", result);
    create_mock.assert();
    session_mock.assert();
    chunk0.assert();
    chunk1.assert();
    chunk2.assert();
    chunk3.assert();

    // Progress follows the actual upload progress and finally reaches every byte.
    let logs = progress_log.lock().unwrap();
    assert!(logs.len() > 1, "expected multiple progress callbacks");
    let last = logs.last().unwrap();
    assert_eq!(
        last.processed_bytes,
        5 * 1024 * 1024,
        "final progress should reach full file size"
    );
}

// ---- Test 3: no upload fires when cancelled beforehand ----

#[test]
fn test_cross_fs_copy_cancellation_before_upload() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let mut server = mockito::Server::new();
    let base_url = server.url();

    // Neither create nor upload may be called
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

    let token = AtomicBool::new(true); // already cancelled

    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(create_gd_fs(&base_url));

    let dest_dir = PathBuf::from("PARENT_FOLDER_ID");
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![src_file],
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &no_op_progress,
        Some(&token),
        &mut conflict,
        false,
        None,
        None,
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

// ---- Shared helpers for the error cases ----

/// Runs `cross_fs_copy_items` on a separate thread and panics if it does not return within `secs`.
/// A guard for detecting a deadlock when a chunk upload fails (#448 P1-1).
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
        let (_outcomes, _unfinished, result) = cross_fs_copy_items(
            srcs,
            None,
            None,
            src_fs,
            dest_dir,
            dest_fs,
            &no_op_progress,
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        let _ = tx.send(result);
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(secs))
        .expect("copy hung — likely a deadlock when a chunk upload fails (#448 P1-1)");
    handle.join().unwrap();
    result
}

/// Registers the preliminary mocks needed for a resumable copy (no conflict → create → session
/// start). The session URI returned is `{base_url}/resumable-session`.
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

// ---- Test 4: a chunk HTTP error returns a failure instead of hanging (#448 P1-1) ----

#[test]
fn test_cross_fs_copy_chunk_http_error_does_not_hang() {
    let mut server = mockito::Server::new();
    let base_url = server.url();
    register_resumable_prelude(&mut server, &base_url);
    // The chunk PUT returns 4xx. Before the fix, write() hung forever waiting for an ACK.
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
        "a 4xx chunk upload should fail the copy: {:?}",
        result
    );
}

// ---- Test 5: a 308 on the final chunk is treated as incomplete and fails (#448 P1-2) ----

#[test]
fn test_cross_fs_copy_final_chunk_308_fails() {
    let mut server = mockito::Server::new();
    let base_url = server.url();
    register_resumable_prelude(&mut server, &base_url);
    // Every chunk returns 308. For intermediate chunks (offset+len < total) it means continued
    // success, but a 308 on the final chunk (offset+len == total) means incomplete, so it must fail.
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
        "a 308 on the final chunk should fail as an incomplete upload: {:?}",
        result
    );
}
