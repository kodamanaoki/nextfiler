//! 仮想エントリの収集が reparse point を辿らないこと（#1535）。
//!
//! 出所を**本物の `LocalFileSystem`** にするのが要点である。ローカル FS はディレクトリの
//! ジャンクションを `FileType::Symlink` ではなく `FileType::Directory` +
//! `FILE_ATTRIBUTE_REPARSE_POINT` として返すため、`resolve_kind` が「フォルダー」と判定して
//! 降りていく。モックで属性ビットを立てただけでは「本当にそう列挙されるか」を確かめたことに
//! ならない（`cross_fs_reparse_tests` / `reparse_point_tests` と同じ理由）。
//!
//! ローカル FS がこの入口へ来ること自体は `is_same_filesystem`（インスタンス同一性）を抜けた
//! 場合に限られるが、`SearchFileSystem` は検索結果項目の列挙を基底 FS へそのまま委譲するので、
//! ローカル検索結果からのドラッグはまさにこの形になる。SFTP / FTP 側（`FileType::Symlink` +
//! `attributes = 0`）は属性ビットを持たないため、`collect` のモックテスト
//! （`symlink_child_is_not_descended`）が受け持つ。

use super::collect::{Collected, SourceItem, collect_entries};
use crate::domain::error::AppError;
use crate::domain::{FileSystem, FileType};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::links::{make_junction, try_file_symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

/// 本物のローカル FS を出所にして `collect_entries` を走らせる。
///
/// **別スレッド + `recv_timeout` で囲む。** ガードが無いと junction cycle を際限なく降り、
/// 止まるのは `MAX_PATH` に当たったときだけ——という偶然の歯止めに頼った状態になる。歯止めが
/// 効かない条件（起点が短い / 将来 `\\?\` 形式へ寄せる）へ回帰したとき、素直に呼んでいると
/// テスト全体がハングして「落ちた」ではなく「終わらない」になり、CI で原因が読めない。
fn collect_from_local(top: Vec<SourceItem>) -> Collected {
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let out = collect_entries(fs.as_ref(), &top, &AtomicBool::new(false));
        let _ = tx.send(out);
    });
    let out: Result<Collected, AppError> = rx
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("収集が返らない — reparse point を辿って junction cycle に入っている (#1535)");
    handle.join().unwrap();
    out.expect("収集は成功する")
}

/// 上位項目（フォルダー）1 件。ローカル FS のフォルダーは列挙でも `FileType::Directory`。
fn top_dir(rel_name: &str, path: &Path) -> SourceItem {
    SourceItem {
        path: path.to_path_buf(),
        rel_dir: String::new(),
        name: rel_name.to_string(),
        size: 0,
        file_type: FileType::Directory,
        subkind: None,
    }
}

/// 相対表示名を列挙順に依存しない形（ソート済み）で取り出す。`FindFirstFileW` の返す順序は
/// ディレクトリの内部順であって、テストが決められるものではない。
fn sorted_names(out: &Collected) -> Vec<String> {
    let mut names: Vec<String> = out.entries.iter().map(|e| e.rel_name.clone()).collect();
    names.sort();
    names
}

/// `root/inner` の中に `root` 自身（＝祖先）を指すジャンクションを 1 つ置いた木を作る。
/// 返すのは `(TempDir, root)`。`TempDir` は生かしておかないと消える。
fn tree_with_ancestor_junction() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    let inner = root.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join("f.txt"), b"x").unwrap();
    make_junction(&inner.join("up"), &root);
    (tmp, root)
}

/// 配下のジャンクションには降りない。記述子にも載せない。
///
/// ガードが無ければ `root\inner\up\inner\up\...` と際限なく深くなり、`MAX_PATH` に当たるまで
/// 終わらない（#1516 の実測では 42 階層）。
#[test]
fn descendant_junction_is_not_descended() {
    let (_tmp, root) = tree_with_ancestor_junction();

    let out = collect_from_local(vec![top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec!["root", "root\\inner", "root\\inner\\f.txt"],
        "ジャンクション自身もその配下も記述子に載せない"
    );
    assert_eq!(
        out.retained_tops,
        vec![0],
        "省略した事実は由来する上位項目に帰属する（外部 MOVE で出所を消させないため）"
    );
}

/// リンクを含まない選択では `retained_tops` は空——つまり外部 MOVE の元削除は従来どおり行われる。
/// ここが空にならないと、リンクと無関係なドラッグまで移動できなくなる。
#[test]
fn tree_without_links_reports_no_retained_tops() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("f.txt"), b"x").unwrap();

    let out = collect_from_local(vec![top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec!["root", "root\\sub", "root\\sub\\f.txt"]
    );
    assert!(out.retained_tops.is_empty());
}

/// **省略は「リンクを含んでいた上位項目」だけに帰属する。** 複数選択のうち 1 つがリンクを抱えて
/// いても、他の上位項目は運びきっているので外部 MOVE で消してよい。深い階層で省略した場合も、
/// 起点の上位項目まで遡って帰属することを同時に確かめる。
#[test]
fn retained_tops_names_only_the_affected_top() {
    let (_tmp, root) = tree_with_ancestor_junction();
    let clean = root.parent().unwrap().join("clean");
    std::fs::create_dir_all(&clean).unwrap();
    std::fs::write(clean.join("g.txt"), b"y").unwrap();

    let out = collect_from_local(vec![top_dir("clean", &clean), top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec![
            "clean",
            "clean\\g.txt",
            "root",
            "root\\inner",
            "root\\inner\\f.txt"
        ]
    );
    assert_eq!(
        out.retained_tops,
        vec![1],
        "省略が起きたのは添字 1（root）の 2 段下。添字 0（clean）は巻き込まない"
    );
}

/// 利用者が掴んだ上位項目がジャンクションなら 1 段降りる（意図してリンクを選んだケース）。
#[test]
fn top_level_junction_is_descended_once() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("target");
    std::fs::create_dir_all(target.join("sub")).unwrap();
    std::fs::write(target.join("a.txt"), b"aa").unwrap();
    std::fs::write(target.join("sub").join("deep.bin"), b"bbb").unwrap();
    let link = tmp.path().join("link");
    make_junction(&link, &target);

    let out = collect_from_local(vec![top_dir("link", &link)]);

    assert_eq!(
        sorted_names(&out),
        vec!["link", "link\\a.txt", "link\\sub", "link\\sub\\deep.bin"],
        "リンク先の中身は渡る（相対名はリンクの表示名から始まる）"
    );
}

/// 祖先を指すジャンクションを**上位項目に選んでも**有限で終わる。1 段降りた先の子は再び
/// ガードを通るため、`up` → `root` → `inner` → （`up` は落ちる）で打ち止めになる。
#[test]
fn top_level_ancestor_junction_terminates() {
    let (_tmp, root) = tree_with_ancestor_junction();
    let link = root.join("inner").join("up");

    let out = collect_from_local(vec![top_dir("up", &link)]);

    assert_eq!(
        sorted_names(&out),
        vec!["up", "up\\inner", "up\\inner\\f.txt"],
        "1 段降りた先の子ジャンクションは落ちる"
    );
}

/// ファイルのシンボリックリンクも配下から落とす。実体の二重転送を避けるためで、フォルダーの
/// リンクと規則を揃える（`FileType::Symlink` としても属性ビットとしても弾かれる）。
///
/// シンボリックリンクの作成には特権が要るので、無い環境ではスキップする。ジャンクション側の
/// テストは必ず走るため、これだけで全体が緑になることはない。
#[test]
fn descendant_file_symlink_is_skipped() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let real = root.join("real.txt");
    std::fs::write(&real, b"real").unwrap();
    if !try_file_symlink(&root.join("link.txt"), &real) {
        return;
    }

    let out = collect_from_local(vec![top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec!["root", "root\\real.txt"],
        "リンクは記述子に載せない（実体は 1 回だけ渡る）"
    );
}
