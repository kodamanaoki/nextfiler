//! LocalFileSystem のテストモジュール

use super::*;
use crate::domain::archive_format::{ArchiveFormat, ExtractOptions};
use crate::domain::file_system::{FileSystem, FileType, collect_directory};
use crate::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
use crate::infrastructure::com_scope::ComScope;
use crate::tests::recycle_bin::{self, Recycled};
use std::fs::File;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

#[test]
fn test_list_directory() {
    // list_directory uses FindFirstFileW which doesn't need COM, but good to have consistency if it changes.
    // Actually it doesn't need it right now.
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("test_file.txt");
    File::create(&file_path).expect("Failed to create test file");
    let dir_path = temp_path.join("test_subdir");
    std::fs::create_dir(&dir_path).expect("Failed to create test subdir");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, temp_path).expect("Failed to list directory");

    let mut found_file = false;
    let mut found_dir = false;

    for item in items {
        if item.name == "test_file.txt" {
            assert_eq!(item.file_type, FileType::File);
            assert!(item.last_modified.is_some());
            found_file = true;
        } else if item.name == "test_subdir" {
            assert_eq!(item.file_type, FileType::Directory);
            found_dir = true;
        }
    }
    assert!(found_file);
    assert!(found_dir);

    // Test listing subdirectory to verify ".." exists and points to parent
    let sub_items = collect_directory(&fs, &dir_path).expect("Failed to list subdirectory");

    // Find ".."
    let parent_entry = sub_items.iter().find(|i| i.name == "..");
    assert!(
        parent_entry.is_some(),
        "'..' entry not found in subdirectory"
    );
    let parent_entry = parent_entry.unwrap();
    assert_eq!(parent_entry.file_type, FileType::ParentDir);
    assert_eq!(parent_entry.path, temp_path.to_path_buf());
}

/// スキャン途中でキャンセルトークンがセットされると、バッチ境界で
/// `OperationCancelled` を返し、全件をスキャンしきらずに停止する（#533 Phase 2）。
#[test]
fn test_list_directory_cancellation_stops_midscan() {
    use crate::domain::error::AppError;
    use crate::domain::file_system::{ListingSink, VecSink};
    use std::sync::atomic::{AtomicBool, Ordering};

    // バッチサイズ(256)を十分上回る数のファイルを用意し、複数バッチにまたがるようにする。
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    for i in 0..600 {
        File::create(temp_path.join(format!("f{i:04}.txt"))).expect("create file");
    }

    // 最初のバッチを受け取った瞬間にキャンセルをセットするシンク。
    // ナビ切替でスキャン途中にトークンが立つ状況を模す。
    struct CancelOnFirstBatch {
        cancel: std::sync::Arc<AtomicBool>,
        received: usize,
    }
    impl ListingSink for CancelOnFirstBatch {
        fn push_batch(&mut self, items: Vec<crate::domain::file_system::FileItem>) {
            self.received += items.len();
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut sink = CancelOnFirstBatch {
        cancel: cancel.clone(),
        received: 0,
    };

    let res = super::query::list_directory(temp_path, &mut sink, Some(&cancel));

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "expected OperationCancelled, got {res:?}"
    );
    // 全 600 件は届かず、次のバッチ境界（おおよそ 512 件付近）までで停止する。
    assert!(
        sink.received < 600,
        "scan should stop mid-way, received {}",
        sink.received
    );

    // キャンセルなしなら全件 + ".." が VecSink に集まることも確認しておく。
    let mut all = VecSink::default();
    super::query::list_directory(temp_path, &mut all, None).expect("full scan");
    assert_eq!(all.items.len(), 601); // 600 files + ".."
}

#[test]
fn test_create_dir() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    // パスを明示的に指定して作成
    let new_folder_path = temp_path.join("Custom Folder");
    fs.create_dir(temp_path, "Custom Folder", None)
        .expect("Failed to create directory");

    assert!(new_folder_path.exists());
}

/// 同名が既にあるときは [`AppError::AlreadyExists`] を返し、**別名を勝手に作らない**（#1705）。
///
/// 旧実装（`IFileOperation::NewItem`）は黙って `dup (2)` を作って `Ok` を返していた。この関数は
/// 入力パスを返す契約（#958）なので戻り値と実体が食い違い、その `OperationRecord::Create` を
/// Undo すると**既存の `dup` のほう**がごみ箱へ行く。ここで「作られた数」まで見るのは、
/// 型だけ見ていると採番が復活しても気付けないため。
#[test]
fn create_dir_reports_a_collision_instead_of_renaming() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let fs = LocalFileSystem::new();
    fs.create_dir(temp_dir.path(), "dup", None)
        .expect("1 回目は作れる");

    let err = fs
        .create_dir(temp_dir.path(), "dup", None)
        .expect_err("2 回目は失敗すること");
    assert!(
        matches!(&err, AppError::AlreadyExists(name) if name == "dup"),
        "既存名の衝突は AlreadyExists で返る: {err:?}"
    );

    let dups: Vec<String> = std::fs::read_dir(temp_dir.path())
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("dup"))
        .collect();
    assert_eq!(dups, vec!["dup".to_string()], "別名を作っていないこと");
}

/// 名前が空なら**打っていない名前を出さずに**弾く（#1871）。
///
/// 素通しすると `C:\a`.join("") が `C:\a\` になり、`file_name()` が親の名前 `a` へ化けて
/// 「a は既に存在します」という**別項目の名前**のトーストが出る。名前が現れないことまで
/// 見るのは、型（`InvalidPath`）だけでは化けた名前の再発に気付けないため。
#[test]
fn create_dir_with_an_empty_name_is_rejected_without_naming_the_parent() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let parent = temp_dir.path().join("a");
    let fs = LocalFileSystem::new();
    fs.create_dir(temp_dir.path(), "a", None).expect("親を作る");

    let err = fs
        .create_dir(&parent, "", None)
        .expect_err("空の名前は失敗すること");
    assert!(
        matches!(err, AppError::InvalidPath(_)),
        "InvalidPath で返ること: {err:?}"
    );
    assert!(
        !matches!(&err, AppError::AlreadyExists(name) if name == "a"),
        "親の名前で衝突を報告しないこと: {err:?}"
    );

    let children: Vec<String> = std::fs::read_dir(&parent)
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(children.is_empty(), "何も作られていないこと: {children:?}");
}

#[test]
fn test_create_dir_recursive() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    // 再帰的にパスを指定して作成
    let new_folder_path = temp_path.join("a").join("b").join("c");
    fs.create_dir(&temp_path.join("a").join("b"), "c", None)
        .expect("Failed to create directory recursively");

    assert!(new_folder_path.exists());
    assert!(temp_path.join("a").exists());
    assert!(temp_path.join("a").join("b").exists());
}

#[test]
fn test_create_dir_forward_slashes() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    // スラッシュを含む名前を指定して作成（バリデーションで弾かれることを期待）。
    // 名前をそのまま渡せるようになった後も、ローカルでは `/` が本物の区切りなので弾く（#1855）。
    let result = fs.create_dir(temp_path, "x/y/z", None);

    assert!(result.is_err());
    if let Err(e) = result {
        let msg = e.to_string();
        assert!(
            msg.contains("forward slashes"),
            "Error message should mention forward slashes, but was: {}",
            msg
        );
    }
}

#[test]
fn test_create_file() {
    let _com = ComScope::new(); // create_file uses basic fs IO but keeping structure
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let fs = LocalFileSystem::new();

    let new_file_path = fs
        .create_file(temp_path, "new_file.txt", None)
        .expect("Failed to create file");

    assert!(new_file_path.exists());
    assert_eq!(new_file_path.file_name().unwrap(), "new_file.txt");
}

#[test]
fn test_rename() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("old_name.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    fs.rename(&file_path, "new_name.txt", None)
        .expect("Failed to rename");

    assert!(!file_path.exists());
    assert!(temp_path.join("new_name.txt").exists());
}

#[test]
fn test_copy_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_copy.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to copy items");

    assert!(file_path.exists()); // Original should still exist
    assert!(dest_dir.join("test_copy.txt").exists());
}

/// 集中複写 / 集中移動（#1479）の宛先名が**シェル転送まで効く**。
///
/// `IFileOperation::CopyItem` / `MoveItem` の `pszCopyName` へ渡す形なので、実 FS で確かめる
/// しかない——モックは「渡した」ことしか見ておらず、**渡した値をシェルが使うか**は別の主張。
///
/// 別フォルダーの同名ファイル 2 件を 1 つの宛先へ運んでも衝突しないこと（本 Issue の目的）が
/// ここで初めて実物として立つ。確認 UI は出ない（衝突しないので `ConflictResolver` を通らない）。
#[test]
fn copy_and_move_place_items_under_the_given_dest_name() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let a = temp_path.join("a");
    let b = temp_path.join("b");
    std::fs::create_dir(&a).expect("create a");
    std::fs::create_dir(&b).expect("create b");
    let from_a = a.join("x.txt");
    let from_b = b.join("x.txt");
    std::fs::write(&from_a, b"a").expect("write a");
    std::fs::write(&from_b, b"b").expect("write b");

    let dest_dir = temp_path.join("out");
    std::fs::create_dir(&dest_dir).expect("create dest");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, true);
    fs.copy_items(
        &[from_a.clone(), from_b.clone()],
        None,
        Some(&[Some("a_x.txt".to_string()), Some("b_x.txt".to_string())]),
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to copy items");

    assert_eq!(
        std::fs::read(dest_dir.join("a_x.txt")).expect("a_x.txt"),
        b"a",
        "畳んだ名前で置かれ、中身は出所のもの"
    );
    assert_eq!(
        std::fs::read(dest_dir.join("b_x.txt")).expect("b_x.txt"),
        b"b",
        "別フォルダーの同名ファイルが衝突せずに並ぶ"
    );
    assert!(!dest_dir.join("x.txt").exists(), "出所の名前では置かれない");

    // 移動も同じ。**コピーだけ直して移動を忘れる**のが対の動詞で最もありがちな落とし方。
    let moved_dest = temp_path.join("moved");
    std::fs::create_dir(&moved_dest).expect("create moved");
    fs.move_items(
        std::slice::from_ref(&from_a),
        None,
        Some(&[Some("a_x.txt".to_string())]),
        &moved_dest,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to move items");

    assert!(moved_dest.join("a_x.txt").exists(), "畳んだ名前で着地する");
    assert!(!from_a.exists(), "出所は消えている");
}

#[test]
fn test_copy_items_to_nonexistent_dest() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source_nonexistent");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_copy.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir = temp_path.join("dest_new");
    // 事前に dest_dir を作成しない

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let result = fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    );

    result.expect("Failed to copy items to nonexistent dest");

    assert!(file_path.exists());
    assert!(dest_dir.join("test_copy.txt").exists());
}

#[test]
fn test_copy_items_to_nonexistent_dest_with_trailing_slash() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source_trailing");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_copy.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir_str = format!("{}\\", temp_path.join("dest_trailing").display());
    let dest_dir = std::path::PathBuf::from(dest_dir_str);

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let result = fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    );

    result.expect("Failed to copy items to nonexistent dest with trailing slash");
}

/// 転送元が既に消えていたら、**理由の分かるエラー**で返すこと（#1720）。
///
/// 名前の形では落とせない（普通の名前）ので、`SHCreateItemFromParsingName` の失敗として
/// 実行時に集まる経路。1 件も queue できないまま `PerformOperations()` を呼ぶと
/// `E_UNEXPECTED`（0x8000FFFF ＝「致命的なエラーです。」）になり、利用者には理由が伝わらない。
///
/// 一覧と実体がずれた選択（他のアプリが消した直後）で普通に起きる状況で、`ItemsNotTransferred`
/// なら「その項目は転送されていない」と名指しで届く。
#[test]
fn test_copy_items_with_a_vanished_source_reports_it() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let dest = temp_dir.path().join("dest");
    std::fs::create_dir(&dest).expect("dest");
    let ghost = temp_dir.path().join("ghost.txt"); // 作らない

    let result = transfer::copy_items(
        std::slice::from_ref(&ghost),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );
    assert!(
        matches!(result, Err(AppError::ItemsNotTransferred(ref names)) if names.contains("ghost.txt")),
        "ItemsNotTransferred で名指しされること: {result:?}"
    );
}

#[test]
fn test_move_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("Failed to create source dir");
    let file_path = source_dir.join("test_move.txt");
    File::create(&file_path).expect("Failed to create file");

    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.move_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to move items");

    assert!(!file_path.exists()); // Original should be gone
    assert!(dest_dir.join("test_move.txt").exists());
}

#[test]
fn test_copy_items_tracked_reports_dest_without_overwrite() {
    // 衝突なしのコピーでは実宛先を捕捉し overwrote=false を返す（#560）。
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("source dir");
    let file_path = source_dir.join("tracked.txt");
    File::create(&file_path).expect("file");
    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let dests = transfer::copy_items(
        std::slice::from_ref(&file_path),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::ASK,
    )
    .expect("tracked copy");

    assert_eq!(dests.len(), 1);
    // 捕捉した実宛先はシェルの長形パス、期待値は tempfile の短縮名パスになり得るため、
    // フルパス文字列ではなく file_name と実体の存在で検証する（CI ランナーの 8.3 名対策）。
    assert_eq!(
        dests[0].dest.file_name().and_then(|n| n.to_str()),
        Some("tracked.txt")
    );
    assert!(dests[0].dest.exists());
    assert!(!dests[0].overwrote);
    assert!(dest_dir.join("tracked.txt").exists());
}

// 上書き判定（事前存在ありの宛先へコピー）は既定では Win32 が OS の確認ダイアログを出し、
// テストがブロックされるため、`preapproved = false` では行わない。判定ロジックは transfer.rs の
// `build_outcomes` 純粋関数の単体テスト（build_outcomes_existing_dest_is_overwrite 等）で検証する。

#[test]
fn copy_items_preapproved_overwrites_without_a_confirmation_dialog() {
    // フォルダー同期（#940）は上書きを実行前に承認済みなので、OS の確認ダイアログを抑止する
    // （`FOF_NOCONFIRMATION`）。抑止できていないとここでテストがブロックし、実アプリでは
    // 「プレビューを承認したのに応答待ちで同期が止まる」状態になる。
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("source dir");
    let file_path = source_dir.join("dup.txt");
    std::fs::write(&file_path, b"NEW").expect("write src");
    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    std::fs::write(dest_dir.join("dup.txt"), b"OLD").expect("write dest");

    let dests = transfer::copy_items(
        std::slice::from_ref(&file_path),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("preapproved copy");

    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"NEW",
        "事前承認済みの上書きは確認を挟まず実行されるべき"
    );
    assert_eq!(dests.len(), 1);
    assert!(dests[0].overwrote, "上書きが起きたことを報告するべき");
}

/// 無人モードの 4 方針が、確認ダイアログを出さずに宛先へ与える結果（#1448）。
///
/// **ダイアログを出してしまうとこのテストはブロックする**ので、「確認を抑止できている」も
/// 同時に測っている（`copy_items_preapproved_overwrites_without_a_confirmation_dialog` と
/// 同じ構え）。宛先の中身まで見るのは、方針を取り違えたときに起きるのが「確認が出る」では
/// なく「違う動作が黙って走る」ことだから——`FOF_NOCONFIRMATION` だけ立てて改名や日時比較の
/// ビットを落としても、内容を見なければ全部「成功」で通ってしまう。
#[test]
fn unattended_policies_land_their_own_result_without_a_dialog() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();

    // 出所を宛先より**新しく**しておく（`KeepNewer` が上書き側へ倒れる向き）。
    //
    // 更新日時は**明示的に**離す。書く順番に頼ると 2 つの書き込みが同じ日時になり
    // （システムクロックの更新間隔は実測でおよそ 15.6ms）、`FOFX_KEEPNEWERFILE` が
    // 「新しくない」と判定して既存を残す——方針の実装ではなく計測の作り方で落ちる。
    let fixture = |name: &str| {
        let temp_dir = TempDir::new().expect("temp dir");
        let source_dir = temp_dir.path().join("source");
        let dest_dir = temp_dir.path().join("dest");
        std::fs::create_dir(&source_dir).expect("source dir");
        std::fs::create_dir(&dest_dir).expect("dest dir");
        let src = source_dir.join(name);
        let dest = dest_dir.join(name);
        std::fs::write(&dest, b"OLD").expect("write dest");
        std::fs::write(&src, b"NEW").expect("write src");
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        let now = std::time::SystemTime::now();
        std::fs::File::options()
            .write(true)
            .open(&dest)
            .expect("open dest")
            .set_modified(now - day * 2)
            .expect("set dest mtime");
        std::fs::File::options()
            .write(true)
            .open(&src)
            .expect("open src")
            .set_modified(now - day)
            .expect("set src mtime");
        (temp_dir, src, dest_dir)
    };

    // 上書き: 宛先の中身が置き換わる。
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
    )
    .expect("overwrite");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"NEW",
        "上書きを選んだのに宛先が古いまま"
    );

    // スキップ: 宛先はそのまま、隣は増えない（改名で代用していないこと）。
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("skip");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"OLD",
        "スキップを選んだのに宛先が書き換わっている"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        1,
        "スキップを選んだのに別名の複製ができている"
    );

    // 両方残す: 宛先はそのまま、別名の 2 件目ができる。
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
    )
    .expect("keep both");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"OLD",
        "両方残すはずが既存を上書きしている"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        2,
        "両方残すはずが 1 件しかない"
    );

    // 新しい方を残す: 出所のほうが新しいので置き換わる。**改名で 2 件にはならない**。
    let (_tmp, src, dest_dir) = fixture("dup.txt");
    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
    )
    .expect("keep newer");
    assert_eq!(
        std::fs::read(dest_dir.join("dup.txt")).expect("read dest"),
        b"NEW",
        "出所のほうが新しいのに残っていない"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        1,
        "新しい方を残すはずが別名の複製ができている"
    );
}

/// 無人モードの上書きで**宛先**がロックされていると、取りこぼしの行が保持者を名指しする
/// （#1348）。
///
/// `COPYENGINE_E_SHARING_VIOLATION_DEST` は Post イベントに `src` しか運んで来ないので、
/// 保持者の照会先は `expected_dest` が組む想定宛先——ここでは自プロセス自身が保持者になる
/// （`share_mode(0)` で開いたまま保持する）。
#[test]
fn unattended_copy_onto_a_locked_dest_names_the_holder() {
    use crate::domain::file_system::{FailureDetail, UnfinishedKind};
    use crate::domain::job_ui::UnattendedPolicy;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    let src = source_dir.join("dup.txt");
    let dest = dest_dir.join("dup.txt");
    std::fs::write(&src, b"NEW").expect("write src");
    std::fs::write(&dest, b"OLD").expect("write dest");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&dest)
        .expect("lock dest");

    let (outcome, _result) = transfer::copy_items_partial(
        std::slice::from_ref(&src),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
        false,
    );

    assert_eq!(
        outcome.unfinished.len(),
        1,
        "ロックした宛先が取りこぼしとして残るはず: {:?}",
        outcome.unfinished
    );
    let item = &outcome.unfinished[0];
    assert_eq!(item.src, src);
    let UnfinishedKind::Failed { detail } = &item.kind else {
        panic!(
            "ロックされた宛先は Failed として報告されるはず: {:?}",
            item.kind
        );
    };
    let FailureDetail::Localized { key, args } = detail else {
        panic!("使用中の詳細は Localized のはず: {detail:?}");
    };
    assert_eq!(*key, transfer::TRANSFER_REPORT_DETAIL_IN_USE_KEY);
    let apps = args
        .iter()
        .find(|(name, _)| *name == "apps")
        .map(|(_, value)| value.clone())
        .expect("apps 引数があるはず");
    let expected_pid = format!("PID {}", std::process::id());
    match apps {
        crate::domain::error::ErrorDetail::Raw(text) => {
            assert!(
                text.contains(&expected_pid),
                "自プロセスが保持者として名指しされるはず: {text}"
            );
        }
        other => panic!("apps は Raw のはず: {other:?}"),
    }
}

/// 無人モードの移動で**転送元**がロックされていると、取りこぼしの行が保持者を名指しする
/// （#1348）。
///
/// `COPYENGINE_E_SHARING_VIOLATION_SRC`（またはそれに相当する in-use コード）は `src` を
/// そのまま照会する経路。
#[test]
fn unattended_move_of_a_locked_source_names_the_holder() {
    use crate::domain::file_system::{FailureDetail, UnfinishedKind};
    use crate::domain::job_ui::UnattendedPolicy;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    let src = source_dir.join("locked.txt");
    std::fs::write(&src, b"NEW").expect("write src");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&src)
        .expect("lock src");

    let (outcome, _result) = transfer::move_items_partial(
        std::slice::from_ref(&src),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
    );

    assert_eq!(
        outcome.unfinished.len(),
        1,
        "ロックした転送元が取りこぼしとして残るはず: {:?}",
        outcome.unfinished
    );
    let item = &outcome.unfinished[0];
    assert_eq!(item.src, src);
    let UnfinishedKind::Failed { detail } = &item.kind else {
        panic!(
            "ロックされた転送元は Failed として報告されるはず: {:?}",
            item.kind
        );
    };
    let FailureDetail::Localized { key, args } = detail else {
        panic!("実測した hr が使用中コードとして扱われなかった（Raw のまま届いた）: {detail:?}");
    };
    assert_eq!(*key, transfer::TRANSFER_REPORT_DETAIL_IN_USE_KEY);
    let apps = args
        .iter()
        .find(|(name, _)| *name == "apps")
        .map(|(_, value)| value.clone())
        .expect("apps 引数があるはず");
    let expected_pid = format!("PID {}", std::process::id());
    match apps {
        crate::domain::error::ErrorDetail::Raw(text) => {
            assert!(
                text.contains(&expected_pid),
                "自プロセスが保持者として名指しされるはず: {text}"
            );
        }
        other => panic!("apps は Raw のはず: {other:?}"),
    }
    assert!(src.exists(), "ロックされた転送元は残る");
}

/// 「新しい方を残す」で**出所のほうが古ければ既存が残る**（#1448）。
///
/// 上の順方向（出所が新しい）と対にして初めて `FOFX_KEEPNEWERFILE` が日時を見ていると言える
/// ——順方向だけだと、`FOF_NOCONFIRMATION` で無条件に上書きしているものと区別が付かない。
/// こちらが上書き側へ倒れると、古いバックアップを新しい実データの上に流し込む事故になる。
#[test]
fn keep_newer_leaves_a_newer_destination_alone() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let src = source_dir.join("dup.txt");
    let dest = dest_dir.join("dup.txt");
    std::fs::write(&src, b"OLD").expect("write src");
    std::fs::write(&dest, b"NEW").expect("write dest");
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();
    std::fs::File::options()
        .write(true)
        .open(&src)
        .expect("open src")
        .set_modified(now - day * 2)
        .expect("set src mtime");
    std::fs::File::options()
        .write(true)
        .open(&dest)
        .expect("open dest")
        .set_modified(now - day)
        .expect("set dest mtime");

    transfer::copy_items(
        std::slice::from_ref(&src),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
    )
    .expect("keep newer");

    assert_eq!(
        std::fs::read(&dest).expect("read dest"),
        b"NEW",
        "宛先のほうが新しいのに上書きされている"
    );
    assert_eq!(
        std::fs::read_dir(&dest_dir).expect("read dir").count(),
        1,
        "残すはずの側を別名で増やしている"
    );
}

/// 既存フォルダーへ運ぶときの 4 方針（#1448）。**粒度がクロス FS 経路と揃っている**こと。
///
/// クロス FS のストリーミング経路は `create_dir` でフォルダーをマージし、衝突したファイル
/// ごとに方針を適用する。ローカルだけがトップレベルのフォルダーごと落とすと、宛先に同名
/// フォルダーが在るというだけで配下が 1 件も運ばれないまま成功で返り、**同じ設定・同じ操作が
/// 宛先の種類で別物になる**。
#[test]
fn unattended_policies_merge_into_an_existing_folder() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();

    // `source/box/{dup.txt, fresh.txt}` と `dest/box/dup.txt` を作る。
    let fixture = || {
        let temp_dir = TempDir::new().expect("temp dir");
        let src_box = temp_dir.path().join("source").join("box");
        let dest_dir = temp_dir.path().join("dest");
        let dest_box = dest_dir.join("box");
        std::fs::create_dir_all(&src_box).expect("source box");
        std::fs::create_dir_all(&dest_box).expect("dest box");
        std::fs::write(dest_box.join("dup.txt"), b"OLD").expect("write dest dup");
        std::fs::write(src_box.join("dup.txt"), b"NEW").expect("write src dup");
        std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");
        (temp_dir, src_box, dest_dir, dest_box)
    };

    // スキップ: 衝突した `dup.txt` は宛先のまま、衝突していない `fresh.txt` は運ばれる。
    let (_tmp, src_box, dest_dir, dest_box) = fixture();
    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("skip");
    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dup"),
        b"OLD",
        "衝突したファイルを上書きしている"
    );
    assert!(
        dest_box.join("fresh.txt").exists(),
        "衝突していないファイルまで落としている（フォルダーごとスキップしていないか）"
    );

    // 上書き: マージして衝突ファイルを置き換える。
    let (_tmp, src_box, dest_dir, dest_box) = fixture();
    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Overwrite),
    )
    .expect("overwrite");
    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dup"),
        b"NEW"
    );
    assert!(dest_box.join("fresh.txt").exists());
}

/// 「両方残す」も既存フォルダーへマージし、**改名されるのはファイルだけ**（#1448）。
///
/// `FOF_RENAMEONCOLLISION` は素で渡すと**フォルダーを丸ごと別名で作り、既存には 1 件も
/// 足さない**（実機実測で発覚。`box` が在ると `box - コピー` ができて `box\fresh.txt` は
/// 作られない）。`expand_colliding_folders` が衝突したフォルダーを開いて葉をシェルへ渡す
/// ことで、他の方針と同じマージ粒度へ揃えている。
///
/// **別名の綴りは照合しない。** OS とロケールが決めるもので、日本語 Windows の実測は
/// `dup - コピー.txt`、同じ環境の OS 確認ダイアログが名乗る綴りは `dup (2).txt` と、
/// 両者すら一致しなかった。見るのは「既存はそのまま」「マージされた」「1 件増えた」の 3 点。
#[test]
fn keep_both_merges_and_renames_only_the_colliding_file() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    std::fs::write(dest_box.join("dup.txt"), b"OLD").expect("write dest dup");
    std::fs::write(src_box.join("dup.txt"), b"NEW").expect("write src dup");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");

    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
    )
    .expect("keep both");

    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dup"),
        b"OLD",
        "既存を上書きしている"
    );
    assert!(
        dest_box.join("fresh.txt").exists(),
        "既存フォルダーへマージしていない（フォルダーごと別名にしていないか）"
    );
    let folders = std::fs::read_dir(&dest_dir)
        .expect("read dest")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(folders, 1, "フォルダーを別名で増やしている");
    // 衝突した `dup.txt` のぶんだけ増える（既存 1 + 改名 1 + 新規 1）。
    let files = std::fs::read_dir(&dest_box)
        .expect("read dest box")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .count();
    assert_eq!(files, 3, "衝突したファイルが別名で残っていない");
}

/// 「新しい方を残す」は**マージする**（#1448。上と対にして粒度の違いを固定する）。
///
/// `FOFX_KEEPNEWERFILE` は改名ではなく日時比較なので、既存フォルダーへ配下を混ぜたうえで
/// ファイルごとに新しい側を残す。ここが `FOF_RENAMEONCOLLISION` と同じ挙動なら、方針の
/// 写像が 1 つに畳まれている。
#[test]
fn keep_newer_merges_into_a_colliding_folder() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    let dest_dup = dest_box.join("dup.txt");
    let src_dup = src_box.join("dup.txt");
    std::fs::write(&dest_dup, b"OLD").expect("write dest dup");
    std::fs::write(&src_dup, b"NEW").expect("write src dup");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");
    // 日時は明示的に離す（書く順に頼ると同じ日時になりうる。同ファイルの他のテスト参照）。
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();
    std::fs::File::options()
        .write(true)
        .open(&dest_dup)
        .expect("open dest dup")
        .set_modified(now - day * 2)
        .expect("set dest mtime");
    std::fs::File::options()
        .write(true)
        .open(&src_dup)
        .expect("open src dup")
        .set_modified(now - day)
        .expect("set src mtime");

    transfer::copy_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
    )
    .expect("keep newer");

    assert_eq!(
        std::fs::read(&dest_dup).expect("read dup"),
        b"NEW",
        "出所のほうが新しいのに残っていない"
    );
    assert!(
        dest_box.join("fresh.txt").exists(),
        "既存フォルダーへマージしていない"
    );
    let folders = std::fs::read_dir(&dest_dir)
        .expect("read dest")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(folders, 1, "フォルダーを別名で増やしている");
}

/// 移動でも同じ方針が効く（#1448）。フラグ写像は copy と共有だが、`move_items` の経路が
/// 方針を渡していなければここで落ちる。
///
/// **スキップした項目が出所に残る**ことも見る——移動は「運んで消す」なので、運ばなかった
/// ものが消えていたらそれは消失である。
#[test]
fn unattended_skip_keeps_the_source_of_what_it_did_not_move() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let hit = source_dir.join("hit.txt");
    let fresh = source_dir.join("fresh.txt");
    std::fs::write(dest_dir.join("hit.txt"), b"OLD").expect("write dest");
    std::fs::write(&hit, b"NEW").expect("write hit");
    std::fs::write(&fresh, b"NEW").expect("write fresh");

    transfer::move_items(
        &[hit.clone(), fresh.clone()],
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("スキップした項目は取りこぼしとして報告しない");

    assert!(hit.exists(), "運ばなかった項目を出所から消している");
    assert_eq!(
        std::fs::read(dest_dir.join("hit.txt")).expect("read dest"),
        b"OLD"
    );
    assert!(!fresh.exists(), "運んだ項目が出所に残っている");
    assert!(dest_dir.join("fresh.txt").exists());
}

/// **別名で運んだフォルダーの配下の行は、別名の下を指す**（#2246）。
///
/// 別名でコピー（#1473）はフォルダーにも効く。宛先に既に在る別名の器 `dest\renamed` へ
/// 無人モードのスキップでマージし、その中で衝突した `hit.txt` を外すと、一覧に 1 行残る。その行の
/// `rel_dir` が実名 `box` から始まると、再試行は別名で作った `dest\renamed\` ではなく
/// 存在しない `dest\box\` を作ってそこへ落ちる。
#[test]
fn renamed_folder_skip_rows_are_placed_under_the_dest_name() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_renamed = dest_dir.join("renamed");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_renamed).expect("dest renamed");
    let hit = src_box.join("hit.txt");
    std::fs::write(&hit, b"NEW").expect("write hit");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write fresh");
    std::fs::write(dest_renamed.join("hit.txt"), b"OLD").expect("write dest hit");

    let (outcome, result) = transfer::copy_items_partial(
        std::slice::from_ref(&src_box),
        Some(&[Some("renamed".to_string())]),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
        false,
    );
    result.expect("スキップした項目は取りこぼしとして報告しない");

    // 前提: 別名の器へマージされ、実名の器は作られていない。
    assert!(dest_renamed.join("fresh.txt").exists());
    assert!(!dest_dir.join("box").exists(), "実名の器を作っている");

    let row = outcome
        .unfinished
        .iter()
        .find(|u| u.name == "hit.txt")
        .unwrap_or_else(|| {
            panic!(
                "スキップした hit.txt が一覧に無い: {:?}",
                outcome.unfinished
            )
        });
    assert_eq!(row.top_src, src_box, "owner は投入したフォルダー");
    assert_eq!(
        row.rel_dir,
        vec!["renamed".to_string()],
        "置き場所の先頭は器が宛先で名乗る名前"
    );
}

/// **シェルが実際に書いた `(出所, 実宛先)` が、配下を含めて `verify_pairs` に載る**（#1387）。
///
/// ファイル 1 件と、配下に 2 件を持つフォルダーをコピーし、3 ファイルの対が実宛先つきで
/// 揃うことを見る。捕捉を `None`/空にする変異、配下を落とす変異（トップレベルだけ積む）で落ちる。
/// フォルダー自身の対も入りうる（絞り込みは検証側）ので、数でなく「含む」で見る。
#[test]
fn copy_items_partial_reports_every_written_file_in_verify_pairs() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    let folder = src_dir.join("box");
    std::fs::create_dir_all(&folder).expect("source box");
    std::fs::create_dir_all(&dest_dir).expect("dest");
    let solo = src_dir.join("solo.txt");
    let a = folder.join("a.txt");
    let b = folder.join("b.txt");
    for p in [&solo, &a, &b] {
        std::fs::write(p, b"DATA").expect("write source file");
    }

    let (outcome, result) = transfer::copy_items_partial(
        &[solo.clone(), folder.clone()],
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(crate::domain::job_ui::UnattendedPolicy::Skip),
        true,
    );
    result.expect("コピーは成功するはず");

    let pairs = outcome
        .verify_pairs
        .expect("ローカル転送は着地を名指せるので Some");
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    for (src, dest) in [
        (&solo, dest_dir.join("solo.txt")),
        (&a, dest_dir.join("box").join("a.txt")),
        (&b, dest_dir.join("box").join("b.txt")),
    ] {
        assert!(
            pairs
                .iter()
                .any(|p| lower(&p.src) == lower(src) && lower(&p.dest) == lower(&dest)),
            "({}, {}) が verify_pairs に無い: {pairs:?}",
            src.display(),
            dest.display()
        );
        assert!(dest.exists(), "前提: 実際に書かれている");
    }
    // 配下の対は、一覧の再試行が元の階層へ戻せる材料を持つ（未完了の行と同じ帰属）。
    // `from_paths` で組むと `top_src` が自分・`rel_dir` が空になり、再試行が宛先の直下へ置き直す。
    let inner = pairs
        .iter()
        .find(|p| lower(&p.src) == lower(&a))
        .expect("配下の a.txt");
    assert_eq!(lower(&inner.top_src), lower(&folder));
    assert_eq!(inner.rel_dir, vec!["box".to_string()]);
    assert_eq!(inner.name, "a.txt");
}

/// 検証を要求しないコピーは、着地の対を組まない（`None`）。旗を無視して常に組む変異で落ちる
/// ——検証しない転送に、捕捉した全件の帰属計算（NAS では `match_key` の往復）を払わせてしまう。
#[test]
fn copy_items_partial_without_verify_builds_no_pairs() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir_all(&src_dir).expect("source");
    std::fs::create_dir_all(&dest_dir).expect("dest");
    let solo = src_dir.join("solo.txt");
    std::fs::write(&solo, b"DATA").expect("write source file");

    let (outcome, result) = transfer::copy_items_partial(
        std::slice::from_ref(&solo),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(crate::domain::job_ui::UnattendedPolicy::Skip),
        false,
    );
    result.expect("コピーは成功するはず");

    assert!(
        dest_dir.join("solo.txt").exists(),
        "前提: 実際に書かれている"
    );
    assert!(outcome.verify_pairs.is_none());
}

/// 「両方残す」で**シェルが器ごと別名で作った**フォルダーを運び、配下の 1 件を失敗させる
/// （#2257）。`prepare` が衝突の形（宛先側の既存物・出所の作り）を決める。
///
/// `spell` は投入する出所の表記（実体は同じ `box`）。シェルが報告する表記と違う綴りで
/// 渡しても owner が引けることを見るのに使う。
///
/// 返すのは `(宛先フォルダー, 実宛先の名前, 失敗行の rel_dir)`。改名の綴りは OS とロケールが
/// 決めるので、実宛先の名前は `dests`（捕捉）から採って比べる。
fn keep_both_renamed_box_with_a_failed_descendant(
    spell: impl FnOnce(&Path) -> PathBuf,
    prepare: impl FnOnce(&Path, &Path, &Path),
) -> (TempDir, PathBuf, String, Vec<String>) {
    use crate::domain::job_ui::UnattendedPolicy;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let content = temp_dir.path().join("content");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir_all(content.join("inner")).expect("content");
    std::fs::create_dir_all(src_box.parent().unwrap()).expect("source");
    std::fs::create_dir_all(&dest_dir).expect("dest");
    std::fs::write(content.join("ok.txt"), b"x").expect("write ok");
    std::fs::write(content.join("inner").join("locked.txt"), b"x").expect("write locked");
    prepare(&content, &src_box, &dest_dir);
    // 共有を一切許さない handle を開いたままにする＝シェルは読めずに失敗する。
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(src_box.join("inner").join("locked.txt"))
        .expect("lock");

    let submitted = spell(&src_box);
    let (outcome, result) = transfer::copy_items_partial(
        std::slice::from_ref(&submitted),
        None,
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
        false,
    );
    assert!(result.is_err(), "前提: ロックした 1 件が失敗として返る");

    // 前提: シェルが器を別名で作った（捕捉した実宛先が要求した `box` でない）。
    let placed = outcome
        .dests
        .iter()
        .find(|d| d.src == submitted)
        .unwrap_or_else(|| panic!("器の実宛先を捕捉していない: {:?}", outcome.dests));
    let placed_name = placed
        .dest
        .file_name()
        .expect("実宛先の名前")
        .to_string_lossy()
        .into_owned();
    assert_ne!(placed_name, "box", "前提: シェルが器を別名で作っていない");
    assert!(
        dest_dir.join(&placed_name).join("ok.txt").exists(),
        "前提: 運べた側は別名の器の中にある"
    );

    let row = outcome
        .unfinished
        .iter()
        .find(|u| u.name == "locked.txt")
        .unwrap_or_else(|| panic!("失敗した locked.txt が一覧に無い: {:?}", outcome.unfinished));
    assert_eq!(row.top_src, submitted, "owner は投入したフォルダー");
    let rel_dir = row.rel_dir.clone();
    (temp_dir, dest_dir, placed_name, rel_dir)
}

/// **出所フォルダー × 宛先ファイル**の衝突（#2257）。両側がフォルダーでないので
/// `expand_colliding_folders` は降りず、シェルが器を別名で作る。行が `box` から始まると、
/// 再試行は宛先の**ファイル** `box` の下を掘ろうとして失敗する。
#[test]
fn keep_both_rows_under_a_folder_renamed_past_a_file_use_the_real_name() {
    let (_tmp, dest_dir, placed_name, rel_dir) = keep_both_renamed_box_with_a_failed_descendant(
        Path::to_path_buf,
        |content, src_box, dest_dir| {
            std::fs::rename(content, src_box).expect("move content into box");
            std::fs::write(dest_dir.join("box"), b"FILE").expect("dest file");
        },
    );
    assert_eq!(rel_dir, vec![placed_name.clone(), "inner".to_string()]);
    assert!(dest_dir.join(&placed_name).join("inner").is_dir());
}

/// 上と同じ形を、**出所を実体と違う大文字小文字で渡して**運ぶ（PR#2259 のレビュー）。
/// シェルが報告する失敗行は実際の綴り（`...\source\box\inner\locked.txt`）で届くので、
/// 投入した `...\SOURCE\BOX` との文字どおりの包含では owner が見つからない。`match_key` で
/// 引けないと `top_src` が投入した項目と食い違い、再試行がこの行を捨てる。
#[test]
fn keep_both_rows_find_their_owner_when_the_source_is_spelled_differently() {
    let (_tmp, _dest_dir, placed_name, rel_dir) = keep_both_renamed_box_with_a_failed_descendant(
        // `<temp>\source\box` → `<temp>\SOURCE\BOX`（実体は同じ）。
        |src_box| {
            src_box
                .parent()
                .unwrap()
                .with_file_name("SOURCE")
                .join("BOX")
        },
        |content, src_box, dest_dir| {
            std::fs::rename(content, src_box).expect("move content into box");
            std::fs::write(dest_dir.join("box"), b"FILE").expect("dest file");
        },
    );
    assert_eq!(rel_dir, vec![placed_name, "inner".to_string()]);
}

/// **出所がジャンクション × 宛先に同名フォルダー**の衝突（#2257）。reparse point には
/// 降りない（#1516）のでマージされず、シェルが器を別名で作って中身を写す。行が `box` から
/// 始まると、再試行は**利用者の既存 `dest\box\` へ黙って混ざる**——いちばん害の大きい形。
#[test]
fn keep_both_rows_under_a_renamed_junction_do_not_point_into_the_existing_folder() {
    let (_tmp, dest_dir, placed_name, rel_dir) = keep_both_renamed_box_with_a_failed_descendant(
        Path::to_path_buf,
        |content, src_box, dest_dir| {
            crate::tests::links::make_junction(src_box, content);
            std::fs::create_dir(dest_dir.join("box")).expect("dest box");
            std::fs::write(dest_dir.join("box").join("mine.txt"), b"MINE").expect("mine");
        },
    );
    assert_eq!(rel_dir, vec![placed_name.clone(), "inner".to_string()]);
    assert!(
        !dest_dir.join("box").join("inner").exists(),
        "前提: 既存の box には何も足していない"
    );
}

/// 既存フォルダーへ**移動**したとき、空になった出所フォルダーが残らない（PR#1909 の P2）。
///
/// マージのために降りたフォルダーは子だけが `MoveItem` に積まれ、フォルダー自身は移動され
/// ない。始末しないと全部運び終えても空の殻が出所に残り、利用者からは**移動したのにコピー
/// されただけ**に見える。
#[test]
fn moving_into_an_existing_folder_leaves_no_empty_source() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    // 衝突が 1 件も無いので、降りた先の子は全部運ばれて出所は空になる。
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");
    std::fs::write(dest_box.join("other.txt"), b"OLD").expect("write dest other");

    transfer::move_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("move");

    assert!(dest_box.join("fresh.txt").exists(), "子が運ばれていない");
    assert!(
        dest_box.join("other.txt").exists(),
        "宛先に元からあったものを消している"
    );
    assert!(
        !src_box.exists(),
        "空になった出所フォルダーが残っている（移動がコピー相当に見える）"
    );
}

/// **スキップした子が残っている出所フォルダーは消さない**（PR#1909 の P2）。
///
/// ここを `remove_dir_all` などで畳むと、利用者が「運ばない」と決めたファイルごと消える。
/// `remove_dir` は空でなければ失敗するので、判定を足さずにこの不変条件が成立する——
/// **その成立を測る**のがこのテスト。
#[test]
fn moving_keeps_a_source_folder_that_still_holds_a_skipped_child() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let src_box = temp_dir.path().join("source").join("box");
    let dest_dir = temp_dir.path().join("dest");
    let dest_box = dest_dir.join("box");
    std::fs::create_dir_all(&src_box).expect("source box");
    std::fs::create_dir_all(&dest_box).expect("dest box");
    std::fs::write(dest_box.join("dup.txt"), b"OLD").expect("write dest dup");
    std::fs::write(src_box.join("dup.txt"), b"NEW").expect("write src dup");
    std::fs::write(src_box.join("fresh.txt"), b"NEW").expect("write src fresh");

    transfer::move_items(
        std::slice::from_ref(&src_box),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("move");

    assert!(
        src_box.join("dup.txt").exists(),
        "スキップした子を消している"
    );
    assert_eq!(
        std::fs::read(src_box.join("dup.txt")).expect("read skipped"),
        b"NEW"
    );
    assert!(
        !src_box.join("fresh.txt").exists(),
        "運んだ子が出所に残っている"
    );
    assert!(dest_box.join("fresh.txt").exists());
    assert_eq!(
        std::fs::read(dest_box.join("dup.txt")).expect("read dest dup"),
        b"OLD",
        "衝突した宛先を上書きしている"
    );
}

/// スキップは**衝突する項目だけ**を落とす（#1448）。
///
/// 衝突していない項目まで落ちると、無人モードの一括コピーが「成功したのに何も運ばれない」に
/// なる。落とした項目を取りこぼし（`ItemsNotTransferred` #1720）として報せないことも同時に
/// 見る——利用者が選んだとおりに転送しなかったのであって、失敗ではない。
#[test]
fn unattended_skip_drops_only_the_colliding_item() {
    use crate::domain::job_ui::UnattendedPolicy;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let hit = source_dir.join("hit.txt");
    let fresh = source_dir.join("fresh.txt");
    std::fs::write(dest_dir.join("hit.txt"), b"OLD").expect("write dest");
    std::fs::write(&hit, b"NEW").expect("write hit");
    std::fs::write(&fresh, b"NEW").expect("write fresh");

    let dests = transfer::copy_items(
        &[hit, fresh],
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(UnattendedPolicy::Skip),
    )
    .expect("スキップした項目は取りこぼしとして報告しない");

    assert_eq!(
        std::fs::read(dest_dir.join("hit.txt")).expect("read hit"),
        b"OLD",
        "衝突した項目は運ばない"
    );
    assert!(
        dest_dir.join("fresh.txt").exists(),
        "衝突していない項目は運ぶ"
    );
    assert_eq!(dests.len(), 1, "実績に載るのは実際に運んだ 1 件だけ");
}

/// ローカル転送（`IFileOperation`）が転送速度・残り時間の材料になる実バイト進捗を
/// 通知することを確かめる（#904）。
///
/// `IFileOperation` 自身はバイト数を教えず `UpdateProgress` の作業単位しかくれないので、
/// 通知側が「トップレベルの実サイズ合計 × 進捗比率」へ写している。これが壊れると
/// 進捗ダイアログのバイトバーと速度表示が同時に無言で死ぬ。
#[test]
fn copy_items_reports_real_byte_progress_for_plain_files() {
    use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
    use std::sync::{Arc, Mutex};

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&source_dir).expect("source dir");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    // 32 KiB（作業単位の粒度）を上回る大きさにして、完了以外の中間通知も出させる。
    let sizes = [4 * 1024 * 1024usize, 2 * 1024 * 1024];
    let srcs: Vec<PathBuf> = sizes
        .iter()
        .enumerate()
        .map(|(i, size)| {
            let p = source_dir.join(format!("f{i}.bin"));
            std::fs::write(&p, vec![7u8; *size]).expect("write src");
            p
        })
        .collect();
    let expected_total: u64 = sizes.iter().map(|s| *s as u64).sum();

    let seen: Arc<Mutex<Vec<(u64, u64, ByteProgressScope)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb = move |info: ProgressInfo| {
        sink.lock()
            .unwrap()
            .push((info.total_bytes, info.processed_bytes, info.byte_scope));
    };
    let logged: &(dyn Fn(ProgressInfo) + Send + Sync) = &cb;

    // 総量の算出は平坦な転送でも別スレッドなので（#1234。トップレベルの stat すら
    // 転送開始の手前に置かない）、量で競争に勝たせるのではなく確定を待ってから転送する
    // （#2312: 負荷下では走査スレッドの起動がコピー全体より遅れ、全通知が `Calculating` になった）。
    let settled = total_bytes::settle_scans_before_transfer();
    transfer::copy_items(
        &srcs,
        &dest_dir,
        None,
        Some(logged),
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");

    // 縫い目が効かないと（`ScanGuard::start` が別スレッドへ移った等）競争へ戻るが、無負荷では
    // 走査が勝つので下の表明は緑のまま。待った回数で直接押さえる。
    assert_eq!(settled.waited(), 1, "走査の確定を待たずに転送している");
    let rows = seen.lock().unwrap().clone();
    assert!(
        rows.iter().all(|r| r.2 != ByteProgressScope::Calculating),
        "走査の確定を待たずに転送している: {rows:?}"
    );
    let with_bytes: Vec<_> = rows.iter().filter(|r| r.0 > 0).collect();
    assert!(
        !with_bytes.is_empty(),
        "バイト進捗がまったく通知されていない: {rows:?}"
    );
    for (total, processed, scope) in &with_bytes {
        assert_eq!(*total, expected_total, "総バイト数が実サイズ合計と違う");
        assert_eq!(
            *scope,
            ByteProgressScope::Job,
            "ジョブ全体の量なので Job スコープでなければ残り時間を出せない"
        );
        assert!(processed <= total, "処理済みが総量を超えている");
    }
    assert_eq!(
        with_bytes.last().map(|r| r.1),
        Some(expected_total),
        "最後の通知で総バイト数に到達していない: {with_bytes:?}"
    );
}

/// フォルダーが混ざる転送でも、配下を走査して総バイト量を求め、速度・残り時間の材料に
/// なる `Job` スコープのバイト進捗を通知する（#1234）。
///
/// **ファイルとフォルダーを混ぜて渡すのが要点**。フォルダー単独だと `metadata().len()` が
/// 0 を返すので、配下を数えていなくても「トップレベルの合計 0」と区別が付かない。ここでは
/// 素のファイル 8 MiB とフォルダー配下 4 MiB を混ぜ、**合計 12 MiB** を要求している。
///
/// 走査は別スレッドなので、確定は転送開始より後になりうる（それが #1234 の狙い）。
/// 実転送との競争は負荷下で走査が負ける（#2312: 走査スレッドの起動だけでコピー全体より
/// 遅れた）ので、ここでは確定を待ってから転送し、配下まで数えた総量への写像だけを見る。
/// `Calculating` からの切り替わりは `progress_sink` 側のユニットテストが決定的に固定している。
#[test]
fn copy_items_reports_byte_progress_for_a_tree() {
    use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
    use std::sync::{Arc, Mutex};

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let source_dir = temp_dir.path().join("source");
    let dest_dir = temp_dir.path().join("dest");
    let tree = source_dir.join("tree");
    let nested = tree.join("nested");
    std::fs::create_dir_all(&nested).expect("tree");
    std::fs::create_dir(&dest_dir).expect("dest dir");
    // 配下は 1 段深いところに置き、トップレベルの直下だけを数えていないことも見る。
    std::fs::write(nested.join("inner.bin"), vec![7u8; 4 * 1024 * 1024]).expect("write inner");
    let plain = source_dir.join("plain.bin");
    std::fs::write(&plain, vec![7u8; 8 * 1024 * 1024]).expect("write plain");
    let expected_total = 12 * 1024 * 1024u64;

    let seen: Arc<Mutex<Vec<(u64, u64, ByteProgressScope)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb = move |info: ProgressInfo| {
        sink.lock()
            .unwrap()
            .push((info.total_bytes, info.processed_bytes, info.byte_scope));
    };
    let logged: &(dyn Fn(ProgressInfo) + Send + Sync) = &cb;

    let settled = total_bytes::settle_scans_before_transfer();
    transfer::copy_items(
        &[plain.clone(), tree.clone()],
        &dest_dir,
        None,
        Some(logged),
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");

    assert_eq!(settled.waited(), 1, "走査の確定を待たずに転送している");
    let rows = seen.lock().unwrap().clone();
    assert!(
        rows.iter().all(|r| r.2 != ByteProgressScope::Calculating),
        "走査の確定を待たずに転送している: {rows:?}"
    );
    let with_bytes: Vec<_> = rows.iter().filter(|r| r.0 > 0).collect();
    assert!(
        !with_bytes.is_empty(),
        "フォルダーを含む転送でバイト進捗がまったく通知されていない: {rows:?}"
    );
    for (total, processed, scope) in &with_bytes {
        assert_eq!(
            *total, expected_total,
            "総バイト数が配下まで数えた実サイズ合計と違う"
        );
        assert_eq!(
            *scope,
            ByteProgressScope::Job,
            "ジョブ全体の量なので Job スコープでなければ残り時間を出せない"
        );
        assert!(processed <= total, "処理済みが総量を超えている");
    }
    assert_eq!(
        with_bytes.last().map(|r| r.1),
        Some(expected_total),
        "最後の通知で総バイト数に到達していない: {with_bytes:?}"
    );
}

#[test]
fn test_move_items_tracked_reports_dest() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp dir");
    let temp_path = temp_dir.path();
    let source_dir = temp_path.join("source");
    std::fs::create_dir(&source_dir).expect("source dir");
    let file_path = source_dir.join("mv.txt");
    File::create(&file_path).expect("file");
    let dest_dir = temp_path.join("dest");
    std::fs::create_dir(&dest_dir).expect("dest dir");

    let dests = transfer::move_items(
        std::slice::from_ref(&file_path),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::ASK,
    )
    .expect("tracked move");

    assert_eq!(dests.len(), 1);
    assert!(!dests[0].overwrote);
    assert!(!file_path.exists());
    assert!(dest_dir.join("mv.txt").exists());
}

#[test]
fn copy_tracked_existing_folder_merges_keeping_dest_only_files() {
    // 同名フォルダーへのコピーは Explorer 同様 OS がマージする（#576）。宛先フォルダー固有の
    // ファイル（コピー元に無いもの）は温存され、コピー元のファイルが追加される。内部ファイルは
    // 衝突しない（keep.txt と new.txt）ため OS の上書き確認は出ずテストはブロックしない。
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("temp");
    let temp_path = temp_dir.path();

    // コピー元: src/folder/new.txt
    let src_folder = temp_path.join("src").join("folder");
    std::fs::create_dir_all(&src_folder).expect("src folder");
    std::fs::write(src_folder.join("new.txt"), b"NEW").expect("write new");

    // 宛先: dest/folder/keep.txt（宛先フォルダー固有のファイル）
    let dest_dir = temp_path.join("dest");
    let dest_folder = dest_dir.join("folder");
    std::fs::create_dir_all(&dest_folder).expect("dest folder");
    std::fs::write(dest_folder.join("keep.txt"), b"KEEP").expect("write keep");

    let dests = transfer::copy_items(
        std::slice::from_ref(&src_folder),
        &dest_dir,
        None,
        None,
        None,
        transfer::ConflictHandling::ASK,
    )
    .expect("tracked copy");

    // マージされ、宛先固有の keep.txt は残り、コピー元の new.txt が加わる。
    assert!(
        dest_folder.join("keep.txt").exists(),
        "宛先フォルダー固有のファイルはマージで温存されるべき (#576)"
    );
    assert!(
        dest_folder.join("new.txt").exists(),
        "コピー元のファイルはマージで追加されるべき"
    );
    // 同名フォルダーへのマージは overwrote=true（旧内容を失い得るため Undo 対象外）。
    assert_eq!(dests.len(), 1);
    assert!(dests[0].overwrote);
}

#[test]
fn test_delete_items() {
    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("test_delete.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&file_path));
    result.expect("Failed to delete items");

    // Wait a bit for async operation? IFileOperation PerformOperations is synchronous usually.
    assert!(!file_path.exists());
}

/// 完全削除（#862）はごみ箱を経由せずファイル・フォルダーを消す。
#[test]
fn test_delete_items_permanently() {
    // ローカル FS は FOF_ALLOWUNDO を外せるため恒久削除を宣言する。
    assert!(LocalFileSystem::new().supports_permanent_delete());
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let file_path = temp_path.join("permanent.txt");
    std::fs::write(&file_path, "bye").expect("Failed to create file");

    let sub_dir = temp_path.join("permanent_dir");
    std::fs::create_dir(&sub_dir).expect("Failed to create dir");
    std::fs::write(sub_dir.join("child.txt"), "bye").expect("Failed to create child file");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(
        &[file_path.clone(), sub_dir.clone()],
        None,
        None,
        None,
        None,
    )
    .expect("Failed to permanently delete");

    assert!(!file_path.exists());
    assert!(!sub_dir.exists());
}

/// 恒久削除で 1 件だけをロック中に消そうとすると `ItemsNotDeletedInUse` で失敗し、
/// ファイルは残る（#1348）。
#[test]
fn permanently_deleting_a_single_locked_item_is_not_ok() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let locked = temp_path.join("locked.txt");
    std::fs::write(&locked, "bye").expect("Failed to create file");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let result = fs.delete_items_permanently(std::slice::from_ref(&locked), None, None, None, None);

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!("ロック中の恒久削除は使用中として名指しで失敗するはず: {result:?}");
    };
    assert!(names.contains("locked.txt"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
    assert!(locked.exists(), "ロックされた項目は残る");
}

#[test]
fn test_update_last_modified() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("test_timestamp.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();

    // Define a time clearly in the past/future
    // Note: Windows FILETIME resolution is high, but SystemTime might vary.
    // Let's use SystemTime::now() + 1 hour.
    let new_time = SystemTime::now() + std::time::Duration::from_secs(3600);

    fs.update_timestamps(&file_path, None, Some(new_time), None, None)
        .expect("Failed to update last modified time");

    let metadata = std::fs::metadata(&file_path).expect("Failed to get metadata");
    let modified = metadata.modified().expect("Failed to get modified time");

    // Check difference. It should be very close to new_time.
    let diff = modified
        .duration_since(new_time)
        .unwrap_or_else(|e| e.duration());

    assert!(diff.as_secs() < 2, "Time difference too large: {:?}", diff);

    // Test Directory
    let dir_path = temp_path.join("test_timestamp_dir");
    std::fs::create_dir(&dir_path).expect("Failed to create dir");

    let new_time_dir = SystemTime::now() - std::time::Duration::from_secs(3600);
    fs.update_timestamps(&dir_path, None, Some(new_time_dir), None, None)
        .expect("Failed to update dir last modified time");

    let metadata_dir = std::fs::metadata(&dir_path).expect("Failed to get dir metadata");
    let modified_dir = metadata_dir
        .modified()
        .expect("Failed to get dir modified time");

    let diff_dir = modified_dir
        .duration_since(new_time_dir)
        .unwrap_or_else(|e| e.duration());

    assert!(
        diff_dir.as_secs() < 2,
        "Dir time difference too large: {:?}",
        diff_dir
    );
}

#[test]
fn test_read_timestamps_roundtrips_created_and_modified() {
    // update_timestamps で設定した作成/更新日時を read_timestamps で読み戻せる（#939）。
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file_path = temp_dir.path().join("ts.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let created = SystemTime::now() - std::time::Duration::from_secs(7200);
    let modified = SystemTime::now() - std::time::Duration::from_secs(3600);
    fs.update_timestamps(&file_path, Some(created), Some(modified), None, None)
        .expect("Failed to set timestamps");

    let read = fs
        .read_timestamps(&file_path)
        .expect("Failed to read timestamps");

    let c_diff = read
        .created
        .expect("created should be present")
        .duration_since(created)
        .unwrap_or_else(|e| e.duration());
    assert!(c_diff.as_secs() < 2, "created diff too large: {:?}", c_diff);

    let m_diff = read
        .modified
        .expect("modified should be present")
        .duration_since(modified)
        .unwrap_or_else(|e| e.duration());
    assert!(
        m_diff.as_secs() < 2,
        "modified diff too large: {:?}",
        m_diff
    );
}

#[test]
fn test_duplicate_item() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let new_name = "duplicate.txt";

    fs.duplicate_item(&file_path, temp_path, new_name, None, None)
        .1
        .expect("Failed to duplicate item");

    assert!(file_path.exists()); // Original should exist
    assert!(temp_path.join(new_name).exists()); // Duplicate should exist
}

/// #2066: 中止の旗は複製の**内部**（シェル転送）にも届き、`OperationCancelled` で終わって
/// 宛先を作らないこと。
///
/// 旗を先に立てて渡す——sink の最初のコールバックで中断されるので、複製の中身の大きさに
/// 依らず決定的。`ProgressSink` を `Advise` していなかった以前の実装では旗を見る場が無く、
/// `Ok` で宛先ができる（ジョブ一覧の「ジョブを中止」が 2 GB でも 20000 件でも効かなかった形）。
///
/// 結末が `Err(cancelled)` で来るか `Ok` + `GetAnyOperationsAborted` で来るかはシェルの都合で、
/// どちらでも `OperationCancelled` に畳む（本体の doc）。ここではその外側だけを固定する。
#[test]
fn duplicate_item_stops_when_the_cancel_flag_is_raised() {
    use std::sync::atomic::AtomicBool;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    std::fs::write(&file_path, b"payload").expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let cancel = AtomicBool::new(true);
    let (made, res) =
        fs.duplicate_item(&file_path, temp_path, "duplicate.txt", None, Some(&cancel));

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "旗が立っていれば中止で終わること: {res:?}"
    );
    assert_eq!(made, None, "旗を先に立てているので何も作らない");
    assert!(file_path.exists(), "出所は無傷");
    assert!(
        !temp_path.join("duplicate.txt").exists(),
        "中止した複製は宛先を作らない"
    );

    // 対照: 旗が伏せてあれば同じ呼び出しが複製を作る（旗の有無だけが差）。
    cancel.store(false, std::sync::atomic::Ordering::Relaxed);
    let (made, res) =
        fs.duplicate_item(&file_path, temp_path, "duplicate.txt", None, Some(&cancel));
    res.expect("旗が伏せてあれば複製できること");
    assert!(temp_path.join("duplicate.txt").exists());
    assert_eq!(
        made,
        Some(temp_path.join("duplicate.txt")),
        "成功なら生成物のパスを返すこと"
    );
}

/// #2066（PR#2067 レビュー P1）: **前から在った宛先**へは複製しない——`AlreadyExists` で返し、
/// 生成物も無く、既存の項目は無傷。
///
/// 名前入力ダイアログは既存名を弾かないので、ここで止めないとシェルの上書き確認へ届き、
/// 「置き換える」を選ばれると前から在った項目を生成物として記録して Undo がごみ箱へ送る。
/// 他の FS（S3 / WebDAV / Graph）の複製も既存名を拒むので、ローカルだけ上書きできる形にしない。
/// 検査を外す変異では、シェルが上書き確認を出すか（owner 無しなので既定で置き換え）宛先が
/// 上書きされて赤。
#[test]
fn duplicate_item_refuses_a_dest_that_existed_before_the_call() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    std::fs::write(&file_path, b"payload").expect("Failed to create file");
    let existing = temp_path.join("taken.txt");
    std::fs::write(&existing, b"theirs").expect("pre-existing dest");

    let fs = LocalFileSystem::new();
    let (made, res) = fs.duplicate_item(&file_path, temp_path, "taken.txt", None, None);

    assert!(
        matches!(res, Err(AppError::AlreadyExists(ref n)) if n == "taken.txt"),
        "既存名へは複製せず AlreadyExists: {res:?}"
    );
    assert_eq!(
        made, None,
        "前から在った宛先をこの操作の生成物として返さないこと"
    );
    assert_eq!(
        std::fs::read(&existing).expect("read"),
        b"theirs",
        "前から在った宛先は無傷"
    );
    let names: Vec<String> = std::fs::read_dir(temp_path)
        .expect("read_dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "一時名の残骸を残さない: {names:?}");
}

/// #2066（PR#2067 レビュー P1）: 成功した複製は**本来の名前**で在り、一時名の残骸を残さない。
///
/// シェルには一時名（`名前.nfdup-…`）で作らせ、成功後に置換なしで改名する。改名を忘れる変異
/// では宛先が一時名のまま残って赤。
#[test]
fn duplicate_item_leaves_no_temp_name_behind_on_success() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    std::fs::write(&file_path, b"payload").expect("Failed to create file");

    let fs = LocalFileSystem::new();
    let (made, res) = fs.duplicate_item(&file_path, temp_path, "copy.txt", None, None);
    res.expect("複製できること");
    assert_eq!(made, Some(temp_path.join("copy.txt")));
    let mut names: Vec<String> = std::fs::read_dir(temp_path)
        .expect("read_dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["copy.txt", "original.txt"],
        "一時名が残らないこと"
    );
    assert_eq!(
        std::fs::read(temp_path.join("copy.txt")).expect("read"),
        b"payload"
    );
}

/// **ローカルの複製は更新日時を保つ**（#1835）。
///
/// クラウド側の複製（`RestCloudFileSystem::duplicate_item`）を出所の日時に揃えたのは、
/// ローカルがこう振る舞うから——**その前提をここで固定する**。シェル転送任せなので普段は
/// 誰も確かめておらず、揃える相手が動いたことに気付けない。
///
/// 見るのは更新日時だけ。作成日時は複製時刻になる（コピーと同じ扱い）。
#[test]
fn duplicate_item_keeps_the_modified_time() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("original.txt");
    File::create(&file_path).expect("Failed to create file");

    // 複製時刻と紛れない過去にする。「今」に近い値だと、保っていなくても差が出ない。
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(981_173_106);
    let fs = LocalFileSystem::new();
    fs.update_timestamps(&file_path, None, Some(old), None, None)
        .expect("set the source modified time");

    fs.duplicate_item(&file_path, temp_path, "duplicate.txt", None, None)
        .1
        .expect("Failed to duplicate item");

    let copied = fs
        .get_item(&temp_path.join("duplicate.txt"))
        .expect("get the duplicate");
    let diff = copied
        .last_modified
        .expect("複製が更新日時を持つこと")
        .duration_since(old)
        .expect("複製の更新日時が出所より前にならないこと");
    assert!(
        diff < Duration::from_secs(2),
        "複製は出所の更新日時を保つべき（差 {diff:?}）"
    );
}

#[test]
fn test_compress_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    // Create source files
    let src1 = temp_path.join("file1.txt");
    let src2 = temp_path.join("file2.txt");
    {
        use std::io::Write;
        let mut f1 = File::create(&src1).unwrap();
        f1.write_all(b"Hello").unwrap();
        let mut f2 = File::create(&src2).unwrap();
        f2.write_all(b"World").unwrap();
    }

    let zip_path = temp_path.join("archive.zip");
    let fs = LocalFileSystem::new();

    fs.compress_items(
        &[src1.clone(), src2.clone()],
        &zip_path,
        &CompressOptions::plain(ArchiveFormat::Zip),
        None,
        None,
        None,
    )
    .expect("Failed to compress items");

    assert!(zip_path.exists());

    // Verify zip content using zip crate
    let file = File::open(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    assert_eq!(archive.len(), 2);
    assert!(archive.by_name("file1.txt").is_ok());
    assert!(archive.by_name("file2.txt").is_ok());
}

#[test]
fn test_extract_items() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    // Create a zip file
    let zip_path = temp_path.join("test.zip");
    {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let file = File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"Hello World").unwrap();
        zip.finish().unwrap();
    }

    let extract_dir = temp_path.join("extracted");
    std::fs::create_dir(&extract_dir).unwrap();

    let fs = LocalFileSystem::new();
    fs.extract_items(
        &zip_path,
        &extract_dir,
        None,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("Failed to extract items");

    let extracted_file = extract_dir.join("hello.txt");
    assert!(extracted_file.exists());

    let content = std::fs::read_to_string(extracted_file).unwrap();
    assert_eq!(content, "Hello World");
}

/// 展開は `LocalFileSystem` が持つコードページで ZIP エントリ名を復号する（#1283）。
///
/// 復号そのものは `archive.rs` 側で検査済みだが、**設定を受け取る経路が繋がっているか**は
/// 別の話で、`with_zip_code_page` の値が `archive::extract_items` まで届かなければ
/// アプリでは何も直らない。既定（`new()`）との違いも併せて見る。
#[test]
fn extract_items_uses_the_code_page_given_to_the_filesystem() {
    use crate::tests::zip_fixtures::{SJIS_NIHONGO_TXT, make_zip_with_raw_entry_names};

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let zip_path = temp_dir.path().join("sjis.zip");
    make_zip_with_raw_entry_names(&zip_path, &[(SJIS_NIHONGO_TXT, b"content")]);

    let dest_932 = temp_dir.path().join("cp932");
    std::fs::create_dir(&dest_932).unwrap();
    LocalFileSystem::with_zip_code_page(932)
        .extract_items(
            &zip_path,
            &dest_932,
            None,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("Failed to extract items");
    assert_eq!(
        std::fs::read_to_string(dest_932.join("日本語.txt")).expect("CP932 の名前で書かれていない"),
        "content"
    );

    // **対照**: 既定（UTF-8）は CP932 として読まないので別の名前になる。これが無いと、
    // コードページを無視して常に CP932 で復号する実装でも緑になる。
    // （閲覧側の `ZipArchiveProvider::default()` と同じく、UTF-8 として復号した結果になる。
    //   `zip` クレートの CP437 復号結果へ戻るわけではない。）
    let dest_default = temp_dir.path().join("default");
    std::fs::create_dir(&dest_default).unwrap();
    LocalFileSystem::new()
        .extract_items(
            &zip_path,
            &dest_default,
            None,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("Failed to extract items");
    let default_names: Vec<String> = std::fs::read_dir(&dest_default)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(default_names.len(), 1, "1 件だけ展開されるはず");
    assert_ne!(
        default_names[0], "日本語.txt",
        "既定のコードページ（UTF-8）では CP932 として復号されないはず"
    );
}

/// 展開は**書庫ごとの上書き**（#1502）を引く。
///
/// 上書きが効いていることと、**同じ `ArchiveEncoding` を共有する別の書庫には効かないこと**を
/// 一組で見る。後者が無いと、上書きを全書庫へ適用してしまう実装でも緑になる——「アーカイブ
/// 単位」という受け入れ条件そのものが落ちる。
#[test]
fn extract_items_uses_the_per_archive_override() {
    use crate::application::archive_encoding::ArchiveEncoding;
    use crate::tests::zip_fixtures::{SJIS_NIHONGO_TXT, make_zip_with_raw_entry_names};
    use std::sync::Arc;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    // 中身が同じ 2 つの書庫。違うのは「どちらに上書きを設定したか」だけ。
    let overridden = temp_dir.path().join("overridden.zip");
    let untouched = temp_dir.path().join("untouched.zip");
    make_zip_with_raw_entry_names(&overridden, &[(SJIS_NIHONGO_TXT, b"content")]);
    make_zip_with_raw_entry_names(&untouched, &[(SJIS_NIHONGO_TXT, b"content")]);

    // 既定は UTF-8。CP932 は片方の書庫にだけ効かせる。
    let encoding = Arc::new(ArchiveEncoding::default());
    encoding.set_override(&overridden, Some(932));
    let fs = LocalFileSystem::with_zip_encoding(encoding);

    let dest_overridden = temp_dir.path().join("overridden");
    std::fs::create_dir(&dest_overridden).unwrap();
    fs.extract_items(
        &overridden,
        &dest_overridden,
        None,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("Failed to extract items");
    assert_eq!(
        std::fs::read_to_string(dest_overridden.join("日本語.txt"))
            .expect("上書きした CP932 の名前で書かれていない"),
        "content"
    );

    let dest_untouched = temp_dir.path().join("untouched");
    std::fs::create_dir(&dest_untouched).unwrap();
    fs.extract_items(
        &untouched,
        &dest_untouched,
        None,
        None,
        ExtractOptions::default(),
        None,
        None,
    )
    .expect("Failed to extract items");
    let names: Vec<String> = std::fs::read_dir(&dest_untouched)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "1 件だけ展開されるはず");
    assert_ne!(
        names[0], "日本語.txt",
        "上書きを設定していない書庫まで CP932 で復号されている"
    );
}

/// 上書きを設定しても**一覧と展開の名前は一致し続ける**（#1283 の不変条件 × #1502）。
///
/// #1283 は「`main.rs` が 1 つの値を両側へ配る」ことで守っていた。書庫ごとの上書きが入ると
/// 値は 1 つではなくなるので、**同じ `ArchiveEncoding` を両側へ配れば同じ答えになる**という
/// 形へ移した。ここはその移し替えが成立していることの番人で、片側だけが上書きを見る実装
/// （閲覧だけ直って展開は既定のまま等）を落とす。
#[test]
fn a_per_archive_override_keeps_listing_and_extraction_in_agreement() {
    use crate::application::archive_encoding::ArchiveEncoding;
    use crate::domain::archive_provider::ArchiveProvider;
    use crate::infrastructure::zip_provider::ZipArchiveProvider;
    use crate::tests::zip_fixtures::{SJIS_HYOU, SJIS_NIHONGO_TXT, make_zip_with_raw_entry_names};
    use std::sync::Arc;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let archive_path = temp_dir.path().join("sjis.zip");
    // 「表」(0x95 0x5C) を混ぜる。2 バイト目が `\` なので、復号がずれると種別まで化ける。
    make_zip_with_raw_entry_names(
        &archive_path,
        &[(SJIS_NIHONGO_TXT, b"top"), (SJIS_HYOU, b"hyou")],
    );

    let encoding = Arc::new(ArchiveEncoding::default());
    encoding.set_override(&archive_path, Some(932));

    let dest = temp_dir.path().join("dest");
    std::fs::create_dir(&dest).unwrap();
    LocalFileSystem::with_zip_encoding(encoding.clone())
        .extract_items(
            &archive_path,
            &dest,
            None,
            None,
            ExtractOptions::default(),
            None,
            None,
        )
        .expect("Failed to extract items");
    let mut extracted: Vec<String> = std::fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    extracted.sort();

    let mut listed: Vec<String> = ZipArchiveProvider::new(encoding)
        .list_entries(&archive_path, None)
        .expect("一覧に失敗")
        .into_iter()
        .map(|e| e.path)
        .collect();
    listed.sort();

    // 期待値も併記する。両側が同じように壊れると突き合わせだけでは気付けない（#1283）。
    assert_eq!(
        listed,
        vec!["日本語.txt".to_string(), "表".to_string()],
        "上書きした CP932 で一覧が復号されていない"
    );
    assert_eq!(
        extracted, listed,
        "上書きのもとで一覧の名前と展開されたファイル名が食い違っている"
    );
}

/// `FileSystem::exists` の正/負。`Path::exists()` ではなく実装側の判定を通す。
/// 上書き確認（`job_manager`）や一意名生成（`unique_name`）はこのメソッドの結果で
/// 分岐するため、ディレクトリ・ファイル・不在の3ケースを固定する。
#[test]
fn test_exists() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let dir_path = temp_path.join("exists_dir");
    std::fs::create_dir(&dir_path).expect("Failed to create dir");
    let file_path = dir_path.join("exists_file.txt");
    File::create(&file_path).expect("Failed to create file");

    let fs = LocalFileSystem::new();
    assert!(fs.exists(&dir_path), "ディレクトリが存在扱いにならない");
    assert!(fs.exists(&file_path), "ファイルが存在扱いにならない");
    assert!(
        !fs.exists(&temp_path.join("nonexistent")),
        "不在パスが存在扱いになっている"
    );
}

/// `get_item` の正常系。名前・種別・パス・サイズが実体どおりに埋まること
/// （不在パスは `test_get_item_non_existent`）。
#[test]
fn test_get_item() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let file_path = temp_path.join("item.txt");
    std::fs::write(&file_path, b"hello").expect("Failed to create file");
    let dir_path = temp_path.join("item_dir");
    std::fs::create_dir(&dir_path).expect("Failed to create dir");

    let fs = LocalFileSystem::new();

    let file_item = fs.get_item(&file_path).expect("Failed to get file item");
    assert_eq!(file_item.name, "item.txt");
    assert_eq!(file_item.file_type, FileType::File);
    assert_eq!(file_item.path, file_path);
    assert_eq!(file_item.size, 5);

    let dir_item = fs.get_item(&dir_path).expect("Failed to get dir item");
    assert_eq!(dir_item.name, "item_dir");
    assert_eq!(dir_item.file_type, FileType::Directory);
    assert_eq!(dir_item.path, dir_path);
}

/// 不在パスの `get_item` は [`AppError::PathNotFound`] に分類される（#1673）。
///
/// **`is_err()` だけを見ていたのがこの穴を通した**。`FindFirstFileW` の失敗を HRESULT の
/// まま `2` / `3` と比べていたので分類は永久に当たらず、利用者には
/// `入出力エラーが発生しました: … (os error -2147024893)` という生 HRESULT が出ていた。
#[test]
fn test_get_item_non_existent() {
    let fs = LocalFileSystem::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let missing = temp_dir.path().join("non_existent_path_lkjasdf_123456789");

    let res = fs.get_item(&missing);
    assert!(
        matches!(res, Err(crate::domain::error::AppError::PathNotFound(_))),
        "expected PathNotFound, got {res:?}"
    );

    // 割り当ての無いドライブも同じ（こちらは経路が違い `ERROR_PATH_NOT_FOUND` ではなく
    // `ERROR_INVALID_DRIVE` などになりうるので、失敗することだけを見る）。
    assert!(
        fs.get_item(Path::new("Z:\\non_existent_path_lkjasdf_123456789"))
            .is_err()
    );
}

/// 不在パスの列挙も同じく [`AppError::PathNotFound`]（#1673）。
///
/// ヘルパー単体のテストだけでは足りない。呼び出し側が生 HRESULT を比べ続けていても
/// ヘルパーのテストは緑のままなので、**実際に `FindFirstFileW` を失敗させる**この経路で
/// 分類を固定する。
#[test]
fn test_list_directory_non_existent() {
    let fs = LocalFileSystem::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let missing = temp_dir.path().join("non_existent_path_lkjasdf_123456789");

    let res = collect_directory(&fs, &missing);
    assert!(
        matches!(res, Err(crate::domain::error::AppError::PathNotFound(_))),
        "expected PathNotFound, got {:?}",
        res.map(|items| items.len())
    );

    let res = collect_directory(&fs, Path::new("Z:\\non_existent_path_lkjasdf_123456789"));
    assert!(res.is_err());
}

#[test]
fn test_rename_collision_auto_renames() {
    // FOF_RENAMEONCOLLISION により、移動先に同名ファイルが存在しても操作は成功し
    // 自動で別名が付けられる（上書きはしない）
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let source = temp_path.join("original.txt");
    std::fs::write(&source, b"source content").expect("Failed to create source file");
    let collision = temp_path.join("new_name.txt");
    std::fs::write(&collision, b"original content").expect("Failed to create collision file");

    let fs = LocalFileSystem::new();
    let result = fs.rename(&source, "new_name.txt", None);
    assert!(
        result.is_ok(),
        "rename with collision should succeed via FOF_RENAMEONCOLLISION: {:?}",
        result
    );
    assert!(
        !source.exists(),
        "source file should no longer exist after rename"
    );

    // 既存の new_name.txt が上書きされていないことを内容で確認
    let collision_content = std::fs::read(&collision).expect("Failed to read collision file");
    assert_eq!(
        collision_content, b"original content",
        "pre-existing collision file must not be overwritten"
    );

    // 自動リネームされたファイルがディレクトリ内に存在することを確認
    let entries: Vec<_> = std::fs::read_dir(temp_path)
        .expect("Failed to read dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    let auto_renamed = entries
        .iter()
        .any(|name| name.starts_with("new_name") && name != "new_name.txt");
    assert!(
        auto_renamed,
        "an auto-renamed file should exist in the directory; found: {:?}",
        entries
    );
}

#[test]
fn test_rename_case_only_change_succeeds() {
    // 大小だけが変わる改名（`photo.jpg` -> `PHOTO.JPG`）。Windows のファイルシステムは大小を
    // 区別しないので、宛先は「自分自身」であり衝突ではない。ここが `FOF_RENAMEONCOLLISION`
    // の衝突と判定されると `PHOTO (2).JPG` が出来てしまい、一括リネームの大文字小文字変換
    // （#938）が丸ごと壊れる。その回帰を FS 層で固定する。
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let source = temp_path.join("photo.jpg");
    std::fs::write(&source, b"content").expect("Failed to create source file");

    let fs = LocalFileSystem::new();
    let result = fs.rename(&source, "PHOTO.JPG", None);
    assert!(
        result.is_ok(),
        "case-only rename should succeed: {:?}",
        result
    );

    let entries: Vec<_> = std::fs::read_dir(temp_path)
        .expect("Failed to read dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        entries,
        vec!["PHOTO.JPG".to_string()],
        "case-only rename must not produce an extra auto-renamed copy"
    );
}

#[test]
fn test_rename_nonexistent_source_returns_error() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let nonexistent = temp_path.join("does_not_exist.txt");
    let fs = LocalFileSystem::new();

    let result = fs.rename(&nonexistent, "new_name.txt", None);
    assert!(
        result.is_err(),
        "rename of nonexistent file should return an error"
    );
}

#[test]
fn test_delete_items_only_nonexistent_path_returns_error() {
    // 不在のパスは `SHCreateItemFromParsingName` の時点で失敗するので 1 件も queue できず、
    // **この削除は何も起こしていない**。実体が消えていたとしても、要求が 1 つも通らなかった
    // ことは伝える（#1706）。以前はここが空の `PerformOperations()` が返す
    // `E_UNEXPECTED`(0x8000FFFF) 頼みで、利用者には理由の分からないエラーだけが出ていた。
    // 1 件でも queue できた混在の場合は下の `..._continues_after_nonexistent_path` のとおり成功。
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let nonexistent = temp_path.join("does_not_exist.txt");
    let fs = LocalFileSystem::new();

    let (_trash, result) = Recycled::send(&fs, &[nonexistent]);
    assert!(
        result.is_err(),
        "delete of only nonexistent path should return an error"
    );
}

#[test]
fn test_delete_items_continues_after_nonexistent_path() {
    // 存在しないパスと存在するパスが混在した場合、PerformOperations は成功し
    // 存在するファイルは削除される（個別の失敗は全体エラーを引き起こさない）
    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let existing = temp_path.join("to_delete.txt");
    File::create(&existing).expect("Failed to create file");
    let nonexistent = temp_path.join("nonexistent.txt");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, &[nonexistent, existing.clone()]);

    assert!(
        result.is_ok(),
        "delete should succeed even with nonexistent path mixed in: {:?}",
        result
    );
    assert!(!existing.exists(), "existing file should be deleted");
}

/// **1 件がロックで残っても、消えた側の実績は返ること**（#1764）。
///
/// シェルの削除は 1 回の `IFileOperation` に複数項目を積むので、**1 件でも積めれば
/// `PerformOperations()` は成功する**——ロックで消せなかった項目は `PostDeleteItem` の
/// `hrDelete` がエラーになるだけで、全体は `Ok` で返る。ここで捕捉件数が投入件数に満たない
/// ことを「全部だめ」と読むと、ごみ箱に入った側まで復元できなくなる（旧実装は `clean` を
/// 落として `trash_paths` を空にしていた）。
///
/// ロックは `share_mode(0)` で作る——`File::open` の既定は `FILE_SHARE_DELETE` を含むので
/// 削除を止められない。
///
/// **#1348 以降は黙って成功にしない。** かつては `FOF_NOERRORUI` の下で 1 件でも積めれば
/// `PerformOperations` が成功を返すのを `result.is_ok()` として固定していたが、それは
/// 「ロックされたファイルが削除されなかった」ことを利用者に伝えない欠陥だった。今は Restart
/// Manager が保持者（このテストプロセス自身）を名指しできるので `ItemsNotDeletedInUse` で返る。
#[test]
fn delete_items_partial_returns_what_it_trashed_when_one_item_is_locked() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let gone = temp_path.join("gone.txt");
    File::create(&gone).expect("Failed to create file");
    let locked = temp_path.join("locked.txt");
    File::create(&locked).expect("Failed to create file");
    // 共有を一切許さない handle を開いたままにする＝シェルからは消せない。
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    // 部分失敗を作るので `send_partial`——`Err` でも実績（＝復元の材料）が返り、ごみ箱へ
    // 入った側をガードが握れる（`send` は `Err` のとき材料を受け取れない）。
    let (_trash, outcome, result) = Recycled::send_partial(&fs, &[gone.clone(), locked.clone()]);

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!("ロック中の項目は使用中として名指しで失敗するはず: {result:?}");
    };
    assert!(names.contains("locked.txt"), "names={names}");
    assert!(!names.contains("gone.txt"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "自プロセスが保持者として名指しされるはず: apps={apps}"
    );
    assert!(!gone.exists(), "ロックされていない側は消える");
    assert!(locked.exists(), "前提: ロックした側は残る");
    assert_eq!(
        outcome
            .trashed
            .iter()
            .map(|t| t.src.clone())
            .collect::<Vec<_>>(),
        vec![gone],
        "消えた側のごみ箱内パスだけが復元の材料として返る"
    );
    assert!(outcome.deleted_any, "実体は変わっている");
}

/// ごみ箱送りでフォルダー配下にロックされた項目があると、**フォルダーごと丸ごと**失敗し、
/// 配下の消せる項目も含めて何も変わらないこと（#1348 self-review H1 の裏取りで判明した実挙動）。
///
/// H1 のレビュー指摘は「配下だけが消えてフォルダー自身が残るケースで `deleted_any` が
/// 偽になる」だったが、**ごみ箱送り（`FOF_ALLOWUNDO`）でこれを実機で確かめると、シェルは
/// フォルダーを 1 つの単位として扱い、配下にロックされた項目が 1 つでもあると `a.txt` の
/// ような消せるはずの項目にも一切手を付けない**（実測。`captured` が空のまま）。恒久削除
/// （[`permanently_deleting_a_folder_with_a_locked_child_reports_the_partial_change`]）は
/// 逆に配下を 1 件ずつ処理するため部分実績が残る——同じ「フォルダー配下がロック」という
/// 状況でも、モードでシェルの挙動そのものが違う。
///
/// ここでは「何も変わっていないときに `deleted_any` を誤って立てないこと」（H1 の修正が
/// 副作用で退行させていないこと）を確かめる。
#[test]
fn deleting_a_folder_with_a_locked_child_via_trash_changes_nothing() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let box_dir = temp_path.join("box");
    std::fs::create_dir(&box_dir).expect("Failed to create box dir");
    let a = box_dir.join("a.txt");
    File::create(&a).expect("Failed to create a.txt");
    let locked = box_dir.join("locked.txt");
    File::create(&locked).expect("Failed to create locked.txt");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let (_trash, outcome, result) = Recycled::send_partial(&fs, std::slice::from_ref(&box_dir));

    let Err(AppError::ItemsNotDeleted(names)) = &result else {
        panic!("フォルダーごと消せなかったことを名指しで失敗するはず: {result:?}");
    };
    assert!(names.contains("box"), "names={names}");
    assert!(a.exists(), "配下も含めて何も消えていない（実測の挙動）");
    assert!(locked.exists(), "ロックされた配下は残る");
    assert!(box_dir.exists(), "フォルダー自身も残る");
    assert!(
        !outcome.deleted_any,
        "何も変わっていないので deleted_any は立たないこと"
    );
    assert!(outcome.trashed.is_empty(), "捕捉できた項目は無い");
}

/// 恒久削除版（#1348 self-review H1）。ごみ箱を経由しない分、消えた配下は復元できないが
/// `deleted_any` は立つべきという点は変わらない。
#[test]
fn permanently_deleting_a_folder_with_a_locked_child_reports_the_partial_change() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let box_dir = temp_path.join("box");
    std::fs::create_dir(&box_dir).expect("Failed to create box dir");
    let a = box_dir.join("a.txt");
    std::fs::write(&a, "hi").expect("Failed to create a.txt");
    let locked = box_dir.join("locked.txt");
    std::fs::write(&locked, "bye").expect("Failed to create locked.txt");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let (outcome, result) =
        fs.delete_items_permanently_partial(std::slice::from_ref(&box_dir), None, None, None, None);

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!(
            "ロック中の子を持つフォルダーの恒久削除は使用中として名指しで失敗するはず: {result:?}"
        );
    };
    assert!(names.contains("box"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
    assert!(!a.exists(), "ロックされていない配下は消える");
    assert!(locked.exists(), "ロックされた配下は残る");
    assert!(
        box_dir.exists(),
        "前提: 空にならなかったフォルダー自身は残る"
    );
    assert!(
        outcome.deleted_any,
        "配下だけでも消えたなら実体は変わっているはず"
    );
}

/// 1 件だけをごみ箱送りで削除し、それがロック中なら `ItemsNotDeletedInUse` で失敗し、
/// ファイルは残る（#1348）。
#[test]
fn deleting_a_single_locked_item_is_not_ok() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let temp_path = temp_dir.path();

    let locked = temp_path.join("locked.txt");
    File::create(&locked).expect("Failed to create file");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&locked));

    let Err(AppError::ItemsNotDeletedInUse { names, apps }) = &result else {
        panic!("ロック中の単体削除は使用中として名指しで失敗するはず: {result:?}");
    };
    assert!(names.contains("locked.txt"), "names={names}");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
    assert!(locked.exists(), "ロックされた項目は残る");
}

/// `open_write` がロックされた既存ファイルへ書こうとすると、Restart Manager が保持者を
/// 名指しした `AppError::FileInUse` で失敗すること（#1348）。
///
/// `File::create` は `share_mode(0)` で開いたファイルに対して `ERROR_SHARING_VIOLATION` を
/// 返す。従来はここが生の `AppError::Io` に潰れていた。
#[test]
fn open_write_on_a_locked_file_is_file_in_use() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let temp_dir = TempDir::new().expect("temp dir");
    let path = temp_dir.path().join("locked.txt");
    std::fs::write(&path, b"x").expect("write");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("lock file");

    let fs = LocalFileSystem::new();
    let result = fs.open_write(&path, None, None, None);

    let Err(AppError::FileInUse { name, apps }) = result else {
        panic!("ロックされたファイルへの書き込みは使用中として失敗するはず");
    };
    assert_eq!(name, "locked.txt");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "apps={apps}"
    );
}

/// 読み取り専用の既存ファイルへ `open_write` すると Win32 5 になり、専用の
/// `AppError::WriteAccessDenied`（書き込んだ対象のパスつき）で返ること（#2343）。
#[test]
fn open_write_on_a_read_only_file_is_write_access_denied() {
    use crate::domain::error::AppError;

    let temp_dir = TempDir::new().expect("temp dir");
    let path = temp_dir.path().join("ro.txt");
    std::fs::write(&path, b"x").expect("write");
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).expect("set readonly");

    let fs = LocalFileSystem::new();
    let result = fs.open_write(&path, None, None, None);

    // 後始末のため、表明の前に属性を戻す。
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).expect("clear readonly");

    let Err(AppError::WriteAccessDenied(p)) = result else {
        panic!("読み取り専用ファイルへの書き込みは WriteAccessDenied になるはず");
    };
    assert!(p.ends_with("ro.txt"), "p={p}");
}

#[test]
fn test_update_timestamps_nonexistent_file_returns_error() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();

    let nonexistent = temp_path.join("nonexistent.txt");
    let fs = LocalFileSystem::new();

    let result = fs.update_timestamps(&nonexistent, None, Some(SystemTime::now()), None, None);
    assert!(
        result.is_err(),
        "update_timestamps on nonexistent file should return an error"
    );
}

/// `as_watchable()` ケイパビリティ経路 (#693) の end-to-end 検証。GUI（pane/tree controller）が
/// 使うのと同じ `file_system.as_watchable().watch(...)` 経路を実ローカルフォルダーに対して駆動し、
/// 外部でのファイル作成が正規化済み [`FsEvent::Added`] として共有バッファへ届き、`on_change`
/// コールバック（GUI では UI へ通知を post する）が発火することを確認する。
#[test]
fn as_watchable_watch_detects_real_file_creation() {
    use crate::domain::watcher::FsEvent;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let watched = temp_dir.path().to_path_buf();

    let fs = LocalFileSystem::new();
    // GUI と同じ入口: FileSystem のケイパビリティとして watchable を取得する。
    let watchable = fs
        .as_watchable()
        .expect("LocalFileSystem must expose the watchable capability");

    let notified = Arc::new(AtomicBool::new(false));
    let events: Arc<Mutex<Vec<FsEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let notified_cb = notified.clone();
    let watch = watchable
        .watch(
            &watched,
            Box::new(move || notified_cb.store(true, Ordering::SeqCst)),
            Some(events.clone()),
            Duration::from_millis(150),
        )
        .expect("watch() should start on a real directory");

    // 監視が実際に張られる（arming 完了）まで待ってから外部変更を起こす。固定 sleep だと高負荷で
    // 発行が間に合わず作成イベントを取りこぼし、後段のポーリングが空振りして落ちる (#1155)。
    assert!(
        watch.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
        "watch() did not arm: the creation below would be missed"
    );
    File::create(watched.join("created.txt")).expect("create file");

    // デバウンス満了 + 通知までポーリングで待つ。
    crate::tests::wait::until(
        || notified.load(Ordering::SeqCst),
        "外部でのファイル作成に対する on_change 通知",
    );
    let collected = events.lock().unwrap();
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, FsEvent::Added(name) if name == "created.txt")),
        "shared buffer should contain Added(created.txt); got {collected:?}"
    );
}

/// `list_drives()` の返り値形式（`"X:\"`）を固定する。
///
/// この文字列はドライブバーの項目としてそのまま `add_drive` へ渡り、
/// `presentation::components::drive_bar::drive_index_for_path` の照合対象になる。形式が
/// 変わると照合が静かに一致しなくなり、ドライブバーが現在パスに追随しなくなる（#972 の再発）。
/// 照合側の単体テストは自前フィクスチャを使うため供給元の変更を検出できないので、
/// ここで供給元の側から形式を固定する。
#[test]
fn test_list_drives_returns_drive_root_form() {
    let fs = LocalFileSystem::new();
    let drives = fs.list_drives().expect("list_drives should succeed");
    assert!(!drives.is_empty(), "at least one drive must exist");
    for d in &drives {
        let chars: Vec<char> = d.chars().collect();
        assert_eq!(chars.len(), 3, "drive entry must be 3 chars: {d:?}");
        assert!(
            chars[0].is_ascii_uppercase(),
            "drive letter must be uppercase: {d:?}"
        );
        assert_eq!(chars[1], ':', "second char must be a colon: {d:?}");
        assert_eq!(chars[2], '\\', "entry must end with a separator: {d:?}");
    }
}

/// 絶対パス `X:\a\b` からルート区切りだけを落として、ドライブ相対形 `X:a\b` を作る（#958）。
fn to_drive_relative(path: &Path) -> PathBuf {
    let s = path.to_string_lossy().into_owned();
    let bytes = s.as_bytes();
    assert!(
        bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\',
        "`X:\\` 形式ではないパス: {}",
        s
    );
    PathBuf::from(format!("{}{}", &s[..2], &s[3..]))
}

// #958: ドライブ相対パス（`X:foo\bar`）で列挙しても、項目パスがドライブルート基準の
// 絶対パスになること。修正前は列挙パターンだけが `X:\*` 相当に解決される一方、項目パスは
// `path.join(name)` で `X:name`（区切り無し）になっていたため、一覧は正しく出るのに
// そこから取ったパスを使う操作（リネーム・削除・コピー）がすべて失敗していた。
#[test]
fn test_list_directory_drive_relative_path() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = temp_dir.path().to_path_buf();
    std::fs::write(root.join("a.txt"), "a").expect("Failed to create file");
    std::fs::create_dir(root.join("sub")).expect("Failed to create dir");

    let drive_relative = to_drive_relative(&root);

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, &drive_relative)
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
}

// #958: ドライブレター単独（`C:`）でも項目パスがドライブルート基準になること。
// 受け入れ条件の「`X:` を渡されても項目パスが `X:\name` になる」を直接見る。
#[test]
fn test_list_directory_drive_letter_only() {
    let _com = ComScope::new();
    let fs = LocalFileSystem::new();

    // 実行環境のドライブレターを使う（CI 固有のドライブ構成に依存しない）
    let cwd = std::env::current_dir().expect("current_dir");
    let drive = match cwd.components().next() {
        Some(std::path::Component::Prefix(prefix)) => {
            prefix.as_os_str().to_string_lossy().into_owned()
        }
        other => panic!("ドライブレターを持たないカレントパス: {:?}", other),
    };
    let drive_root = format!("{}\\", drive);

    let items = collect_directory(&fs, Path::new(&drive))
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
}

// #958: ドライブ相対パスで作成しても、戻り値がドライブルート基準の絶対パスになること。
// `create_dir` の戻り値はクロス FS コピーで子項目の親パスとして伝播するため、区切りを
// 欠いたまま返すと下流の書き込みが壊れる。
#[test]
fn test_create_returns_normalized_path() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = temp_dir.path().to_path_buf();
    let fs = LocalFileSystem::new();

    let new_dir = root.join("created");
    let created_dir = fs
        .create_dir(&to_drive_relative(&root), "created", None)
        .expect("Failed to create dir");
    assert_eq!(created_dir, new_dir);
    assert!(new_dir.is_dir());

    let created_file = fs
        .create_file(&to_drive_relative(&root), "n.txt", None)
        .expect("Failed to create file");
    assert_eq!(created_file, root.join("n.txt"));
    assert!(created_file.is_file());
}

// #958: プレフィックスを持たない相対パスは入口正規化の対象外にする。`normalize_path_buf`
// は `..` を解決するため、無条件に通すと `..` がプロセスのカレントディレクトリ基準という
// 意味を失い（`..` → 空 → パターン `\*`）、まったく別のディレクトリを列挙してしまう。
#[test]
fn test_list_directory_keeps_relative_path_meaning() {
    let _com = ComScope::new();
    let fs = LocalFileSystem::new();

    let cwd = std::env::current_dir().expect("current_dir");
    assert!(
        cwd.parent().is_some(),
        "カレントがドライブルートのためこのテストは成立しない: {:?}",
        cwd
    );

    let items = collect_directory(&fs, Path::new(".."))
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
}

// ---------------------------------------------------------------------------
// #1563: 妥当な UTF-16 でない名前（未対サロゲート）を `String` へ落とさない
//
// Windows のファイル名は UTF-16 コードユニット列であって、妥当な UTF-16 である必要は無い。
// `String::from_utf16_lossy` / `to_string_lossy()` を挟むとそういう名前は U+FFFD に化け、
// そこから組んだパスは**実在しないパス**になる。一覧が返す `FileItem.path` は同一性の基準
// なので、化けた時点でその項目に対する全操作（実行・コピー/移動・削除・プロパティ）が
// 失敗する。ここでは各操作が元の UTF-16 のまま Win32 へ届くことを見る。
// ---------------------------------------------------------------------------

/// 未対の上位サロゲート `U+D83D` で始まる名前。
fn lone_surrogate_name(suffix: &str) -> std::ffi::OsString {
    lone_surrogate_name_with(0xD83D, suffix)
}

/// 指定した未対サロゲートで始まる名前。`lead` を変えると、`String` を経由する実装では
/// **同じ U+FFFD へ潰れて区別できなくなる**別々のファイルを作れる。
fn lone_surrogate_name_with(lead: u16, suffix: &str) -> std::ffi::OsString {
    let mut wide = vec![lead];
    wide.extend(suffix.encode_utf16());
    std::ffi::OsString::from_wide(&wide)
}

fn wide_of(value: &std::ffi::OsStr) -> Vec<u16> {
    value.encode_wide().collect()
}

/// 未対サロゲート名のファイルを作る。作れない環境（将来の Windows / 特殊な FS）では
/// テストの前提が崩れるため、その場で落として気づけるようにする。
fn create_lone_surrogate_file(dir: &Path, suffix: &str) -> PathBuf {
    let path = dir.join(lone_surrogate_name(suffix));
    File::create(&path).unwrap_or_else(|e| panic!("未対サロゲート名のファイルを作れない: {e:?}"));
    path
}

// 一覧が返す `FileItem.path` が実在するパスであること（本 Issue の中核）。
#[test]
fn test_list_directory_keeps_lone_surrogate_in_path() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = temp_dir.path();
    let created = create_lone_surrogate_file(root, "item.txt");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, root).expect("Failed to list directory");

    let entries: Vec<_> = items.iter().filter(|i| i.name != "..").collect();
    assert_eq!(entries.len(), 1, "列挙結果が想定と違う: {:?}", entries);
    let item = entries[0];

    // 表示名は lossy な `String` のままでよい（U+FFFD になる）。パスだけが無損失であればよい。
    assert!(
        item.name.contains('\u{FFFD}'),
        "前提が崩れている: 表示名が lossy でない: {:?}",
        item.name
    );

    assert_eq!(
        item.path.file_name().map(wide_of),
        Some(wide_of(&lone_surrogate_name("item.txt"))),
        "項目パスの名前が元の UTF-16 と違う"
    );
    assert_eq!(item.path, created);
    assert!(
        std::fs::metadata(&item.path).is_ok(),
        "一覧が返したパスが実在しない: {:?}",
        item.path
    );
}

// 未対サロゲートを名前に持つ**フォルダー**の中身を列挙できること。列挙パターン
// （`<dir>\*`）を `String` で組んでいると、ここで存在しないディレクトリを見にいく。
#[test]
fn test_list_directory_inside_lone_surrogate_directory() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let dir = temp_dir.path().join(lone_surrogate_name("dir"));
    std::fs::create_dir(&dir).expect("Failed to create dir");
    std::fs::write(dir.join("child.txt"), "x").expect("Failed to create child");

    let fs = LocalFileSystem::new();
    let items =
        collect_directory(&fs, &dir).unwrap_or_else(|e| panic!("{:?} の列挙に失敗: {:?}", dir, e));

    let names: Vec<&str> = items
        .iter()
        .filter(|i| i.name != "..")
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(names, vec!["child.txt"]);
}

// `get_item` / `set_attributes` / `update_timestamps` が同じ名前で通ること。
#[test]
fn test_query_and_attribute_ops_on_lone_surrogate() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = create_lone_surrogate_file(temp_dir.path(), "attr.txt");
    let fs = LocalFileSystem::new();

    let item = fs
        .get_item(&path)
        .unwrap_or_else(|e| panic!("get_item に失敗: {:?}", e));
    assert_eq!(item.path, path);
    assert_eq!(item.file_type, FileType::File);

    let hidden = windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN.0;
    fs.set_attributes(&path, hidden)
        .unwrap_or_else(|e| panic!("set_attributes に失敗: {:?}", e));
    assert_eq!(
        fs.get_item(&path).expect("get_item").attributes & hidden,
        hidden,
        "属性が実体へ反映されていない"
    );

    let stamp = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs.update_timestamps(&path, None, Some(stamp), None, None)
        .unwrap_or_else(|e| panic!("update_timestamps に失敗: {:?}", e));
    assert_eq!(
        fs.get_item(&path).expect("get_item").last_modified,
        Some(stamp),
        "更新日時が実体へ反映されていない"
    );
}

// `GetLongPathNameW` の往復で名前が落ちないこと。長形化はコピー/削除の照合キーの土台で、
// ここが化けると Undo 用の捕捉（`TransferDest` / `TrashedItem`）が突き合わせに失敗する。
#[test]
fn test_get_long_path_name_keeps_lone_surrogate() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = create_lone_surrogate_file(temp_dir.path(), "long.txt");

    let long = query::get_long_path_name(&path);
    assert_eq!(
        long.file_name().map(wide_of),
        Some(wide_of(&lone_surrogate_name("long.txt"))),
        "長形化で名前が落ちた: {:?}",
        long
    );
    // ドライブレターの大文字化（UTF-16 のまま行う）が効いていること。
    let head: Vec<u16> = wide_of(long.as_os_str()).into_iter().take(2).collect();
    if head.len() == 2 && head[1] == u16::from(b':') {
        assert!(
            u8::try_from(head[0]).is_ok_and(|c| c.is_ascii_uppercase()),
            "ドライブレターが大文字化されていない: {:?}",
            long
        );
    }
}

// 8.3 に収まらない名前も実表記へ直ること（#2264）。`GetLongPathNameW` は短い名前として一致した
// 構成要素しか直さないので、長い名前を大小違いで渡すと入力どおりの表記が返っていた。
// 現在パスがその表記で確定し、`folder_views` のフォルダー別設定が引けなかった。
#[test]
fn real_case_path_fixes_long_names_typed_in_other_case() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    std::fs::create_dir_all(root.join("NfLongParent").join("ChildFolderName"))
        .expect("Failed to create dirs");

    let typed = root.join("nflongparent").join("CHILDFOLDERNAME");
    assert_eq!(
        query::real_case_path(&typed),
        root.join("NfLongParent").join("ChildFolderName")
    );
    // ドライブのルートは構成要素を引かず、ドライブレターだけ揃える。
    assert_eq!(
        query::real_case_path(Path::new(r"c:\")),
        PathBuf::from(r"C:\")
    );
}

// ジャンクションを経由するパスはリンクの位置のまま実表記へ直ること（#2264）。リンク先へ
// 解決すると、利用者が入ったフォルダーとは別の場所が現在パスになる。
#[test]
fn real_case_path_keeps_the_junction_position() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    let target = root.join("NfTargetDir");
    std::fs::create_dir_all(target.join("ChildFolderName")).expect("Failed to create dirs");
    let link = root.join("NfJunctionName");
    crate::tests::links::make_junction(&link, &target);

    let typed = root.join("nfjunctionname").join("childfoldername");
    assert_eq!(
        query::real_case_path(&typed),
        link.join("ChildFolderName"),
        "リンクの名前のまま実表記へ直ること（リンク先へ飛ばない）"
    );
}

// ワイルドカードを含む入力を、パターンに当たった実在の別フォルダーへすり替えないこと。
// 構成要素は `FindFirstFileW` へパターンとして渡る。守っているのは 2 段——存在確認
// （`GetLongPathNameW` の失敗で打ち切る）と、大小を除いた一致の判定——で、両方を外すとここが落ちる。
#[test]
fn real_case_path_does_not_expand_wildcards() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    std::fs::create_dir(root.join("Alpha123456")).expect("Failed to create dir");

    for pattern in ["alph*", "alpha12345?", "alph<"] {
        let typed = root.join(pattern);
        assert_eq!(query::real_case_path(&typed), typed, "{pattern}");
    }
}

// 存在しないパスは入力のまま返ること（`GetLongPathNameW` の失敗時と同じ契約）。途中まで実在する
// パスでも、実在する前半を大小違いで書いた部分を直さない——直すなら構成要素を引いたということで、
// 届かない共有では構成要素の数だけ待ちが重なる（`GetLongPathNameW` の失敗で打ち切っていない）。
#[test]
fn real_case_path_returns_missing_paths_unchanged() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    std::fs::create_dir(root.join("NfExistingDir")).expect("Failed to create dir");

    let typed = root.join("nfexistingdir").join("no_such_dir_2264");
    assert_eq!(query::real_case_path(&typed), typed);
}

// 8.3 短縮名で渡したパスも長い名前の実表記へ直ること（`canonicalize_path` の実体が
// `real_case_path` に替わっても 8.3 展開を落とさない）。
#[test]
fn real_case_path_expands_short_names() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    let long = root.join("NfShortNameExpand");
    std::fs::create_dir(&long).expect("Failed to create dir");
    let Some(short) = crate::infrastructure::win32_path::short_path(&long) else {
        eprintln!("skip: 8.3 短縮名が生成されないボリューム");
        return;
    };
    if short == long {
        eprintln!("skip: 8.3 短縮名が生成されないボリューム");
        return;
    }
    assert_eq!(query::real_case_path(&short), long, "{short:?}");
}

// 未対サロゲートを含む名前も落とさずに実表記へ直ること（#1563 の契約）。
#[test]
fn real_case_path_keeps_lone_surrogate() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let root = query::real_case_path(temp_dir.path());
    create_lone_surrogate_file(&root, "MixedCaseName.txt");

    let got = query::real_case_path(&root.join(lone_surrogate_name("mixedcasename.TXT")));
    assert_eq!(
        got.file_name().map(wide_of),
        Some(wide_of(&lone_surrogate_name("MixedCaseName.txt"))),
        "{got:?}"
    );
}

// コピー（`IFileOperation`）が同じ名前で通り、Undo 用の実宛先まで捕捉できること。
#[test]
fn test_copy_lone_surrogate_item() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let src = create_lone_surrogate_file(temp_dir.path(), "copy.txt");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let outcomes = fs
        .copy_items(
            std::slice::from_ref(&src),
            None,
            None,
            &dest_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("copy_items に失敗: {:?}", e));

    let copied = dest_dir.join(lone_surrogate_name("copy.txt"));
    assert!(copied.is_file(), "コピー先が作られていない: {:?}", copied);
    assert_eq!(outcomes.len(), 1, "実宛先の捕捉件数が違う: {:?}", outcomes);
    assert_eq!(outcomes[0].src, src);
    assert_eq!(
        outcomes[0].dest.file_name().map(wide_of),
        copied.file_name().map(wide_of)
    );
    // `IShellItem` の表示名を厳密な UTF-16 デコードで受けていると、この名前では空文字に
    // なって実宛先を捕捉できない。捕捉漏れは安全側で「上書きした」と見なされ、その項目が
    // 黙って Undo 対象から外れる——宛先パス自体はフォールバックで同じ値になるため、
    // ここを見ないと捕捉漏れに気づけない。
    assert!(
        !outcomes[0].overwrote,
        "実宛先を捕捉できていない（上書き扱いになり Undo 対象から外れる）"
    );
}

// 未対サロゲート**だけ**が違う 2 件を一度にコピーしたとき、実宛先が取り違えられないこと
// （PR#1567 レビュー P2）。照合キー（`match_key`）が `String` を経由すると両者は同じ
// U+FFFD のキーへ潰れ、`build_outcomes` の `find` が 2 件目にも 1 件目の捕捉結果を返す
// ——Undo が別のファイルを消しにいく。
#[test]
fn test_copy_two_items_differing_only_in_lone_surrogate() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let src_dir = temp_dir.path().join("src");
    std::fs::create_dir(&src_dir).expect("Failed to create src dir");
    let dest_dir = temp_dir.path().join("dest");
    std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

    // 名前が異なるのは先頭の未対サロゲートだけ。lossy にすると両方 "\u{FFFD}pair.txt"。
    let a = src_dir.join(lone_surrogate_name_with(0xD83D, "pair.txt"));
    let b = src_dir.join(lone_surrogate_name_with(0xD83E, "pair.txt"));
    File::create(&a).unwrap_or_else(|e| panic!("a を作れない: {e:?}"));
    File::create(&b).unwrap_or_else(|e| panic!("b を作れない: {e:?}"));
    assert_ne!(wide_of(a.as_os_str()), wide_of(b.as_os_str()));
    assert_eq!(
        a.to_string_lossy(),
        b.to_string_lossy(),
        "前提が崩れている: lossy にしても 2 件が区別できてしまう"
    );

    let fs = LocalFileSystem::new();
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    let outcomes = fs
        .copy_items(
            &[a.clone(), b.clone()],
            None,
            None,
            &dest_dir,
            None,
            &mut conflict,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("copy_items に失敗: {:?}", e));

    assert_eq!(outcomes.len(), 2, "捕捉件数が違う: {:?}", outcomes);
    for (src, expected_name) in [
        (&a, lone_surrogate_name_with(0xD83D, "pair.txt")),
        (&b, lone_surrogate_name_with(0xD83E, "pair.txt")),
    ] {
        let o = outcomes
            .iter()
            .find(|o| wide_of(o.src.as_os_str()) == wide_of(src.as_os_str()))
            .unwrap_or_else(|| panic!("{:?} の結果が無い", src));
        assert_eq!(
            o.dest.file_name().map(wide_of),
            Some(wide_of(&expected_name)),
            "実宛先を取り違えている（Undo が別のファイルを消す）"
        );
        assert!(!o.overwrote, "上書き扱いになっている: {:?}", o);
        assert!(o.dest.is_file(), "コピー先が無い: {:?}", o.dest);
    }
}

// ごみ箱送りでも `(元パス, ごみ箱内パス)` を捕捉できること＝Undo（復元）が効くこと。
// ごみ箱内アイテムの parsing 名も同じ経路で受け取るため、こちらは削除の側から見る。
#[test]
fn test_trash_lone_surrogate_item_is_undoable() {
    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let path = create_lone_surrogate_file(temp_dir.path(), "trash.txt");

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&path));
    let trashed = result.unwrap_or_else(|e| panic!("delete_items に失敗: {:?}", e));

    assert!(std::fs::metadata(&path).is_err(), "削除されていない");
    assert_eq!(
        trashed.len(),
        1,
        "ごみ箱内パスを捕捉できていない（Undo できない）: {:?}",
        trashed
    );
    assert_eq!(trashed[0].src, path);
}

// 恒久削除が同じ名前で通ること（ごみ箱を汚さない側で見る）。
#[test]
fn test_permanently_delete_lone_surrogate_item() {
    let _com = ComScope::new();
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = create_lone_surrogate_file(temp_dir.path(), "delete.txt");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(std::slice::from_ref(&path), None, None, None, None)
        .unwrap_or_else(|e| panic!("delete_items_permanently に失敗: {:?}", e));

    assert!(
        std::fs::metadata(&path).is_err(),
        "削除されていない: {:?}",
        path
    );
}

/// `get_item` はドライブルートの属性を読めない（#1620）。
///
/// これはツリーの `A`（属性変更）が**ドライブのルートを対象にしない**根拠そのもの。実装は
/// `FindFirstFileW` 一本で、Win32 の仕様としてルートディレクトリは検索できない
/// （実測: `FindFirstFileW(r"C:\")` は `ERROR_FILE_NOT_FOUND`）。ツリーには実ドライブのノードが
/// 並ぶので、旧属性の唯一の供給元が落ちるこの経路を入口で塞いでいる
/// （[`FilePropertiesController::handle_show_tree_attributes`](crate::presentation::windows::window_state::FilePropertiesController)）。
///
/// この前提が崩れた（＝ルートも読めるようになった）ら、入口のガードを見直せるのでここが落ちる。
/// 併せて `GetFileAttributesW` 相当なら読めること（`std::fs::metadata` は成功する）も測り、
/// 「読む手段が無い」ではなく「この実装では読めない」であることを残す。
#[test]
fn get_item_cannot_read_a_drive_root() {
    let fs = LocalFileSystem::new();
    let root = std::path::Path::new("C:\\");

    assert!(
        std::fs::metadata(root).is_ok(),
        "前提: ルート自体は実在し、別 API なら属性を読める"
    );
    let res = fs.get_item(root);
    assert!(
        res.is_err(),
        "FindFirstFileW はルートを検索できない（読めるようになったら入口のガードを見直す）"
    );
    // ただし **`PathNotFound` は名乗らない**（#1673）。ルートは `ERROR_FILE_NOT_FOUND` で
    // 失敗するが実在しており、`PathNotFound` はコードベース全体で「確かに無い」の契約
    // （`exists_from_lookup` / `presence_from_app_error` がそれだけを「無い」に写し、後戻り
    // できない動作の根拠になる）。コードだけで分類するとそこが「消えた」側へ倒れる。
    assert!(
        !matches!(res, Err(crate::domain::error::AppError::PathNotFound(_))),
        "実在するルートを不在として分類してはならない"
    );
}

/// 列挙が返す属性は 0 にならない（#1621）。
///
/// これは属性一括変更の Undo が「旧値が空か」を判定**しない**根拠そのもの。属性ダイアログへ
/// 到達できるのは `supports_attribute_change()` が真＝ローカル FS だけで、旧属性の供給元は
/// ここで測っている `FindFirstFileW` の `dwFileAttributes`。**全属性を落としても
/// `FILE_ATTRIBUTE_NORMAL`（0x80）が立つ**ので「空の旧属性」という状態が作れない
/// （タイムスタンプ側は `Option` が空になりうるので `is_undoable` が旧値を見る, #1621）。
///
/// 併せて `set_attributes(_, 0)` が**実変更**（全属性クリア）であることも測る。0 を書き戻す
/// Undo は日時側のような黙った no-op にはならない。この前提が崩れたらここが落ちる。
#[test]
fn enumerated_attributes_are_never_zero() {
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let temp_path = temp_dir.path();
    let cleared = temp_path.join("cleared.txt");
    File::create(&cleared).expect("Failed to create test file");
    std::fs::create_dir(temp_path.join("subdir")).expect("Failed to create test subdir");

    let fs = LocalFileSystem::new();
    fs.set_attributes(&cleared, 0)
        .unwrap_or_else(|e| panic!("set_attributes(0) に失敗: {:?}", e));

    assert_eq!(
        fs.get_item(&cleared).expect("get_item").attributes,
        FILE_ATTRIBUTE_NORMAL,
        "属性を全部落としても 0 にはならず NORMAL が立つ"
    );

    let items = collect_directory(&fs, temp_path).expect("Failed to list directory");
    let zero: Vec<&str> = items
        .iter()
        .filter(|i| i.attributes == 0)
        .map(|i| i.name.as_str())
        .collect();
    assert!(
        zero.is_empty(),
        "属性 0 の項目が列挙された（旧属性が「空」になりうることになる）: {:?}",
        zero
    );
}

/// 空のフォルダーは `remove_empty_dir` で消せる（#2029）。
#[test]
fn remove_empty_dir_removes_an_empty_folder() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let target = temp_dir.path().join("empty");
    std::fs::create_dir(&target).expect("フォルダー作成");

    let fs = LocalFileSystem::new();
    let outcome = fs
        .remove_empty_dir(&target)
        .expect("空のフォルダーは消せること");

    assert_eq!(
        outcome,
        crate::domain::file_system::EmptyDirRemoval::Removed
    );
    assert!(!target.exists(), "フォルダーが残っている");
}

/// 子を持つフォルダーは `remove_empty_dir` が拒み、フォルダーも子も残る（#2029）。
///
/// `std::fs::remove_dir` を `remove_dir_all` 相当へ変えると子ごと消えてしまう変異を
/// この一致が検出する。
#[test]
fn remove_empty_dir_refuses_a_folder_with_a_child_and_keeps_it() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let target = temp_dir.path().join("not_empty");
    std::fs::create_dir(&target).expect("フォルダー作成");
    let child = target.join("child.txt");
    File::create(&child).expect("子ファイル作成");

    let fs = LocalFileSystem::new();
    let result = fs.remove_empty_dir(&target);

    assert!(result.is_err(), "空でないフォルダーは消せてはならない");
    assert!(target.exists(), "フォルダー自体が消えてしまった");
    assert!(child.exists(), "子ファイルが消えてしまった");
}

/// `remove_zone_identifier` が `FileSystem::as_writable()` 経由の `WritableFileSystem` 契約を
/// 通って実ストリームを消すこと（#1373）。
#[test]
fn remove_zone_identifier_goes_through_the_writable_contract() {
    use crate::domain::file_system::WritableFileSystem;

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let path = temp_dir.path().join("downloaded.txt");
    std::fs::write(&path, b"x").expect("ファイル作成");
    let stream_path = format!("{}:Zone.Identifier", path.display());
    std::fs::write(&stream_path, b"[ZoneTransfer]\r\nZoneId=3\r\n").expect("ストリーム作成");

    let fs = LocalFileSystem::new();
    let writable: &dyn WritableFileSystem =
        FileSystem::as_writable(&fs).expect("LocalFileSystem は WritableFileSystem を持つ");

    assert!(writable.supports_zone_identifier_removal());
    assert!(
        writable
            .remove_zone_identifier(&path)
            .expect("remove_zone_identifier に失敗")
    );
    assert!(
        std::fs::metadata(&stream_path).is_err(),
        "Zone.Identifier ストリームが残っている"
    );
}

/// `query::direct_modified` は中身の変化を直接 stat で追える（#2327）。一覧
/// （`FindFirstFileW`）や `get_item` が無期限に古いままなのに対する直接 stat の役割そのもの。
#[test]
fn direct_modified_sees_a_change_inside_the_folder() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let child = temp_dir.path().join("child");
    std::fs::create_dir(&child).expect("子フォルダー作成");

    let t0 = query::direct_modified(&child).expect("直接 stat できるはず");

    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(child.join("new.txt"), b"x").expect("子フォルダー内へ書き込み");

    let t1 = query::direct_modified(&child).expect("直接 stat できるはず");
    assert!(
        t1 > t0,
        "子フォルダーへの書き込みが直接 stat の値へ反映されるはず: t0={t0:?}, t1={t1:?}"
    );

    let missing = temp_dir.path().join("no-such-child");
    assert_eq!(
        query::direct_modified(&missing),
        None,
        "存在しないパスは None のはず"
    );
}

/// 実パスの既知フォルダー（ダウンロード）の表示名は Explorer と同じシェル表示名（#2320）。
/// 日本語環境では「ダウンロード」、英語環境では両方 `Downloads` で、環境によらず一致する。
/// 配線が外れると日本語環境で `Downloads` になって落ちる。
#[test]
fn display_name_of_known_folder_matches_shell_display_name() {
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let _com = ComScope::new();
    // SAFETY: 成功時の PWSTR は CoTaskMemAlloc 確保で、文字列へ写した後に解放する。
    let downloads = unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)
            .expect("FOLDERID_Downloads を解決できるはず");
        let path = pwstr.to_string().expect("UTF-16 として読めるはず");
        windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
        std::path::PathBuf::from(path)
    };
    if crate::infrastructure::network_path::is_network_path(&downloads) {
        // NAS へリダイレクトされた環境では表へ入れない仕様（英名のまま）。
        return;
    }
    let expected = crate::infrastructure::drives_root_filesystem::shell_display_name(
        &downloads.to_string_lossy(),
    )
    .expect("ダウンロードのシェル表示名を引けるはず");
    assert_eq!(
        LocalFileSystem::new().get_display_name(&downloads),
        Some(expected)
    );
}

/// 既知フォルダーの名前は `file_name()` より優先される（#2320）。表は実機の言語で決まる
/// （英語環境では空）ので、偽の表で環境によらず表明する。表が答えない場所は従来どおり。
#[test]
fn display_name_prefers_known_folder_name_over_file_name() {
    let known = |path: &Path| {
        (path == Path::new(r"C:\Users\u\Downloads")).then(|| "ダウンロード".to_string())
    };
    assert_eq!(
        display_name_of(Path::new(r"C:\Users\u\Downloads"), known).as_deref(),
        Some("ダウンロード")
    );
    assert_eq!(
        display_name_of(Path::new(r"C:\Users\u\Downloads\sub"), known).as_deref(),
        Some("sub")
    );
    assert_eq!(
        display_name_of(Path::new(r"C:\"), known).as_deref(),
        Some("C:")
    );
}

/// 既知フォルダーでない場所の表示名は従来どおり（#2320 の退行防止）。通常のフォルダーは
/// フォルダー名（既知フォルダーと同名でも）、ドライブルートは `C:`。
#[test]
fn display_name_of_ordinary_folder_and_drive_root_unchanged() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let dir = temp_dir.path().join("Downloads");
    std::fs::create_dir(&dir).unwrap();
    let fs = LocalFileSystem::new();
    assert_eq!(fs.get_display_name(&dir).as_deref(), Some("Downloads"));
    assert_eq!(
        fs.get_display_name(Path::new(r"C:\")).as_deref(),
        Some("C:")
    );
}

/// ボリュームの判定（#2621）。出所が 1 件でも宛先と違うボリュームなら「書き直す」。
///
/// 先頭の 1 件だけ見る変異（兄弟がジャンクションで別ボリュームに解決されるのを見落とす）と、
/// 解決できないときに偽へ倒す変異（照合を飛ばして出所を消しうる）で落ちる。
#[test]
fn move_rewrites_data_checks_every_source_and_fails_safe() {
    let identity = |p: &Path| -> Option<Vec<u16>> {
        let s = p.to_string_lossy();
        if s.starts_with("C:") {
            Some(vec![1])
        } else if s.starts_with("D:") {
            Some(vec![2])
        } else {
            None
        }
    };
    let c = |s: &str| PathBuf::from(s);
    assert!(!move_rewrites_data(
        &[c("C:\\a"), c("C:\\b")],
        Path::new("C:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("C:\\a"), c("D:\\b")],
        Path::new("C:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("C:\\a")],
        Path::new("D:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("X:\\a")],
        Path::new("C:\\dest"),
        &identity
    ));
    assert!(move_rewrites_data(
        &[c("C:\\a")],
        Path::new("X:\\dest"),
        &identity
    ));
}

/// 同じボリュームの中の移動は書き直さない（実ボリュームで解く）。
#[test]
fn native_move_within_one_volume_does_not_rewrite_data() {
    let temp = TempDir::new().unwrap();
    let src = temp.path().join("a.txt");
    File::create(&src).unwrap();
    let dest = temp.path().join("dest");
    std::fs::create_dir(&dest).unwrap();
    let fs = LocalFileSystem::new();
    assert!(!WritableFileSystem::native_move_rewrites_data(
        &fs,
        &[src],
        &dest
    ));
}

/// `supports_exclusive_create` の宣言（#1391）を実 FS で裏付ける。チェックサムファイルの作成は
/// 「`create_file` が既存を拒否する」ことに頼って他者のファイルを守るので、宣言が真なのに
/// `create_file` が既存を切り詰めるよう変わったら、ここで落ちる。
#[test]
fn exclusive_create_declaration_matches_create_file() {
    let fs = LocalFileSystem::new();
    let writable = fs.as_writable().expect("LocalFileSystem は書ける");
    assert!(writable.supports_exclusive_create());

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("out.sha256"), b"someone else's").unwrap();
    let r = writable.create_file(tmp.path(), "out.sha256", None);
    assert!(
        matches!(&r, Err(AppError::AlreadyExists(n)) if n == "out.sha256"),
        "{r:?}"
    );
    assert_eq!(
        std::fs::read(tmp.path().join("out.sha256")).unwrap(),
        b"someone else's",
        "既存の中身を変えない"
    );
}

// ---- #1464 圧縮 / 暗号化 / 非インデックスの属性変更 ----

pub(super) mod ntfs_attribute_tests {
    use super::*;
    use crate::domain::error::AppError;
    use std::os::windows::fs::MetadataExt;

    const R: u32 = 0x1;
    const C: u32 = 0x800;
    const N: u32 = 0x2000;
    const E: u32 = 0x4000;

    fn attrs(path: &Path) -> u32 {
        std::fs::metadata(path).expect("metadata").file_attributes()
    }

    /// `path` のボリュームが圧縮（`FILE_FILE_COMPRESSION`）を報告するか。報告しないときだけ
    /// ログを出して `false`（テストを飛ばす）。報告するなら `true` で、以降の `Unsupported` は
    /// 退行として失敗させる——黙って緑にしない。
    pub(in crate::infrastructure::local_filesystem) fn compression_available(
        path: &Path,
        what: &str,
    ) -> bool {
        use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
        use windows::core::PCWSTR;
        const FILE_FILE_COMPRESSION: u32 = 0x10;

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut root = vec![0u16; 261];
        // SAFETY: `wide` は NUL 終端、`root` は書き込み先の可変バッファ。
        let got_root = unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut root) }.is_ok();
        let mut flags = 0u32;
        let supported = got_root
            // SAFETY: `root` は `GetVolumePathNameW` が NUL 終端で書いたパス。
            && unsafe {
                GetVolumeInformationW(
                    PCWSTR(root.as_ptr()),
                    None,
                    None,
                    None,
                    Some(&mut flags),
                    None,
                )
            }
            .is_ok()
            && flags & FILE_FILE_COMPRESSION != 0;
        if !supported {
            eprintln!("skip {what}: 一時ディレクトリのボリュームが圧縮を報告しない");
        }
        supported
    }

    #[test]
    fn set_attributes_compresses_and_decompresses_file_and_dir() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("big.txt");
        std::fs::write(&file, vec![b'a'; 64 * 1024]).expect("write");
        let dir = tmp.path().join("sub");
        std::fs::create_dir(&dir).expect("mkdir");
        let fs = LocalFileSystem::new();
        if !compression_available(tmp.path(), "compress") {
            return;
        }

        for target in [&file, &dir] {
            let cur = attrs(target);
            fs.set_attributes(target, cur | C).expect("compress");
            assert_eq!(attrs(target) & C, C, "{target:?} に C が立つ");
            let cur = attrs(target);
            fs.set_attributes(target, cur & !C).expect("decompress");
            assert_eq!(attrs(target) & C, 0, "{target:?} から C が消える");
        }
    }

    #[test]
    fn set_attributes_compresses_readonly_file() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("ro.txt");
        std::fs::write(&file, vec![b'b'; 32 * 1024]).expect("write");
        let fs = LocalFileSystem::new();
        if !compression_available(tmp.path(), "compress readonly") {
            return;
        }
        let base = attrs(&file);
        fs.set_attributes(&file, base | R).expect("readonly");

        fs.set_attributes(&file, attrs(&file) | C)
            .expect("compress readonly");
        let a = attrs(&file);
        assert_eq!(a & (R | C), R | C, "R と C が両方立つ: {a:#x}");
        // 後始末（読み取り専用だと TempDir の削除が失敗しうる）。
        fs.set_attributes(&file, a & !R & !C).expect("cleanup");
    }

    #[test]
    fn set_attributes_toggles_not_content_indexed() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("n.txt");
        std::fs::write(&file, b"x").expect("write");
        let fs = LocalFileSystem::new();
        fs.set_attributes(&file, attrs(&file) | N).expect("set N");
        assert_eq!(attrs(&file) & N, N);
        fs.set_attributes(&file, attrs(&file) & !N)
            .expect("clear N");
        assert_eq!(attrs(&file) & N, 0);
    }

    /// mask の外のビット（圧縮 C）は、渡した値が 0 でも実際の属性のまま残る（#1464）。
    /// 退行（mask の外を値どおり 0 にして解凍する）で C が消えて落ちる。
    #[test]
    fn set_attributes_masked_keeps_bits_outside_mask() {
        const H: u32 = 0x2;
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("m.txt");
        std::fs::write(&file, vec![b'c'; 64 * 1024]).expect("write");
        let fs = LocalFileSystem::new();
        if !compression_available(tmp.path(), "masked keeps compressed") {
            return;
        }
        fs.set_attributes(&file, attrs(&file) | C)
            .expect("compress");
        assert_eq!(attrs(&file) & C, C, "前提: C が立っている");

        // 古い値（C 無し）+ H を、mask=H で適用する。
        let stale = attrs(&file) & !C;
        fs.set_attributes_masked(&file, stale | H, H)
            .expect("masked");
        let a = attrs(&file);
        assert_eq!(a & C, C, "mask の外の C が残る: {a:#x}");
        assert_eq!(a & H, H, "H が付く: {a:#x}");

        fs.set_attributes_masked(&file, 0, H | C).expect("cleanup");
    }

    /// mask のビットだけが外れ、他（読み取り専用 R）は残る。
    #[test]
    fn set_attributes_masked_clears_only_masked_bit() {
        const H: u32 = 0x2;
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("hr.txt");
        std::fs::write(&file, b"x").expect("write");
        let fs = LocalFileSystem::new();
        fs.set_attributes(&file, attrs(&file) | H | R).expect("H|R");

        fs.set_attributes_masked(&file, 0, H).expect("clear H");
        let a = attrs(&file);
        assert_eq!(a & H, 0, "H が外れる: {a:#x}");
        assert_eq!(a & R, R, "R は残る: {a:#x}");

        fs.set_attributes(&file, a & !R).expect("cleanup");
    }

    #[ignore = "EncryptFileW は初回にユーザーの証明書ストアへ EFS 証明書を自動生成し、実行環境を恒久的に変えるため手動実行のみ"]
    #[test]
    fn set_attributes_encrypt_ok_or_unsupported() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("enc.txt");
        std::fs::write(&file, b"secret").expect("write");
        let fs = LocalFileSystem::new();
        match fs.set_attributes(&file, attrs(&file) | E) {
            Ok(()) => {
                assert_eq!(
                    attrs(&file) & E,
                    E,
                    "Ok なのに E が立たない（黙った no-op）"
                );
                fs.set_attributes(&file, attrs(&file) & !E)
                    .expect("decrypt");
                assert_eq!(attrs(&file) & E, 0, "解除で E が消える");
            }
            Err(AppError::Unsupported) => {
                eprintln!("encrypt: この環境では非対応（Unsupported）");
            }
            Err(e) => panic!("Ok でも Unsupported でもない: {e:?}"),
        }
    }
}

// ─── open_overwrite_existing（#1369）───────────────────────────────────────

/// 隠し属性のファイルを置き換えられ、隠し属性が残る。`File::create`（CREATE_ALWAYS）で実装すると
/// アクセス拒否で失敗する（成功しても属性が消える）。
#[test]
fn open_overwrite_existing_keeps_hidden_attribute() {
    use std::io::Write;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("hidden.txt");
    std::fs::write(&path, b"old old old").expect("write");
    let fs = LocalFileSystem::new();
    let hidden = FILE_ATTRIBUTE_HIDDEN.0;
    fs.set_attributes(&path, hidden).expect("set hidden");

    let mut w = fs
        .open_overwrite_existing(&path)
        .unwrap_or_else(|e| panic!("隠し属性のファイルを開けない: {e:?}"));
    w.write_all(b"new").expect("write");
    w.flush().expect("flush");
    drop(w);

    assert_eq!(std::fs::read(&path).expect("read"), b"new");
    assert_eq!(
        fs.get_item(&path).expect("get_item").attributes & hidden,
        hidden,
        "隠し属性が消えた"
    );
}

/// 無いパスは作らずに失敗する（置き換え専用の口で、新規作成に化けない）。
#[test]
fn open_overwrite_existing_does_not_create() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("missing.txt");
    let fs = LocalFileSystem::new();
    assert!(fs.open_overwrite_existing(&path).is_err());
    assert!(!path.exists(), "無いパスにファイルが作られた");
}

/// 仮想ごみ箱（#1434）: UNC は文字列の形だけで対象になる（`\\?\UNC\` の拡張表記も）。
#[test]
fn unc_paths_support_virtual_trash() {
    let fs = LocalFileSystem::new();
    assert!(fs.supports_virtual_trash(Path::new(r"\\server\share\a")));
    assert!(fs.supports_virtual_trash(Path::new(r"\\?\UNC\server\share\a")));
}

/// 仮想ごみ箱（#1434）: 固定ディスク（実機のシステムドライブ）はシェルのごみ箱を使うので対象外。
#[test]
fn fixed_system_drive_does_not_support_virtual_trash() {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let fs = LocalFileSystem::new();
    assert!(!fs.supports_virtual_trash(Path::new(&format!(r"{drive}\Windows\a.txt"))));
}

/// 仮想ごみ箱（#1434）の分類規則。ドライブ種別を差し替えて、リムーバブル・ネットワークだけが
/// 真になること、`\\?\C:\` の長形式もドライブ文字として扱うこと、判定できない形は偽であることを守る。
#[test]
fn virtual_trash_location_rule_depends_on_drive_type() {
    let types = |letter: char| match letter.to_ascii_lowercase() {
        'r' => DRIVE_REMOVABLE,
        'n' => DRIVE_REMOTE,
        _ => 3, // DRIVE_FIXED
    };
    assert!(location_lacks_recycle_bin(r"R:\a", types));
    assert!(location_lacks_recycle_bin(r"n:\a", types));
    assert!(location_lacks_recycle_bin(r"\\?\N:\a", types));
    assert!(!location_lacks_recycle_bin(r"C:\a", types));
    assert!(!location_lacks_recycle_bin(r"\\?\C:\a", types));
    assert!(location_lacks_recycle_bin("//server/share/a", types));
    assert!(!location_lacks_recycle_bin(r"relative\a", types));
    assert!(!location_lacks_recycle_bin("::{GUID}", types));
    assert_eq!(classify_location(r"\\?\unc\s\x"), PathLocation::Unc);
    assert_eq!(classify_location(r"\\?\C:\x"), PathLocation::Drive('C'));
}

/// ローカルの `item_location` は境界パスをそのまま物理パスにする（UNC も同じ）。
#[test]
fn item_location_matches_resolver_identity() {
    let fs = LocalFileSystem::new();
    for p in [r"C:\x\a.txt", r"\\srv\share\a.txt"] {
        assert_eq!(
            fs.item_location(Path::new(p)),
            Some(crate::domain::virtual_path::VirtualPath::Physical(
                PathBuf::from(p)
            ))
        );
    }
}

/// 取得コピーのゾーンはファイル自身のマークをそのまま返す（#2896）。
#[test]
fn fetched_copy_zone_reads_the_file_itself() {
    use crate::domain::zone_identifier::ZoneId;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"x").unwrap();
    let fs = LocalFileSystem::new();
    assert_eq!(fs.fetched_copy_zone(&path), None);

    std::fs::write(
        format!("{}:Zone.Identifier", path.display()),
        "[ZoneTransfer]\r\nZoneId=3\r\n",
    )
    .unwrap();
    assert_eq!(fs.fetched_copy_zone(&path), Some(ZoneId::Internet));
}
