use super::*;
use crate::test_mocks::{CallLog, MockFileSystem};
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Foundation::HWND;

// HWND mock is just a number
const MOCK_HWND: HWND = HWND(1234 as *mut _);

#[test]
fn test_request_create_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let target_path = PathBuf::from("C:\\test\\new_dir");
    service.request_create_dir(target_path.clone());

    // Wait for worker thread
    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::CreateDir(p) => assert_eq!(p, &target_path),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }
}

#[test]
fn test_request_create_file() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let parent_path = PathBuf::from("C:\\test");
    service.request_create_file(parent_path.clone());

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    // CreateDir check exists loop, then create_file
    // MockFileSystem::exists always returns false or based on init.
    // Init empty -> exists return false.
    // Logic:
    // base_name = "New File"
    // while fs.exists(...) { ... } -> false immediately
    // fs.create_file(...)

    // We expect at least one create_file call.
    // note: exists call might be logged if we uncommented logging in MockFileSystem

    // Find CreateFile call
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
}

#[test]
fn test_request_delete_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let targets = vec![
        PathBuf::from("C:\\test\\file1.txt"),
        PathBuf::from("C:\\test\\file2.txt"),
    ];
    service.request_delete_items(targets.clone());

    thread::sleep(Duration::from_millis(100));

    let calls = fs.get_calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        CallLog::DeleteItems(p) => assert_eq!(p, &targets),
        _ => panic!("Unexpected call: {:?}", calls[0]),
    }
}

#[test]
fn test_request_copy_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_copy_items(srcs.clone(), dst.clone());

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
}

#[test]
fn test_request_move_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst");
    service.request_move_items(srcs.clone(), dst.clone());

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
}

#[test]
fn test_request_rename() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let target = PathBuf::from("C:\\test\\old.txt");
    let new_name = "new.txt".to_string();
    service.request_rename(target.clone(), new_name.clone());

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
}

#[test]
fn test_request_change_attributes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let target = PathBuf::from("C:\\test\\file.txt");
    let attrs = 123;
    service.request_change_attributes(target.clone(), attrs);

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
}

#[test]
fn test_request_duplicate_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let source = PathBuf::from("C:\\test\\source.txt");
    let new_name = "copy.txt".to_string();
    service.request_duplicate_item(source.clone(), new_name.clone());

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
}

#[test]
fn test_request_compress_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let srcs = vec![PathBuf::from("C:\\src\\file1.txt")];
    let dst = PathBuf::from("C:\\dst\\archive.zip");
    service.request_compress_items(srcs.clone(), dst.clone());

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
}

#[test]
fn test_request_extract_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let service = FileService::new(MOCK_HWND, fs.clone());

    let src = PathBuf::from("C:\\src\\archive.zip");
    let dst = PathBuf::from("C:\\dst");
    service.request_extract_items(src.clone(), dst.clone());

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
}
