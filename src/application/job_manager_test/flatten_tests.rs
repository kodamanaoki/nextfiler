//! 集中複写 / 集中移動（#1479）の検証。
//!
//! 階層再現（#1645, [`keep_folders_tests`]）と**対の向き**——収集は同じで、所在をサブフォルダー
//! へ切る代わりに**名前の頭へ畳む**。したがって見るところも対になる:
//!
//! - 名前の組み立て（[`TransferSource::with_flattened_name`]）——畳む / 畳まないの境目。
//! - グループ分けは**割れない**（`rel_dir` を使わないので宛先は 1 つ）。
//! - FS 境界へ**宛先名が届く**こと。ここを見ないと、名前を組む側だけが正しくて誰も使って
//!   いない、という壊れ方に気付けない。
//!
//! [`keep_folders_tests`]: super::keep_folders_tests

use super::super::jobs::group_transfer_items;
use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferUndoInfo};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo, RelativeLocation, TransferSource};
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// 既定の区切り（`_`）。設定を通した解釈は `domain::config` 側で見る。
const SEP: char = crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR;

fn mock_fs() -> Arc<dyn FileSystem> {
    Arc::new(MockFileSystem::new(vec![]))
}

/// 一覧が載せた所在。ローカル検索の区切り（`\`）で書く。空文字は「所在なし」。
fn rel(joined: &str) -> Option<RelativeLocation> {
    RelativeLocation::from_joined(joined, '\\')
}

/// `(パス, 所在)` から、全項目が同一 FS の**集中複写用**の項目列を作る。
fn srcs(items: &[(&str, &str)], fs: &Arc<dyn FileSystem>) -> Vec<TransferSource> {
    items
        .iter()
        .map(|(path, joined)| {
            let name = Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            TransferSource::all_from(vec![PathBuf::from(path)], vec![name.clone()], fs)
                .remove(0)
                .with_flattened_name(rel(joined).as_ref(), &name, SEP)
        })
        .collect()
}

/// ジョブを 1 件実行する（進捗 no-op・キャンセル無し・上書きは常に「上書き」）。
fn run_job(job: impl FileJob) -> Result<(), AppError> {
    run_job_capture(job).0
}

/// ジョブを実行し、結果と捕捉した `transfer_undo`（#560）の両方を返す。
fn run_job_capture(job: impl FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let (res, undo, _) = run_job_with(job, OverwriteChoice::Overwrite);
    (res, undo)
}

/// 上書きの選択を指定してジョブを実行し、実績と一覧（#1904）まで返す。
fn run_job_with(
    job: impl FileJob,
    choice: OverwriteChoice,
) -> (
    Result<(), AppError>,
    Option<TransferUndoInfo>,
    Option<crate::application::job_manager::TransferReport>,
) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(choice);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let undo = ctx.transfer_undo.borrow_mut().take();
    let report = ctx.transfer_report.borrow_mut().take();
    (res, undo, report)
}

/// `fs` が転送で受け取った宛先名の列（呼び出しごとに 1 本）。
fn dest_names(fs: &MockFileSystem) -> Vec<Vec<Option<String>>> {
    fs.transfer_dest_names.lock().unwrap().clone()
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

// ---- 名前の組み立て（TransferSource::with_flattened_name）----

/// 所在のセグメントが区切りで連結され、名前の頭に付く。
#[test]
fn the_location_segments_are_folded_into_the_name() {
    let fs = mock_fs();
    assert_eq!(
        srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs)[0].dest_name,
        Some("src_a_x.rs".to_string())
    );
}

/// 所在が無い項目（通常のフォルダー・`pinned://`・ツリー）は**出所の名前のまま**。
///
/// 通常のフォルダー一覧で集中複写を実行しても素のコピーと同じ結果になる、という仕様が
/// ここで決まる。
#[test]
fn the_name_is_untouched_without_a_location() {
    let fs = mock_fs();
    assert_eq!(srcs(&[("C:\\proj\\x.rs", "")], &fs)[0].dest_name, None);
}

/// 区切り文字は差し替えられる（設定 `file_operations.flatten_separator`, #1479）。
#[test]
fn the_separator_is_configurable() {
    let fs = mock_fs();
    let source = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
        vec!["x.rs".to_string()],
        &fs,
    )
    .remove(0)
    .with_flattened_name(rel("src\\a").as_ref(), "x.rs", '-');
    assert_eq!(source.dest_name, Some("src-a-x.rs".to_string()));
}

/// **絶対所在は畳まない**（#1772）。タグ集約（`tag://{id}`）の所在は起点を持たないので、
/// ドライブレターやサーバー URL が名前の頭に付いてしまう。
///
/// 判定は [`RelativeLocation::root`] の有無で、**「`C:` が実名にならないこと」に頼らない**
/// ——`root` をセグメントの外へ移した時点で、残りは `work` / `docs` という実名として通る
/// （#1757 の「ガードとして効いていたのが偶然なら、形を変えた時点でその偶然は消える」）。
#[test]
fn an_absolute_location_is_never_folded() {
    let fs = mock_fs();
    let cases: Vec<(&str, &str, Vec<&str>)> = vec![
        ("ドライブルート", "C:\\", vec!["work", "docs"]),
        (
            "サーバールート",
            "sftp://alice@example.com:22/",
            vec!["home"],
        ),
        ("ルート直下（セグメントなし）", "C:\\", Vec::new()),
    ];
    for (why, root, segments) in cases {
        let location = RelativeLocation::absolute(
            root,
            segments.iter().map(|s| Arc::from(*s)).collect(),
            '\\',
        )
        .expect("空でない所在");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\work\\docs\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), "x.rs", SEP);
        assert_eq!(
            source.dest_name, None,
            "{why}: 絶対所在は宛先の名前へ畳んでも意味が無い"
        );
    }
}

/// 畳んだ名前が**宛先で実名にならない**なら出所の名前のまま置く。
///
/// **セグメントは 1 つずつ渡す**（`RelativeLocation::new` の経路）。ここを `from_joined` で
/// 組むと、テスト側が検証対象と同じ取り違えをしてしまい、区切り入りの名前を作れない
/// ——Google Drive はフォルダー名に `/` を置けるので、`2024/Q1` という 1 つのフォルダーが
/// 所在に現れうる。
#[test]
fn a_name_that_would_not_be_a_plain_name_is_left_alone() {
    let fs = mock_fs();
    let cases: Vec<(&str, Vec<&str>, char)> = vec![
        ("名前に / を含む（Google Drive）", vec!["2024/Q1"], SEP),
        ("名前に \\ を含む", vec!["a\\b"], SEP),
        ("代替データストリーム", vec!["a:b"], SEP),
        ("区切り文字そのものが使えない綴り", vec!["src"], '/'),
    ];
    for (why, segments, separator) in cases {
        let location = RelativeLocation::new(segments.iter().map(|s| Arc::from(*s)).collect(), '|')
            .expect("空でない所在");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), "x.rs", separator);
        assert_eq!(
            source.dest_name, None,
            "{why}: 畳むと宛先で名前にできないので出所の名前へ倒すべき"
        );
    }
}

/// **`is_plain_child_name` を通るだけでは足りない**（レビュー P2）。
///
/// 所在のセグメントは列挙した FS の実名で、Google Drive はフォルダー名に `*` や `?` を置ける。
/// あちらが弾くのは空・`.`・`..`・`/` `\` `:` だけなので、`a*b_x.txt` を「検証済みの宛先名」
/// として渡してしまい、ローカルへの集中複写が新名の時点で転送失敗する——「実名にならないなら
/// 出所の名前のまま」という規約が、弾く条件にこの綴りが入って初めて成り立つ。
///
/// 長さも同じ枠で見る。255 UTF-16 単位を超える名前はどの宛先でも拒否されるので、作らない。
#[test]
fn a_name_windows_would_reject_is_left_alone_too() {
    let fs = mock_fs();
    let long = "x".repeat(300);
    let cases: Vec<(&str, String, &str)> = vec![
        ("ワイルドカード *", "a*b".to_string(), "x.rs"),
        ("ワイルドカード ?", "a?b".to_string(), "x.rs"),
        ("引用符", "a\"b".to_string(), "x.rs"),
        ("< >", "a<b>c".to_string(), "x.rs"),
        ("パイプ", "a|b".to_string(), "x.rs"),
        ("制御文字", "a\u{1}b".to_string(), "x.rs"),
        (
            "末尾がドット（通常名前空間が落とす）",
            "src".to_string(),
            "x.",
        ),
        ("末尾がスペース", "src".to_string(), "x "),
        ("255 UTF-16 単位を超える", long.clone(), "x.rs"),
    ];
    for (why, segment, name) in cases {
        let location =
            RelativeLocation::new(vec![Arc::from(segment.as_str())], '\\').expect("空でない所在");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), name, SEP);
        assert_eq!(
            source.dest_name, None,
            "{why}: 宛先で拒否される名前は作らず、出所の名前へ倒すべき"
        );
    }

    // **対照**: 同じ形で綴りだけ正常なら畳む。上が「常に `None`」で通っていないことを見る。
    let ok = RelativeLocation::new(vec![Arc::from("a b")], '\\').expect("空でない所在");
    let source = TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
        .remove(0)
        .with_flattened_name(Some(&ok), "x.rs", SEP);
    assert_eq!(source.dest_name.as_deref(), Some("a b_x.rs"));
}

/// **区切りを `.` にすると予約デバイス名が生まれる**（レビュー P2 の再指摘）。
///
/// 「畳んだ名前は必ず『セグメント + 区切り + 名前』だから `CON.txt` は生まれない」は成立しない
/// ——区切り文字は設定で変えられ、`.` はファイル名に使える 1 文字なので有効値である。所在 `CON`
/// と名前 `txt` を `.` で畳むと `CON.txt` がそのまま出て、ローカルでは
/// `validate_new_file_name` が拒否する＝元名へのフォールバックではなく**転送失敗**になる。
///
/// 判定は `file_name::is_reserved_device_name` の 1 か所で、ローカル FS の入力検査と共有する。
#[test]
fn a_reserved_device_name_is_never_generated() {
    let fs = mock_fs();
    for (segment, name) in [
        ("CON", "txt"),
        ("AUX", "log"),
        ("com1", "dat"),
        ("NUL", "x"),
    ] {
        let location = RelativeLocation::new(vec![Arc::from(segment)], '\\').expect("空でない所在");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), name, '.');
        assert_eq!(
            source.dest_name, None,
            "{segment}.{name} は予約デバイス名なので作らず、出所の名前へ倒すべき"
        );
    }

    // **対照 1**: 同じ所在でも既定の区切り（`_`）なら予約名にならない。`CON_x.txt` の
    // 最初のドットより前は `CON_x` で、予約名ではない。
    let location = RelativeLocation::new(vec![Arc::from("CON")], '\\').expect("空でない所在");
    let folded = TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
        .remove(0)
        .with_flattened_name(Some(&location), "x.txt", SEP);
    assert_eq!(folded.dest_name.as_deref(), Some("CON_x.txt"));

    // **対照 2**: 区切りが `.` でも、綴りが予約名でなければ畳む。
    let plain = RelativeLocation::new(vec![Arc::from("2024")], '\\').expect("空でない所在");
    let dotted = TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
        .remove(0)
        .with_flattened_name(Some(&plain), "x.txt", '.');
    assert_eq!(dotted.dest_name.as_deref(), Some("2024.x.txt"));
}

// ---- グループ分け ----

/// 集中複写は**グループを割らない**。所在が違っても宛先は 1 つなので、1 回の転送に束ねる。
///
/// 階層再現（#1645）はここが所在ごとに割れる。同じ収集から始まって配置だけが違う 2 つの
/// コマンドの、ジョブ層での差はこれだけ。
#[test]
fn flattening_keeps_every_item_in_one_group() {
    let fs = mock_fs();
    let items = srcs(
        &[
            ("C:\\proj\\src\\a\\x.rs", "src\\a"),
            ("C:\\proj\\y.rs", ""),
            ("C:\\proj\\src\\b\\x.rs", "src\\b"),
        ],
        &fs,
    );
    let groups = group_transfer_items(&items);
    assert_eq!(groups.len(), 1, "宛先は 1 つなので束ねる");
    assert!(groups[0].rel_dir.is_empty(), "サブフォルダーは切らない");
    assert_eq!(groups[0].items.len(), 3);
}

// ---- ジョブ全体（FS 境界へ届くか）----

/// コピーは**宛先の直下**へ運び、畳んだ名前を FS 境界まで届ける。
///
/// 別フォルダーの同名ファイル 2 件（`src\a\x.rs` と `src\b\x.rs`）が 1 つの宛先へ並んでも
/// 衝突しないことが本 Issue の目的なので、届いた名前が割れていることを見る。
#[test]
fn copy_places_every_item_flat_under_the_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
                ("C:\\proj\\src\\b\\x.rs", "src\\b"),
            ],
            &fs_dyn,
        ),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    run_job(job).expect("コピーは成功するべき");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\proj\\src\\a\\x.rs"),
                PathBuf::from("C:\\proj\\src\\b\\x.rs"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "宛先はサブフォルダーを切らない 1 つ"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![
            Some("src_a_x.rs".to_string()),
            Some("src_b_x.rs".to_string()),
        ]],
        "畳んだ名前が FS 境界まで届く"
    );
}

/// 移動も同じ。**コピーだけ直して移動を忘れる**のが、対の動詞を持つ機能で最もありがちな
/// 落とし方（#1479 の `move_one` に `new_name` を足した理由でもある）。
#[test]
fn move_carries_the_folded_name_too() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs_dyn),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
    };
    run_job(job).expect("移動は成功するべき");

    assert_eq!(dest_names(&fs), vec![vec![Some("src_a_x.rs".to_string())]]);
}

/// 所在を持たない項目が混ざっても、その項目だけ `None`（出所の名前のまま）で並びは保つ。
///
/// **列がずれないこと**がここの主題。1 つずれると、利用者が選んでいない名前で置くことになる。
#[test]
fn items_without_a_location_keep_their_slot_in_the_name_list() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\y.rs", ""),
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
                ("C:\\proj\\z.rs", ""),
            ],
            &fs_dyn,
        ),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    run_job(job).expect("コピーは成功するべき");

    assert_eq!(
        dest_names(&fs),
        vec![vec![None, Some("src_a_x.rs".to_string()), None]]
    );
}

// ---- FS 跨ぎ（ストリーミング経路）----

/// FS 跨ぎ（`cross_fs_copy_items`）でも畳んだ名前で置く。**トップレベルだけが改名され、
/// 降りた先の子は出所の名前のまま**（#1479）。
///
/// ネイティブ転送（同一インスタンス）とは別の経路で、宛先を組んでいるのは `copy_one_item` の
/// `placed_name`。上のジョブのテストは `MockFileSystem` の同一 Arc を src / dest に渡すので
/// 必ずネイティブ枝へ入る——**この経路はそちらでは 1 行も踏まれない**。
///
/// フォルダー `img`（所在 `src\a`）は `src_a_img` として作られ、その配下の `photo.jpg` は
/// `src_a_img` の下へそのままの名前で入る。ファイル `x.txt`（所在 `src\b`）は
/// `src_b_x.txt` として宛先の直下へ書かれる。
#[test]
fn a_cross_fs_copy_renames_only_the_top_level_item() {
    use crate::domain::file_system::{FileItem, FileType};

    let src = Arc::new(MockFileSystem::new(vec![]));
    let img = PathBuf::from("C:\\proj\\src\\a\\img");
    let photo = img.join("photo.jpg");
    src.mark_as_dir(img.clone());
    src.set_directory_listing(
        img.clone(),
        vec![FileItem::new(
            "photo.jpg".to_string(),
            photo.clone(),
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_read_data(photo.clone(), b"p".to_vec());
    let leaf = PathBuf::from("C:\\proj\\src\\b\\x.txt");
    src.set_read_data(leaf.clone(), b"x".to_vec());

    // **別インスタンス**にすることで `use_native_transfer` が偽になり、ストリーミング経路へ入る。
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let items = vec![
        TransferSource::all_from(vec![img], vec!["img".to_string()], &src_fs)
            .remove(0)
            .with_flattened_name(rel("src\\a").as_ref(), "img", SEP),
        TransferSource::all_from(vec![leaf], vec!["x.txt".to_string()], &src_fs)
            .remove(0)
            .with_flattened_name(rel("src\\b").as_ref(), "x.txt", SEP),
    ];
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        verify: false,
    };
    run_job(job).expect("コピーは成功するべき");

    let calls = dest.calls.lock().unwrap().clone();
    let created: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(parent, name) => {
                Some(crate::domain::fs_boundary_path::join_child(parent, name))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        created,
        vec![PathBuf::from("D:\\out\\src_a_img")],
        "器は畳んだ名前で作る"
    );

    let written: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(path, _) => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        written,
        vec![
            PathBuf::from("D:\\out\\src_a_img\\photo.jpg"),
            PathBuf::from("D:\\out\\src_b_x.txt"),
        ],
        "配下の名前は変えず、トップレベルのファイルだけ畳んだ名前で書く"
    );
}

/// 一覧（#1904）に載る配下項目の**再試行先は畳んだ器の名前**（#1479）。
///
/// `copy_one_item` が子へ積むのは「器が宛先で名乗っている名前」で、ここを出所の名前
/// （`img`）に戻しても上のテストは緑のまま——再試行が存在しないフォルダーへ着地する形は、
/// 一覧を見ないと捕まえられない。
#[test]
fn a_skipped_child_records_the_folded_container_as_its_place() {
    use crate::domain::file_system::{FileItem, FileType};

    let src = Arc::new(MockFileSystem::new(vec![]));
    let img = PathBuf::from("C:\\proj\\src\\a\\img");
    let photo = img.join("photo.jpg");
    src.mark_as_dir(img.clone());
    src.set_directory_listing(
        img.clone(),
        vec![FileItem::new(
            "photo.jpg".to_string(),
            photo.clone(),
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_read_data(photo, b"p".to_vec());

    // 宛先に**畳んだ器の下の**同名がある＝子が衝突する。
    let dest = Arc::new(MockFileSystem::new(vec!["D:\\out\\src_a_img\\photo.jpg"]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: vec![
            TransferSource::all_from(vec![img.clone()], vec!["img".to_string()], &src_fs)
                .remove(0)
                .with_flattened_name(rel("src\\a").as_ref(), "img", SEP),
        ],
        dest: PathBuf::from("D:\\out"),
        dest_fs,
        hwnd: None,
        verify: false,
    };
    let (result, _, report) = run_job_with(job, OverwriteChoice::Skip);
    result.expect("スキップは失敗ではない");

    let unfinished = report.expect("一覧を書き出すべき").unfinished;
    assert_eq!(unfinished.len(), 1);
    assert_eq!(unfinished[0].name, "photo.jpg", "名前は変えない");
    assert_eq!(unfinished[0].top_src, img, "投入したトップレベルへ結び付く");
    assert_eq!(
        unfinished[0].rel_dir,
        vec!["src_a_img".to_string()],
        "再試行の着地点は畳んだ器の名前"
    );
}

/// Undo の材料（[`TransferUndoInfo`]）が指すのは**畳んだあとの宛先**（#560 / #1479）。
///
/// 出所の名前で記録すると、取り消しが宛先に無いファイルを消そうとする——あるいは、たまたま
/// 同名で在った**無関係なファイル**を消す。
#[test]
fn the_undo_material_points_at_the_folded_destination() {
    let fs = Arc::new(MockFileSystem {
        capture_transfer_dests: true,
        ..MockFileSystem::new(vec![])
    });
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs_dyn),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    let (result, undo) = run_job_capture(job);
    result.expect("コピーは成功するべき");

    assert_eq!(
        undo.expect("実績を返すべき").items,
        vec![(
            PathBuf::from("C:\\proj\\src\\a\\x.rs"),
            PathBuf::from("D:\\out\\src_a_x.rs"),
        )]
    );
}
