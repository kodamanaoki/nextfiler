use nextfiler::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use nextfiler::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use std::fs;
use tempfile::tempdir;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

fn init_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

fn uninit_com() {
    unsafe {
        CoUninitialize();
    }
}

#[test]
fn test_local_fs_basic_ops() {
    init_com();
    let dir = tempdir().unwrap();
    let root_path = dir.path().to_path_buf();
    let fs = LocalFileSystem::new();

    // 1. ディレクトリ作成
    let subdir = root_path.join("test_dir");
    fs.create_dir(&subdir, None).expect("Failed to create dir");
    assert!(subdir.exists());
    assert!(subdir.is_dir());

    // 2. ファイル作成
    let file_path = subdir.join("test_file.txt");
    fs.create_file(&subdir, "test_file.txt")
        .expect("Failed to create file");
    assert!(file_path.exists());
    assert!(file_path.is_file());

    // 3. 存在確認
    assert!(fs.exists(&subdir));
    assert!(fs.exists(&file_path));
    assert!(!fs.exists(&root_path.join("nonexistent")));

    // 4. リスト表示
    let items = collect_directory(&fs, &subdir).expect("Failed to list directory");
    // items[0] は ".." (ParentDir), items[1] は "test_file.txt"
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|i| i.name == "test_file.txt"));

    // 5. アイテム取得
    let item = fs.get_item(&file_path).expect("Failed to get item");
    assert_eq!(item.name, "test_file.txt");
    assert!(!item.file_type.is_dir());

    // 6. 削除
    fs.delete_items(std::slice::from_ref(&file_path), None, None, None, None)
        .expect("Failed to delete file");
    assert!(!file_path.exists());
    uninit_com();
}

#[test]
fn test_local_fs_rename_and_move() {
    init_com();
    let dir = tempdir().unwrap();
    let root_path = dir.path().to_path_buf();
    let fs = LocalFileSystem::new();

    let src = root_path.join("src.txt");
    fs::write(&src, "hello").unwrap();

    // Rename
    fs.rename(&src, "dest.txt", None).expect("Failed to rename");
    let dest = root_path.join("dest.txt");
    assert!(!src.exists());
    assert!(dest.exists());

    // Move
    let sub = root_path.join("sub");
    fs::create_dir(&sub).unwrap();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        std::slice::from_ref(&dest),
        None,
        &sub,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to move");
    assert!(!dest.exists());
    assert!(sub.join("dest.txt").exists());
    uninit_com();
}

#[test]
fn test_local_fs_copy() {
    init_com();
    let dir = tempdir().unwrap();
    let root_path = dir.path().to_path_buf();
    let fs = LocalFileSystem::new();

    let src = root_path.join("original.txt");
    fs::write(&src, "content").unwrap();

    let dest_dir = root_path.join("backup");
    fs::create_dir(&dest_dir).unwrap();

    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        std::slice::from_ref(&src),
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to copy");
    assert!(src.exists());
    assert!(dest_dir.join("original.txt").exists());
    uninit_com();
}
