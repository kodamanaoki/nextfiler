//! 集中複写 / 集中移動でマークしたフォルダーの配下全階層を集める（#1984）の検証。
//!
//! 配置だけを見る [`flatten_tests`](super::flatten_tests) の続きで、こちらは**収集**を見る。
//! 主題は 3 つ:
//!
//! - フォルダー 1 件の投入が、配下のファイル n 件の項目になること（＝ジョブ層で降りたこと）。
//! - 降りて組んだ名前が **FS 境界まで届く**こと。名前を組む側だけ正しくて誰も使っていない、
//!   という壊れ方はここを見ないと捕まらない。
//! - 降りないもの（reparse point・列挙に失敗した枝・実体がフォルダーでない項目）と、
//!   降りきれないもの（畳めない綴り・中断）の扱い。**降りなかったものは一覧に載る**（#1904）
//!   ——ここで載せないと誰も載せないので、黙って取りこぼした形になる。
//!
//! 展開は `group_transfer_items` の**前**で起きるので、ネイティブ転送（同一 Arc）でも
//! ストリーミング（別 Arc）でも同じ項目列が流れる。既定はネイティブ経路で見て、分母
//! （#904 / #1234）だけはストリーミング側で見る——`total_items` を持つのはあちらだけ。

use super::super::{
    CopyJob, FileJob, FilteredDeleteScan, FilteredDeleteScanJob, JobContext, MoveJob,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    Descend, FileItem, FileSystem, FileType, ProgressInfo, RelativeLocation, SubtreeFilter,
    TransferSource, UnfinishedItem, UnfinishedKind,
};
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// 既定の区切り（`_`）。設定を通した解釈は `domain::config` 側で見る。
const SEP: char = crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR;

/// Windows のディレクトリジャンクション（`FILE_ATTRIBUTE_REPARSE_POINT`）。
const REPARSE: u32 = 0x0000_0400;

/// 一覧が載せた所在。ローカル検索の区切り（`\`）で書く。空文字は「所在なし」
/// （＝通常のフォルダー一覧。本 Issue の主な使い方）。
fn rel(joined: &str) -> Option<RelativeLocation> {
    RelativeLocation::from_joined(joined, '\\')
}

fn leaf(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// マークした**フォルダー** 1 件。`apply_placement` が `Flatten` で組む形と同じ
/// （所在を名前へ畳み、そのうえで降下の指示を載せる）。
fn marked_dir(path: &str, joined: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name.clone()], fs)
        .remove(0)
        .with_flattened_name(rel(joined).as_ref(), &name, SEP)
        .with_descend(Some(Descend::Flatten { separator: SEP }))
}

/// マークした**ファイル** 1 件。降下の指示は付かない（`apply_placement` はディレクトリに
/// しか載せない）。
fn marked_file(path: &str, joined: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name.clone()], fs)
        .remove(0)
        .with_flattened_name(rel(joined).as_ref(), &name, SEP)
}

/// 保持フィルター（#2229）のマスク付きフォルダー 1 件。`descend` は付けない
/// （普通のコピー / 移動でフォルダーを選び、配下だけ照合語で絞る形）。
fn masked_dir(path: &str, mask: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_subtree(Some(SubtreeFilter::Include(mask.to_string())))
}

/// マスク付き集中複写 / 集中移動のフォルダー 1 件（`descend` と `mask` を両方付ける）。
fn masked_flatten_dir(path: &str, mask: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_descend(Some(Descend::Flatten { separator: SEP }))
        .with_subtree(Some(SubtreeFilter::Include(mask.to_string())))
}

/// 引き上げ（#1439）を指示したフォルダー 1 件。名前は畳まない。
fn lifted_dir(path: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_descend(Some(Descend::Lift))
}

/// `dir` を `children`（`(名前, ディレクトリか)`）を持つフォルダーとして仕込む。
fn put_dir(mock: &MockFileSystem, dir: &str, children: &[(&str, bool)]) {
    put_dir_with(
        mock,
        dir,
        &children
            .iter()
            .map(|(name, is_dir)| (*name, *is_dir, 0u32))
            .collect::<Vec<_>>(),
    );
}

/// [`put_dir`] に子の属性まで指定できる形（reparse point の再現用）。
fn put_dir_with(mock: &MockFileSystem, dir: &str, children: &[(&str, bool, u32)]) {
    let dir = PathBuf::from(dir);
    mock.mark_as_dir(dir.clone());
    let items = children
        .iter()
        .map(|(name, is_dir, attributes)| {
            let path = dir.join(name);
            if !*is_dir {
                mock.set_read_data(path.clone(), b"x".to_vec());
            }
            FileItem::new(
                (*name).to_string(),
                path,
                if *is_dir {
                    FileType::Directory
                } else {
                    FileType::File
                },
                1,
                None,
                *attributes,
            )
        })
        .collect();
    mock.set_directory_listing(dir, items);
}

fn copy_job(items: Vec<TransferSource>, dest_fs: &Arc<dyn FileSystem>) -> CopyJob {
    CopyJob {
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
}

fn move_job(items: Vec<TransferSource>, dest_fs: &Arc<dyn FileSystem>) -> MoveJob {
    MoveJob {
        verify: false,
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
    }
}

/// ジョブを 1 件実行する（進捗は捨てる・キャンセル無し・上書きは常に「上書き」）。
fn run_job(job: impl FileJob) -> Result<(), AppError> {
    run_job_watching(job, &|_| {}, false).0
}

/// ジョブを実行し、結果と**運ばれなかった項目の一覧**（#1904）を `(出所, 種別)` で返す。
fn run_job_report(job: impl FileJob) -> (Result<(), AppError>, Vec<(PathBuf, UnfinishedKind)>) {
    let (res, unfinished) = run_job_unfinished(job);
    (
        res,
        unfinished
            .into_iter()
            .map(|item| (item.src, item.kind))
            .collect(),
    )
}

/// 一覧の行を**まるごと**返す（置き場所まで見たいとき）。
fn run_job_unfinished(job: impl FileJob) -> (Result<(), AppError>, Vec<UnfinishedItem>) {
    run_job_watching(job, &|_| {}, false)
}

/// 進捗の観測とキャンセルの事前指定ができる実行。
fn run_job_watching(
    job: impl FileJob,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancelled: bool,
) -> (Result<(), AppError>, Vec<UnfinishedItem>) {
    let cancel = AtomicBool::new(cancelled);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress,
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let report = ctx
        .transfer_report
        .borrow_mut()
        .take()
        .map(|r| r.unfinished)
        .unwrap_or_default();
    (res, report)
}

/// `fs` に記録された `CopyItems` の `(元パス列, 宛先)` 列。
fn copied(fs: &MockFileSystem) -> Vec<(Vec<PathBuf>, PathBuf)> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::CopyItems(srcs, dest) => Some((srcs.clone(), dest.clone())),
            _ => None,
        })
        .collect()
}

/// `fs` に記録された `MoveItems` の `(元パス列, 宛先)` 列。
fn moved(fs: &MockFileSystem) -> Vec<(Vec<PathBuf>, PathBuf)> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::MoveItems(srcs, dest) => Some((srcs.clone(), dest.clone())),
            _ => None,
        })
        .collect()
}

/// `fs` が転送で受け取った宛先名の列（呼び出しごとに 1 本）。
fn dest_names(fs: &MockFileSystem) -> Vec<Vec<Option<String>>> {
    fs.transfer_dest_names.lock().unwrap().clone()
}

/// `fs` が列挙したディレクトリ（＝降りた先）。
fn listed(fs: &MockFileSystem) -> Vec<PathBuf> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::ListDirectory(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

// ---- 降りること ----

/// **本 Issue の中核。** 普通のフォルダー一覧でフォルダーをマークすると、配下全階層の
/// ファイルが 1 件 1 項目になって宛先の直下へ並ぶ。器は作られない。
///
/// 落ちる条件: 降りない（フォルダー 1 件のまま FS へ渡り、`D:\out\img` が作られる）。
#[test]
fn a_marked_folder_becomes_one_item_per_descendant_file() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true), ("y.png", false)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\proj\\img\\y.png"),
                PathBuf::from("C:\\proj\\img\\a\\x.png"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "フォルダーではなく配下のファイルが、宛先の直下へ 1 件ずつ渡る"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![
            Some("img_y.png".to_string()),
            Some("img_a_x.png".to_string()),
        ]],
        "器の名前を頭に残したまま、配下の所在を区切りで畳んだ名前が FS 境界まで届く"
    );
}

/// 一覧が所在を載せている（検索結果）なら、その所在が畳んだ名前の**さらに頭**に付く。
///
/// 起点は一覧の起点のままで、マークしたフォルダーはその途中の 1 段として名前に残る。
///
/// 落ちる条件: 器の名前に `dest_name`（#1479 が畳んだ名前）ではなく出所の名前を使う
/// ——`img_a_x.png` になり、別フォルダーの同名ファイルと衝突する道が戻る。
#[test]
fn the_listing_location_stays_at_the_head_of_the_folded_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\src\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\src\\img\\a", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\src\\img", "src", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    assert_eq!(
        dest_names(&fs),
        vec![vec![Some("src_img_a_x.png".to_string())]],
        "一覧の所在 → 器の名前 → 配下の所在 → ファイル名 の順に畳む"
    );
}

/// 移動も同じ。**コピーだけ直して移動を忘れる**のが、対の動詞を持つ機能で最もありがちな
/// 落とし方（#1479 の `move_one` に `new_name` を足した理由でもある）。
///
/// 落ちる条件: `MoveJob::execute` に展開を入れ忘れる。
#[test]
fn move_carries_the_descended_names_too() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("移動は成功するべき");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\a\\x.png")],
            PathBuf::from("D:\\out"),
        )],
        "移動でも配下のファイルが 1 件ずつ渡る"
    );
    assert_eq!(dest_names(&fs), vec![vec![Some("img_a_x.png".to_string())]]);
}

/// フォルダーと並んでマークされたファイルは、自分の配置のまま**同じ列に居続ける**。
///
/// **列がずれないこと**がここの主題。フォルダーが n 件へ膨らむとき、その前後のファイルの
/// 位置がずれると、利用者が選んでいない名前でファイルが置かれる。
///
/// 落ちる条件: 展開結果を末尾へ寄せる／並び順を作り直す。
#[test]
fn a_file_beside_a_marked_folder_keeps_its_own_slot() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\before.txt"), b"b".to_vec());
    fs.set_read_data(PathBuf::from("C:\\proj\\after.txt"), b"a".to_vec());
    put_dir(&fs, "C:\\proj\\img", &[("y.png", false)]);

    run_job(copy_job(
        vec![
            marked_file("C:\\proj\\before.txt", "", &fs_dyn),
            marked_dir("C:\\proj\\img", "", &fs_dyn),
            marked_file("C:\\proj\\after.txt", "", &fs_dyn),
        ],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\proj\\before.txt"),
                PathBuf::from("C:\\proj\\img\\y.png"),
                PathBuf::from("C:\\proj\\after.txt"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "展開はその項目の居た位置で起きる"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![None, Some("img_y.png".to_string()), None]],
        "所在を持たないファイルは出所の名前のまま（`None`）で枠を保つ"
    );
}

// ---- 降りないもの ----

/// 起点より下の reparse point（ジャンクション）には降りず、**運ばれなかった項目として
/// 一覧に載せる**（#1516 / #1904）。
///
/// 自分の祖先を指すジャンクションを辿ると列挙が終わらない。ただし黙って落とすと、
/// 「配下全階層を集める」と言った機能が一部を取りこぼしたことに利用者が気付けない
/// ——`log::warn!` は誰も読まない。`copy_one_item` が降りなかったリンクに対して
/// `note_skipped` するのと同じ扱いで、**ここで載せないと誰も載せない**（展開後の項目は
/// ファイルばかりなので、転送側はリンクの存在を知らない）。
///
/// 落ちる条件: `is_reparse_point()` を見ない（無限降下が戻る）／見るが一覧へ載せない。
#[test]
fn a_skipped_reparse_point_is_reported_as_not_transferred() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir_with(
        &fs,
        "C:\\proj\\img",
        &[("y.png", false, 0), ("link", true, REPARSE)],
    );
    // 降りてしまったときに「降りた」と分かるよう、リンク先にも中身を置いておく。
    put_dir(&fs, "C:\\proj\\img\\link", &[("trapped.png", false)]);

    let (res, report) = run_job_report(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\y.png")],
            PathBuf::from("D:\\out"),
        )],
        "リンクの中の `trapped.png` は項目にならない"
    );
    assert_eq!(
        report,
        vec![(
            PathBuf::from("C:\\proj\\img\\link"),
            UnfinishedKind::Skipped
        )],
        "降りなかったリンクは一覧に残る"
    );
}

/// 列挙に失敗したサブフォルダーは**そこだけ諦めて一覧に載せ**、兄弟のファイルは運ぶ。
///
/// 1 つの失敗で選択全体を落とすと、運べるはずだった残りまで運べなくなる。かといって
/// 黙って飛ばすと、そのサブツリーが丸ごと消えたことに気付けない。
///
/// 落ちる条件: 列挙失敗でジョブごと落とす／一覧へ載せずに飛ばす／兄弟まで落とす。
#[test]
fn a_subtree_that_cannot_be_listed_is_reported_and_its_siblings_still_move() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // `broken` はディレクトリとして列挙結果に現れるが、その中身は登録しない
    // （＝`list_directory` が `PathNotFound` で失敗する）。
    put_dir(&fs, "C:\\proj\\img", &[("broken", true), ("y.png", false)]);

    let (res, report) = run_job_report(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("列挙できない枝があってもジョブは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\y.png")],
            PathBuf::from("D:\\out"),
        )],
        "兄弟のファイルはそのまま運ぶ"
    );
    let (src, kind) = report
        .first()
        .expect("一覧が空（列挙失敗が消えている）")
        .clone();
    assert_eq!(src, PathBuf::from("C:\\proj\\img\\broken"));
    assert!(
        matches!(kind, UnfinishedKind::Failed { .. }),
        "列挙できなかった枝は「運ぶつもりで運べなかった」: {kind:?}"
    );
}

/// 実体を引けなかった項目は**運ばず、一覧に載せる**（PR#2027 レビュー P2）。
///
/// そのまま通すと、`get_item` が一時的に失敗しただけの場合に**フォルダー全体が階層付きで
/// 運ばれる**——後段の `copy_items_partial` / `move_items_partial` は別の呼び出しなので成功
/// しうる。利用者が頼んだのは平坦化なのに、逆のことをすることになる。move ではさらに悪く、
/// 残すはずの器まで動いたうえ、投入側が降下を理由に戻し先を落としているので取り消せない。
///
/// 落ちる条件: 引けなかった項目をそのまま `expanded` へ積む。
#[test]
fn a_source_that_cannot_be_read_is_reported_instead_of_carried_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("y.png", false)]);
    // 実体はフォルダーとして在るが、`get_item` だけが失敗する（一時的な失敗の再現）。
    fs.set_get_item_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());

    let (res, report) = run_job_report(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("他に運ぶものが無くてもジョブは成功するべき");

    assert!(
        moved(&fs).is_empty(),
        "フォルダーを階層付きで運んでしまっている: {:?}",
        moved(&fs)
    );
    let (src, kind) = report
        .first()
        .expect("一覧が空（失敗が消えている）")
        .clone();
    assert_eq!(src, PathBuf::from("C:\\proj\\img"));
    assert!(
        matches!(kind, UnfinishedKind::Failed { .. }),
        "引けなかった項目は「運ぶつもりで運べなかった」: {kind:?}"
    );
}

/// 降りなかった行は、**その地点までの畳み済み接頭辞**を置き場所として持ち帰る（#1984）。
///
/// 一覧から再試行したとき、`transfer_report_controller::retry_sources` がこの列を名前の頭へ
/// 畳んで宛先名にする。空にすると再試行だけが接頭辞を失い（`img_a_link` ではなく `link`）、
/// 別フォルダーの同名ファイルとの衝突をこの機能が防げなくなる。
///
/// 落ちる条件: `rel_dir` を空のままにする／自分の名前まで接頭辞に含める（二重に付く）。
#[test]
fn a_skipped_row_carries_the_folded_prefix_of_its_branch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir_with(
        &fs,
        "C:\\proj\\img\\a",
        &[("link", true, REPARSE), ("broken", true, 0)],
    );
    // `broken` は列挙結果に現れるが中身を登録しない＝`list_directory` が失敗する。

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("コピーは成功するべき");

    let placed: Vec<(String, Vec<String>)> = unfinished
        .iter()
        .map(|item| (item.name.clone(), item.rel_dir.clone()))
        .collect();
    assert_eq!(
        placed,
        vec![
            // 降りなかったリンク: 接頭辞は「器の名前 → そこまでの所在」。自分の名前は含まない。
            ("link".to_string(), vec!["img".to_string(), "a".to_string()]),
            // 列挙に失敗した枝: 自分の名前（`broken`）を落とした列が接頭辞。
            (
                "broken".to_string(),
                vec!["img".to_string(), "a".to_string()]
            ),
        ],
        "畳み済み接頭辞を持ち帰ること"
    );
}

/// マークしたフォルダー**自身**の列挙が失敗したら、一覧の行は接頭辞を持たない（#2233）。
///
/// 再試行（`transfer_report_controller::descended_retry`）は `rel_dir` が空の行を「起点
/// そのもの」として読み、器の宛先名を投入時のもの（`owner.dest_name`）から採る。ここで
/// `[img]` を持たせると `img` + 自分の名前 `img` を畳んだ `img_img` が器の宛先名になり、
/// 再展開したファイルが `img_img_x.png` で置かれる。一覧が所在を載せていた起点
/// （`proj_img`）でも同じく `proj_img_img` になる。`get_item` 失敗の行と同じ形にそろえる。
/// 読み手側の対は `transfer_report_controller_tests::a_descending_origin_retries_with_the_descent_intact`
/// / `a_descending_origin_keeps_the_folded_container_name`（空の `rel_dir` を前提に組む）。
///
/// 落ちる条件: 起点自身の列挙失敗でも `rel_dir` に `[base]` を積んでしまう／起点の失敗を
/// 2 行以上積む。
#[test]
fn flatten_root_listing_failure_is_recorded_without_a_prefix() {
    for joined in ["", "proj"] {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let fs_dyn: Arc<dyn FileSystem> = fs.clone();
        fs.mark_as_dir(PathBuf::from("C:\\proj\\img"));
        // 列挙だけを失敗させる（`get_item` は `mark_as_dir` で成功する）。
        fs.set_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());

        let (res, unfinished) = run_job_unfinished(copy_job(
            vec![marked_dir("C:\\proj\\img", joined, &fs_dyn)],
            &fs_dyn,
        ));
        res.expect("他に運ぶものが無くてもジョブは成功するべき");

        assert_eq!(unfinished.len(), 1, "起点の失敗は 1 行: {unfinished:?}");
        let item = &unfinished[0];
        assert_eq!(item.src, PathBuf::from("C:\\proj\\img"));
        assert!(
            matches!(item.kind, UnfinishedKind::Failed { .. }),
            "列挙できなかった起点は「運ぶつもりで運べなかった」: {:?}",
            item.kind
        );
        assert_eq!(
            item.rel_dir,
            Vec::<String>::new(),
            "起点自身の列挙失敗は接頭辞を持たない（所在 {joined:?}）"
        );
    }
}

/// 列挙には**中断トークンを FS まで渡す**（PR#2027 レビュー P2）。
///
/// `collect_directory` は `list_directory(.., None)` を呼ぶので、トークンは 1 ディレクトリの
/// 列挙が**終わってから**しか見られない。巨大な単一ディレクトリやクラウドの列挙の最中に
/// 止まらないと、Issue が問題にしている列挙コストへの中断にならない。
///
/// ここで見るのは「渡しているか」まで。**届いた後にどう効かせるかは各 FS の契約**で、
/// `local_filesystem::query` は列挙ループの中で見ている。
///
/// 落ちる条件: `collect_directory`（トークンを渡さない）へ戻す。
#[test]
fn the_enumeration_hands_the_cancellation_token_to_the_filesystem() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true), ("y.png", false)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    let supplied = fs.list_cancel_supplied.lock().unwrap().clone();
    assert_eq!(
        supplied,
        vec![true, true],
        "降りた 2 段ともトークン付きで列挙する"
    );
}

/// 一覧が「フォルダー」と言っていても、**実体がフォルダーでなければ降りない**。
///
/// 一覧のスナップショットは投入までの間に古くなる（同名のファイルへ置き換わっている等）。
/// そのときは降下の指示を無視してその項目をそのまま運び、後段に任せる——ここで選択から
/// 落とすと、利用者が選んだものが黙って減る。
///
/// 落ちる条件: 指示を鵜呑みにして `list_directory` を呼ぶ（ファイルの列挙で失敗し、
/// 運べたはずの 1 件が運ばれない）。
#[test]
fn a_stale_entry_that_is_not_a_folder_is_carried_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // `mark_as_dir` を呼ばない＝`get_item` はファイルとして返す。
    fs.set_read_data(PathBuf::from("C:\\proj\\img"), b"x".to_vec());

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img")],
            PathBuf::from("D:\\out"),
        )],
        "その項目自身をそのまま運ぶ"
    );
    assert!(
        listed(&fs).is_empty(),
        "ファイルを列挙しようとしない: {:?}",
        listed(&fs)
    );
}

/// 配下にファイルが 1 つも無いフォルダーは、項目を 1 件も生まない（＝宛先に空の器は残らない）。
///
/// 落ちる条件: サブフォルダー自身を項目にする（空フォルダーが宛先に現れる）。
#[test]
fn an_empty_marked_folder_contributes_no_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("empty", true)]);
    put_dir(&fs, "C:\\proj\\img\\empty", &[]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("運ぶものが無くても成功するべき");

    assert!(
        copied(&fs).is_empty(),
        "1 件も転送しない（空の器も作らない）: {:?}",
        copied(&fs)
    );
}

/// 畳むと宛先で名前にできない綴りになる子は、**出所の名前のまま**宛先直下へ置く。
///
/// 半端に整形して別の名前で書くより、従来どおりの配置へ倒して同名衝突を上書き確認へ
/// 委ねるほうが安全側（`with_rel_dir` / `with_flattened_name` と同じ構え）。
///
/// 落ちる条件: `is_generatable_name` を通さずに組み、Windows が許さない名前を作る。
#[test]
fn an_unfoldable_descendant_falls_back_to_its_own_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // `?` は Windows がファイル名に許さない。名前に `?` を置ける FS（クラウド）から来た
    // 所在は、畳むと宛先で名前にできない綴りになる。
    put_dir(&fs, "C:\\proj\\img", &[("a?b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a?b", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    // **運んだのが子であることを先に見る。** 宛先名だけを見ると、降下そのものを素通り
    // させても（フォルダー 1 件が `dest_name: None` で渡るので）同じ `vec![vec![None]]` に
    // なり、緑のまま抜ける。
    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\a?b\\x.png")],
            PathBuf::from("D:\\out"),
        )],
        "降りた先のファイルを運んでいる"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![None]],
        "畳めない子は `None`＝出所の名前のまま"
    );
}

// ---- 中断と分母 ----

/// 列挙は中断できる。クラウドの巨大な木で「止められない」形にしない（#445）。
///
/// **見るのは「列挙を 1 回もしていない」こと。** 「中断で返った」だけでは足りない——
/// 展開を素通りさせても、その先の転送が同じ中断を返すので緑のままになる（実際に
/// `expand_descended` を no-op に変異させても、戻り値の検査だけでは落ちなかった）。
///
/// 落ちる条件: 列挙のループで中断トークンを見ない。
#[test]
fn the_expansion_is_cancellable() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("y.png", false)]);

    let (res, _) = run_job_watching(
        copy_job(vec![marked_dir("C:\\proj\\img", "", &fs_dyn)], &fs_dyn),
        &|_| {},
        true,
    );

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "中断として返る: {res:?}"
    );
    assert_eq!(
        listed(&fs),
        Vec::<PathBuf>::new(),
        "中断済みなら 1 段も降りない"
    );
    assert!(
        copied(&fs).is_empty(),
        "1 件も転送していない: {:?}",
        copied(&fs)
    );
}

/// 転送の進捗の**分母は展開後のファイル数**（#904 / #1234）。
///
/// 投入したのはフォルダー 1 件だが、運ぶのはファイル 3 件。分母が 1 のままだと、
/// 進捗は最初の 1 件で 100% に達してそこから動かない。
///
/// **別 Arc**（＝ストリーミング経路）で見るのは、`total_items` を組むのが
/// `cross_fs_copy_items` だけだから——ネイティブ経路の分母はシェルが持つ。
///
/// 落ちる条件: 展開をグループ分けの後ろへ動かす／`srcs` ではなく投入時の件数を分母にする。
#[test]
fn the_progress_denominator_counts_the_descended_files() {
    let src = Arc::new(MockFileSystem::new(vec![]));
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    put_dir(
        &src,
        "C:\\proj\\img",
        &[("a", true), ("y.png", false), ("z.png", false)],
    );
    put_dir(&src, "C:\\proj\\img\\a", &[("x.png", false)]);

    let totals = std::sync::Mutex::new(Vec::new());
    let watch = |info: ProgressInfo| {
        if info.processed_items > 0 {
            totals.lock().unwrap().push(info.total_items);
        }
    };
    run_job_watching(
        copy_job(vec![marked_dir("C:\\proj\\img", "", &src_fs)], &dest_fs),
        &watch,
        false,
    )
    .0
    .expect("コピーは成功するべき");

    let totals = totals.lock().unwrap().clone();
    assert!(!totals.is_empty(), "転送の進捗が 1 通も来ていない");
    assert!(
        totals.iter().all(|t| *t == 3),
        "分母は展開後のファイル数 3: {totals:?}"
    );
}

// ---- 出所での居場所を実名で運ぶ（#2033） ----

/// 実名と実パスを別々に指定してフォルダーを仕込む（#2033）。
///
/// [`put_dir`] は `Path::join` でパスを組むので、**綴りと実名が一致する FS しか作れない**。
/// URL 型クラウド（SharePoint / OneDrive / Dropbox）の境界パスはパーセントエンコード済みで、
/// `FileItem::name` だけが復号済みの実名——その食い違いを作れないと本 Issue の主題は測れない。
fn put_dir_named(mock: &MockFileSystem, dir: &str, children: &[(&str, &str, bool)]) {
    let dir = PathBuf::from(dir);
    mock.mark_as_dir(dir.clone());
    let items = children
        .iter()
        .map(|(name, path, is_dir)| {
            let path = PathBuf::from(*path);
            if !*is_dir {
                mock.set_read_data(path.clone(), b"x".to_vec());
            }
            FileItem::new(
                (*name).to_string(),
                path,
                if *is_dir {
                    FileType::Directory
                } else {
                    FileType::File
                },
                1,
                None,
                0,
            )
        })
        .collect();
    mock.set_directory_listing(dir, items);
}

/// ジョブを実行し、Undo 基盤へ渡る実績（#560 / #2033）を返す。
fn run_job_undo(job: impl FileJob) -> crate::application::job_manager::TransferUndoInfo {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).expect("ジョブは成功するべき");
    ctx.transfer_undo
        .borrow_mut()
        .take()
        .expect("転送ジョブは実績を書き出す")
}

/// 出所での居場所 `(相対階層, 名前)` を引く。`None` は「導けない」。
fn origin_of_src(
    info: &crate::application::job_manager::TransferUndoInfo,
    src: &str,
) -> Option<(Vec<String>, String)> {
    let placed = info
        .descended_placements
        .get(Path::new(src))
        .unwrap_or_else(|| panic!("運んだ項目 {src} の配置が積まれていない"));
    placed
        .origin
        .as_ref()
        .map(|o| (o.rel_dir.clone(), o.name.clone()))
}

/// **本 Issue の主題。** 出所での居場所は**綴りではなく実名**で積む（#2033）。
///
/// 境界パスがパーセントエンコード済み（`Photo Album` は `Photo%20Album`、`資料.txt` は
/// `%E8%B3%87%E6%96%99.txt`）でも、列挙が返す `FileItem::name` は復号済みの実名なので、
/// 展開時に拾えば綴りを一度も読まずに戻し先を組める。
///
/// 落ちる条件: パスの綴りを割って積む形へ戻す——`Photo%20Album` が実名として
/// `ensure_dest_subdir` へ渡り、Graph が `%` 入りのフォルダーを作って成功を返す。
/// **「戻せない」より悪い「別の場所へ戻して成功を名乗る」**になる。
#[test]
fn the_origin_is_recorded_with_decoded_real_names() {
    const BASE: &str = "https://tenant.sharepoint.com/sites/Team/Shared%20Documents";
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let album = format!("{BASE}/Photo%20Album");
    let file = format!("{album}/%E8%B3%87%E6%96%99.txt");
    put_dir_named(&fs, BASE, &[("Photo Album", &album, true)]);
    put_dir_named(&fs, &album, &[("資料.txt", &file, false)]);
    // マークしたフォルダー自身の実名は `get_item` から採る（列挙ではなく引き直し）。Graph は
    // API の応答に復号済みの名前を載せるので、綴りからは導けないこの値がそこで取れる。
    fs.set_item_name(PathBuf::from(BASE), "Shared Documents");

    let marked = TransferSource::all_from(
        vec![PathBuf::from(BASE)],
        vec!["Shared Documents".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_descend(Some(Descend::Flatten { separator: SEP }));
    let info = run_job_undo(move_job(vec![marked], &fs_dyn));

    assert_eq!(
        origin_of_src(&info, &file),
        Some((
            vec!["Shared Documents".to_string(), "Photo Album".to_string()],
            "資料.txt".to_string()
        )),
        "階層も名前もデコード済みの実名（`%20` / `%E8%B3%87%E6%96%99` が混ざってはいけない）"
    );
}

/// 出所での居場所の頭は**マークしたフォルダーの実名**で、畳んだ名前ではない（#2033）。
///
/// 落ちる条件: `folded_prefix` を流用する——あちらは `dest_name`（一覧が所在を載せていると
/// `src_img` のような合成名）から組むので、戻し先が実在しないフォルダー名になる。
#[test]
fn the_origin_starts_at_the_marked_folders_real_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\img\\a\\x.png"),
        Some((
            vec!["img".to_string(), "a".to_string()],
            "x.png".to_string()
        )),
        "起点はマークしたフォルダーの親。フォルダー自身の実名がその 1 段目に残る"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\img\\a\\x.png"))
            .and_then(|p| p.dest_name.clone()),
        Some("img_a_x.png".to_string()),
        "前向き（Redo 用）は畳んだ名前——同じ枠に両向きが載る"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\img\\a\\x.png"))
            .map(|p| p.top_src.clone()),
        Some(PathBuf::from("C:\\proj\\img")),
        "タグ追従（#1319）が投入時の表と結び付けるための、投入したトップレベル項目の境界パス"
    );
}

/// **一覧が所在を載せている項目の出所は導けない**（#2033）。
///
/// 戻し先（`PendingTransfer::src_dir`）は「選択項目が並んでいた場所」なので、マークした
/// フォルダーがその直下に居ないと `[実名] + sub_dirs` は戻し先からの相対にならない。所在を
/// 載せる一覧（検索 / タグ集約）から降りた項目はそれに当たり、`dest_name` が埋まっていることで
/// 判別できる。
///
/// 落ちる条件: 一覧の起点を無視して積む——`C:\proj\src\img\a\x.png` を `C:\proj\img\a\` へ
/// 戻すことになり、**別の階層へ戻したうえで成功を名乗る**。「導けなかった」を既定の場所へ
/// 化けさせない（#1947）。
#[test]
fn an_item_from_a_listing_with_a_location_has_no_derivable_origin() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\src\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\src\\img\\a", &[("x.png", false)]);

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\proj\\src\\img", "src", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\src\\img\\a\\x.png"),
        None,
        "所在を載せた一覧から降りた項目に戻し先は導けない"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\src\\img\\a\\x.png"))
            .and_then(|p| p.dest_name.clone()),
        Some("src_img_a_x.png".to_string()),
        "前向きは導ける——導けないのは出所側だけ"
    );
}

/// フォルダーと並んでマークされた**素のファイル**も、自分の実名で出所を名乗る（#2033）。
///
/// `apply_placement` の `Flatten` 腕はディレクトリにしか降下の指示を載せないので、これが
/// 実運用の普通の構成。落ちる条件: 展開した子だけに配置を積む——素のファイルが実績に現れず、
/// 記録側が「1 件でも引けなければ非可逆」で**バッチ全体の Undo を落とす**。
#[test]
fn a_loose_file_beside_a_marked_folder_records_its_own_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("x.png", false)]);
    fs.set_read_data(PathBuf::from("C:\\proj\\top.txt"), b"x".to_vec());

    let info = run_job_undo(move_job(
        vec![
            marked_dir("C:\\proj\\img", "", &fs_dyn),
            marked_file("C:\\proj\\top.txt", "", &fs_dyn),
        ],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\top.txt"),
        Some((Vec::new(), "top.txt".to_string())),
        "降りなかった項目は戻し先の直下に居たまま"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\top.txt"))
            .and_then(|p| p.dest_name.clone()),
        None,
        "畳んでいないので前向きの改名も無い"
    );
}

/// 降下の指示が 1 つも無い転送は配置を積まない（#2033）。
///
/// 記録側は `PendingTransfer::descended` が立っているときしか読まないので、そこへ費用を
/// 払わない。落ちる条件: 常に積む——巨大な普通の転送で、誰も読まない map が項目数ぶん膨らむ。
#[test]
fn a_transfer_without_any_descent_records_no_placements() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\top.txt"), b"x".to_vec());

    let info = run_job_undo(move_job(
        vec![marked_file("C:\\proj\\top.txt", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert!(
        info.descended_placements.is_empty(),
        "従来の転送は 1 バイトも違わない道を通る"
    );
}

/// コピーも同じ配置を積む（#2033）。
///
/// copy の Undo は宛先をごみ箱送りするので戻し先は要らないが、**Redo は前向きの配置を要る**
/// ——投入時の配置は展開前のフォルダーを指していて展開後のファイルでは引けない。
/// 落ちる条件: 移動だけ直してコピーを忘れる（この機能で最もありがちな落とし方）。
#[test]
fn copy_records_the_same_placements_as_move() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    let info = run_job_undo(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\img\\a\\x.png"),
        Some((
            vec!["img".to_string(), "a".to_string()],
            "x.png".to_string()
        ))
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\img\\a\\x.png"))
            .and_then(|p| p.dest_name.clone()),
        Some("img_a_x.png".to_string())
    );
}

// ---- 空になった出所フォルダーの始末（#2029） ----

/// `fs` に記録された `RemoveEmptyDir` の呼び出し順（＝試した順）。
fn removed(fs: &MockFileSystem) -> Vec<PathBuf> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::RemoveEmptyDir(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

/// **本 Issue の中核。** 移動が運び終えたあと、降下で開いた出所フォルダーを深い順に消す。
///
/// 親を先に試すと、まだ子フォルダーが残っている（`remove_empty_dir` の原語は空でなければ
/// 必ず失敗する）ので必ず失敗する。
///
/// 落ちる条件: 始末をまったく呼ばない／浅い順（列挙順）のまま試す。
#[test]
fn move_removes_the_opened_source_folders_deepest_first() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("移動は成功するべき");

    assert_eq!(
        removed(&fs),
        vec![
            PathBuf::from("C:\\proj\\img\\a\\b"),
            PathBuf::from("C:\\proj\\img\\a"),
            PathBuf::from("C:\\proj\\img"),
        ],
        "深い順に後始末を試すこと"
    );
}

/// copy では出所が残るのが正しいので、開いた出所フォルダーの始末を一切呼ばない。
///
/// 落ちる条件: `CopyJob::execute` からも `remove_emptied_sources` を呼んでしまう。
#[test]
fn copy_leaves_the_opened_source_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    assert!(
        removed(&fs).is_empty(),
        "copy は出所フォルダーを消しに行かない: {:?}",
        removed(&fs)
    );
}

/// 空でないフォルダーで `remove_empty_dir` が `Err` を返しても、他のフォルダーの後始末は
/// 続ける（ジョブ自体も失敗にしない）。
///
/// 落ちる条件: 最初の `Err` で打ち切る（残りのフォルダーが試されない）／ジョブの結果が
/// `Err` になる（空でないための失敗は正しい振る舞いで、警告にもしない）。
#[test]
fn a_folder_that_refuses_removal_does_not_stop_the_rest() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);
    fs.set_nonempty_dir(PathBuf::from("C:\\proj\\img\\a"));

    let res = run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("空でないフォルダーが混ざっていても移動自体は成功するべき");

    assert_eq!(
        removed(&fs),
        vec![
            PathBuf::from("C:\\proj\\img\\a\\b"),
            PathBuf::from("C:\\proj\\img\\a"),
            PathBuf::from("C:\\proj\\img"),
        ],
        "拒まれたフォルダーの前後とも試すこと"
    );
}

/// 列挙に失敗したフォルダーは、開いたフォルダーの一覧に載らない＝後始末の対象にしない。
///
/// 列挙が返さなかった子が残っている可能性があるので、削除を試みると失うものが増える側に
/// 倒れる。
///
/// 落ちる条件: 列挙に失敗したフォルダーも後始末の対象にする。
#[test]
fn a_subtree_that_could_not_be_listed_is_not_removed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true), ("ok", true)]);
    // `img\a` は列挙に失敗させる（`put_dir` しない＝`list_directory` が `PathNotFound` を返す。
    // 既存テスト `a_subtree_that_cannot_be_listed_is_reported_and_its_siblings_still_move` と
    // 同じ仕込み方）。
    fs.set_error(PathBuf::from("C:\\proj\\img\\a"), "boom".to_string());
    put_dir(&fs, "C:\\proj\\img\\ok", &[("z.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("列挙できない枝があっても移動は成功するべき");

    let removed = removed(&fs);
    assert!(
        !removed.contains(&PathBuf::from("C:\\proj\\img\\a")),
        "列挙に失敗したフォルダーは後始末の対象にしない: {removed:?}"
    );
    assert!(removed.contains(&PathBuf::from("C:\\proj\\img\\ok")));
    assert!(removed.contains(&PathBuf::from("C:\\proj\\img")));
}

/// マークしたフォルダー自身（起点）が reparse point なら、配下のファイルは運ぶが後始末は
/// しない——`remove_dir` はジャンクションをリンク先が空でなくても消してしまう。
///
/// 落ちる条件: 起点の reparse point 判定を見ずに後始末の対象へ入れる。
#[test]
fn a_reparse_point_marked_folder_is_not_removed() {
    let fs = Arc::new(MockFileSystem::new(vec![]).item_attributes(REPARSE));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\link", &[("x.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\link", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("移動は成功するべき");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\link\\x.png")],
            PathBuf::from("D:\\out"),
        )],
        "配下のファイルは運ぶ"
    );
    assert!(
        removed(&fs).is_empty(),
        "起点が reparse point なら後始末しない: {:?}",
        removed(&fs)
    );
}

/// 利用者が中断した move は、開いた出所フォルダーの後始末をしない——クラウドへ余計な
/// 往復を足さない。
///
/// 落ちる条件: 中断結果でも後始末を呼んでしまう。
#[test]
fn a_cancelled_move_leaves_the_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);

    let (res, _) = run_job_watching(
        move_job(vec![marked_dir("C:\\proj\\img", "", &fs_dyn)], &fs_dyn),
        &|_| {},
        true,
    );

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "中断として返る: {res:?}"
    );
    assert!(
        removed(&fs).is_empty(),
        "中断した move は後始末をしない: {:?}",
        removed(&fs)
    );
}

// ---- 引き上げ（#1439）: 直下の子をそのまま 1 段上へ ----

/// **本 Issue の中核。** 引き上げは直下の子（ファイルもフォルダーも）をそのまま 1 件 1 項目
/// にして親へ運ぶ。配下全階層を降りる集中複写と違い、サブフォルダー `inner` はそれ自身が
/// 1 項目で、中の `c.txt` は展開されない。名前も畳まない（`dest_name` は全て `None`）。
///
/// 落ちる条件: `inner` の配下まで降りて `c.txt` を単独の項目にする／名前を畳む。
#[test]
fn lift_moves_the_direct_children_as_whole_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("inner", true)]);
    put_dir(&fs, "C:\\p\\sub\\inner", &[("c.txt", false)]);

    run_job(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn))
        .expect("移動は成功するべき");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\p\\sub\\a.txt"),
                PathBuf::from("C:\\p\\sub\\inner"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "直下の子がそのまま 1 件ずつ渡ること（inner の配下へは降りない）"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![None, None]],
        "引き上げは名前を畳まない"
    );
}

/// 引き上げた項目の出所での居場所は**器の実名**（#2030 / #2033 と同じ導出）。move の Undo が
/// これを戻し先として使う。
///
/// 落ちる条件: 配置を積まない／`dest_name` を付けてしまう。
#[test]
fn lift_records_the_container_as_the_origin() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    let info = run_job_undo(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));

    assert_eq!(
        origin_of_src(&info, "C:\\p\\sub\\a.txt"),
        Some((vec!["sub".to_string()], "a.txt".to_string()))
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\p\\sub\\a.txt"))
            .and_then(|p| p.dest_name.clone()),
        None,
        "引き上げは名前を畳まない"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\p\\sub\\a.txt"))
            .map(|p| p.top_src.clone()),
        Some(PathBuf::from("C:\\p\\sub")),
        "タグ追従（#1319）が投入時の表と結び付けるための、投入したトップレベル項目の境界パス"
    );
}

/// move が運び終えたあと、引き上げで開いた器（深さ 0 の [`OpenedSource`]）を消す（#2029）。
///
/// 落ちる条件: 器を後始末の対象にしない／子（フォルダーも含む）まで消しに行く。
#[test]
fn lift_removes_the_emptied_container_after_the_move() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    run_job(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn))
        .expect("移動は成功するべき");

    assert_eq!(
        removed(&fs),
        vec![PathBuf::from("C:\\p\\sub")],
        "器だけを 1 回消しに行くこと"
    );
}

/// 実績の `removed_sources` を `(path, top_src, sub_dirs)` の列で引く（#2784）。
fn removed_sources_of(
    info: &crate::application::job_manager::TransferUndoInfo,
) -> Vec<(PathBuf, PathBuf, Vec<String>)> {
    info.removed_sources
        .iter()
        .map(|r| (r.path.clone(), r.top_src.clone(), r.sub_dirs.clone()))
        .collect()
}

/// 実績の `removed_sources` の `top_name` の列（#2784）。
fn removed_top_names_of(info: &crate::application::job_manager::TransferUndoInfo) -> Vec<String> {
    info.removed_sources
        .iter()
        .map(|r| r.top_name.clone())
        .collect()
}

/// 階層を畳む move が実際に消した出所フォルダーを、トップレベル項目と起点からの実名列つきで
/// 実績へ載せる（読み手はタグ追従, #2784）。
///
/// 落ちる条件: 消したフォルダーが実績に載らない／`top_src`・`sub_dirs` が違う。
#[test]
fn flatten_move_reports_removed_source_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("S", true)]);
    put_dir(&fs, "C:\\p\\sub\\S", &[("b.txt", false)]);

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\p\\sub", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        removed_sources_of(&info),
        vec![
            (
                PathBuf::from("C:\\p\\sub\\S"),
                PathBuf::from("C:\\p\\sub"),
                vec!["S".to_string()],
            ),
            (
                PathBuf::from("C:\\p\\sub"),
                PathBuf::from("C:\\p\\sub"),
                Vec::new(),
            ),
        ],
        "深い順に、消したフォルダーだけが載ること"
    );
    assert_eq!(
        removed_top_names_of(&info),
        vec!["sub".to_string(), "sub".to_string()],
        "どの深さのフォルダーにも起点の実名が載ること（Undo の戻し先の階層を組む材料）"
    );
}

/// 消せなかった（空でない）フォルダーは実績に載らない。
///
/// 落ちる条件: 試しただけで消えていないフォルダーまで載せる。
#[test]
fn removed_sources_omits_folders_that_were_not_removed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("S", true)]);
    put_dir(&fs, "C:\\p\\sub\\S", &[("b.txt", false)]);
    fs.set_nonempty_dir(PathBuf::from("C:\\p\\sub\\S"));

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\p\\sub", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        removed(&fs),
        vec![PathBuf::from("C:\\p\\sub\\S"), PathBuf::from("C:\\p\\sub")],
        "両方とも試すこと（前提）"
    );
    assert_eq!(
        removed_sources_of(&info),
        vec![(
            PathBuf::from("C:\\p\\sub"),
            PathBuf::from("C:\\p\\sub"),
            Vec::new(),
        )],
        "拒まれた `S` は載らない"
    );
}

/// copy では出所を消さないので、消したフォルダーの実績は空。
///
/// 落ちる条件: copy でも `removed_sources` を埋める。
#[test]
fn flatten_copy_reports_no_removed_sources() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("S", true)]);
    put_dir(&fs, "C:\\p\\sub\\S", &[("b.txt", false)]);

    let info = run_job_undo(copy_job(
        vec![marked_dir("C:\\p\\sub", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert!(
        info.removed_sources.is_empty(),
        "copy は出所を消さない: {:?}",
        info.removed_sources
    );
}

/// 引き上げの move が消した器（起点）が実績に載る。`sub_dirs` は空。
///
/// 落ちる条件: 引き上げの経路で `OpenedSource` の `top_src` / `sub_dirs` を組み損ねる／
/// 器を実績に載せない。
#[test]
fn lift_reports_the_removed_container() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    let info = run_job_undo(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));

    assert_eq!(
        removed_sources_of(&info),
        vec![(
            PathBuf::from("C:\\p\\sub"),
            PathBuf::from("C:\\p\\sub"),
            Vec::new(),
        )],
        "器が載ること"
    );
    assert_eq!(
        removed_top_names_of(&info),
        vec!["sub".to_string()],
        "引き上げの経路でも起点の実名が載ること"
    );
}

/// copy では出所が残るのが正しいので、引き上げで開いた器の始末を一切呼ばない。
///
/// 落ちる条件: `CopyJob::execute` からも `remove_emptied_sources` を呼んでしまう。
#[test]
fn lift_copy_leaves_the_container() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    run_job(copy_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn))
        .expect("コピーは成功するべき");

    assert!(
        removed(&fs).is_empty(),
        "copy は器を消しに行かない: {:?}",
        removed(&fs)
    );
}

/// 器と同名（大小違いも含む、既定の [`NameEquivalence::IgnoreCase`]）の子は、引き上げた先
/// （親）で器自身と衝突するので運ばない——一覧に「スキップ」として残す。
///
/// 落ちる条件: 同名の子をそのまま運んでしまう（親で器自身と衝突する）／一覧に載せない。
#[test]
fn lift_skips_a_child_that_shares_the_containers_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("SUB", true), ("x.txt", false)]);

    let (res, unfinished) =
        run_job_unfinished(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));
    res.expect("移動は成功するべき");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![PathBuf::from("C:\\p\\sub\\x.txt")],
            PathBuf::from("D:\\out"),
        )],
        "器と同名の子は運ばれない"
    );
    let skipped = unfinished
        .iter()
        .find(|u| u.src == Path::new("C:\\p\\sub\\SUB"))
        .expect("同名の子が一覧に残っているべき");
    assert_eq!(skipped.kind, UnfinishedKind::Skipped);
    assert_eq!(
        skipped.top_src,
        PathBuf::from("C:\\p\\sub"),
        "投入時トップレベル（器）を指すこと"
    );
}

/// 一覧のスナップショットは古くなりうる。実体を引き直した結果**フォルダーでなければ**、
/// 自分自身を親（＝自分の所在）へ move しようとする自己転送にせず、運ばずに一覧へ残す。
///
/// 落ちる条件: そのまま通して自己転送を試みる（[`Descend::Flatten`] の「非ディレクトリは
/// 素通し」を流用してしまう）。
#[test]
fn lift_reports_a_stale_non_folder_instead_of_moving_it_onto_itself() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // ディレクトリとしてマークしない = get_item はファイルを返す。
    fs.set_read_data(PathBuf::from("C:\\p\\notdir"), b"x".to_vec());

    let (res, report) = run_job_report(move_job(
        vec![lifted_dir("C:\\p\\notdir", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("他に運ぶものが無くてもジョブは成功するべき");

    assert!(
        moved(&fs).is_empty(),
        "フォルダーでない項目を運んでしまっている: {:?}",
        moved(&fs)
    );
    assert_eq!(
        report,
        vec![(PathBuf::from("C:\\p\\notdir"), UnfinishedKind::Skipped)]
    );
}

/// 器そのものの列挙に失敗したら、何も運ばず、後始末（器の削除）も試さない。
///
/// 落ちる条件: 列挙失敗をジョブごと落とす／後始末を試みてしまう。
#[test]
fn lift_leaves_a_container_whose_listing_failed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // ディレクトリとして在ることは `get_item` から分かるが、列挙先を登録しないので
    // `list_directory` は `PathNotFound` で失敗する。
    fs.mark_as_dir(PathBuf::from("C:\\p\\sub"));

    let (res, report) = run_job_report(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));
    res.expect("列挙に失敗しても他に運ぶものが無ければジョブは成功するべき");

    assert!(moved(&fs).is_empty());
    assert!(
        removed(&fs).is_empty(),
        "列挙に失敗した器は後始末の対象にしない: {:?}",
        removed(&fs)
    );
    let (src, kind) = report
        .first()
        .expect("一覧が空（列挙失敗が消えている）")
        .clone();
    assert_eq!(src, PathBuf::from("C:\\p\\sub"));
    assert!(
        matches!(kind, UnfinishedKind::Failed { .. }),
        "列挙できなかった器は「運ぶつもりで運べなかった」: {kind:?}"
    );
}

// ---- 保持フィルターによる範囲指定（#2229） ----

/// **本 Issue の中核。** `descend` の指示は無い普通のコピーでも、マスクが付いていれば
/// フォルダーは必ず辿り、ファイルは一致したものだけへ絞って運ぶ。階層は維持する
/// （集中複写と違って名前は畳まない）。
///
/// 落ちる条件: マスクを無視して全部運ぶ／照合を外して一致しないファイルも運ぶ／階層を
/// 畳んでしまう（名前へ折り込む）。
#[test]
fn masked_folder_keeps_hierarchy_with_matching_files_only() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\a",
        &[("x.jpg", false), ("y.txt", false), ("sub", true)],
    );
    put_dir(&fs, "C:\\proj\\a\\sub", &[("z.jpg", false)]);

    run_job(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    let mut groups = copied(&fs);
    groups.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        groups,
        vec![
            (
                vec![PathBuf::from("C:\\proj\\a\\x.jpg")],
                PathBuf::from("D:\\out\\a"),
            ),
            (
                vec![PathBuf::from("C:\\proj\\a\\sub\\z.jpg")],
                PathBuf::from("D:\\out\\a\\sub"),
            ),
        ],
        "y.txt は運ばれず、階層はそのまま宛先へ再現される"
    );
}

/// 一致するファイルが 1 件も無いフォルダー（元から空、または一致ゼロの枝）は、宛先に
/// 空の器を作らせない（項目ゼロ）。エラーにもしない。
///
/// 落ちる条件: 一致ゼロの枝でも器を作る／展開が `Err` を返す。
#[test]
fn masked_folder_does_not_create_folders_without_matches() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("empty", true), ("other", true)]);
    put_dir(&fs, "C:\\proj\\a\\empty", &[]);
    put_dir(&fs, "C:\\proj\\a\\other", &[("w.txt", false)]);

    let res = run_job(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("一致ゼロでもジョブは成功するべき");

    assert!(
        copied(&fs).is_empty(),
        "1 件も一致しないので何も転送しない: {:?}",
        copied(&fs)
    );
}

/// move の後始末（#2029）は、**実際にファイルを運び出したフォルダーだけ**を消す。元から
/// 空だった枝や、一致ゼロで空のまま残った枝は消さない——利用者がマスクで意図的に除いた
/// 場所を、たまたま空だったからと後始末で消してはいけない。
///
/// 落ちる条件: マスクなしの降下集約と同じく無条件に消す（`empty` / `other` まで消える）。
#[test]
fn masked_move_removes_only_folders_it_emptied() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\a",
        &[("x.jpg", false), ("empty", true), ("other", true)],
    );
    put_dir(&fs, "C:\\proj\\a\\empty", &[]);
    put_dir(&fs, "C:\\proj\\a\\other", &[("w.txt", false)]);

    run_job(move_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("移動は成功するべき");

    assert_eq!(
        removed(&fs),
        vec![PathBuf::from("C:\\proj\\a")],
        "一致ファイルを運び出したフォルダーだけを消す（empty / other は残す）"
    );
}

/// マスクで絞った子の配置は、通常の降下と同じ規約で出所の実位置を積む（#2033）。Undo が
/// 戻す先はこの `origin`。
///
/// 落ちる条件: 配置を積まない／`origin` を導けないことにする（別名コピーでない通常の
/// マスク付き転送で Undo が丸ごと非可逆へ落ちる）。
#[test]
fn masked_placements_carry_origin_for_undo() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("sub", true)]);
    put_dir(&fs, "C:\\proj\\a\\sub", &[("z.jpg", false)]);

    let info = run_job_undo(move_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\a\\sub\\z.jpg"),
        Some((
            vec!["a".to_string(), "sub".to_string()],
            "z.jpg".to_string()
        )),
        "出所での居場所は実名の階層列"
    );
}

/// [`Descend::Flatten`]（集中複写 / 集中移動）にマスクを付けると、名前は畳んだままファイルを
/// 絞る。
///
/// 落ちる条件: マスクを無視して `y.txt` も畳んで運ぶ。
#[test]
fn flatten_with_mask_skips_non_matching() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("x.jpg", false), ("y.txt", false)]);

    run_job(copy_job(
        vec![masked_flatten_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\a\\x.jpg")],
            PathBuf::from("D:\\out"),
        )],
        "y.txt は畳まれず運ばれもしない"
    );
    assert_eq!(dest_names(&fs), vec![vec![Some("a_x.jpg".to_string())]]);
}

/// マスクがファイルそのものに付いていても絞らない——利用者が明示的に選んだ項目は、名前が
/// マスクに一致しなくてもそのまま運ぶ。
///
/// 落ちる条件: トップレベルのファイルにも照合をかけて落としてしまう。
#[test]
fn mask_on_a_top_level_file_passes_it_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\note.txt"), b"x".to_vec());

    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\note.txt")],
        vec!["note.txt".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_subtree(Some(SubtreeFilter::Include("*.jpg".to_string())));

    run_job(copy_job(vec![item], &fs_dyn)).expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\note.txt")],
            PathBuf::from("D:\\out"),
        )],
        "マスクに一致しない名前でも、選んだファイルそのものは運ぶ"
    );
}

/// [`Descend::Lift`]（引き上げ）はマスクを無視する（#2229 M1）。直下の子は一致に関わらず
/// 全部運ぶ。
///
/// 落ちる条件: 引き上げでも一致しない子を落としてしまう。
#[test]
fn lift_ignores_mask() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("b.jpg", false)]);

    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\p\\sub")],
        vec!["sub".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_descend(Some(Descend::Lift))
    .with_subtree(Some(SubtreeFilter::Include("*.jpg".to_string())));

    run_job(move_job(vec![item], &fs_dyn)).expect("移動は成功するべき");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\p\\sub\\a.txt"),
                PathBuf::from("C:\\p\\sub\\b.jpg"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "マスクに関わらず直下の子を全部運ぶ"
    );
}

/// 別名コピー / 移動（トップの `dest_name` が別名）でも、マスクで絞った配下の宛先階層は
/// **その別名**を土台にする——出所の実名 `a` ではなく、利用者が名指しした `b` の下に置く。
///
/// 落ちる条件: 宛先階層の頭に出所の実名を使ってしまう（利用者が指定した別名が反映されない）。
#[test]
fn masked_rel_dir_follows_the_renamed_top() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("x.jpg", false)]);

    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\a")],
        vec!["a".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_new_name("b")
    .expect("`b` は生成可能な名前")
    .with_subtree(Some(SubtreeFilter::Include("*.jpg".to_string())));

    run_job(copy_job(vec![item], &fs_dyn)).expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\a\\x.jpg")],
            PathBuf::from("D:\\out\\b"),
        )],
        "宛先の階層は別名 `b` の下に切られる"
    );
}

/// マスク付き最上位フォルダー**自身**の列挙が失敗したら、一覧の行は接頭辞を持たない
/// （起点そのものが降りられなかったので、まだ何のサブフォルダーも切っていない）。
///
/// 再試行（`retry_sources`）はこの行を `owner.rel_dir + item.rel_dir` にマスクを付けて
/// 再投入し、`expand_masked` が改めて `[base]` を積む。ここで `[base]` を持たせると、
/// 再試行のたびに宛先階層へ器の名前が二重に積まれる。
///
/// 落ちる条件: 起点自身の列挙失敗でも `rel_dir` に `[base]` を積んでしまう。
#[test]
fn masked_root_listing_failure_is_recorded_without_a_prefix() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.mark_as_dir(PathBuf::from("C:\\proj\\a"));
    // 列挙だけを失敗させる（`get_item` は `mark_as_dir` で成功する）。
    fs.set_error(PathBuf::from("C:\\proj\\a"), "boom".to_string());

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("他に運ぶものが無くてもジョブは成功するべき");

    let item = unfinished
        .first()
        .expect("一覧が空（列挙失敗が消えている）");
    assert_eq!(item.src, PathBuf::from("C:\\proj\\a"));
    assert!(
        matches!(item.kind, UnfinishedKind::Failed { .. }),
        "列挙できなかった起点は「運ぶつもりで運べなかった」: {:?}",
        item.kind
    );
    assert_eq!(
        item.rel_dir,
        Vec::<String>::new(),
        "起点自身の列挙失敗は接頭辞を持たない（再試行が二重に積むのを防ぐ）"
    );
}

/// マスク付き最上位フォルダーの配下の**サブフォルダー**の列挙が失敗したら、一覧の行は
/// 「器の名前まで」を接頭辞に持つ（[`a_skipped_row_carries_the_folded_prefix_of_its_branch`]
/// と同じ規約）。
///
/// 落ちる条件: サブフォルダーの列挙失敗でも接頭辞を持たない（起点自身と同じ扱いにしてしまう）。
#[test]
fn masked_sub_listing_failure_is_recorded_under_the_top() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("sub", true)]);
    // `sub` はディレクトリとして列挙結果に現れるが、その中身は登録しない
    // （＝`list_directory` が `PathNotFound` で失敗する）。

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("他に運ぶものが無くてもジョブは成功するべき");

    let item = unfinished
        .first()
        .expect("一覧が空（列挙失敗が消えている）");
    assert_eq!(item.src, PathBuf::from("C:\\proj\\a\\sub"));
    assert!(
        matches!(item.kind, UnfinishedKind::Failed { .. }),
        "列挙できなかったサブフォルダーは「運ぶつもりで運べなかった」: {:?}",
        item.kind
    );
    assert_eq!(
        item.rel_dir,
        vec!["a".to_string()],
        "サブフォルダーの列挙失敗は器の名前を接頭辞に持つ"
    );
}

// ---- 条件付き削除の走査（#2240） ----

/// `collect_masked_files` を直接呼ぶ（進捗は捨て、キャンセル無し）。
fn collect_masked(
    items: Vec<TransferSource>,
) -> (Result<Vec<TransferSource>, AppError>, Vec<UnfinishedItem>) {
    let cancel = AtomicBool::new(false);
    let mut unfinished = Vec::new();
    let res = super::super::flatten_descend::collect_masked_files(
        &items,
        &|_| {},
        &cancel,
        &mut unfinished,
        &crate::infrastructure::item_metadata::MetadataResolver,
    );
    (res, unfinished)
}

/// マスク付きフォルダーは一致ファイルへ展開され、フォルダー自身と不一致ファイルは結果に
/// 残らない。マスクの無い直接選択のファイルはそのまま通る。
///
/// 落ちる条件: 不一致ファイルかフォルダー自身が結果へ混ざる。
#[test]
fn collect_masked_files_returns_only_matching_files_and_no_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\top",
        &[
            ("a.log", false),
            ("b.txt", false),
            ("sub", true),
            ("empty", true),
        ],
    );
    put_dir(
        &fs,
        "C:\\proj\\top\\sub",
        &[("c.log", false), ("d.txt", false)],
    );
    put_dir(&fs, "C:\\proj\\top\\empty", &[]);
    fs.set_read_data(PathBuf::from("C:\\proj\\direct.log"), b"x".to_vec());

    let direct = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\direct.log")],
        vec!["direct.log".to_string()],
        &fs_dyn,
    )
    .remove(0);

    let (res, unfinished) =
        collect_masked(vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn), direct]);
    let files = res.expect("走査は成功するべき");
    assert!(
        unfinished.is_empty(),
        "列挙は全て成功するはず: {unfinished:?}"
    );

    let mut names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "a.log".to_string(),
            "c.log".to_string(),
            "direct.log".to_string()
        ],
        "一致したファイルと直接選択のファイルだけが残ること（フォルダー・不一致は含まない）"
    );

    let c_log = files
        .iter()
        .find(|f| f.name == "c.log")
        .expect("sub 配下の一致ファイルが結果に無い");
    assert_eq!(
        c_log.rel_dir,
        vec!["top".to_string(), "sub".to_string()],
        "rel_dir は item.rel_dir + [base] + sub_dirs"
    );
}

/// 配下の列挙に失敗したフォルダーは `unfinished` に載り、他の一致ファイルは返る。
///
/// 落ちる条件: 列挙失敗を握り潰す／失敗で走査全体を諦める。
#[test]
fn collect_masked_files_counts_unreadable_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\top", &[("a.log", false), ("broken", true)]);
    // `broken` はディレクトリとして列挙結果に現れるが、その中身は登録しない
    // （＝`list_directory` が `PathNotFound` で失敗する）。

    let (res, unfinished) = collect_masked(vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn)]);
    let files = res.expect("走査は成功するべき（列挙失敗は握り潰さず記録する）");

    assert_eq!(
        files.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
        vec!["a.log".to_string()],
        "読めた一致ファイルは返る"
    );
    assert_eq!(
        unfinished.len(),
        1,
        "列挙できなかったフォルダーが記録される: {unfinished:?}"
    );
    assert_eq!(unfinished[0].src, PathBuf::from("C:\\proj\\top\\broken"));
}

/// 起点（選んだフォルダー）がジャンクション / シンボリックリンクなら、削除の走査は降りずに
/// `unfinished` へ Skipped で載せる——転送は起点のリンクへ 1 回だけ降りるが、削除でそれを
/// するとリンク先の実ファイルがごみ箱へ行く（通常の削除はリンク自体しか消さない）。
///
/// 落ちる条件: 起点の reparse point 判定を見ずに展開する。
#[test]
fn collect_masked_files_does_not_descend_into_a_reparse_origin() {
    let fs = Arc::new(MockFileSystem::new(vec![]).item_attributes(REPARSE));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\link", &[("x.log", false)]);

    let (res, unfinished) = collect_masked(vec![masked_dir("C:\\proj\\link", "*.log", &fs_dyn)]);
    let files = res.expect("走査は成功するべき");

    assert!(
        files.is_empty(),
        "リンク先のファイルを対象にしない: {files:?}"
    );
    assert_eq!(unfinished.len(), 1, "{unfinished:?}");
    assert_eq!(unfinished[0].src, PathBuf::from("C:\\proj\\link"));
    assert!(matches!(unfinished[0].kind, UnfinishedKind::Skipped));
}

/// `FilteredDeleteScanJob::execute` を最小の `JobContext` で回す。
fn run_filtered_delete_scan(job: &FilteredDeleteScanJob, cancelled: bool) -> Result<(), AppError> {
    let cancel = AtomicBool::new(cancelled);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// キャンセル済みトークンで走らせると `Err(OperationCancelled)` を返し、`collected` は
/// 既定値のまま書かれない。
///
/// 落ちる条件: キャンセルでも `collected` へ部分結果を書いてしまう
/// （確認ダイアログが未走査の枝を見落としたまま件数を見せることになる）。
#[test]
fn filtered_delete_scan_job_writes_nothing_when_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\top", &[("a.log", false)]);

    let collected = Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default()));
    let job = FilteredDeleteScanJob {
        items: vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn)],
        collected: collected.clone(),
    };

    let res = run_filtered_delete_scan(&job, true);
    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "中断として返る: {res:?}"
    );
    let scan = collected.lock().unwrap();
    assert!(
        scan.files.is_empty(),
        "キャンセル時は結果を書かない: {:?}",
        scan.files
    );
    assert_eq!(scan.unfinished_count, 0);
}

/// 成功時は `collected` にファイル列と `unfinished_count` が書かれる。
///
/// 落ちる条件: 成功しても `collected` を更新しない／件数が食い違う。
#[test]
fn filtered_delete_scan_job_records_files_and_unfinished_count() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\top", &[("a.log", false), ("broken", true)]);

    let collected = Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default()));
    let job = FilteredDeleteScanJob {
        items: vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn)],
        collected: collected.clone(),
    };

    run_filtered_delete_scan(&job, false).expect("走査は成功するべき");

    let scan = collected.lock().unwrap();
    assert_eq!(
        scan.files
            .iter()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>(),
        vec!["a.log".to_string()],
        "一致ファイルが書き込まれる"
    );
    assert_eq!(
        scan.unfinished_count, 1,
        "列挙できなかったフォルダーの件数が書き込まれる"
    );
}

// ---- 除外パターン（#1406） ----

/// 除外パターン付きのフォルダー 1 件（`descend` は付けない。普通のコピー / 移動の形）。
fn excluded_dir(path: &str, patterns: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    let patterns = crate::domain::exclude_patterns::ExcludePatterns::parse(patterns)
        .expect("読めるパターン")
        .expect("空でないパターン");
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_subtree(Some(SubtreeFilter::Exclude(patterns)))
}

/// 宛先に作ったフォルダー（`(親, 名前)`）。
fn created_dirs(fs: &MockFileSystem) -> Vec<(PathBuf, String)> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(parent, name) => Some((parent.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

/// 運んだ出所パスを平らに並べる（呼び出しの区切りは見ない）。
fn copied_srcs(fs: &MockFileSystem) -> Vec<PathBuf> {
    let mut srcs: Vec<PathBuf> = copied(fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    srcs
}

/// 典型形: `src/{a.txt, b.tmp, empty/, node_modules/x.js, sub/c.tmp, keep/d.txt}`。
fn put_typical_tree(fs: &MockFileSystem) {
    put_dir(
        fs,
        "C:\\p\\src",
        &[
            ("a.txt", false),
            ("b.tmp", false),
            ("empty", true),
            ("node_modules", true),
            ("sub", true),
            ("keep", true),
        ],
    );
    put_dir(fs, "C:\\p\\src\\empty", &[]);
    put_dir(fs, "C:\\p\\src\\node_modules", &[("x.js", false)]);
    put_dir(fs, "C:\\p\\src\\sub", &[("c.tmp", false)]);
    put_dir(fs, "C:\\p\\src\\keep", &[("d.txt", false)]);
}

/// 除外に当たるフォルダーへは降りない（列挙すらしない）。
///
/// 落ちる条件: 除外フォルダーも辿ってから中身を捨てる形（`node_modules` の巨大な木を
/// 丸ごと列挙する）。
#[test]
fn excluded_dir_is_not_descended() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("ジョブは成功するべき");

    assert!(
        !listed(&fs).contains(&PathBuf::from("C:\\p\\src\\node_modules")),
        "除外フォルダーを列挙した: {:?}",
        listed(&fs)
    );
    let srcs = copied_srcs(&fs);
    for gone in [
        "C:\\p\\src\\b.tmp",
        "C:\\p\\src\\node_modules",
        "C:\\p\\src\\sub\\c.tmp",
    ] {
        assert!(
            !srcs.contains(&PathBuf::from(gone)),
            "{gone} は除外されるべき: {srcs:?}"
        );
    }
}

/// 除外に当たるものを含まない枝はフォルダーのまま 1 項目で運ぶ（空のフォルダーも残る）。
///
/// 落ちる条件: 全部ファイルへ分解する（`keep` が `keep\d.txt` に、空の `empty` が消える）。
#[test]
fn untainted_subtree_stays_one_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("ジョブは成功するべき");

    assert_eq!(
        copied_srcs(&fs),
        vec![
            PathBuf::from("C:\\p\\src\\a.txt"),
            PathBuf::from("C:\\p\\src\\empty"),
            PathBuf::from("C:\\p\\src\\keep"),
        ],
        "汚れていない枝はフォルダー 1 項目、汚れた `sub` は除外物しか持たない"
    );
    // 起点の直下の項目は宛先 `D:\out\src` へ（階層を保つ）。
    for (_, dest) in copied(&fs) {
        assert_eq!(dest, PathBuf::from("D:\\out\\src"));
    }
}

/// 中身が全部除外されたフォルダーも、宛先には空で作る（「除外分だけ欠けた複製」）。
///
/// 落ちる条件: 運ぶ項目の無いフォルダーは器ごと消える（`ensure_dirs` を作らない）。
#[test]
fn emptied_dir_is_ensured() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("ジョブは成功するべき");

    let created = created_dirs(&fs);
    assert!(
        created.contains(&(PathBuf::from("D:\\out\\src"), "sub".to_string())),
        "中身が全部除外された `sub` を宛先に作るべき: {created:?}"
    );
    assert!(
        !created.iter().any(|(_, name)| name == "node_modules"),
        "除外したフォルダーは作らない: {created:?}"
    );
}

/// 除外が 1 件も当たらなければ、起点は絞り込みなしのフォルダー 1 項目のまま（従来の転送と同じ形）。
///
/// 落ちる条件: 当たらなくても分解する／絞り込みを付けたまま流して二度展開する。
#[test]
fn nothing_excluded_keeps_the_folder_whole() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\src", &[("a.txt", false), ("keep", true)]);
    put_dir(&fs, "C:\\p\\src\\keep", &[("d.txt", false)]);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("ジョブは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(vec![PathBuf::from("C:\\p\\src")], PathBuf::from("D:\\out"))]
    );
    assert!(created_dirs(&fs).is_empty(), "器を別に作らない");
}

/// 移動は除外物を出所に残し、後始末（#2029）で出所フォルダーを消しに行かない。
///
/// 落ちる条件: 降りたフォルダーを `opened` へ積む（除外物ごと消す試みが走る）。
#[test]
fn excluded_move_pushes_no_opened() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(move_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("ジョブは成功するべき");

    let mut srcs: Vec<PathBuf> = moved(&fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    assert_eq!(
        srcs,
        vec![
            PathBuf::from("C:\\p\\src\\a.txt"),
            PathBuf::from("C:\\p\\src\\empty"),
            PathBuf::from("C:\\p\\src\\keep"),
        ]
    );
    assert!(
        removed(&fs).is_empty(),
        "後始末を呼ばない: {:?}",
        removed(&fs)
    );
}

/// 運んだ項目（ファイルもフォルダーのままの枝も）には出所での居場所が積まれる（Undo 用）。
///
/// 落ちる条件: フォルダーのまま運んだ枝の配置が欠ける（移動の Undo が非可逆へ倒れる）。
#[test]
fn excluded_placements_cover_dir_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);
    put_dir(&fs, "C:\\p\\src\\sub", &[("c.tmp", false), ("inner", true)]);
    put_dir(&fs, "C:\\p\\src\\sub\\inner", &[("e.txt", false)]);

    let info = run_job_undo(move_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\p\\src\\keep"),
        Some((vec!["src".to_string()], "keep".to_string()))
    );
    assert_eq!(
        origin_of_src(&info, "C:\\p\\src\\sub\\inner"),
        Some((
            vec!["src".to_string(), "sub".to_string()],
            "inner".to_string()
        ))
    );
}

/// 列挙に失敗した枝は運ばず一覧へ載せる（中を読めないので除外を保証できない）。
///
/// 落ちる条件: 読めなかった枝をフォルダーのまま運ぶ（除外物を素通しで運びうる）。
#[test]
fn excluded_listing_failure_is_reported_not_carried() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // `locked` は一覧に現れるが中身を登録しない（＝`list_directory` が失敗する）。
    put_dir(&fs, "C:\\p\\src", &[("a.txt", false), ("locked", true)]);

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("ジョブは成功するべき");

    assert_eq!(copied_srcs(&fs), vec![PathBuf::from("C:\\p\\src\\a.txt")]);
    let row = unfinished
        .iter()
        .find(|u| u.src == Path::new("C:\\p\\src\\locked"))
        .expect("読めなかった枝は一覧に載る");
    assert_eq!(row.rel_dir, vec!["src".to_string()]);
}

// ---- 中身を透過的に読める reparse tag（重複除去など。#2402） ----

/// `dir` の直下にファイルだけを `(名前, reparse tag)` で仕込む。属性は `REPARSE | ARCHIVE`
/// （tag は合成なので、運ばれることはモックで確かめる——実 FS で読むと 1920 で失敗する）。
fn put_dir_tagged_files(mock: &MockFileSystem, dir: &str, files: &[(&str, u32)]) {
    let dir = PathBuf::from(dir);
    mock.mark_as_dir(dir.clone());
    let items = files
        .iter()
        .map(|(name, tag)| {
            let path = dir.join(name);
            mock.set_read_data(path.clone(), b"x".to_vec());
            FileItem::new(
                (*name).to_string(),
                path,
                FileType::File,
                1,
                None,
                REPARSE | 0x20,
            )
            .with_reparse_tag(*tag)
        })
        .collect();
    mock.set_directory_listing(dir, items);
}

const DEDUP_TAG: u32 = 0x8000_0013;
const AF_UNIX_TAG: u32 = 0x8000_0023;

/// 降下集約（集中複写）の展開は、重複除去の子を運ぶ項目に入れ、未完了に載せない。読めない
/// tag（AF_UNIX）の子は今までどおり Skipped として載せる。
///
/// 落ちる条件: 降下集約の子の判定を `is_reparse_point()` に戻す。
#[test]
fn the_flatten_descent_carries_a_dedup_child() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir_tagged_files(
        &fs,
        "C:\\proj\\img",
        &[("dedup.bin", DEDUP_TAG), ("sock", AF_UNIX_TAG)],
    );

    let (res, report) = run_job_report(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("コピーは成功するべき");

    let mut srcs: Vec<PathBuf> = copied(&fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    assert_eq!(srcs, vec![PathBuf::from("C:\\proj\\img\\dedup.bin")]);
    assert_eq!(
        report,
        vec![(
            PathBuf::from("C:\\proj\\img\\sock"),
            UnfinishedKind::Skipped
        )],
        "未完了に載るのは読めない tag の子だけ"
    );
}

/// 保持フィルターの展開も、重複除去の子を運ぶ項目に入れ、未完了に載せない。
///
/// 落ちる条件: 保持フィルター展開の子の判定を `is_reparse_point()` に戻す。
#[test]
fn the_masked_expansion_carries_a_dedup_child() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir_tagged_files(
        &fs,
        "C:\\proj\\a",
        &[("dedup.bin", DEDUP_TAG), ("sock.bin", AF_UNIX_TAG)],
    );

    let (res, report) = run_job_report(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.bin", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("コピーは成功するべき");

    let mut srcs: Vec<PathBuf> = copied(&fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    assert_eq!(srcs, vec![PathBuf::from("C:\\proj\\a\\dedup.bin")]);
    assert_eq!(
        report,
        vec![(
            PathBuf::from("C:\\proj\\a\\sock.bin"),
            UnfinishedKind::Skipped
        )],
        "未完了に載るのは読めない tag の子だけ"
    );
}

// ---- マスクのメタデータ条件（#2577） ----

/// パス → 幅の表を引くリゾルバ（表に無いパスは値なし）。
struct WidthResolver(Vec<(PathBuf, u32)>);

impl crate::application::roles_updater::RoleResolver for WidthResolver {
    fn resolve(
        &self,
        item: &crate::application::roles_updater::RoleItem,
        _kind: crate::application::roles_updater::RoleKind,
    ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
        let meta = self.0.iter().find(|(p, _)| *p == item.path).map(|(_, w)| {
            Arc::new(crate::domain::item_metadata::ItemMetadata {
                width: Some(*w),
                ..Default::default()
            })
        });
        Ok(crate::application::roles_updater::RoleValue::Metadata(meta))
    }
}

fn widths(table: &[(&str, u32)]) -> WidthResolver {
    WidthResolver(table.iter().map(|(p, w)| (PathBuf::from(p), *w)).collect())
}

/// `expand_descended` を偽のリゾルバで直接呼ぶ（進捗は捨て、キャンセル無し）。展開後の項目の出所パス
/// （ソート済み）と `unfinished` を返す。
fn expand_with(
    items: Vec<TransferSource>,
    resolver: &dyn crate::application::roles_updater::RoleResolver,
) -> (Vec<PathBuf>, Vec<UnfinishedItem>) {
    let cancel = AtomicBool::new(false);
    let mut unfinished = crate::application::job_manager::UnfinishedRows::new();
    let expansion = super::super::flatten_descend::expand_descended(
        &items,
        &|_| {},
        &cancel,
        &mut unfinished,
        resolver,
    )
    .expect("展開は成功するべき");
    let mut paths: Vec<PathBuf> = expansion.items.iter().map(|i| i.path.clone()).collect();
    paths.sort();
    (paths, unfinished.into_parts().0)
}

/// メタデータ条件のマスク付きフォルダーは、値を読んで一致したファイルだけに展開される。
///
/// 落ちる条件: メタデータ条件を落とす（全 jpg を運ぶ）、または値なしを一致扱いにする。
#[test]
fn masked_expansion_evaluates_metadata() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\pics",
        &[
            ("big.jpg", false),
            ("small.jpg", false),
            ("none.jpg", false),
            ("note.txt", false),
        ],
    );
    let resolver = widths(&[
        ("C:\\proj\\pics\\big.jpg", 4000),
        ("C:\\proj\\pics\\small.jpg", 800),
        ("C:\\proj\\pics\\note.txt", 4000),
    ]);

    let (paths, unfinished) = expand_with(
        vec![masked_dir("C:\\proj\\pics", "*.jpg width:>1000", &fs_dyn)],
        &resolver,
    );

    assert_eq!(paths, vec![PathBuf::from("C:\\proj\\pics\\big.jpg")]);
    assert!(
        unfinished.is_empty(),
        "不一致は黙って飛ばす: {unfinished:?}"
    );
}

/// 集中複写 / 集中移動（`Descend::Flatten`）＋マスクの経路でも同じ判定をする。
///
/// 落ちる条件: Flatten 腕のマスクだけメタデータ条件を落とす。
#[test]
fn masked_flatten_evaluates_metadata() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\pics",
        &[("big.jpg", false), ("small.jpg", false), ("sub", true)],
    );
    put_dir(&fs, "C:\\proj\\pics\\sub", &[("deep.jpg", false)]);
    let resolver = widths(&[
        ("C:\\proj\\pics\\big.jpg", 4000),
        ("C:\\proj\\pics\\small.jpg", 800),
        ("C:\\proj\\pics\\sub\\deep.jpg", 2000),
    ]);

    let (paths, unfinished) = expand_with(
        vec![masked_flatten_dir(
            "C:\\proj\\pics",
            "*.jpg width:>1000",
            &fs_dyn,
        )],
        &resolver,
    );

    assert_eq!(
        paths,
        vec![
            PathBuf::from("C:\\proj\\pics\\big.jpg"),
            PathBuf::from("C:\\proj\\pics\\sub\\deep.jpg"),
        ]
    );
    assert!(unfinished.is_empty(), "{unfinished:?}");
}

/// マスク付きの**ファイル**項目（条件付き操作がジョブへ委ねた形）は、メタデータ条件を
/// 評価する。不一致なら展開結果から消え、`unfinished` にも載らない。一致なら残る。
///
/// 落ちる条件: ファイル項目を無条件に通す（不一致が残る）、または一致を落とす。
#[test]
fn a_top_level_file_with_a_metadata_mask_is_evaluated() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\big.jpg"), b"x".to_vec());
    fs.set_read_data(PathBuf::from("C:\\proj\\small.jpg"), b"x".to_vec());
    let resolver = widths(&[("C:\\proj\\big.jpg", 4000), ("C:\\proj\\small.jpg", 800)]);
    let masked_file = |path: &str| {
        TransferSource::all_from(vec![PathBuf::from(path)], vec![leaf(path)], &fs_dyn)
            .remove(0)
            .with_subtree(Some(SubtreeFilter::Include(
                "*.jpg width:>1000".to_string(),
            )))
    };

    let (paths, unfinished) = expand_with(
        vec![
            masked_file("C:\\proj\\big.jpg"),
            masked_file("C:\\proj\\small.jpg"),
        ],
        &resolver,
    );

    assert_eq!(paths, vec![PathBuf::from("C:\\proj\\big.jpg")]);
    assert!(unfinished.is_empty(), "黙って運ばない: {unfinished:?}");
}

/// 読むたびに呼び出しを数え、最初の 1 回で中断を立てるリゾルバ。
struct CancellingResolver<'a> {
    cancel: &'a AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
}

impl crate::application::roles_updater::RoleResolver for CancellingResolver<'_> {
    fn resolve(
        &self,
        _item: &crate::application::roles_updater::RoleItem,
        _kind: crate::application::roles_updater::RoleKind,
    ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(crate::application::roles_updater::RoleValue::Metadata(None))
    }
}

/// 直接選んだファイルのメタデータ読み取り（#2577）の合間にも中断を見る。1 件目の読み取り中に
/// 中断されたら、2 件目を読まずに `OperationCancelled` で抜ける。
///
/// 落ちる条件: 項目ループで中断を見ない（選んだ全ファイルを読み終えるまで止まらない）。
#[test]
fn reading_top_level_files_stops_at_cancellation() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\a.jpg"), b"x".to_vec());
    fs.set_read_data(PathBuf::from("C:\\proj\\b.jpg"), b"x".to_vec());
    let masked_file = |path: &str| {
        TransferSource::all_from(vec![PathBuf::from(path)], vec![leaf(path)], &fs_dyn)
            .remove(0)
            .with_subtree(Some(SubtreeFilter::Include(
                "*.jpg width:>1000".to_string(),
            )))
    };
    let cancel = AtomicBool::new(false);
    let resolver = CancellingResolver {
        cancel: &cancel,
        calls: Default::default(),
    };
    let mut unfinished = crate::application::job_manager::UnfinishedRows::new();

    let res = super::super::flatten_descend::expand_descended(
        &[
            masked_file("C:\\proj\\a.jpg"),
            masked_file("C:\\proj\\b.jpg"),
        ],
        &|_| {},
        &cancel,
        &mut unfinished,
        &resolver,
    );

    assert!(matches!(res, Err(AppError::OperationCancelled)));
    assert_eq!(
        resolver.calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "中断後に 2 件目を読まない"
    );
}

/// ジョブを実行し、ジョブが書いた報告をそのまま返す（`run_job_watching` は `unfinished` しか返さない）。
fn run_job_full(
    job: &dyn FileJob,
) -> (
    Result<(), AppError>,
    Option<crate::application::job_manager::TransferReport>,
) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let report = ctx.transfer_report.borrow_mut().take();
    (res, report)
}

/// 包含マスク付きの転送が 1 件も運ばずに終わったら、報告に `nothing_matched` が立つ（#2577）。
/// 一致があれば立たない。copy と move の両方で見る。
///
/// 落ちる条件: 0 件を報告しない（承認した転送が黙って何もせず終わる）、または一致があるのに立てる。
#[test]
fn a_masked_transfer_that_matches_nothing_reports_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("w.txt", false)]);
    put_dir(&fs, "C:\\proj\\b", &[("x.jpg", false)]);

    for is_move in [false, true] {
        let job = |items: Vec<TransferSource>| -> Box<dyn FileJob> {
            if is_move {
                Box::new(move_job(items, &fs_dyn))
            } else {
                Box::new(copy_job(items, &fs_dyn))
            }
        };
        let (res, report) =
            run_job_full(job(vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)]).as_ref());
        res.expect("一致ゼロでもジョブは成功するべき");
        let report = report.expect("報告は常に書かれる");
        assert!(report.nothing_matched, "is_move={is_move}");
        assert!(report.has_anything(), "UI まで届く");

        let (_, report) =
            run_job_full(job(vec![masked_dir("C:\\proj\\b", "*.jpg", &fs_dyn)]).as_ref());
        assert!(!report.unwrap().nothing_matched, "is_move={is_move}");
    }
}

/// 展開が長引いたときだけ「収集中」（`ByteProgressScope::Collecting`）の進捗が届く（#2577）。
/// 一瞬で終わる展開では送らない（上書き確認より前に進捗ダイアログを割り込ませない）。
///
/// 落ちる条件: 長引いても送らない（処理件数 0 のままダイアログが出ず、キャンセルできない）、
/// または速い展開でも送る。
#[test]
fn a_slow_expansion_reports_collecting_progress() {
    struct SlowResolver;
    impl crate::application::roles_updater::RoleResolver for SlowResolver {
        fn resolve(
            &self,
            _item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            std::thread::sleep(std::time::Duration::from_millis(300));
            Ok(crate::application::roles_updater::RoleValue::Metadata(None))
        }
    }
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\pics",
        &[("a.jpg", false), ("b.jpg", false), ("c.jpg", false)],
    );
    let collect = |resolver: &dyn crate::application::roles_updater::RoleResolver| {
        let seen = std::sync::Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let mut unfinished = crate::application::job_manager::UnfinishedRows::new();
        super::super::flatten_descend::expand_descended(
            &[masked_dir("C:\\proj\\pics", "*.jpg width:>1000", &fs_dyn)],
            &|info: ProgressInfo| seen.lock().unwrap().push(info),
            &cancel,
            &mut unfinished,
            resolver,
        )
        .expect("展開は成功するべき");
        seen.into_inner()
            .unwrap()
            .into_iter()
            .filter(|i| i.byte_scope == crate::domain::file_system::ByteProgressScope::Collecting)
            .count()
    };

    // 3 件 × 300ms：2 件目を調べる時点で 0.5 秒を過ぎている。一致は 0 件のまま（値なし）なので、
    // 一致件数ではなく時間で知らせていることも同時に見ている。速い展開で送らないことは
    // 壁時計に頼らない `the_collect_ticker_waits_and_throttles` が見る。
    assert!(
        collect(&SlowResolver) >= 1,
        "長引いた展開は収集中を知らせる"
    );
}

/// 「収集中」の間引き（#2577）。開始から 0.5 秒未満は送らず、送った後は 250ms 空くまで送らない。
/// 知らせ始めた後は既存の収集中の通知も Collecting で載せる（速度の行がちらつかない）。
///
/// 落ちる条件: 速い展開でも送る（上書き確認より先にダイアログが割り込む）、間引かずに毎件送る、
/// または知らせ始めた後も既存の通知を Item のまま送る。
#[test]
fn the_collect_ticker_waits_and_throttles() {
    use crate::domain::file_system::ByteProgressScope;
    let seen = std::sync::Mutex::new(Vec::new());
    let progress = |info: ProgressInfo| seen.lock().unwrap().push(info.byte_scope);

    let mut fresh = super::super::flatten_descend::CollectTicker::new();
    fresh.tick(0, "a.jpg", &progress);
    assert!(seen.lock().unwrap().is_empty(), "始まったばかりは送らない");
    assert_eq!(fresh.scope(), ByteProgressScope::Item);

    let mut slow = super::super::flatten_descend::CollectTicker::started_at(
        std::time::Instant::now() - std::time::Duration::from_secs(1),
    );
    slow.tick(0, "a.jpg", &progress);
    slow.tick(0, "b.jpg", &progress);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![ByteProgressScope::Collecting],
        "長引いたら送り、直後の 2 件目は間引く"
    );
    assert_eq!(slow.scope(), ByteProgressScope::Collecting);
}

/// メタデータを読まないマスク（`*.png`）が付いたファイルは、名前が合わなくても素通し
/// （直接選んだファイルは常に対象、という従来の規約）。
///
/// 落ちる条件: メタデータ条件が無いマスクまでファイル項目に効かせる。
#[test]
fn a_top_level_file_without_metadata_mask_passes_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\a.jpg"), b"x".to_vec());
    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\a.jpg")],
        vec!["a.jpg".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_subtree(Some(SubtreeFilter::Include("*.png".to_string())));

    let (paths, unfinished) = expand_with(vec![item], &widths(&[]));

    assert_eq!(paths, vec![PathBuf::from("C:\\proj\\a.jpg")]);
    assert!(unfinished.is_empty());
}

/// 実ファイルの JPEG を条件付き削除の走査ジョブで読み、幅 > 1000 だけを返す。
///
/// 落ちる条件: 本番リゾルバがつながっていない（メタデータ条件が常に不一致になり 0 件）。
/// プロパティハンドラーが無い環境では 0 件が正しい（検索 FS のテストと同じ扱い）。
#[cfg(windows)]
#[test]
fn filtered_delete_scan_reads_real_jpeg_metadata() {
    use crate::infrastructure::item_metadata::fixtures::{handler_registered, jpeg_bytes_with};
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("big.jpg"),
        jpeg_bytes_with(4000, 100, "2024:05:06 10:00:00"),
    )
    .unwrap();
    std::fs::write(
        temp.path().join("small.jpg"),
        jpeg_bytes_with(800, 100, "2024:05:06 10:00:00"),
    )
    .unwrap();
    let fs_dyn: Arc<dyn FileSystem> =
        Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());

    // ジョブ（`FilteredDeleteScanJob`）を実際に走らせる——`jobs.rs` が本番のリゾルバを
    // 渡していることまでをここで見る（展開関数を直接呼ぶと配線の抜けを捕まえられない）。
    let collected = Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default()));
    run_job(FilteredDeleteScanJob {
        items: vec![masked_dir(
            &temp.path().to_string_lossy(),
            "*.jpg width:>1000",
            &fs_dyn,
        )],
        collected: collected.clone(),
    })
    .unwrap();
    let scan = collected.lock().unwrap().clone();
    let names: Vec<String> = scan.files.into_iter().map(|f| f.name).collect();

    assert_eq!(scan.unfinished_count, 0);
    if handler_registered(".jpg") {
        assert_eq!(names, vec!["big.jpg".to_string()]);
    } else {
        assert!(names.is_empty(), "ハンドラー無しでは 0 件のはず: {names:?}");
    }
}

/// 降下の入口で取りこぼした行（起点が引けない・起点の列挙失敗）は、**その項目自身の FS** と対で
/// 報告へ載る（#2648）。横断集約一覧では別 FS の同じ境界パスが 1 転送に混ざるので、
/// FS が行ごとに付かないと再試行が別接続の FS で走る。
///
/// 同じパス `C:\proj\img` を 2 つの別 FS から出し、1 つ目は `get_item` の失敗（起点が引けない）、
/// 2 つ目は列挙の失敗にする。
///
/// 落ちる条件: 降下の行に FS を付けない（長さが合わない）、先頭の項目の FS を全行に付ける、
/// `continue` する経路（起点が引けない行）の行を次の項目の FS へ付ける。
#[test]
fn descent_rows_carry_the_fs_of_the_item_they_came_from() {
    use crate::application::job_manager::UnfinishedRows;
    let fs1 = Arc::new(MockFileSystem::new(vec![]));
    let fs2 = Arc::new(MockFileSystem::new(vec![]));
    let fs1_dyn: Arc<dyn FileSystem> = fs1.clone();
    let fs2_dyn: Arc<dyn FileSystem> = fs2.clone();
    put_dir(&fs1, "C:\\proj\\img", &[("y.png", false)]);
    fs1.set_get_item_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());
    fs2.mark_as_dir(PathBuf::from("C:\\proj\\img"));
    fs2.set_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());

    let items = vec![
        marked_dir("C:\\proj\\img", "", &fs1_dyn),
        marked_dir("C:\\proj\\img", "", &fs2_dyn),
    ];
    let cancel = AtomicBool::new(false);
    let mut rows = UnfinishedRows::new();
    super::super::flatten_descend::expand_descended(
        &items,
        &|_| {},
        &cancel,
        &mut rows,
        &crate::infrastructure::item_metadata::MetadataResolver,
    )
    .expect("展開は成功するべき");
    let (unfinished, fs) = rows.into_parts();

    assert_eq!(unfinished.len(), 2, "{unfinished:?}");
    assert_eq!(fs.len(), unfinished.len());
    assert!(
        crate::domain::file_system::is_same_filesystem(fs[0].0.as_ref(), fs1_dyn.as_ref()),
        "1 件目（起点が引けない）は 1 つ目の FS"
    );
    assert!(
        crate::domain::file_system::is_same_filesystem(fs[1].0.as_ref(), fs2_dyn.as_ref()),
        "2 件目（起点の列挙失敗）は 2 つ目の FS"
    );
}
