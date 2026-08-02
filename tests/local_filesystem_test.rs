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

/// ローカル転送（`IFileOperation`）が転送速度・残り時間の材料になる実バイト進捗を
/// 通知することを確かめる（#904）。
///
/// `IFileOperation` 自身はバイト数を教えず `UpdateProgress` の作業単位しかくれないので、
/// 通知側が「トップレベルの実サイズ合計 × 進捗比率」へ写している。これが壊れると
/// 進捗ダイアログのバイトバーと速度表示が同時に無言で死ぬ。
#[test]
fn copy_items_reports_real_byte_progress_for_plain_files() {
    use nextfiler::domain::file_system::{ByteProgressScope, ProgressInfo};
    use std::sync::{Arc, Mutex};

    init_com();
    let dir = tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dest_dir = dir.path().join("dest");
    fs::create_dir_all(&src_dir).expect("src dir");
    fs::create_dir_all(&dest_dir).expect("dest dir");

    // 32 KiB（作業単位の粒度）を上回る大きさにして、完了以外の中間通知も出させる。
    let sizes = [200 * 1024usize, 100 * 1024];
    let mut srcs = Vec::new();
    for (i, size) in sizes.iter().enumerate() {
        let p = src_dir.join(format!("f{i}.bin"));
        fs::write(&p, vec![7u8; *size]).expect("write src");
        srcs.push(p);
    }
    let expected_total: u64 = sizes.iter().map(|s| *s as u64).sum();

    let seen: Arc<Mutex<Vec<(u64, u64, ByteProgressScope)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb = move |info: ProgressInfo| {
        sink.lock()
            .unwrap()
            .push((info.total_bytes, info.processed_bytes, info.byte_scope));
    };
    let logged: &(dyn Fn(ProgressInfo) + Send + Sync) = &cb;

    let fs_impl = LocalFileSystem::new();
    let delegate = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&delegate, true);
    fs_impl
        .copy_items(
            &srcs,
            None,
            &dest_dir,
            None,
            &mut conflict,
            Some(logged),
            None,
        )
        .expect("copy");

    let rows = seen.lock().unwrap().clone();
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
    uninit_com();
}

/// フォルダーが混ざる転送では総バイト量を確定できない（再帰走査が要る）ため、
/// バイト進捗は 0 のまま＝速度・残り時間は出さない（#904）。
///
/// **ファイルとフォルダーを混ぜて渡すのが要点**。フォルダー単独だと `metadata().len()` が
/// 0 を返すので「ディレクトリを弾く」判定を消しても総量 0 ＝出さない、で通ってしまう。
#[test]
fn copy_items_reports_no_byte_progress_when_a_directory_is_included() {
    use nextfiler::domain::file_system::ProgressInfo;
    use std::sync::{Arc, Mutex};

    init_com();
    let dir = tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dest_dir = dir.path().join("dest");
    let tree = src_dir.join("tree");
    fs::create_dir_all(&tree).expect("tree");
    fs::create_dir_all(&dest_dir).expect("dest dir");
    fs::write(tree.join("inner.bin"), vec![7u8; 100 * 1024]).expect("write inner");
    let plain = src_dir.join("plain.bin");
    fs::write(&plain, vec![7u8; 200 * 1024]).expect("write plain");

    let seen: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let cb = move |info: ProgressInfo| sink.lock().unwrap().push(info.total_bytes);
    let logged: &(dyn Fn(ProgressInfo) + Send + Sync) = &cb;

    let fs_impl = LocalFileSystem::new();
    let delegate = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&delegate, true);
    fs_impl
        .copy_items(
            &[plain.clone(), tree.clone()],
            None,
            &dest_dir,
            None,
            &mut conflict,
            Some(logged),
            None,
        )
        .expect("copy");

    let rows = seen.lock().unwrap().clone();
    assert!(!rows.is_empty(), "進捗が 1 件も来ていない");
    assert!(
        rows.iter().all(|t| *t == 0),
        "総量が分からないのにバイト進捗を出している: {rows:?}"
    );
    uninit_com();
}
