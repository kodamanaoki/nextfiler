//! `LocalFileSystem` を **クレート外部から** 公開 API 経由で駆動できることの確認（#713）。
//!
//! 個々の操作の詳細な振る舞いは `src/infrastructure/local_filesystem/tests.rs` の
//! ユニットテストが受け持つ。ここで固定するのはユニットテストからは見えない一点、
//! 「外部クレートが `nextfiler::` の公開パスだけで一連のファイル操作を組み立てられる」
//! こと。トレイトや型の可視性が下がる（`pub` 剥がし・モジュールの非公開化）と、
//! src 内のテストは `use super::*` で通り続けるのにこのテストだけがコンパイルで落ちる。

use nextfiler::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use nextfiler::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use tempfile::tempdir;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

struct ComGuard;

impl ComGuard {
    fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        ComGuard
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

/// 作成 → 列挙 → コピー → 削除を公開 API だけで一巡させる。
#[test]
fn public_api_drives_local_filesystem_round_trip() {
    let _com = ComGuard::new();
    let temp_dir = tempdir().expect("Failed to create temp dir");
    let root = temp_dir.path();
    let fs = LocalFileSystem::new();

    // WritableFileSystem: 作成
    let sub_dir = fs
        .create_dir(&root.join("smoke"), None)
        .expect("Failed to create dir");
    let file_path = fs
        .create_file(&sub_dir, "smoke.txt")
        .expect("Failed to create file");

    // FileSystem: 存在確認・単体取得・列挙
    assert!(fs.exists(&file_path));
    assert_eq!(
        fs.get_item(&file_path).expect("Failed to get item").name,
        "smoke.txt"
    );
    let items = collect_directory(&fs, &sub_dir).expect("Failed to list directory");
    // `..`（親ディレクトリ自身）と作成したファイルの2件
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|i| i.name == "smoke.txt"));

    // WritableFileSystem + domain::job_ui: 競合解決を伴う転送
    let dest_dir = fs
        .create_dir(&root.join("dest"), None)
        .expect("Failed to create dest dir");
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to copy");
    assert!(fs.exists(&dest_dir.join("smoke.txt")));

    // WritableFileSystem: 削除
    fs.delete_items(std::slice::from_ref(&file_path), None, None, None, None)
        .expect("Failed to delete file");
    assert!(!fs.exists(&file_path));
}
