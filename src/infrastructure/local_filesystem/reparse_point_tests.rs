//! リパースポイント（ジャンクション / シンボリックリンク）に対する破壊的操作の安全性検証（#1402）。
//!
//! リンクを辿ってしまう実装は **リンク先の実データを壊す**（削除なら中身が消え、タイムスタンプ
//! 変更ならリンク先の日時が書き換わる）。ここでは削除・タイムスタンプ変更・コピー/移動を実際の
//! リンクに対して実行し、毎回「リンク先の実体が無傷であること」を確かめる。
//!
//! リンクの作り方（ジャンクションは必ず作れる / シンボリックリンクは特権が要るのでスキップ）は
//! [`crate::tests::links`] に集約してある。クロス FS コピーの走査ガード（#1516）が同じリンクを
//! 材料にするため、両方から使えるところへ置いた。

use super::*;
use crate::domain::file_system::FileType;
use crate::infrastructure::com_scope::ComScope;
use crate::tests::links::{
    is_reparse_point, link_is_gone, make_junction, set_reparse_tag, try_dir_symlink,
    try_file_symlink,
};
use crate::tests::recycle_bin::{Recycled, SweptTempDir, temp_dir};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// リンク先の実体一式。`target_dir/payload.txt` と `target_file` が無傷かどうかで
/// 「リンクを辿って壊したか」を判定する。
struct Fixture {
    _temp: SweptTempDir,
    root: PathBuf,
    target_dir: PathBuf,
    target_file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        // ごみ箱へ送る材料を作るので、名前に目印と PID の入る一時ディレクトリを使う（#1786）。
        let temp = temp_dir();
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

// ---------------------------------------------------------------- 一覧

/// `list_directory` はジャンクションの reparse tag（0xA0000003）を載せ、通常ファイルは 0（#1481）。
#[test]
fn list_directory_carries_reparse_tag_for_junction() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.list_directory(&fx.root, &mut sink, None).expect("list");

    let find = |name: &str| {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} が一覧に無い"))
    };
    let j = find("J");
    assert_eq!(j.reparse_tag, 0xA000_0003);
    assert!(j.is_link_reparse_point());
    let f = find("targetfile.txt");
    assert_eq!(f.reparse_tag, 0);
    assert!(!f.is_link_reparse_point());
}

/// 重複除去（0x8000_0013）tag のファイルは `File` 型、リンク系の tag（AF_UNIX 0x8000_0023）は
/// `Symlink` 型で返る。一覧（`list_directory`）と単項目取得（`get_item`）の**両方**で（#2402）。
///
/// 落ちる条件: `query.rs` の分類を reparse 属性だけの判定へ戻す、または一覧／単項目の
/// どちらかの分類だけ書き漏らす。合成 tag のファイルは読むと 1920 になるので内容は読まない。
#[test]
fn list_directory_types_a_dedup_tagged_file_as_file() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let dedup = fx.root.join("dedup.bin");
    let unix = fx.root.join("afunix.bin");
    std::fs::write(&dedup, b"x").expect("dedup file");
    std::fs::write(&unix, b"x").expect("afunix file");
    set_reparse_tag(&dedup, 0x8000_0013);
    set_reparse_tag(&unix, 0x8000_0023);

    let fs = LocalFileSystem::new();
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.list_directory(&fx.root, &mut sink, None).expect("list");
    let find = |name: &str| {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} が一覧に無い"))
            .clone()
    };

    let check = |d: &FileItem, u: &FileItem, via: &str| {
        assert_eq!(d.file_type, FileType::File, "{via}: dedup は File");
        assert_eq!(d.reparse_tag, 0x8000_0013, "{via}");
        assert!(d.is_reparse_point(), "{via}");
        assert!(!d.is_opaque_reparse_point(), "{via}");
        assert_eq!(u.file_type, FileType::Symlink, "{via}: AF_UNIX は Symlink");
        assert!(u.is_opaque_reparse_point(), "{via}");
    };
    check(&find("dedup.bin"), &find("afunix.bin"), "list_directory");
    let d = fs.get_item(&dedup).expect("get_item dedup");
    let u = fs.get_item(&unix).expect("get_item afunix");
    check(&d, &u, "get_item");
}

// ---------------------------------------------------------------- 削除

/// ごみ箱削除（D）はジャンクション自体だけを消し、リンク先の中身を巻き込まない。
#[test]
fn trash_delete_of_a_junction_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&link));
    result.expect("ジャンクションのごみ箱削除");

    assert!(link_is_gone(&link), "ジャンクション自体が消えていない");
    fx.assert_target_dir_intact("ジャンクションのごみ箱削除");
}

/// 完全削除（Shift+D）も同じくジャンクション自体だけを消す。
#[test]
fn permanent_delete_of_a_junction_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(std::slice::from_ref(&link), None, None, None, None)
        .expect("ジャンクションの完全削除");

    assert!(link_is_gone(&link), "ジャンクション自体が消えていない");
    fx.assert_target_dir_intact("ジャンクションの完全削除");
}

/// `remove_empty_dir`（#2029）はジャンクション自体を拒み、リンク先の中身を巻き込まない。
///
/// ターゲット（`target_dir`）は空でない（`payload.txt` を持つ）——reparse point はリンク先が
/// 空でなくても消えてしまうので、`FILE_ATTRIBUTE_REPARSE_POINT` を先に見て拒む契約を確かめる。
#[test]
fn remove_empty_dir_refuses_a_junction_and_keeps_the_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let result = fs.remove_empty_dir(&link);

    assert!(result.is_err(), "ジャンクションは消せてはならない");
    assert!(!link_is_gone(&link), "ジャンクション自体が消えてしまった");
    fx.assert_target_dir_intact("remove_empty_dir のジャンクション拒否");
}

/// **配下にジャンクションを含むフォルダー**を削除しても、リンク先の実体は巻き込まれない。
///
/// 本命の事故シナリオ。トップレベルのリンクを消すときと違い、こちらは再帰削除の途中で
/// リンクに出くわす。ごみ箱削除・完全削除の両方で確かめる。
#[test]
fn deleting_a_folder_that_contains_a_junction_keeps_the_link_target() {
    for permanent in [false, true] {
        let _com = ComScope::new();
        let fx = Fixture::new();
        let outer = fx.root.join("outer");
        std::fs::create_dir(&outer).expect("outer");
        std::fs::write(outer.join("own.txt"), b"own").expect("own file");
        make_junction(&outer.join("J"), &fx.target_dir);

        let fs = LocalFileSystem::new();
        // ごみ箱送りの側だけガードが要る（完全削除はごみ箱を経由しないので残骸を作らない）。
        let mut _trash = None;
        let what = if permanent {
            fs.delete_items_permanently(std::slice::from_ref(&outer), None, None, None, None)
                .expect("配下にジャンクションを含むフォルダーの完全削除");
            "配下にジャンクションを含むフォルダーの完全削除"
        } else {
            let (guard, result) = Recycled::send(&fs, std::slice::from_ref(&outer));
            result.expect("配下にジャンクションを含むフォルダーのごみ箱削除");
            _trash = Some(guard);
            "配下にジャンクションを含むフォルダーのごみ箱削除"
        };

        assert!(link_is_gone(&outer), "{what}: フォルダー自体が消えていない");
        fx.assert_target_dir_intact(what);
    }
}

/// ディレクトリシンボリックリンクでも、ごみ箱削除・完全削除ともリンク自体だけを消す。
#[test]
fn delete_of_a_directory_symlink_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();

    let trashed = fx.root.join("DS_trash");
    if !try_dir_symlink(&trashed, &fx.target_dir) {
        return;
    }
    let permanent = fx.root.join("DS_perm");
    assert!(try_dir_symlink(&permanent, &fx.target_dir));

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&trashed));
    result.expect("ディレクトリシンボリックリンクのごみ箱削除");
    fs.delete_items_permanently(std::slice::from_ref(&permanent), None, None, None, None)
        .expect("ディレクトリシンボリックリンクの完全削除");

    assert!(link_is_gone(&trashed), "リンク自体が消えていない（ごみ箱）");
    assert!(link_is_gone(&permanent), "リンク自体が消えていない（完全）");
    fx.assert_target_dir_intact("ディレクトリシンボリックリンクの削除");
}

/// ファイルシンボリックリンクの削除でも、リンク先ファイルは残る。
#[test]
fn delete_of_a_file_symlink_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();

    let trashed = fx.root.join("FS_trash.txt");
    if !try_file_symlink(&trashed, &fx.target_file) {
        return;
    }
    let permanent = fx.root.join("FS_perm.txt");
    assert!(try_file_symlink(&permanent, &fx.target_file));

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&trashed));
    result.expect("ファイルシンボリックリンクのごみ箱削除");
    fs.delete_items_permanently(std::slice::from_ref(&permanent), None, None, None, None)
        .expect("ファイルシンボリックリンクの完全削除");

    assert!(link_is_gone(&trashed), "リンク自体が消えていない（ごみ箱）");
    assert!(link_is_gone(&permanent), "リンク自体が消えていない（完全）");
    fx.assert_target_file_intact("ファイルシンボリックリンクの削除");
}

/// 昇格しない恒久削除（#2368。リンク置き換えの退避の削除と巻き戻しのリンク撤去）も 1 パス目は
/// 通常の恒久削除と同じなので、リンク自体だけを消し、通常のファイルは消せる。
#[test]
fn permanent_delete_without_elevation_removes_only_the_link() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let plain = fx.root.join("plain.txt");
    std::fs::write(&plain, b"x").unwrap();
    let junction = fx.root.join("J_noelev");
    make_junction(&junction, &fx.target_dir);

    let fs = LocalFileSystem::new();
    fs.delete_permanently_without_elevation(&[plain.clone(), junction.clone()])
        .expect("昇格しない恒久削除");

    assert!(
        std::fs::symlink_metadata(&plain).is_err(),
        "通常のファイルが消えていない"
    );
    assert!(link_is_gone(&junction), "ジャンクション自体が消えていない");
    fx.assert_target_dir_intact("昇格しない恒久削除");

    let file_link = fx.root.join("FS_noelev.txt");
    if !try_file_symlink(&file_link, &fx.target_file) {
        return;
    }
    fs.delete_permanently_without_elevation(std::slice::from_ref(&file_link))
        .expect("ファイルシンボリックリンクの昇格しない恒久削除");
    assert!(link_is_gone(&file_link), "リンク自体が消えていない");
    fx.assert_target_file_intact("ファイルシンボリックリンクの昇格しない恒久削除");
}

// ------------------------------------------------- タイムスタンプ変更

/// タイムスタンプ変更（T）はジャンクション自体の日時を変え、リンク先の日時は変えない（#1402）。
///
/// `CreateFileW` から `FILE_FLAG_OPEN_REPARSE_POINT` を外すと、この assert のうち
/// 「リンク先が動いていない」側が落ちる（実測でリンク先の更新日時が新日時に書き換わった）。
#[test]
fn update_timestamps_on_a_junction_does_not_touch_the_link_target() {
    let _com = ComScope::new();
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
    let _com = ComScope::new();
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
    let _com = ComScope::new();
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
    let _com = ComScope::new();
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
        transfer::ConflictHandling::PREAPPROVED,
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
        transfer::ConflictHandling::PREAPPROVED,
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
