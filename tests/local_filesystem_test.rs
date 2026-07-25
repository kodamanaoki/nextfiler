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

/// 完全削除（#862）はごみ箱を経由せずファイル・フォルダーを消す。
#[test]
fn test_local_fs_delete_items_permanently() {
    // ローカル FS は FOF_ALLOWUNDO を外せるため恒久削除を宣言する。
    assert!(LocalFileSystem::new().supports_permanent_delete());
    init_com();
    let dir = tempdir().unwrap();
    let root_path = dir.path().to_path_buf();
    let fs = LocalFileSystem::new();

    let file_path = root_path.join("permanent.txt");
    fs::write(&file_path, "bye").unwrap();

    let subdir = root_path.join("permanent_dir");
    fs::create_dir(&subdir).unwrap();
    let child = subdir.join("child.txt");
    fs::write(&child, "bye").unwrap();

    fs.delete_items_permanently(&[file_path.clone(), subdir.clone()], None, None, None, None)
        .expect("Failed to permanently delete");

    assert!(!file_path.exists());
    assert!(!subdir.exists());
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

/// 絶対パス `X:\a\b` からルート区切りだけを落として、ドライブ相対形 `X:a\b` を作る（#958）。
fn to_drive_relative(path: &std::path::Path) -> std::path::PathBuf {
    let s = path.to_string_lossy().into_owned();
    let bytes = s.as_bytes();
    assert!(
        bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\',
        "`X:\\` 形式ではないパス: {}",
        s
    );
    std::path::PathBuf::from(format!("{}{}", &s[..2], &s[3..]))
}

// #958: ドライブ相対パス（`X:foo\bar`）で列挙しても、項目パスがドライブルート基準の
// 絶対パスになること。修正前は列挙パターンだけが `X:\*` 相当に解決される一方、項目パスは
// `path.join(name)` で `X:name`（区切り無し）になっていたため、一覧は正しく出るのに
// そこから取ったパスを使う操作（リネーム・削除・コピー）がすべて失敗していた。
#[test]
fn test_list_directory_drive_relative_path() {
    use std::path::PathBuf;

    init_com();
    let dir = tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::create_dir(root.join("sub")).unwrap();

    let drive_relative = to_drive_relative(&root);

    let fs_impl = LocalFileSystem::new();
    let items = collect_directory(&fs_impl, &drive_relative)
        .unwrap_or_else(|e| panic!("{:?} の列挙に失敗: {:?}", drive_relative, e));

    // `..` は親ディレクトリ自身を指すエントリなので実項目とは分けて見る
    let mut paths: Vec<PathBuf> = items
        .iter()
        .filter(|i| i.name != "..")
        .map(|i| i.path.clone())
        .collect();
    paths.sort();
    let mut expected = vec![root.join("a.txt"), root.join("sub")];
    expected.sort();
    assert_eq!(paths, expected, "ドライブ相対パスが項目パスに漏れている");

    // `..` エントリも正規化済みパスを指すこと。ここが未正規化だと、遡った先で
    // 同じ問題（`X:` から join した子項目が `X:name` になる）が再発する。
    let parent_entry = items
        .iter()
        .find(|i| i.name == "..")
        .expect("`..` エントリが無い");
    assert_eq!(
        parent_entry.path,
        root.parent().expect("一時ディレクトリに親が無い"),
        "`..` エントリにドライブ相対パスが漏れている"
    );
    uninit_com();
}

// #958: ドライブレター単独（`C:`）でも項目パスがドライブルート基準になること。
// 受け入れ条件の「`X:` を渡されても項目パスが `X:\name` になる」を直接見る。
#[test]
fn test_list_directory_drive_letter_only() {
    use std::path::{Component, Path};

    init_com();
    let fs_impl = LocalFileSystem::new();

    // 実行環境のドライブレターを使う（CI 固有のドライブ構成に依存しない）
    let cwd = std::env::current_dir().expect("current_dir");
    let drive = match cwd.components().next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str().to_string_lossy().into_owned(),
        other => panic!("ドライブレターを持たないカレントパス: {:?}", other),
    };
    let drive_root = format!("{}\\", drive);

    let items = collect_directory(&fs_impl, Path::new(&drive))
        .unwrap_or_else(|e| panic!("{} の列挙に失敗: {:?}", drive, e));
    assert!(!items.is_empty(), "{} の列挙が空になった", drive);
    for item in &items {
        let path = item.path.to_string_lossy();
        assert!(
            path.starts_with(&drive_root),
            "ドライブ相対パスが項目パスに漏れている: {}",
            path
        );
    }
    uninit_com();
}

// #958: ドライブ相対パスで作成しても、戻り値がドライブルート基準の絶対パスになること。
// `create_dir` の戻り値はクロス FS コピーで子項目の親パスとして伝播するため、区切りを
// 欠いたまま返すと下流の書き込みが壊れる。
#[test]
fn test_create_returns_normalized_path() {
    init_com();
    let dir = tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let fs_impl = LocalFileSystem::new();

    let new_dir = root.join("created");
    let created_dir = fs_impl
        .create_dir(&to_drive_relative(&new_dir), None)
        .expect("Failed to create dir");
    assert_eq!(created_dir, new_dir);
    assert!(new_dir.is_dir());

    let created_file = fs_impl
        .create_file(&to_drive_relative(&root), "n.txt")
        .expect("Failed to create file");
    assert_eq!(created_file, root.join("n.txt"));
    assert!(created_file.is_file());
    uninit_com();
}

// #958: プレフィックスを持たない相対パスは入口正規化の対象外にする。`normalize_path_buf`
// は `..` を解決するため、無条件に通すと `..` がプロセスのカレントディレクトリ基準という
// 意味を失い（`..` → 空 → パターン `\*`）、まったく別のディレクトリを列挙してしまう。
#[test]
fn test_list_directory_keeps_relative_path_meaning() {
    use std::path::Path;

    init_com();
    let fs_impl = LocalFileSystem::new();

    let cwd = std::env::current_dir().expect("current_dir");
    assert!(
        cwd.parent().is_some(),
        "カレントがドライブルートのためこのテストは成立しない: {:?}",
        cwd
    );

    let items = collect_directory(&fs_impl, Path::new(".."))
        .unwrap_or_else(|e| panic!(".. の列挙に失敗: {:?}", e));
    // 先頭の `..` エントリ（親ディレクトリ自身）を除いた実項目を見る。
    // カレント自身が必ず含まれるので空にはならない。
    let entries: Vec<_> = items.iter().filter(|i| i.name != "..").collect();
    assert!(!entries.is_empty(), ".. の列挙が空になった");
    for item in entries {
        let path = item.path.to_string_lossy();
        assert!(
            path.starts_with(r"..\"),
            "相対パスの意味が失われている（`..` が解決された）: {}",
            path
        );
    }
    uninit_com();
}
