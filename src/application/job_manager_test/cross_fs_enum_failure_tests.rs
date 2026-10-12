//! FS をまたぐコピー・移動で、フォルダーの列挙に失敗したときの扱い（#2625）。
//!
//! 列挙の失敗を黙って捨てると、運んでいない子を残したままトップレベルが `Copied` になり、
//! Move がそれを「消してよい」と読んで出所ごと削除する。子のファイルの読み書きの失敗と同じ
//! fail-fast に揃え、トップレベルを `Failed` として一覧へ載せる。

use super::super::{
    FileJob, ItemOutcome, ItemOutcomeKind, JobContext, MoveJob, TransferSource, cross_fs_copy_items,
};
use crate::domain::file_system::{FileItem, FileSystem, UnfinishedItem, UnfinishedKind};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn item(path: &str, name: &str, file_type: crate::domain::FileType) -> FileItem {
    FileItem::new(name.to_string(), PathBuf::from(path), file_type, 4, None, 0)
}

/// 出所: `C:\src\dir\{a.txt, sub\}` と単独の `C:\src\solo.txt`。
///
/// `fail` に挙げたフォルダーだけ列挙が失敗する（`set_error` は `list_directory` を落とし、
/// `get_item` は通す。削除・改名などパス単位の他の操作も落ちる）。失敗させないフォルダーは中身を仕込む。
fn source(fail: &[&str]) -> Arc<MockFileSystem> {
    let src = Arc::new(MockFileSystem::new(vec![
        "C:\\src\\dir",
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\sub",
        "C:\\src\\dir\\sub\\b.txt",
        "C:\\src\\solo.txt",
    ]));
    let listings = [
        (
            "C:\\src\\dir",
            vec![
                item(
                    "C:\\src\\dir\\a.txt",
                    "a.txt",
                    crate::domain::FileType::File,
                ),
                item(
                    "C:\\src\\dir\\sub",
                    "sub",
                    crate::domain::FileType::Directory,
                ),
            ],
        ),
        (
            "C:\\src\\dir\\sub",
            vec![item(
                "C:\\src\\dir\\sub\\b.txt",
                "b.txt",
                crate::domain::FileType::File,
            )],
        ),
    ];
    for (dir, children) in listings {
        src.mark_as_dir(PathBuf::from(dir));
        if fail.contains(&dir) {
            src.set_error(PathBuf::from(dir), "access denied".to_string());
        } else {
            src.set_directory_listing(PathBuf::from(dir), children);
        }
    }
    for p in [
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\sub\\b.txt",
        "C:\\src\\solo.txt",
    ] {
        src.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    src
}

fn dest() -> Arc<MockFileSystem> {
    Arc::new(MockFileSystem::new(vec!["C:\\dest"]))
}

/// `cross_fs_copy_items` を直接走らせる（Copy / Move / 同期の 3 入口の合流点）。
fn copy(
    src: &Arc<MockFileSystem>,
    dest: &Arc<MockFileSystem>,
    srcs: &[&str],
) -> (
    Vec<ItemOutcome>,
    Vec<UnfinishedItem>,
    Result<(), crate::domain::error::AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    cross_fs_copy_items(
        srcs.iter().map(PathBuf::from).collect(),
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
        None,
    )
}

/// 一覧のうち `Failed` 行の `top_src`。
fn failed_rows(unfinished: &[UnfinishedItem]) -> Vec<PathBuf> {
    unfinished
        .iter()
        .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
        .map(|u| u.top_src.clone())
        .collect()
}

/// 配下のフォルダーを列挙できなければ、その項目は `Failed` で一覧に載り、ジョブは失敗する。
///
/// 列挙の `Err` を捨てる実装（#2625 以前）では `Copied`・一覧は空・`Ok` で終わり、宛先には
/// `sub` の中身が無いまま「コピーできた」になる。
#[test]
fn copy_reports_a_subfolder_that_cannot_be_listed() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err(), "列挙の失敗が成功として返った");
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed,
                ..
            }]
        ),
        "列挙できなかった項目が完全コピー扱いになっている: {outcomes:?}"
    );
    assert_eq!(
        failed_rows(&unfinished),
        vec![PathBuf::from("C:\\src\\dir")]
    );
}

/// トップレベルのフォルダー自身を列挙できない場合も同じく `Failed`。
#[test]
fn root_folder_that_cannot_be_listed_fails() {
    let src = source(&["C:\\src\\dir"]);
    let dest = dest();
    let (outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err(), "列挙の失敗が成功として返った");
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed,
                ..
            }]
        ),
        "{outcomes:?}"
    );
    assert_eq!(
        failed_rows(&unfinished),
        vec![PathBuf::from("C:\\src\\dir")]
    );
}

/// `solo.txt` を先に、`dir` を後に運ぶ Move。
fn move_job(src: &Arc<MockFileSystem>, dest: &Arc<MockFileSystem>) -> MoveJob {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let items = [("C:\\src\\solo.txt", "solo.txt"), ("C:\\src\\dir", "dir")]
        .into_iter()
        .map(|(path, name)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from(path),
            name: name.to_string(),
            fs: src_fs.clone(),
            rel_dir: Vec::new(),
        })
        .collect();
    MoveJob {
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
}

/// Move を 1 本走らせ、`(成功したか, 出所 FS へ削除を頼んだパス)` を返す。
fn run_move(src: &Arc<MockFileSystem>, dest: &Arc<MockFileSystem>) -> (bool, Vec<PathBuf>) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let ok = move_job(src, dest).execute(&ctx).is_ok();
    let mut deleted: Vec<PathBuf> = src
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(paths) => Some(paths),
            _ => None,
        })
        .flatten()
        .collect();
    deleted.sort();
    (ok, deleted)
}

/// 配下を列挙できなかったフォルダーの出所は、Move でも消さない（データ損失の本体）。
#[test]
fn move_keeps_the_source_when_a_subfolder_cannot_be_listed() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (ok, deleted) = run_move(&src, &dest);

    assert!(!ok, "列挙の失敗が成功として返った");
    assert!(
        !deleted.contains(&PathBuf::from("C:\\src\\dir")),
        "運んでいない子ごと出所フォルダーを消した: {deleted:?}"
    );
}

/// 失敗より前に運び終えた項目の出所は、従来どおり消す。
///
/// fail-fast にしたことで、運び終えた項目の削除まで止まる退行をここで止める。
#[test]
fn move_still_deletes_items_copied_before_the_failure() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (_ok, deleted) = run_move(&src, &dest);

    assert_eq!(deleted, vec![PathBuf::from("C:\\src\\solo.txt")]);
}
