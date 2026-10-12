//! クロス FS のストリーミングコピーが reparse point を辿らないこと（#1516）。
//!
//! ローカル→ローカルのコピー/移動は `IFileOperation` に委ねているので、この穴はローカル→
//! クラウド / SFTP / FTP / WebDAV の自前コピー経路（`cross_fs_copy_items`）にしか無い。宛先を
//! `MockFileSystem` にすれば実クラウドは要らず、**出所側だけ本物のローカル FS** にできる。
//!
//! 出所を本物にするのが要点である。ローカル FS はディレクトリのジャンクションを
//! `FileType::Symlink` ではなく `FileType::Directory` + `FILE_ATTRIBUTE_REPARSE_POINT` として
//! 返すため、`is_dir()` が true になって降りていく。モックで属性ビットを立てただけでは
//! 「本当にそう列挙されるか」を確かめたことにならない。

use super::super::{ItemOutcome, ItemOutcomeKind, cross_fs_copy_items};
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::links::{make_junction, try_file_symlink};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

/// 宛先を出所と別インスタンスにして cross-FS 経路を強制するラッパー。
/// `is_same_filesystem` はインスタンス同一性なので、別インスタンスなら必ず異 FS 扱いになる。
struct DestFs(Arc<MockFileSystem>);

impl FileSystem for DestFs {
    fn list_directory(
        &self,
        p: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(p, sink, cancel)
    }
    fn exists(&self, p: &Path) -> bool {
        self.0.exists(p)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, p: &Path) -> Result<crate::domain::file_system::FileItem, AppError> {
        self.0.get_item(p)
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(self.0.as_ref())
    }
    fn open_read(&self, p: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(p)
    }
}

/// 宛先ルート。`join_child` が絶対パスとして扱うよう、ドライブ付きにしておく。
const DEST_ROOT: &str = "C:\\dest";

/// 本物のローカル FS を出所、`MockFileSystem` を宛先にして `cross_fs_copy_items` を走らせる。
///
/// **別スレッド + `recv_timeout` で囲む。** 走査ガードが無いと junction cycle を際限なく降り、
/// 止まるのは `MAX_PATH` に当たったときだけ——という偶然の歯止めに頼った状態になる。歯止めが
/// 効かない条件（起点が短い / 将来 `\\?\` 形式へ寄せる）へ回帰したとき、素直に呼んでいると
/// テスト全体がハングして「落ちた」ではなく「終わらない」になり、CI で原因が読めない。
fn copy_from_local(
    srcs: Vec<PathBuf>,
    dest: &Arc<MockFileSystem>,
    secs: u64,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest.clone()));

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
        let out = cross_fs_copy_items(
            srcs,
            None,
            None,
            src_fs,
            PathBuf::from(DEST_ROOT),
            dest_fs,
            &|_| {},
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(std::time::Duration::from_secs(secs))
        .expect("コピーが返らない — reparse point を辿って junction cycle に入っている (#1516)");
    handle.join().unwrap();
    out
}

/// 宛先に作られたディレクトリのパス一覧（`create_dir` の呼び出し記録）。
fn created_dirs(dest: &MockFileSystem) -> Vec<PathBuf> {
    dest.get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some(crate::domain::fs_boundary_path::join_child(&p, &n)),
            _ => None,
        })
        .collect()
}

/// 宛先へ書かれたファイルのうち、名前が `name` のものの件数。
fn written_named(dest: &MockFileSystem, name: &str) -> usize {
    dest.get_calls()
        .into_iter()
        .filter(|c| match c {
            CallLog::OpenWrite(p, _) => p.file_name().is_some_and(|n| n == name),
            _ => false,
        })
        .count()
}

/// 配下にジャンクションを含むフォルダーのクロス FS コピー。
///
/// リンクの中へ降りないこと・リンク先の実体を二重に運ばないことの両方をここで固定する。
/// `tree/loop` は `tree` 自身を指す（`C:\Users\<user>\Application Data` と同じ、自分の祖先を
/// 指すジャンクション）ので、辿ると `tree/loop/loop/loop/…` と限りなく深くなる。
///
/// ガードを外した実測（#1516）では 42 階層降り、宛先に空フォルダーを 43 個作った末に
/// `ERROR_PATH_NOT_FOUND` でジョブ全体が失敗した。キューが LIFO でリンクの側から降りるため、
/// **`leaf.txt` は 1 バイトも書かれない**。だから「エラーで返ること」を期待値にしてはいけない
/// ——降りていないことは宛先に作られたフォルダーで見る。
#[test]
fn a_junction_inside_the_tree_is_not_followed() {
    let temp = TempDir::new().expect("temp dir");
    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).expect("tree");
    std::fs::write(tree.join("leaf.txt"), b"leaf").expect("leaf");
    make_junction(&tree.join("loop"), &tree);

    let dest = Arc::new(MockFileSystem::new(vec![]));
    // 結果種別は `skipping_a_link_keeps_the_move_source` が受け持つ。ここは走査だけを見る。
    let (_outcomes, _unfinished, result) = copy_from_local(vec![tree.clone()], &dest, 60);
    assert!(result.is_ok(), "コピーが失敗した: {result:?}");

    // ジャンクションの中へは降りない＝宛先に `loop` は作られない。
    let dirs = created_dirs(&dest);
    assert!(
        !dirs.iter().any(|p| p.ends_with("loop")),
        "ジャンクションを辿って宛先に複製している: {dirs:?}"
    );
    assert_eq!(
        dirs,
        vec![PathBuf::from(DEST_ROOT).join("tree")],
        "作られるのはトップレベルのフォルダーだけのはず"
    );

    // リンク先の実体（= tree 自身）を二重に運ばない。
    assert_eq!(
        written_named(&dest, "leaf.txt"),
        1,
        "リンク先の実体を二重に転送している"
    );
    assert_eq!(
        dest.get_write_data(&PathBuf::from(DEST_ROOT).join("tree").join("leaf.txt")),
        Some(b"leaf".to_vec()),
        "リンク以外の中身は普通に運ばれること"
    );
}

/// リンクを飛ばした項目は「完全コピー」ではない（#1516）。
///
/// ここが `Copied` だと、クロス FS の Move が出所を削除する。リンク先の実体は無傷でも
/// **ジャンクションそのものが黙って消える**ので、競合スキップと同じ `CopiedPartial` にして
/// 出所を残す。`MoveJob` はこの種別だけを見て削除対象を決めている。
#[test]
fn skipping_a_link_keeps_the_move_source() {
    let temp = TempDir::new().expect("temp dir");
    let target = temp.path().join("target");
    std::fs::create_dir(&target).expect("target");
    std::fs::write(target.join("payload.txt"), b"important data").expect("payload");

    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).expect("tree");
    std::fs::write(tree.join("leaf.txt"), b"leaf").expect("leaf");
    make_junction(&tree.join("link"), &target);

    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, _unfinished, result) = copy_from_local(vec![tree.clone()], &dest, 60);
    assert!(result.is_ok(), "コピーが失敗した: {result:?}");

    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "リンクを飛ばしたのに完全コピー扱いになっている（Move が出所を消す）: {outcomes:?}"
    );
    assert_eq!(
        written_named(&dest, "payload.txt"),
        0,
        "リンク先の中身を運んでいる"
    );

    // リンク先の実体は元のまま（走査が触れていない）。
    assert_eq!(
        std::fs::read(target.join("payload.txt")).expect("payload 読み取り"),
        b"important data"
    );
}

/// ファイルのシンボリックリンクも飛ばす。
///
/// ファイルのリパースポイントは `FileType::Symlink` として列挙されるので `is_dir()` は false、
/// つまり cycle にはならない。それでも飛ばすのは、辿るとリンク先の実体を二重に運ぶうえ、
/// 再帰する他の 5 箇所（フォルダーサイズ / 同期 / 重複検索 / 検索 / 表示プロパティ）が
/// すべて種別ではなく `is_reparse_point()` で弾いているためである。
///
/// シンボリックリンクの作成には特権が要るので、作れない環境ではスキップする。
#[test]
fn a_file_symlink_inside_the_tree_is_not_followed() {
    let temp = TempDir::new().expect("temp dir");
    let target = temp.path().join("targetfile.txt");
    std::fs::write(&target, b"important file").expect("target file");

    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).expect("tree");
    std::fs::write(tree.join("leaf.txt"), b"leaf").expect("leaf");
    if !try_file_symlink(&tree.join("link.txt"), &target) {
        return;
    }

    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, _unfinished, result) = copy_from_local(vec![tree.clone()], &dest, 60);
    assert!(result.is_ok(), "コピーが失敗した: {result:?}");

    assert_eq!(
        written_named(&dest, "link.txt"),
        0,
        "ファイルシンボリックリンクを辿ってリンク先の実体を運んでいる"
    );
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "リンクを飛ばしたのに完全コピー扱いになっている: {outcomes:?}"
    );
}

/// ユーザーが明示的に選んだ起点は、それ自体がジャンクションでも 1 回降りる（#1516）。
///
/// フォルダーサイズ（`application::folder_size`）と同じ規約。「このジャンクションをクラウドへ
/// 上げたい」に対して空のフォルダーを作るのは答えになっていないし、ローカル同士のコピーが
/// リンク先の実体を複製する（#1402 で実測・仕様化）のとも揃う。
///
/// 起点を降りた先の reparse point は弾かれるので、起点が自分の祖先を指していても有限で終わる。
/// それを確かめるため、リンク先の中にもう 1 つジャンクションを置いてある。
#[test]
fn the_selected_root_is_descended_once_even_if_it_is_a_junction() {
    let temp = TempDir::new().expect("temp dir");
    let target = temp.path().join("target");
    std::fs::create_dir(&target).expect("target");
    std::fs::write(target.join("payload.txt"), b"important data").expect("payload");
    // リンク先の中の入れ子ジャンクション（自分の親を指す）。起点の 1 段下なので弾かれる。
    make_junction(&target.join("inner"), &target);

    let link = temp.path().join("link");
    make_junction(&link, &target);

    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, _unfinished, result) = copy_from_local(vec![link.clone()], &dest, 60);
    assert!(result.is_ok(), "コピーが失敗した: {result:?}");

    assert_eq!(
        dest.get_write_data(&PathBuf::from(DEST_ROOT).join("link").join("payload.txt")),
        Some(b"important data".to_vec()),
        "起点のジャンクションの中身が運ばれていない（起点は 1 回降りる）"
    );
    let dirs = created_dirs(&dest);
    assert!(
        !dirs.iter().any(|p| p.ends_with("inner")),
        "起点の 1 段下のジャンクションまで辿っている: {dirs:?}"
    );
    // 起点自身は「降りた」ので完全コピー。中で弾いた `inner` があるため partial になる。
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "{outcomes:?}"
    );
}

/// 出所をモック FS にして `cross_fs_copy_items` を走らせる（同期。合成 tag は実 FS で読めない）。
fn copy_from_mock(
    src: &Arc<MockFileSystem>,
    srcs: Vec<PathBuf>,
    dest: &Arc<MockFileSystem>,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = Arc::new(DestFs(src.clone()));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest.clone()));
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::from(DEST_ROOT),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    )
}

/// 配下の重複除去ファイル（reparse だが中身を透過的に読める）は実体として運ぶ。
/// 読めない tag（AF_UNIX）は今までどおり運ばず、未完了一覧に載せて `CopiedPartial` にする
/// （#2402）。
///
/// 合成 tag のファイルを実 FS で読むと 1920 で失敗するので、出所はモックにしている。
///
/// 落ちる条件: `copy_one_item` の子の判定を `is_reparse_point()` に戻す
/// （重複除去の子が書かれず、`Copied` でなく `CopiedPartial` になる）。
#[test]
fn a_dedup_file_inside_the_tree_is_copied() {
    use crate::domain::file_system::{FileItem, FileType};
    let src = Arc::new(MockFileSystem::new(vec![]));
    let tree = PathBuf::from(r"C:\src\tree");
    src.mark_as_dir(tree.clone());
    let dedup_path = tree.join("dedup.bin");
    let sock_path = tree.join("sock");
    src.set_read_data(dedup_path.clone(), b"dedup-body".to_vec());
    src.set_directory_listing(
        tree.clone(),
        vec![
            FileItem::new(
                "dedup.bin".to_string(),
                dedup_path,
                FileType::File,
                10,
                None,
                0x400 | 0x20,
            )
            .with_reparse_tag(0x8000_0013),
        ],
    );
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, unfinished, result) = copy_from_mock(&src, vec![tree.clone()], &dest);
    assert!(result.is_ok(), "コピーが失敗した: {result:?}");
    assert_eq!(
        dest.get_write_data(&PathBuf::from(DEST_ROOT).join("tree").join("dedup.bin")),
        Some(b"dedup-body".to_vec()),
        "重複除去ファイルが宛先へ運ばれていない"
    );
    assert!(
        unfinished.is_empty(),
        "未完了に載ってはならない: {unfinished:?}"
    );
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Copied { .. },
                ..
            }]
        ),
        "運びきったので完全コピー（Move は出所を消してよい）: {outcomes:?}"
    );

    // 比較: 読めない tag は今までどおり運ばず、未完了に載せて部分コピーにする。
    src.set_directory_listing(
        tree.clone(),
        vec![
            FileItem::new(
                "sock".to_string(),
                sock_path.clone(),
                FileType::File,
                0,
                None,
                0x400 | 0x20,
            )
            .with_reparse_tag(0x8000_0023),
        ],
    );
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, unfinished, result) = copy_from_mock(&src, vec![tree], &dest);
    assert!(result.is_ok(), "コピーが失敗した: {result:?}");
    assert_eq!(written_named(&dest, "sock"), 0);
    assert_eq!(unfinished.len(), 1, "{unfinished:?}");
    assert_eq!(unfinished[0].src, sock_path);
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "{outcomes:?}"
    );
}
