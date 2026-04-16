use super::super::*;
use crate::tests::mocks::{CallLog, MockFileSystem, MockReadOnlyFs};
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
