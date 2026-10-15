//! FS をまたぐコピー・移動で、フォルダーの列挙に失敗したときの扱い（#2625）。
//!
//! 失敗行は**止まった葉**（フォルダー / ファイル）を名指しする（#2632）。トップレベルだけを指すと、
//! 巨大なフォルダーのどこで失敗したのかが一覧から分からない。`top_src` はトップレベルのまま。
//! 同じトップレベルの中で**まだ試していなかった配下**は「未試行」の行で並ぶ——葉の行の再試行は
//! その葉しか運ばないので、落とすと兄弟が一覧からも再試行からも消える。
//!
//! 列挙の失敗を黙って捨てると、運んでいない子を残したままトップレベルが `Copied` になり、
//! Move がそれを「消してよい」と読んで出所ごと削除する。子のファイルの読み書きの失敗と同じ
//! fail-fast に揃え、トップレベルの顛末を `Failed` にする。

use super::super::{
    CopyJob, FileJob, ItemOutcome, ItemOutcomeKind, JobContext, MoveJob, TransferReport,
    TransferSource, cross_fs_copy_items,
};
use crate::domain::file_system::{Descend, FileItem, FileSystem, UnfinishedItem, UnfinishedKind};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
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
    copy_with(src, dest, srcs, None)
}

/// [`copy`] のトップレベルの宛先名（#1479）を指定できる版。
fn copy_with(
    src: &Arc<MockFileSystem>,
    dest: &Arc<MockFileSystem>,
    srcs: &[&str],
    dest_names: Option<&[Option<String>]>,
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
        dest_names,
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

/// `Failed` の行がちょうど 1 件であることを確かめて、それを返す。
fn only_failed(unfinished: &[UnfinishedItem]) -> &UnfinishedItem {
    let rows: Vec<&UnfinishedItem> = unfinished
        .iter()
        .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
        .collect();
    assert_eq!(rows.len(), 1, "Failed 行が 1 件でない: {unfinished:?}");
    rows[0]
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
                kind: ItemOutcomeKind::Failed { wrote: true },
                ..
            }]
        ),
        "列挙できなかった項目が完全コピー扱いになっている: {outcomes:?}"
    );
    assert_eq!(
        failed_rows(&unfinished),
        vec![PathBuf::from("C:\\src\\dir")]
    );
    // 失敗行は列挙できなかった `sub` を名指しする（トップレベル `dir` ではなく）。
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub"));
    assert_eq!(row.name, "sub");
    assert_eq!(row.rel_dir, vec!["dir".to_string()]);
}

/// 一覧のうち「未試行」の行を `(src, rel_dir, top_src)` で。
fn not_attempted_rows(unfinished: &[UnfinishedItem]) -> Vec<(PathBuf, Vec<String>, PathBuf)> {
    unfinished
        .iter()
        .filter(|u| u.kind == UnfinishedKind::NotAttempted)
        .map(|u| (u.src.clone(), u.rel_dir.clone(), u.top_src.clone()))
        .collect()
}

/// 失敗で止まったとき、同じトップレベルの中で**まだ試していなかった兄弟**は「未試行」で載る。
///
/// キューは LIFO なので `dir` の子は `sub` が先に取り出され、その列挙で止まる——`a.txt` は
/// 一度も試されない。失敗行（`sub`）の再試行は `sub` しか運ばないので、未試行の行を積まない
/// 実装では `a.txt` が一覧からも再試行からも消える（セルフレビュー high）。
#[test]
fn untried_siblings_are_listed_as_not_attempted() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (_outcomes, unfinished, _res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert_eq!(
        not_attempted_rows(&unfinished),
        vec![(
            PathBuf::from("C:\\src\\dir\\a.txt"),
            vec!["dir".to_string()],
            PathBuf::from("C:\\src\\dir"),
        )]
    );
    let row = unfinished
        .iter()
        .find(|u| u.kind == UnfinishedKind::NotAttempted)
        .unwrap();
    assert_eq!(row.name, "a.txt");
    // 宛先には書かれていない（運ばれていないことが確かな行）。
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if p.ends_with("a.txt"))),
        "未試行のはずの a.txt が書かれている"
    );
}

/// 深い葉で止まったときも、祖先側に積まれたままの兄弟が未試行で載る。
#[test]
fn untried_items_above_a_deep_failure_are_listed() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let (_outcomes, unfinished, _res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert_eq!(
        not_attempted_rows(&unfinished),
        vec![(
            PathBuf::from("C:\\src\\dir\\a.txt"),
            vec!["dir".to_string()],
            PathBuf::from("C:\\src\\dir"),
        )]
    );
}

/// トップレベル自身の失敗では未試行の行は出ない（降りる前に止まっている）。キャンセルでも出ない。
#[test]
fn a_root_failure_has_no_untried_rows() {
    let src = source(&["C:\\src\\dir"]);
    let dest = dest();
    let (_outcomes, unfinished, _res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(not_attempted_rows(&unfinished).is_empty(), "{unfinished:?}");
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
                kind: ItemOutcomeKind::Failed { wrote: true },
                ..
            }]
        ),
        "{outcomes:?}"
    );
    assert_eq!(
        failed_rows(&unfinished),
        vec![PathBuf::from("C:\\src\\dir")]
    );
    // トップレベル自身の失敗は従来どおりトップレベルの行（置き場所は宛先直下）。
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir"));
    assert!(row.rel_dir.is_empty(), "{:?}", row.rel_dir);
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

/// 配下のファイルが読めなければ、失敗行はそのファイルを名指しする（置き場所は包む器の列）。
///
/// 葉を控えない実装（#2632 以前）は `dir` を名指しし、`name` が `dir`・`rel_dir` が空になる。
#[test]
fn failed_file_in_subfolder_is_reported_as_the_leaf() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    assert_eq!(row.name, "b.txt");
    assert_eq!(row.rel_dir, vec!["dir".to_string(), "sub".to_string()]);
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// 行の名前は**列挙が返した表示名**で、`src` の末尾から導かない。
///
/// `get_item` が失敗した子でも名前が要る（そのとき手元にあるのは列挙の `FileItem::name` だけ）。
/// パス末尾から導く実装は `b.txt` を出し、列挙名 `Listed B` と食い違う。
#[test]
fn failed_get_item_uses_the_listed_name() {
    let src = source(&[]);
    src.set_directory_listing(
        PathBuf::from("C:\\src\\dir\\sub"),
        vec![item(
            "C:\\src\\dir\\sub\\b.txt",
            "Listed B",
            crate::domain::FileType::File,
        )],
    );
    src.set_get_item_error(
        PathBuf::from("C:\\src\\dir\\sub\\b.txt"),
        "boom".to_string(),
    );
    let dest = dest();
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    assert_eq!(row.name, "Listed B");
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// 器が宛先で別名を名乗る（集中複写の畳み, #1479）とき、`rel_dir` はその別名で積まれる。
///
/// 出所の名前（`dir`）で積むと、再試行の着地点が存在しないフォルダーを指す。
#[test]
fn failed_leaf_under_renamed_container_uses_placed_name() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let names = [Some("renamed".to_string())];
    let (_outcomes, unfinished, res) = copy_with(&src, &dest, &["C:\\src\\dir"], Some(&names));

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.name, "b.txt");
    assert_eq!(row.rel_dir, vec!["renamed".to_string(), "sub".to_string()]);
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// フラット id 系の出所でも、行の名前は列挙名で、`top_src` はトップレベルの id パス。
///
/// 名前を `file_name()` から導く実装は `CHILD`（id）を出す。
#[test]
fn flat_id_failed_leaf_carries_listed_name() {
    let src = Arc::new(MockFileSystem::new(vec!["gdrive://ROOT", "gdrive://CHILD"]));
    src.mark_as_dir(PathBuf::from("gdrive://ROOT"));
    src.set_directory_listing(
        PathBuf::from("gdrive://ROOT"),
        vec![item(
            "gdrive://CHILD",
            "Report.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_open_read_unsupported(PathBuf::from("gdrive://CHILD"));
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let names = ["My Folder".to_string()];
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://ROOT")],
        Some(&names),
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
    );

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("gdrive://CHILD"));
    assert_eq!(row.name, "Report.txt");
    assert_eq!(row.top_src, PathBuf::from("gdrive://ROOT"));
}

/// ID ベース宛先で子フォルダーの作成に失敗したら、行はそのフォルダーを名指しする。
///
/// ID ベースは親 id が無いと先へ進めないので `create_dir` の失敗を伝播する。
#[test]
fn id_based_dest_create_dir_failure_names_the_subfolder() {
    let src = source(&[]);
    let dest =
        Arc::new(MockFileSystem::new(vec!["C:\\dest"]).with_flat_id_children("C:\\dest", vec![]));
    dest.set_error(PathBuf::from("C:\\dest\\dir\\sub"), "denied".to_string());
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub"));
    assert_eq!(row.name, "sub");
    assert_eq!(row.rel_dir, vec!["dir".to_string()]);
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// フォルダーの中でキャンセルされても、失敗行は積まれない（利用者が止めたものを失敗にしない）。
///
/// 葉を控える仕掛けがキャンセルにも行を積むと、自分で止めた操作が「失敗」として並ぶ。
#[test]
fn cancel_inside_folder_adds_no_row() {
    let src = source(&[]);
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let cancel = AtomicBool::new(false);
    // 最初のファイルの進捗通知で取り消す＝フォルダーの配下で止まる。
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\dir")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        Some(&cancel),
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(
        unfinished.is_empty(),
        "キャンセルが行になった: {unfinished:?}"
    );
}

/// 配下のファイルが読めなかったフォルダーの出所は、Move でも消さない。
#[test]
fn move_keeps_the_source_when_a_leaf_fails() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let (ok, deleted) = run_move(&src, &dest);

    assert!(!ok);
    assert!(
        !deleted.contains(&PathBuf::from("C:\\src\\dir")),
        "運んでいない子ごと出所フォルダーを消した: {deleted:?}"
    );
}

// ---- #2638: 失敗より後ろの項目は「未試行」で並ぶ ----

/// `(src, 失敗行か)` の並び。順序の表明用。
fn rows_in_order(unfinished: &[UnfinishedItem]) -> Vec<(PathBuf, bool)> {
    unfinished
        .iter()
        .map(|u| {
            (
                u.src.clone(),
                matches!(u.kind, UnfinishedKind::Failed { .. }),
            )
        })
        .collect()
}

/// 失敗したトップレベルより**後ろのトップレベル項目**も「未試行」で載る。
///
/// fail-fast で止まった後の項目は一度も試されていない。載せない実装では `solo.txt` が一覧からも
/// 再試行からも消える。並びは 失敗行・同じトップレベルの未試行・後続のトップレベル。
#[test]
fn later_top_level_items_are_listed_as_not_attempted() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir", "C:\\src\\solo.txt"]);

    assert!(res.is_err());
    assert_eq!(
        rows_in_order(&unfinished),
        vec![
            (PathBuf::from("C:\\src\\dir\\sub"), true),
            (PathBuf::from("C:\\src\\dir\\a.txt"), false),
            (PathBuf::from("C:\\src\\solo.txt"), false),
        ]
    );
    let solo = unfinished.last().unwrap();
    assert_eq!(solo.kind, UnfinishedKind::NotAttempted);
    assert_eq!(solo.name, "solo.txt");
    assert_eq!(solo.top_src, PathBuf::from("C:\\src\\solo.txt"));
    assert!(solo.rel_dir.is_empty());
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if p.ends_with("solo.txt"))),
        "未試行のはずの solo.txt が書かれている"
    );
}

/// 後続のトップレベルの名前は `src_names` から引く（フラット id では `file_name()` が id を返す）。
#[test]
fn later_top_level_rows_use_src_names() {
    let src = Arc::new(MockFileSystem::new(vec![
        "gdrive://ROOT",
        "gdrive://CHILD",
        "gdrive://SOLO",
    ]));
    src.mark_as_dir(PathBuf::from("gdrive://ROOT"));
    src.set_directory_listing(
        PathBuf::from("gdrive://ROOT"),
        vec![item(
            "gdrive://CHILD",
            "Report.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_open_read_unsupported(PathBuf::from("gdrive://CHILD"));
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let names = ["My Folder".to_string(), "Solo Doc".to_string()];
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![
            PathBuf::from("gdrive://ROOT"),
            PathBuf::from("gdrive://SOLO"),
        ],
        Some(&names),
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
    );

    assert!(res.is_err());
    let row = unfinished
        .iter()
        .find(|u| u.kind == UnfinishedKind::NotAttempted)
        .expect("後続の未試行行が無い");
    assert_eq!(row.src, PathBuf::from("gdrive://SOLO"));
    assert_eq!(row.top_src, PathBuf::from("gdrive://SOLO"));
    assert_eq!(row.name, "Solo Doc");
}

/// キャンセルでは後続のトップレベルを載せない（#2632 と同じ規約）。
#[test]
fn cancel_adds_no_rows_for_later_items() {
    let src = source(&[]);
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let cancel = AtomicBool::new(false);
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt"),
        ],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        Some(&cancel),
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(unfinished.is_empty(), "{unfinished:?}");
}

/// 別の出所 FS（`C:\other`）。`x.txt` / `y.txt` を読める。
fn other_source() -> Arc<MockFileSystem> {
    let other = Arc::new(MockFileSystem::new(vec![
        "C:\\other\\x.txt",
        "C:\\other\\y.txt",
    ]));
    for p in ["C:\\other\\x.txt", "C:\\other\\y.txt"] {
        other.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    other
}

/// `dir`（`src1`）→ `x.txt`, `y.txt`（`src2`）の順に別グループで並ぶ項目列。
fn two_group_items(src1: &Arc<MockFileSystem>, src2: &Arc<MockFileSystem>) -> Vec<TransferSource> {
    let fs1: Arc<dyn FileSystem> = src1.clone();
    let fs2: Arc<dyn FileSystem> = src2.clone();
    let mut items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\dir")],
        vec!["dir".to_string()],
        &fs1,
    );
    items.extend(TransferSource::all_from(
        vec![
            PathBuf::from("C:\\other\\x.txt"),
            PathBuf::from("C:\\other\\y.txt"),
        ],
        vec!["x.txt".to_string(), "y.txt".to_string()],
        &fs2,
    ));
    items
}

fn copy_job(items: Vec<TransferSource>, dest: &Arc<MockFileSystem>) -> CopyJob {
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    CopyJob {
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

/// ジョブを実行して `TransferReport` を取り出す。`cancel_on_progress` なら最初の進捗でキャンセルを立てる。
fn run_report(
    job: impl FileJob,
    cancel_on_progress: bool,
) -> (Result<(), crate::domain::error::AppError>, TransferReport) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        if cancel_on_progress {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let report = ctx
        .transfer_report
        .borrow_mut()
        .take()
        .expect("TransferReport が書かれていない");
    (res, report)
}

/// 一覧の**全行**が 失敗行(sub)・同じトップレベルの未試行(a.txt)・後続グループ(x, y) の順で、
/// 後続グループの行が owner へ引き当たること。全行を見るのは、1 つ目のグループの項目が未試行へ
/// 重複して載る退行や並びの崩れも捕まえるため。
fn assert_later_group_rows(report: &TransferReport) {
    assert_eq!(
        rows_in_order(&report.unfinished),
        vec![
            (PathBuf::from("C:\\src\\dir\\sub"), true),
            (PathBuf::from("C:\\src\\dir\\a.txt"), false),
            (PathBuf::from("C:\\other\\x.txt"), false),
            (PathBuf::from("C:\\other\\y.txt"), false),
        ],
        "{:?}",
        report.unfinished
    );
    let rows: Vec<&UnfinishedItem> = report
        .unfinished
        .iter()
        .filter(|u| u.src.starts_with("C:\\other"))
        .collect();
    for row in rows {
        assert_eq!(row.kind, UnfinishedKind::NotAttempted);
        assert!(row.rel_dir.is_empty());
        assert_eq!(row.top_src, row.src);
        assert!(
            report.sources.iter().any(|s| s.path == row.top_src),
            "未試行行の top_src が sources に居ない: {row:?}"
        );
    }
}

/// Copy: 1 つ目のグループが失敗で止まったら、2 つ目のグループの項目が未試行で載る。
///
/// グループ間の継ぎ目で何も積まない実装では x, y が一覧にも再試行にも現れない。
#[test]
fn copy_job_lists_items_of_later_groups() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = other_source();
    let dest = dest();
    let (res, report) = run_report(copy_job(two_group_items(&src1, &src2), &dest), false);

    assert!(res.is_err());
    assert_later_group_rows(&report);
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if p.ends_with("x.txt"))),
        "未試行のはずの x.txt が書かれている"
    );
}

/// Move: 同じく後続グループが未試行で載り、その出所は消されない。
#[test]
fn move_job_lists_later_groups_and_keeps_their_sources() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = other_source();
    let dest = dest();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
        items: two_group_items(&src1, &src2),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let (res, report) = run_report(job, false);

    assert!(res.is_err());
    assert_later_group_rows(&report);
    assert!(
        !src2
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "未試行の出所を消した: {:?}",
        src2.get_calls()
    );
}

/// 宛先にグループの中間フォルダー（階層再現 #1645）を作れずに止まったら、**そのグループ自身の
/// 項目も**未試行で載る（転送に着手していない）。先に運べたグループの項目は載らない。
///
/// 「着手した」を `ensure_dest_subdir` より前で数える実装では、止まったグループの `y.txt` が
/// 一覧から消える（#2638 の症状そのもの）。
#[test]
fn group_whose_dest_folder_cannot_be_made_is_listed_as_not_attempted() {
    let src = other_source();
    let dest =
        Arc::new(MockFileSystem::new(vec!["C:\\dest"]).with_flat_id_children("C:\\dest", vec![]));
    dest.set_error(PathBuf::from("C:\\dest\\deep"), "denied".to_string());
    let fs: Arc<dyn FileSystem> = src.clone();
    let mut items = TransferSource::all_from(
        vec![
            PathBuf::from("C:\\other\\x.txt"),
            PathBuf::from("C:\\other\\y.txt"),
        ],
        vec!["x.txt".to_string(), "y.txt".to_string()],
        &fs,
    );
    // `y.txt` だけ宛先の `deep` の下へ置く＝別グループ。
    items[1].rel_dir = vec!["deep".to_string()];
    let (res, report) = run_report(copy_job(items, &dest), false);

    assert!(res.is_err());
    assert_eq!(
        rows_in_order(&report.unfinished),
        vec![(PathBuf::from("C:\\other\\y.txt"), false)],
        "{:?}",
        report.unfinished
    );
    let row = &report.unfinished[0];
    assert_eq!(row.kind, UnfinishedKind::NotAttempted);
    assert!(report.sources.iter().any(|s| s.path == row.top_src));
}

/// 1 つ目のグループでキャンセルされたら、2 つ目のグループの行は出ない。
#[test]
fn cancelled_group_loop_adds_no_rows() {
    let src1 = source(&[]);
    let src2 = other_source();
    let dest = dest();
    let (res, report) = run_report(copy_job(two_group_items(&src1, &src2), &dest), true);

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(report.unfinished.is_empty(), "{:?}", report.unfinished);
}

/// 降下集約で展開した項目列でも、失敗後の未試行行の `top_src` は `sources`（展開後）に居る。
///
/// 居ないと、一覧から再試行しても owner を引き当てられず何も起きない（#1984）。
#[test]
fn flattened_items_after_failure_resolve_to_their_owner() {
    let src = Arc::new(MockFileSystem::new(vec![]));
    src.mark_as_dir(PathBuf::from("C:\\proj\\img"));
    let children = ["f1.png", "f2.png", "f3.png"]
        .iter()
        .map(|n| {
            let path = PathBuf::from("C:\\proj\\img").join(n);
            src.set_read_data(path.clone(), b"x".to_vec());
            src.set_open_read_unsupported(path.clone());
            FileItem::new(
                (*n).to_string(),
                path,
                crate::domain::FileType::File,
                1,
                None,
                0,
            )
        })
        .collect();
    src.set_directory_listing(PathBuf::from("C:\\proj\\img"), children);
    let fs: Arc<dyn FileSystem> = src.clone();
    let items = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\img")],
        vec!["img".to_string()],
        &fs,
    )
    .into_iter()
    .map(|s| s.with_descend(Some(Descend::Flatten { separator: '_' })))
    .collect();
    let dest = dest();
    let (res, report) = run_report(copy_job(items, &dest), false);

    assert!(res.is_err());
    let not_attempted: Vec<&UnfinishedItem> = report
        .unfinished
        .iter()
        .filter(|u| u.kind == UnfinishedKind::NotAttempted)
        .collect();
    assert_eq!(not_attempted.len(), 2, "{:?}", report.unfinished);
    for row in not_attempted {
        assert!(
            report.sources.iter().any(|s| s.path == row.top_src),
            "top_src が展開後の sources に居ない: {row:?} / {:?}",
            report.sources.iter().map(|s| &s.path).collect::<Vec<_>>()
        );
    }
}

// ---- #2648: 行ごとの出所 FS ----

/// 報告の `unfinished_src_fs` が `unfinished` と同順・同数で、行ごとに `expected(行)` の FS を指すこと。
fn assert_row_fs(
    report: &TransferReport,
    expected: impl Fn(&UnfinishedItem) -> Arc<dyn FileSystem>,
) {
    assert_eq!(
        report.unfinished_src_fs.len(),
        report.unfinished.len(),
        "unfinished_src_fs は unfinished と同数: {:?}",
        report.unfinished
    );
    for (row, fs) in report.unfinished.iter().zip(&report.unfinished_src_fs) {
        let want = expected(row);
        assert!(
            crate::domain::file_system::is_same_filesystem(fs.0.as_ref(), want.as_ref()),
            "行 {row:?} に別グループの FS が付いている"
        );
    }
}

/// 同じパス `C:\src\dir` を、別インスタンスの 2 つの FS から出す（横断集約一覧の再現）。
/// 1 つ目は `sub` の列挙に失敗して止まり、2 つ目は未試行になる。
fn same_path_two_fs_items(
    src1: &Arc<MockFileSystem>,
    src2: &Arc<MockFileSystem>,
) -> Vec<TransferSource> {
    let fs1: Arc<dyn FileSystem> = src1.clone();
    let fs2: Arc<dyn FileSystem> = src2.clone();
    let mut items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\dir")],
        vec!["dir".to_string()],
        &fs1,
    );
    items.extend(TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\dir")],
        vec!["dir".to_string()],
        &fs2,
    ));
    items
}

fn same_path_report_fs_check(
    report: &TransferReport,
    fs1: &Arc<dyn FileSystem>,
    fs2: &Arc<dyn FileSystem>,
) {
    // 失敗行（sub）・同じトップレベルの未試行（a.txt）は 1 つ目の FS、後続グループの
    // `C:\src\dir`（1 つ目と同じパス）は 2 つ目の FS。
    assert_eq!(report.unfinished.len(), 3, "{:?}", report.unfinished);
    assert_row_fs(report, |row| {
        if row.kind == UnfinishedKind::NotAttempted && row.src == Path::new("C:\\src\\dir") {
            fs2.clone()
        } else {
            fs1.clone()
        }
    });
}

/// 同じ境界パスが 2 つの FS から混ざっても、一覧の各行は**自分のグループの FS** を運ぶ（#2648）。
/// Copy 側。
///
/// 落ちる条件: FS を積まない（長さが合わない）、先頭グループの FS を全行に付ける、
/// 未試行行にグループごとの FS ではなく失敗したグループの FS を付ける。
#[test]
fn unfinished_rows_carry_their_group_fs_copy() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = source(&[]);
    let dest = dest();
    let (res, report) = run_report(copy_job(same_path_two_fs_items(&src1, &src2), &dest), false);
    assert!(res.is_err());
    let (fs1, fs2): (Arc<dyn FileSystem>, Arc<dyn FileSystem>) = (src1, src2);
    same_path_report_fs_check(&report, &fs1, &fs2);
}

/// [`unfinished_rows_carry_their_group_fs_copy`] の Move 側（`MoveJob` の積み込みは別の腕）。
///
/// 落ちる条件: コピー側と同じ（Move の積み込み箇所だけ FS を付け忘れる／取り違える）。
#[test]
fn unfinished_rows_carry_their_group_fs_move() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = source(&[]);
    let dest = dest();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
        items: same_path_two_fs_items(&src1, &src2),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let (res, report) = run_report(job, false);
    assert!(res.is_err());
    let (fs1, fs2): (Arc<dyn FileSystem>, Arc<dyn FileSystem>) = (src1, src2);
    same_path_report_fs_check(&report, &fs1, &fs2);
}

/// 経路 (c): 先頭グループの失敗で止まったあとの `untried_group_rows`。後続グループ（別の FS、
/// 別のパス）の未試行行は、その項目自身の FS を運ぶ。
///
/// 落ちる条件: 未試行行に失敗したグループの FS を付ける／グループをまたいで FS の列がずれる。
#[test]
fn untried_group_rows_carry_the_fs_of_their_own_group() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = other_source();
    let dest = dest();
    let (res, report) = run_report(copy_job(two_group_items(&src1, &src2), &dest), false);
    assert!(res.is_err());
    let (fs1, fs2): (Arc<dyn FileSystem>, Arc<dyn FileSystem>) = (src1, src2);
    assert_eq!(report.unfinished.len(), 4, "{:?}", report.unfinished);
    assert_row_fs(&report, |row| {
        if row.src.starts_with("C:\\other") {
            fs2.clone()
        } else {
            fs1.clone()
        }
    });
}

// -------------------------------------------------------------------------
// 途中で失敗・中断した転送の後始末（#2633）
// -------------------------------------------------------------------------

/// 出所: `C:\src\d\{sub\x.txt, bad.txt}`。すべての項目が更新日時を持つ。
///
/// 列挙は `[bad.txt, sub]` の順で、キューが LIFO なので `sub` が先に運ばれ（`x.txt` を書く）、
/// 最後に `bad.txt` で止まる。`bad.txt` は読めない（`open_read` が失敗する）。
fn source_with_times() -> Arc<MockFileSystem> {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = Arc::new(
        MockFileSystem::new(vec![
            "C:\\src\\d",
            "C:\\src\\d\\sub",
            "C:\\src\\d\\sub\\x.txt",
            "C:\\src\\d\\bad.txt",
        ])
        .item_last_modified(stamp),
    );
    src.mark_as_dir(PathBuf::from("C:\\src\\d"));
    src.mark_as_dir(PathBuf::from("C:\\src\\d\\sub"));
    src.set_directory_listing(
        PathBuf::from("C:\\src\\d"),
        vec![
            item(
                "C:\\src\\d\\bad.txt",
                "bad.txt",
                crate::domain::FileType::File,
            ),
            item("C:\\src\\d\\sub", "sub", crate::domain::FileType::Directory),
        ],
    );
    src.set_directory_listing(
        PathBuf::from("C:\\src\\d\\sub"),
        vec![item(
            "C:\\src\\d\\sub\\x.txt",
            "x.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_read_data(PathBuf::from("C:\\src\\d\\sub\\x.txt"), b"data".to_vec());
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\d\\bad.txt"));
    src
}

/// 更新日時の変更を受け付ける宛先。
fn timestamp_dest() -> Arc<MockFileSystem> {
    Arc::new(
        MockFileSystem::new(vec!["C:\\dest"])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    )
}

/// 宛先へ届いた `update_timestamps` のパス（呼ばれた順）。
fn stamped(dest: &Arc<MockFileSystem>) -> Vec<PathBuf> {
    dest.get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::UpdateTimestamps(p) => Some(p),
            _ => None,
        })
        .collect()
}

/// `preserve_dir_timestamps = true` で `cross_fs_copy_items` を走らせる。
/// `cancel` を渡したときは、最初の進捗通知で立てる（フォルダーの配下で中断する）。
fn copy_preserving_dir_times(
    src: &Arc<MockFileSystem>,
    dest: &Arc<MockFileSystem>,
    srcs: &[&str],
    cancel: Option<&AtomicBool>,
) -> (
    Vec<ItemOutcome>,
    Vec<UnfinishedItem>,
    Result<(), crate::domain::error::AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        if let Some(c) = cancel {
            c.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    cross_fs_copy_items(
        srcs.iter().map(PathBuf::from).collect(),
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        cancel,
        &mut conflict,
        true,
        None,
        None,
    )
}

/// 途中で失敗しても、それまでに作ったフォルダー（`d` と `d\sub`）の更新日時を書き戻す。
///
/// 書き戻しを完走時だけに置く実装（#2633 以前）では、`x.txt` を書いた時点で進んだ `d\sub` の
/// 日時が転送時刻のまま残る。なお書き戻す値（出所の日時）はモックのログに載らないので、
/// ここは「どのパスへ届いたか」だけを見る。
#[test]
fn failed_item_restores_times_of_folders_it_created() {
    let src = source_with_times();
    let dest = timestamp_dest();
    let (_outcomes, _unfinished, res) =
        copy_preserving_dir_times(&src, &dest, &["C:\\src\\d"], None);

    assert!(res.is_err(), "bad.txt の失敗が成功として返った");
    let dirs: Vec<PathBuf> = stamped(&dest)
        .into_iter()
        .filter(|p| p.extension().is_none())
        .collect();
    // 適用は子が先（`apply_modified` は逆順）。
    assert_eq!(
        dirs,
        vec![
            PathBuf::from("C:\\dest\\d\\sub"),
            PathBuf::from("C:\\dest\\d")
        ]
    );
}

/// 利用者が中断したときは、フォルダーの更新日時を書き戻さない（`update_timestamps` が 1 件も届かない）。
///
/// 中断でも書き戻す実装は、止めた操作のあとに宛先（クラウドなら往復）へ手を足す。
#[test]
fn cancelled_item_does_not_restore_folder_times() {
    let src = source_with_times();
    let dest = timestamp_dest();
    let cancel = AtomicBool::new(false);
    let (_outcomes, _unfinished, res) =
        copy_preserving_dir_times(&src, &dest, &["C:\\src\\d"], Some(&cancel));

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(
        stamped(&dest).is_empty(),
        "中断なのに日時を書き戻した: {:?}",
        stamped(&dest)
    );
}

/// 失敗した項目は、失敗するまでに宛先へ書いたかを `wrote` で運ぶ。
///
/// 子を書いた後の失敗は `wrote: true`。トップレベルのファイル自身が `open_read` で失敗したときは
/// 宛先に何も作っていない（`open_read` は `create_file` / `open_write` より前）ので `wrote: false`。
#[test]
fn failed_item_reports_what_it_wrote() {
    let src = source_with_times();
    let dst = dest();
    let (outcomes, _unfinished, res) = copy(&src, &dst, &["C:\\src\\d"]);
    assert!(res.is_err());
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: true },
                ..
            }]
        ),
        "書いた物が残るのに wrote が立たない: {outcomes:?}"
    );

    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\solo.txt"));
    let dst = dest();
    let (outcomes, _unfinished, res) = copy(&src, &dst, &["C:\\src\\solo.txt"]);
    assert!(res.is_err());
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: false },
                ..
            }]
        ),
        "何も書いていないのに wrote が立っている: {outcomes:?}"
    );
}

/// ジョブを実行して `transfer_undo`（履歴の材料）を取り出す。
fn run_undo(
    job: impl FileJob,
) -> (
    Result<(), crate::domain::error::AppError>,
    crate::application::job_manager::TransferUndoInfo,
) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: crate::domain::file_system::ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let info = ctx
        .transfer_undo
        .borrow_mut()
        .take()
        .expect("TransferUndoInfo が書かれていない");
    (res, info)
}

/// 途中で失敗したコピーが宛先に残した物は、ジョブが書き出す履歴の材料（`TransferUndoInfo`）の
/// `changed_any` に載る（#2633）。取り消せる記録（`items`）には載らない。何も書かずに失敗したら
/// 立たない。
///
/// 落ちる条件: アキュムレーターの印を `finish` で書き出さない（`changed_any: false` へ戻す）
/// ——履歴側は Redo を捨てる材料を受け取れず、残した物があるのに古い Redo が生き残る。
#[test]
fn copy_job_failure_with_writes_reports_changed_any() {
    let src = source_with_times();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dst = dest();
    let items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\d")],
        vec!["d".to_string()],
        &src_fs,
    );
    let (res, info) = run_undo(copy_job(items, &dst));
    assert!(res.is_err());
    assert!(info.changed_any, "宛先に残した物が実変更として届かない");
    assert!(info.items.is_empty(), "{:?}", info.items);

    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\solo.txt"));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dst = dest();
    let items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\solo.txt")],
        vec!["solo.txt".to_string()],
        &src_fs,
    );
    let (res, info) = run_undo(copy_job(items, &dst));
    assert!(res.is_err());
    assert!(
        !info.changed_any,
        "何も書いていない失敗が実変更になっている"
    );
}

/// 既存のフォルダーへ結合した直後に失敗すると、作った物は無いが既存フォルダーの日時は
/// 書き戻しで変わる。それも実変更として `wrote` に数える（PR#2659 レビュー P2）。
///
/// 出所は `C:\src\d\bad.txt` だけで、`bad.txt` は読めない（`open_read` は `create_file` /
/// `open_write` より前なので、宛先には何も作られない）。宛先には `C:\dest\d` が既にある。
///
/// 落ちる条件: 失敗時の日時の書き戻しを `wrote` に反映しない——`Failed { wrote: false }` に
/// なり、既存フォルダーの日時を変えたのに古い Redo が生き残る。
#[test]
fn failed_merge_that_restamps_an_existing_folder_counts_as_written() {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = Arc::new(
        MockFileSystem::new(vec!["C:\\src\\d", "C:\\src\\d\\bad.txt"]).item_last_modified(stamp),
    );
    src.mark_as_dir(PathBuf::from("C:\\src\\d"));
    src.set_directory_listing(
        PathBuf::from("C:\\src\\d"),
        vec![item(
            "C:\\src\\d\\bad.txt",
            "bad.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\d\\bad.txt"));
    let dst = Arc::new(
        MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\d"])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    );
    dst.mark_as_dir(PathBuf::from("C:\\dest\\d"));

    let (outcomes, _unfinished, res) = copy_preserving_dir_times(&src, &dst, &["C:\\src\\d"], None);

    assert!(res.is_err());
    assert_eq!(stamped(&dst), vec![PathBuf::from("C:\\dest\\d")]);
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: true },
                ..
            }]
        ),
        "既存フォルダーの日時を変えたのに wrote が立たない: {outcomes:?}"
    );
}
