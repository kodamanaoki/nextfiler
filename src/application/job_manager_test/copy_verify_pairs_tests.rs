//! コピー後の検証（#1387）の対象の収集——`cross_fs_copy_items` の `verify_pairs`。
//!
//! 積むのは「書き込みを終えたファイル」だけで、その着地は実際に書いた先であること。
//! スキップ・変換書き出しが混ざらないことは、検証が「在るはずのない宛先」を読みに行かない
//! ために要る。

use super::super::cross_fs_copy_items;
use crate::application::copy_verify::VerifyPair;
use crate::domain::file_system::{FileItem, FileSystem};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;

/// `src` → `dest` を `cross_fs_copy_items` で運び、積まれた対を返す。
fn collect_pairs(
    srcs: Vec<PathBuf>,
    src: Arc<MockFileSystem>,
    dest: Arc<MockFileSystem>,
    choice: OverwriteChoice,
) -> Vec<VerifyPair> {
    let src_fs: Arc<dyn FileSystem> = src;
    let dest_fs: Arc<dyn FileSystem> = dest;
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let cell = std::cell::RefCell::new(Vec::new());
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        Some(&cell),
    );
    assert!(result.is_ok(), "コピーは成功するはず: {result:?}");
    cell.into_inner()
}

fn file_item(path: &str, name: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(path),
        crate::domain::FileType::File,
        4,
        None,
        0,
    )
}

/// 出所: `C:\src\dir\{a,b}.txt` を持つフォルダー `dir` と単独の `solo.txt`。
fn source_with_a_folder_and_a_file() -> Arc<MockFileSystem> {
    let src = Arc::new(MockFileSystem::new(vec![
        "C:\\src\\dir",
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\b.txt",
        "C:\\src\\solo.txt",
    ]));
    src.mark_as_dir(PathBuf::from("C:\\src\\dir"));
    src.set_directory_listing(
        PathBuf::from("C:\\src\\dir"),
        vec![
            file_item("C:\\src\\dir\\a.txt", "a.txt"),
            file_item("C:\\src\\dir\\b.txt", "b.txt"),
        ],
    );
    for p in [
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\b.txt",
        "C:\\src\\solo.txt",
    ] {
        src.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    src
}

/// フォルダー配下のファイルとトップレベルのファイルの**全部**が、実際の着地つきで積まれる。
///
/// 配下を落とす（トップレベルだけ積む）変異、`is_root` のファイルを落とす変異、着地を
/// 合成パスでなく別のものにする変異で落ちる。フォルダー自身は積まない。
#[test]
fn streaming_copy_collects_verify_pairs_for_descendants() {
    let src = source_with_a_folder_and_a_file();
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));

    let mut pairs = collect_pairs(
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt"),
        ],
        src,
        dest,
        OverwriteChoice::Overwrite,
    );
    pairs.sort_by(|a, b| a.src.cmp(&b.src));

    let got: Vec<(String, String, String)> = pairs
        .iter()
        .map(|p| {
            (
                p.src.to_string_lossy().into_owned(),
                p.dest.to_string_lossy().into_owned(),
                p.name.clone(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "C:\\src\\dir\\a.txt".to_string(),
                "C:\\dest\\dir\\a.txt".to_string(),
                "a.txt".to_string()
            ),
            (
                "C:\\src\\dir\\b.txt".to_string(),
                "C:\\dest\\dir\\b.txt".to_string(),
                "b.txt".to_string()
            ),
            (
                "C:\\src\\solo.txt".to_string(),
                "C:\\dest\\solo.txt".to_string(),
                "solo.txt".to_string()
            ),
        ]
    );
    // 再試行の材料は、投入時のトップレベル項目（配下はフォルダー、単独はそれ自身）。
    assert_eq!(pairs[0].top_src, PathBuf::from("C:\\src\\dir"));
    assert_eq!(pairs[2].top_src, PathBuf::from("C:\\src\\solo.txt"));
}

/// 衝突でスキップしたファイルは積まれない（運んだものだけが積まれる）。
///
/// スキップ後も積む変異で落ちる——在るはずのない（あるいは利用者の既存の）宛先を、
/// 検証が出所と比べて「不一致」と報せてしまう。
#[test]
fn streaming_copy_does_not_collect_skipped_items() {
    let src = source_with_a_folder_and_a_file();
    // `solo.txt` だけ宛先に居る＝スキップを選ばせる。
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\solo.txt"]));

    let pairs = collect_pairs(
        vec![
            PathBuf::from("C:\\src\\solo.txt"),
            PathBuf::from("C:\\src\\dir"),
        ],
        src,
        dest,
        OverwriteChoice::Skip,
    );

    assert!(
        pairs
            .iter()
            .all(|p| p.src.as_path() != std::path::Path::new("C:\\src\\solo.txt")),
        "スキップした solo.txt が積まれている: {pairs:?}"
    );
    // 衝突しなかった配下の 2 件は運ばれて積まれる（空にする変異との区別）。
    assert_eq!(pairs.len(), 2, "{pairs:?}");
}

/// 「両方残す」で別名に着地したら、積まれた対は**その別名**を `dest_name` に持つ（#1387）。
///
/// 再試行が元の名前（`solo.txt`）で入ると、残した既存のほうを上書きする。`dest_name` を
/// 常に `name` にする変異で落ちる。名前の規則は `unique_name::resolve_duplicate_name`。
#[test]
fn keep_both_records_the_landed_name() {
    let src = source_with_a_folder_and_a_file();
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\solo.txt"]));

    let pairs = collect_pairs(
        vec![PathBuf::from("C:\\src\\solo.txt")],
        src,
        dest,
        OverwriteChoice::KeepBoth,
    );

    assert_eq!(pairs.len(), 1, "{pairs:?}");
    assert_eq!(pairs[0].name, "solo.txt");
    assert_eq!(pairs[0].dest_name, "solo~1.txt");
    assert_eq!(pairs[0].dest, PathBuf::from("C:\\dest\\solo~1.txt"));
}
