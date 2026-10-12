//! FS 跨ぎのストリーミングコピーが、宛先の既存物へ着地した項目を `Landed` で返すこと（#2532）。
//!
//! 結合したフォルダーと［上書き］したファイルは、移動とその Undo / Redo が「取り消せる項目」
//! として記録へ載せると、次の取り消しが利用者の既存の中身ごと運んでしまう。フォルダーの結合は
//! 書き込み先 FS の `create_dir` の戻り値から見分けられない（`MockFileSystem::create_dir` は
//! 既存でも `Ok` を返す——S3 のマーカー PUT が冪等なのと同じ形）ので、`copy_one_item` が作る前に
//! `try_exists` で確かめている。ここでは `cross_fs_copy_items` を直接呼んで、その判定を固定する。

use super::super::{ItemOutcome, ItemOutcomeKind, cross_fs_copy_items};
use super::id_based_cross_fs_tests::GdMockFs;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ListingSink, WritableFileSystem};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::file_system_mock::CallLog;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 宛先を出所と別インスタンスにするラッパー（`is_same_filesystem` はインスタンス同一性）。
///
/// **`try_exists` を内側へ転送する。** `FileSystem` トレイトの既定 `try_exists` は `exists` を
/// 呼ぶだけなので、転送しないと `presence_unknown` が返す `Err` が届かず、「存在が分からない」
/// を試すテストが偽の前提（ただの「無い」）で動く。
struct DestFs(Arc<MockFileSystem>);

impl FileSystem for DestFs {
    fn list_directory(
        &self,
        p: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(p, sink, cancel)
    }
    fn exists(&self, p: &Path) -> bool {
        self.0.exists(p)
    }
    fn try_exists(&self, p: &Path) -> Result<bool, AppError> {
        self.0.try_exists(p)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, p: &Path) -> Result<FileItem, AppError> {
        self.0.get_item(p)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self.0.as_ref())
    }
    fn open_read(&self, p: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(p)
    }
}

/// パス型 FS の宛先ルート。
const DEST_ROOT: &str = "C:\\dest";

/// `src` を出所、`dest_fs` を宛先ルート `dest_root` にして `cross_fs_copy_items` を走らせ、
/// 項目ごとの結果を返す。コピー自体は成功していること（`Err` ならここで落ちる）。
fn copy_outcomes(
    srcs: Vec<PathBuf>,
    src: MockFileSystem,
    dest_root: &str,
    dest_fs: Arc<dyn FileSystem>,
    choice: OverwriteChoice,
) -> Vec<ItemOutcome> {
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::from(dest_root),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "コピーが失敗した: {result:?}");
    outcomes
}

/// 中身の無いフォルダー `path` を持つ出所 FS。`get_item` が `Directory` を返し、列挙は 0 件。
fn source_with_empty_folder(path: &str) -> MockFileSystem {
    let src = MockFileSystem::new(vec![]);
    src.mark_as_dir(PathBuf::from(path));
    src.set_directory_listing(PathBuf::from(path), vec![]);
    src
}

/// 中身 `body` のファイル `path` を持つ出所 FS。
fn source_with_file(path: &str, body: &[u8]) -> MockFileSystem {
    let src = MockFileSystem::new(vec![]);
    src.set_read_data(PathBuf::from(path), body.to_vec());
    src
}

/// 宛先に同名のフォルダーが既にあるとき、トップレベルのフォルダーは `Landed`（結合）で返る。
///
/// モックの `create_dir` は既存でも `Ok` を返す——戻り値からは結合を見分けられないので、作る前の
/// `try_exists` が唯一の手がかりになる。落ちる条件: その確認を外す（結合が `Copied` に畳まれ、
/// 移動の記録が利用者の既存フォルダーを「取り消せる項目」として載せる）。
#[test]
fn streaming_copy_into_existing_folder_reports_landed() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\a"]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Landed {
            dest: PathBuf::from("C:\\dest\\a")
        }
    );
}

/// 宛先に無いフォルダーを新しく作ったときは `Copied`。
///
/// 落ちる条件: 判定を締めすぎて新規作成まで着地扱いにする、または作った直後の自分自身を
/// 「既存」と見てしまう（取り消せる記録が常に空になり、Undo が効かなくなる）。
#[test]
fn streaming_copy_into_fresh_folder_reports_copied() {
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Copied {
            dest: PathBuf::from("C:\\dest\\a")
        }
    );
}

/// 宛先に同名のフォルダーがあるか**分からない**（`try_exists` が `Err`）ときも `Landed`。
///
/// 確かめられないのを「無い」に畳むと、取り消せる記録に利用者のフォルダーが載りうる。`Landed` に
/// 倒しても記録から外れるだけで、利用者の物を運ぶ向きには倒れない。落ちる条件: `Err` を
/// 「無い」として扱う（`!matches!(.., Ok(false))` を `.unwrap_or(false)` 系に変える）。
#[test]
fn unknown_presence_of_the_destination_folder_counts_as_landed() {
    let dest = Arc::new(MockFileSystem::new(vec![]).presence_unknown(vec!["C:\\dest\\a"]));
    // 前提の確認: ラッパー越しでも `Err` が届く（転送し忘れると、ただの「無い」で緑になる）。
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));
    assert!(
        dest_fs.try_exists(Path::new("C:\\dest\\a")).is_err(),
        "ラッパーが try_exists を転送していない"
    );

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Landed {
            dest: PathBuf::from("C:\\dest\\a")
        }
    );
}

/// ID ベース宛先（Google Drive 相当）には存在確認を送らず、結果は `Copied`。
///
/// 合成パス（`{ルート}/a`）は有効な id でなく、Google Drive は同名を新しく作るので結合は起きない。
/// 同名の既存（`ID::old`）があっても `Landed` にならない。落ちる条件: ID ベース FS にも
/// 存在確認を送る（内側の呼び出しログに合成パスへの `Exists` が現れる）。
#[test]
fn id_based_destination_is_not_probed_and_reports_copied() {
    const ROOT: &str = "ROOT";
    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let dest_fs: Arc<dyn FileSystem> =
        Arc::new(GdMockFs::new(dest_inner.clone()).with_existing("a", "ID::old"));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Copied {
            dest: PathBuf::from("ID::a")
        }
    );

    let synthetic = join_child(Path::new(ROOT), "a");
    let probed: Vec<PathBuf> = dest_inner
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::Exists(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !probed.contains(&synthetic),
        "ID ベース FS の合成パス {synthetic:?} へ存在確認を送ってはならない; got: {probed:?}"
    );
}

/// 既存ファイルをトップレベルで［上書き］したら `Landed`。
///
/// ジョブ全体の「上書きした」印だけでは、どの項目が既存物へ着地したかが分からない。落ちる条件:
/// 上書きの腕で項目単位の印（`landed |= is_root`）を立てない（`Copied` に畳まれる）。
#[test]
fn overwriting_a_top_level_file_reports_landed() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\f.txt"]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\f.txt")],
        source_with_file("C:\\src\\f.txt", b"new body"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Landed {
            dest: PathBuf::from("C:\\dest\\f.txt")
        }
    );
}

/// ［両方残す］は既存を残して別名で書くので `Copied`（着地ではない）。
///
/// 取り消しても失うものが無い。落ちる条件: KeepBoth まで着地扱いにする（記録から外れ、
/// 新しく作った別名のファイルが Undo できなくなる）。
#[test]
fn keeping_both_for_a_top_level_file_reports_copied() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\f.txt"]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\f.txt")],
        source_with_file("C:\\src\\f.txt", b"new body"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::KeepBoth,
    );

    assert_eq!(outcomes.len(), 1);
    let ItemOutcomeKind::Copied { dest } = &outcomes[0].kind else {
        panic!(
            "KeepBoth は Copied のはず（Landed ではない）: {:?}",
            outcomes[0].kind
        );
    };
    assert_ne!(
        dest,
        &PathBuf::from("C:\\dest\\f.txt"),
        "既存を残して別名で書くはず"
    );
}

/// ［スキップ］したトップレベルのファイルは `Skipped`。
///
/// 落ちる条件: スキップを着地・コピー済みとして返す（Move が出所を消して中身を失う）。
#[test]
fn skipping_a_top_level_file_reports_skipped() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\f.txt"]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\f.txt")],
        source_with_file("C:\\src\\f.txt", b"new body"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Skip,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].kind, ItemOutcomeKind::Skipped);
}
