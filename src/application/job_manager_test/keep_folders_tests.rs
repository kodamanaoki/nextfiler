//! 階層再現コピー / 移動（#1645）の検証。
//!
//! 転送は宛先を 1 つしか持たないので、階層再現は**項目ごとの相対階層**
//! （[`TransferSource::rel_dir`]）をジョブ層のグループ分けに足す形で実現している。ここで見るのは
//! 「どこへ運んだか」と「中間フォルダーをいくつ作ったか」の 2 つで、どちらもモック FS の
//! [`CallLog`] から機械判定できる。
//!
//! 相対階層の**中身**（一覧が載せた所在を写す）は presentation 側の責務なので、ここでは扱わない。

use super::super::jobs::{distinct_src_fs_count, ensure_dest_subdir, group_transfer_items};
use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferUndoInfo};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo, RelativeLocation, TransferSource};
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn mock_fs() -> Arc<dyn FileSystem> {
    Arc::new(MockFileSystem::new(vec![]))
}

/// 一覧が載せた所在。ローカル検索の区切り（`\`）で書く。空文字は「所在なし」。
fn rel(joined: &str) -> Option<RelativeLocation> {
    RelativeLocation::from_joined(joined, '\\')
}

/// `(パス, 相対階層)` から、全項目が同一 FS の転送項目列を作る。
fn srcs(items: &[(&str, &str)], fs: &Arc<dyn FileSystem>) -> Vec<TransferSource> {
    items
        .iter()
        .map(|(path, joined)| {
            let name = Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                path: PathBuf::from(path),
                name,
                fs: fs.clone(),
                rel_dir: Vec::new(),
            }
            .with_rel_dir(rel(joined).as_ref())
        })
        .collect()
}

/// ジョブを 1 件実行する（進捗 no-op・キャンセル無し・上書きは常に「上書き」）。
fn run_job(job: impl FileJob) -> Result<(), AppError> {
    run_job_capture(job).0
}

/// ジョブを実行し、結果と捕捉した `transfer_undo`（#560）の両方を返す。
fn run_job_capture(job: impl FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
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
    (res, undo)
}

/// `fs` に記録された `CreateDir` のパス列（作成順）。
fn created_dirs(fs: &MockFileSystem) -> Vec<PathBuf> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some(crate::domain::fs_boundary_path::join_child(p, n)),
            _ => None,
        })
        .collect()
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

// ---- 相対階層の組み立て（TransferSource::with_rel_dir） ----

/// 所在のセグメントがそのまま宛先のサブフォルダーになる。
#[test]
fn rel_dir_comes_from_the_location_segments() {
    let fs = mock_fs();
    assert_eq!(
        srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs)[0].rel_dir,
        vec!["src", "a"]
    );
}

/// 所在が無い項目（通常のフォルダー・`pinned://`・ツリー）は宛先直下。
#[test]
fn rel_dir_is_empty_without_a_location() {
    let fs = mock_fs();
    assert!(srcs(&[("C:\\proj\\x.rs", "")], &fs)[0].rel_dir.is_empty());
}

/// 宛先で実名にできないセグメントが 1 つでもあれば**所在ごと捨てる**（宛先直下へ倒す）。
///
/// **区切りを含む名前もここで落ちる**（#1645 レビュー）。Google Drive はフォルダー名に `/` を
/// 置けるので、`2024/Q1` という 1 つのフォルダーが所在に現れうる——それを割って 2 段にすると
/// **元の階層とは別の場所へ書く**。半端に整形するより、従来どおりの配置へ倒して同名衝突を
/// 上書き確認へ委ねるほうが安全側になる。
///
/// **セグメントは 1 つずつ渡す**（`RelativeLocation::new` の経路）。ここを `from_joined` で
/// 組むと、テスト側が検証対象と同じ取り違えをしてしまい、区切り入りの名前を作れない。
#[test]
fn rel_dir_is_dropped_when_a_segment_is_not_a_plain_name() {
    let fs = mock_fs();
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("親フォルダーそのものを指す", vec![".."]),
        ("途中で遡る", vec!["src", "..", ".."]),
        ("代替データストリーム", vec!["a:b"]),
        ("名前に / を含む（Google Drive）", vec!["2024/Q1"]),
        ("名前に \\ を含む", vec!["a\\b"]),
    ];
    for (why, segments) in cases {
        let location = RelativeLocation::new(segments.iter().map(|s| Arc::from(*s)).collect(), '/')
            .expect("空でない所在");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_rel_dir(Some(&location));
        assert!(
            source.rel_dir.is_empty(),
            "{why}: 所在 {segments:?} は宛先でフォルダー名にできないので直下へ倒すべき"
        );
    }
}

// ---- グループ分け ----

/// グループは `(出所 FS, 相対階層)` で切る。同じ所在の項目は 1 グループに束ね、出現順を保つ。
#[test]
fn groups_split_by_rel_dir_and_keep_first_appearance_order() {
    let fs = mock_fs();
    let items = srcs(
        &[
            ("C:\\proj\\src\\a\\x.rs", "src\\a"),
            ("C:\\proj\\y.rs", ""),
            ("C:\\proj\\src\\a\\z.rs", "src\\a"),
            ("C:\\proj\\src\\b\\w.rs", "src\\b"),
        ],
        &fs,
    );
    let groups = group_transfer_items(&items);
    let shape: Vec<(Vec<String>, usize)> = groups
        .iter()
        .map(|g| (g.rel_dir.clone(), g.items.len()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (vec!["src".to_string(), "a".to_string()], 2),
            (Vec::new(), 1),
            (vec!["src".to_string(), "b".to_string()], 1),
        ]
    );
}

/// 可逆判定が数えるのは**グループ数ではなく出所 FS の異なり数**（#1645）。
///
/// グループ数で数えると、同一 FS で完結した転送が相対階層を持つだけで「複数 FS にまたがった」
/// 扱いになり、Undo 対象から黙って落ちる。
#[test]
fn distinct_src_fs_count_ignores_the_rel_dir_split() {
    let one = mock_fs();
    let other = mock_fs();
    let single_fs = srcs(
        &[
            ("C:\\proj\\src\\a\\x.rs", "src\\a"),
            ("C:\\proj\\src\\b\\y.rs", "src\\b"),
        ],
        &one,
    );
    assert_eq!(group_transfer_items(&single_fs).len(), 2);
    assert_eq!(distinct_src_fs_count(&group_transfer_items(&single_fs)), 1);

    let mut mixed = single_fs;
    mixed.extend(srcs(&[("C:\\other\\z.rs", "src\\a")], &other));
    assert_eq!(distinct_src_fs_count(&group_transfer_items(&mixed)), 2);
}

// ---- 中間フォルダーの作成 ----

/// 作成は**所在の実数**だけ。共通プレフィックス（`src`）は 1 回しか作らず、同じ所在が何度
/// 現れてもキャッシュが効く。中間フォルダーの作成はクラウドでも遅い（#445）。
#[test]
fn ensure_dest_subdir_creates_each_prefix_once() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let base = Path::new("D:\\out");
    let mut cache: HashMap<Vec<String>, PathBuf> = HashMap::new();
    let a = vec!["src".to_string(), "a".to_string()];
    let b = vec!["src".to_string(), "b".to_string()];

    let first = ensure_dest_subdir(fs.as_ref(), base, &a, &mut cache).expect("作れるべき");
    let again = ensure_dest_subdir(fs.as_ref(), base, &a, &mut cache).expect("作れるべき");
    let second = ensure_dest_subdir(fs.as_ref(), base, &b, &mut cache).expect("作れるべき");

    assert_eq!(first, PathBuf::from("D:\\out\\src\\a"));
    assert_eq!(again, first);
    assert_eq!(second, PathBuf::from("D:\\out\\src\\b"));
    assert_eq!(
        created_dirs(&fs),
        vec![
            PathBuf::from("D:\\out\\src"),
            PathBuf::from("D:\\out\\src\\a"),
            PathBuf::from("D:\\out\\src\\b"),
        ],
        "共通プレフィックスは 1 回だけ・同じ所在の 2 回目は API を叩かない"
    );
}

/// 相対階層が空なら宛先そのもの。API を 1 回も呼ばない（従来経路のコストを変えない）。
#[test]
fn ensure_dest_subdir_is_a_no_op_without_a_rel_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let mut cache = HashMap::new();
    let dest = ensure_dest_subdir(fs.as_ref(), Path::new("D:\\out"), &[], &mut cache)
        .expect("宛先をそのまま返すべき");
    assert_eq!(dest, PathBuf::from("D:\\out"));
    assert!(created_dirs(&fs).is_empty());
    assert!(cache.is_empty());
}

// ---- ジョブ全体 ----

/// コピーは所在ごとのサブフォルダーへ運ぶ。**別フォルダーの同名ファイルが同じ宛先に並ばない**
/// ことが本 Issue の目的なので、宛先が所在ごとに割れていることを見る。
#[test]
fn copy_places_items_under_their_own_location() {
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
        vec![
            (
                vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
                PathBuf::from("D:\\out\\src\\a")
            ),
            (
                vec![PathBuf::from("C:\\proj\\src\\b\\x.rs")],
                PathBuf::from("D:\\out\\src\\b")
            ),
        ]
    );
}

/// 所在を持つ項目と持たない項目が混ざる選択では、持たない側が宛先直下へ行く。
#[test]
fn copy_places_items_without_a_location_directly_under_the_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\readme.md", ""),
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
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
        vec![
            (
                vec![PathBuf::from("C:\\proj\\readme.md")],
                PathBuf::from("D:\\out")
            ),
            (
                vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
                PathBuf::from("D:\\out\\src\\a")
            ),
        ]
    );
    assert_eq!(
        created_dirs(&fs),
        vec![
            PathBuf::from("D:\\out\\src"),
            PathBuf::from("D:\\out\\src\\a")
        ],
        "所在を持たない側のために余分なフォルダーを作らない"
    );
}

/// 移動も同じ規則で運ぶ（Copy と Move で置き場所の決め方が割れていない）。
#[test]
fn move_places_items_under_their_own_location() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = MoveJob {
        verify: false,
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
    };
    run_job(job).expect("移動は成功するべき");

    assert_eq!(
        moved(&fs),
        vec![
            (
                vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
                PathBuf::from("D:\\out\\src\\a")
            ),
            (
                vec![PathBuf::from("C:\\proj\\src\\b\\x.rs")],
                PathBuf::from("D:\\out\\src\\b")
            ),
        ]
    );
}

/// 移動は宛先の下に確かめた／作った中間フォルダーを、各接頭辞のキーで実績へ載せる（#2784）。
/// 読み手は移動の Undo のタグ付け替え（ID 型 FS で作り直したフォルダーの新しい ID を引く）。
///
/// 落ちる条件: 実績に載せない／葉だけで中間の接頭辞（`["src"]`）を載せない／値が実際に作った
/// フォルダーのパスでない。
#[test]
fn move_reports_ensured_dirs() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = MoveJob {
        verify: false,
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
    };
    let (res, undo) = run_job_capture(job);
    res.expect("移動は成功するべき");

    let undo = undo.expect("転送は Undo 情報を残すべき");
    let seg = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let expected: HashMap<Vec<String>, PathBuf> = [
        (seg(&["src"]), PathBuf::from("D:\\out\\src")),
        (seg(&["src", "a"]), PathBuf::from("D:\\out\\src\\a")),
        (seg(&["src", "b"]), PathBuf::from("D:\\out\\src\\b")),
    ]
    .into();
    assert_eq!(
        undo.ensured_dirs, expected,
        "接頭辞ごとに、作ったフォルダーのパスが載ること"
    );
}

/// 相対階層で割ってもグループは同一 FS で完結しているので、**転送は可逆のまま**（#1645）。
///
/// グループ数で「複数 FS にまたがったか」を数える実装だと、階層再現のコピーが常に非可逆に
/// なり、直後の `Z`（Undo）が一つ前の無関係な操作を取り消す。捕捉した宛先は所在ごとの
/// サブフォルダーを指しており、逆操作はそこを消せばよい。
#[test]
fn a_rel_dir_split_stays_reversible_within_one_filesystem() {
    let fs = Arc::new(MockFileSystem::new(vec![]).capture_transfer_dests());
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
    let (res, undo) = run_job_capture(job);
    res.expect("コピーは成功するべき");

    let undo = undo.expect("転送は Undo 情報を残すべき");
    assert!(
        undo.clean,
        "同一 FS で完結した転送は、所在ごとに割れていても可逆"
    );
    assert_eq!(
        undo.items,
        vec![
            (
                PathBuf::from("C:\\proj\\src\\a\\x.rs"),
                PathBuf::from("D:\\out\\src\\a\\x.rs")
            ),
            (
                PathBuf::from("C:\\proj\\src\\b\\x.rs"),
                PathBuf::from("D:\\out\\src\\b\\x.rs")
            ),
        ],
        "逆操作の対象は所在ごとのサブフォルダーの中"
    );
}

/// 出所 FS が本当に 2 つに分かれていれば従来どおり非可逆（#560 の規則は変わっていない）。
#[test]
fn a_transfer_across_two_filesystems_stays_irreversible() {
    let one = Arc::new(MockFileSystem::new(vec![]).capture_transfer_dests());
    // 別 FS 側はストリーミング経路（`cross_fs_copy_items`）を通るので中身を読ませる。
    let other = Arc::new(MockFileSystem::new(vec!["C:\\other\\y.rs"]).capture_transfer_dests());
    other
        .read_data
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\other\\y.rs"), b"y".to_vec());
    let one_dyn: Arc<dyn FileSystem> = one.clone();
    let other_dyn: Arc<dyn FileSystem> = other;
    let mut items = srcs(&[("C:\\proj\\x.rs", "src\\a")], &one_dyn);
    items.extend(srcs(&[("C:\\other\\y.rs", "src\\a")], &other_dyn));
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: one_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    let (res, undo) = run_job_capture(job);
    res.expect("コピーは成功するべき");
    assert!(
        !undo.expect("転送は Undo 情報を残すべき").clean,
        "出所が 2 つの FS にまたがる転送は同一 FS で完結していない"
    );
}

/// 従来の呼び出し（相対階層なし）は 1 グループ 1 回の転送のまま。中間フォルダーも作らない。
#[test]
fn transfer_without_rel_dirs_is_unchanged() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(&[("C:\\proj\\a.txt", ""), ("C:\\proj\\b.txt", "")], &fs_dyn),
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
                PathBuf::from("C:\\proj\\a.txt"),
                PathBuf::from("C:\\proj\\b.txt")
            ],
            PathBuf::from("D:\\out")
        )]
    );
    assert!(created_dirs(&fs).is_empty());
}
