//! リパースポイント（ジャンクション / シンボリックリンク）に対する破壊的操作の安全性検証（#1402）。
//!
//! リンクを辿ってしまう実装は **リンク先の実データを壊す**（削除なら中身が消え、タイムスタンプ
//! 変更ならリンク先の日時が書き換わる）。ここでは削除・タイムスタンプ変更・コピー/移動を実際の
//! リンクに対して実行し、毎回「リンク先の実体が無傷であること」を確かめる。
//!
//! リンクの作り方で 2 段構えになっている点に注意：
//!
//! - **ジャンクション** は特権を必要としないため CI でも必ず作れる。作成失敗は環境不備なので
//!   panic させる（スキップにすると、テストが 1 つも実体を検証しないまま緑になる）。
//! - **シンボリックリンク** は `SeCreateSymbolicLinkPrivilege`（管理者権限か開発者モード）が要る。
//!   作成できない環境ではスキップする。ジャンクション側が必ず走るので、スキップだけで
//!   全体が緑になることはない。

use super::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;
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

/// リンク先の実体一式。`target_dir/payload.txt` と `target_file` が無傷かどうかで
/// 「リンクを辿って壊したか」を判定する。
struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    target_dir: PathBuf,
    target_file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = temp.path().to_path_buf();
        let target_dir = root.join("target");
        std::fs::create_dir(&target_dir).expect("target dir");
        std::fs::write(target_dir.join("payload.txt"), b"important data").expect("payload");
        let target_file = root.join("targetfile.txt");
        std::fs::write(&target_file, b"important file").expect("target file");
        Fixture {
            _temp: temp,
            root,
            target_dir,
            target_file,
        }
    }

    /// リンク先のディレクトリとその中身がそのまま残っていること。
    fn assert_target_dir_intact(&self, what: &str) {
        assert!(
            self.target_dir.is_dir(),
            "{what}: リンク先ディレクトリごと消えている: {}",
            self.target_dir.display()
        );
        let payload = self.target_dir.join("payload.txt");
        assert!(
            payload.exists(),
            "{what}: リンクを辿ってリンク先の中身を消している: {}",
            payload.display()
        );
        assert_eq!(
            std::fs::read(&payload).expect("payload 読み取り"),
            b"important data",
            "{what}: リンク先の中身が書き換わっている"
        );
    }

    /// リンク先のファイルがそのまま残っていること。
    fn assert_target_file_intact(&self, what: &str) {
        assert_eq!(
            std::fs::read(&self.target_file).unwrap_or_default(),
            b"important file",
            "{what}: リンクを辿ってリンク先のファイルを壊している: {}",
            self.target_file.display()
        );
    }
}

/// ディレクトリジャンクションを作る。特権不要なので、作れない場合は環境不備として panic する。
fn make_junction(link: &Path, target: &Path) {
    let out = Command::new("cmd")
        .args([
            "/c",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .output()
        .expect("mklink /J の起動に失敗");
    assert!(
        is_reparse_point(link),
        "ジャンクションを作成できなかった（特権不要のはずなので環境不備）: {} status={} stdout={} stderr={}",
        link.display(),
        out.status,
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
}

/// ディレクトリシンボリックリンクを作る。特権が無ければ `false`（スキップ）。
fn try_dir_symlink(link: &Path, target: &Path) -> bool {
    match std::os::windows::fs::symlink_dir(target, link) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skip: ディレクトリシンボリックリンクを作成できない環境 ({e})");
            false
        }
    }
}

/// ファイルシンボリックリンクを作る。特権が無ければ `false`（スキップ）。
fn try_file_symlink(link: &Path, target: &Path) -> bool {
    match std::os::windows::fs::symlink_file(target, link) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skip: ファイルシンボリックリンクを作成できない環境 ({e})");
            false
        }
    }
}

/// パス自身がリパースポイントか（辿らずに判定する）。
fn is_reparse_point(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
            m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        })
        .unwrap_or(false)
}

/// リンク自体が消えたか（`exists()` はリンクを辿るので、辿らない `symlink_metadata` で見る）。
fn link_is_gone(link: &Path) -> bool {
    std::fs::symlink_metadata(link).is_err()
}

/// リンク自体の更新日時（辿らない）。
fn own_modified(path: &Path) -> SystemTime {
    std::fs::symlink_metadata(path)
        .expect("symlink_metadata")
        .modified()
        .expect("modified")
}

fn assert_close(actual: SystemTime, expected: SystemTime, what: &str) {
    let diff = actual
        .duration_since(expected)
        .unwrap_or_else(|e| e.duration());
    assert!(
        diff < Duration::from_secs(2),
        "{what}: 期待した日時と離れすぎている (差 {diff:?})"
    );
}

// ---------------------------------------------------------------- 削除

/// ごみ箱削除（D）はジャンクション自体だけを消し、リンク先の中身を巻き込まない。
#[test]
fn trash_delete_of_a_junction_keeps_the_link_target() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    fs.delete_items(std::slice::from_ref(&link), None, None, None, None)
        .expect("ジャンクションのごみ箱削除");

    assert!(link_is_gone(&link), "ジャンクション自体が消えていない");
    fx.assert_target_dir_intact("ジャンクションのごみ箱削除");
}

/// 完全削除（Shift+D）も同じくジャンクション自体だけを消す。
#[test]
fn permanent_delete_of_a_junction_keeps_the_link_target() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(std::slice::from_ref(&link), None, None, None, None)
        .expect("ジャンクションの完全削除");

    assert!(link_is_gone(&link), "ジャンクション自体が消えていない");
    fx.assert_target_dir_intact("ジャンクションの完全削除");
}

/// **配下にジャンクションを含むフォルダー**を削除しても、リンク先の実体は巻き込まれない。
///
/// 本命の事故シナリオ。トップレベルのリンクを消すときと違い、こちらは再帰削除の途中で
/// リンクに出くわす。ごみ箱削除・完全削除の両方で確かめる。
#[test]
fn deleting_a_folder_that_contains_a_junction_keeps_the_link_target() {
    for permanent in [false, true] {
        let _com = ComGuard::new();
        let fx = Fixture::new();
        let outer = fx.root.join("outer");
        std::fs::create_dir(&outer).expect("outer");
        std::fs::write(outer.join("own.txt"), b"own").expect("own file");
        make_junction(&outer.join("J"), &fx.target_dir);

        let fs = LocalFileSystem::new();
        let what = if permanent {
            fs.delete_items_permanently(std::slice::from_ref(&outer), None, None, None, None)
                .expect("配下にジャンクションを含むフォルダーの完全削除");
            "配下にジャンクションを含むフォルダーの完全削除"
        } else {
            fs.delete_items(std::slice::from_ref(&outer), None, None, None, None)
                .expect("配下にジャンクションを含むフォルダーのごみ箱削除");
            "配下にジャンクションを含むフォルダーのごみ箱削除"
        };

        assert!(link_is_gone(&outer), "{what}: フォルダー自体が消えていない");
        fx.assert_target_dir_intact(what);
    }
}

/// ディレクトリシンボリックリンクでも、ごみ箱削除・完全削除ともリンク自体だけを消す。
#[test]
fn delete_of_a_directory_symlink_keeps_the_link_target() {
    let _com = ComGuard::new();
    let fx = Fixture::new();

    let trashed = fx.root.join("DS_trash");
    if !try_dir_symlink(&trashed, &fx.target_dir) {
        return;
    }
    let permanent = fx.root.join("DS_perm");
    assert!(try_dir_symlink(&permanent, &fx.target_dir));

    let fs = LocalFileSystem::new();
    fs.delete_items(std::slice::from_ref(&trashed), None, None, None, None)
        .expect("ディレクトリシンボリックリンクのごみ箱削除");
    fs.delete_items_permanently(std::slice::from_ref(&permanent), None, None, None, None)
        .expect("ディレクトリシンボリックリンクの完全削除");

    assert!(link_is_gone(&trashed), "リンク自体が消えていない（ごみ箱）");
    assert!(link_is_gone(&permanent), "リンク自体が消えていない（完全）");
    fx.assert_target_dir_intact("ディレクトリシンボリックリンクの削除");
}

/// ファイルシンボリックリンクの削除でも、リンク先ファイルは残る。
#[test]
fn delete_of_a_file_symlink_keeps_the_link_target() {
    let _com = ComGuard::new();
    let fx = Fixture::new();

    let trashed = fx.root.join("FS_trash.txt");
    if !try_file_symlink(&trashed, &fx.target_file) {
        return;
    }
    let permanent = fx.root.join("FS_perm.txt");
    assert!(try_file_symlink(&permanent, &fx.target_file));

    let fs = LocalFileSystem::new();
    fs.delete_items(std::slice::from_ref(&trashed), None, None, None, None)
        .expect("ファイルシンボリックリンクのごみ箱削除");
    fs.delete_items_permanently(std::slice::from_ref(&permanent), None, None, None, None)
        .expect("ファイルシンボリックリンクの完全削除");

    assert!(link_is_gone(&trashed), "リンク自体が消えていない（ごみ箱）");
    assert!(link_is_gone(&permanent), "リンク自体が消えていない（完全）");
    fx.assert_target_file_intact("ファイルシンボリックリンクの削除");
}

// ------------------------------------------------- タイムスタンプ変更

/// タイムスタンプ変更（T）はジャンクション自体の日時を変え、リンク先の日時は変えない（#1402）。
///
/// `CreateFileW` から `FILE_FLAG_OPEN_REPARSE_POINT` を外すと、この assert のうち
/// 「リンク先が動いていない」側が落ちる（実測でリンク先の更新日時が新日時に書き換わった）。
#[test]
fn update_timestamps_on_a_junction_does_not_touch_the_link_target() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    // リンク先に既知の基準日時を置く（リンク自体の新日時とは十分離す）。
    let base = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    fs.update_timestamps(&fx.target_dir, None, Some(base), None, None)
        .expect("リンク先の基準日時設定");

    let new_time = SystemTime::now() - Duration::from_secs(3600);
    fs.update_timestamps(&link, None, Some(new_time), None, None)
        .expect("ジャンクションのタイムスタンプ変更");

    // 事故の内容を直接名指しできるよう、リンク先が動いていないことを先に見る。
    assert_close(
        own_modified(&fx.target_dir),
        base,
        "リンク先の更新日時が書き換わっている（リンクを辿っている）",
    );
    assert_close(
        own_modified(&link),
        new_time,
        "ジャンクション自体の更新日時",
    );
    fx.assert_target_dir_intact("ジャンクションのタイムスタンプ変更");
}

/// ファイルシンボリックリンクでも、変更対象はリンク自体でリンク先は動かない。
#[test]
fn update_timestamps_on_a_file_symlink_does_not_touch_the_link_target() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let link = fx.root.join("FS.txt");
    if !try_file_symlink(&link, &fx.target_file) {
        return;
    }

    let fs = LocalFileSystem::new();
    let base = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    fs.update_timestamps(&fx.target_file, None, Some(base), None, None)
        .expect("リンク先の基準日時設定");

    let new_time = SystemTime::now() - Duration::from_secs(3600);
    fs.update_timestamps(&link, None, Some(new_time), None, None)
        .expect("シンボリックリンクのタイムスタンプ変更");

    assert_close(
        own_modified(&fx.target_file),
        base,
        "リンク先の更新日時が書き換わっている（リンクを辿っている）",
    );
    assert_close(own_modified(&link), new_time, "リンク自体の更新日時");
    fx.assert_target_file_intact("シンボリックリンクのタイムスタンプ変更");
}

/// 読み取り側もリンク自体を見る。ダイアログの初期値と Undo の旧値が、書き込み対象
/// （リンク自体）と食い違わないために必要（#1402）。
#[test]
fn read_timestamps_returns_the_links_own_timestamps() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let target_time = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    fs.update_timestamps(&fx.target_dir, None, Some(target_time), None, None)
        .expect("リンク先の日時設定");
    let link_time = SystemTime::now() - Duration::from_secs(3600);
    fs.update_timestamps(&link, None, Some(link_time), None, None)
        .expect("リンクの日時設定");

    let read = fs.read_timestamps(&link).expect("read_timestamps");
    assert_close(
        read.modified.expect("modified"),
        link_time,
        "read_timestamps がリンク先の日時を返している",
    );
}

// -------------------------------------------------------- コピー / 移動

/// ジャンクションのコピー・移動でリンク先の中身が失われないこと、および現状の挙動
/// （コピー = 実体の複製 / 移動 = リンクのまま）を仕様として固定する（#1402）。
///
/// 移動が「リンクのまま」なのは **同一ボリューム内**（`TempDir` の下で完結する）の話。
/// ボリュームをまたぐ移動は測っていないので、ここでは何も主張しない。
#[test]
fn copy_and_move_of_a_junction_keep_the_link_target() {
    let _com = ComGuard::new();
    let fx = Fixture::new();
    let dest = fx.root.join("dest");
    std::fs::create_dir(&dest).expect("dest");

    let copied_src = fx.root.join("J_copy");
    make_junction(&copied_src, &fx.target_dir);
    transfer::copy_items(
        std::slice::from_ref(&copied_src),
        &dest,
        None,
        None,
        None,
        true,
    )
    .expect("ジャンクションのコピー");
    let copied = dest.join("J_copy");

    let moved_src = fx.root.join("J_move");
    make_junction(&moved_src, &fx.target_dir);
    transfer::move_items(
        std::slice::from_ref(&moved_src),
        &dest,
        None,
        None,
        None,
        true,
    )
    .expect("ジャンクションの移動");
    let moved = dest.join("J_move");

    // コピーはリンクを辿り、リンク先の実体を複製する（コピー先はジャンクションではない）。
    assert!(
        !is_reparse_point(&copied),
        "コピー先がジャンクションになっている（実測ではリンクは複製されず実体が複製される）"
    );
    assert!(
        copied.join("payload.txt").exists(),
        "コピー先にリンク先の中身が複製されていない"
    );

    // 同一ボリューム内の移動はジャンクションのまま運ばれ、出所からは消える。
    assert!(
        is_reparse_point(&moved),
        "移動先がジャンクションでなくなっている（同一ボリュームの移動はリンクのまま運ばれる）"
    );
    assert!(
        link_is_gone(&moved_src),
        "移動元のジャンクションが残っている"
    );
    assert!(
        moved.join("payload.txt").exists(),
        "移動後のジャンクションがリンク先を指していない"
    );

    fx.assert_target_dir_intact("ジャンクションのコピー/移動");
}
