//! FS をまたぐ移動の検証（#2621）——出所を消す前に照合し、一致した項目だけ出所を消す。
//!
//! 守りたいのは「宛先が壊れたまま出所を消さない」こと。観測は出所 FS への削除呼び出し
//! （[`CallLog::DeleteItems`]）と、ジョブが書き出した一覧・Undo の材料で行う。

use super::super::{FileJob, JobContext, MoveJob, TransferSource};
use crate::domain::file_system::{
    FileItem, FileSystem, ProgressInfo, UnfinishedItem, UnfinishedKind,
};
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// 出所: フォルダー `C:\src\dir\{a,b}.txt` と単独の `C:\src\solo.txt`（どれも中身 "data"）。
fn source() -> Arc<MockFileSystem> {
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

/// 宛先。`corrupt` に挙げた着地だけ、読み直すと違う中身（"datx"）を返す
/// （モックの書き込みは読み口へ反映されないので、記憶装置に届いたバイト列をここで決める）。
fn dest(corrupt: &[&str]) -> Arc<MockFileSystem> {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    for p in [
        "C:\\dest\\dir\\a.txt",
        "C:\\dest\\dir\\b.txt",
        "C:\\dest\\solo.txt",
    ] {
        let data: &[u8] = if corrupt.contains(&p) {
            b"datx"
        } else {
            b"data"
        };
        dest.set_read_data(PathBuf::from(p), data.to_vec());
    }
    dest
}

fn move_job(src: &Arc<MockFileSystem>, dest: &Arc<MockFileSystem>, verify: bool) -> MoveJob {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let items = [("C:\\src\\dir", "dir"), ("C:\\src\\solo.txt", "solo.txt")]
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
        verify,
    }
}

struct Ran {
    ok: bool,
    cancelled: bool,
    unfinished: Vec<UnfinishedItem>,
    move_source_retained: bool,
}

/// ジョブを 1 本走らせる。`cancel_on_verify` が真なら、照合の進捗が来た時点でキャンセルする。
fn run(job: &MoveJob, cancel_on_verify: bool) -> Ran {
    let cancel = AtomicBool::new(false);
    let progress = |info: ProgressInfo| {
        if cancel_on_verify
            && info.byte_scope == crate::domain::file_system::ByteProgressScope::Verify
        {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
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
    let unfinished = ctx
        .transfer_report
        .borrow()
        .clone()
        .expect("転送ジョブは一覧の枠を必ず書き出すこと")
        .unfinished;
    let move_source_retained = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .is_some_and(|info| info.move_source_retained);
    Ran {
        ok: res.is_ok(),
        cancelled: matches!(res, Err(crate::domain::error::AppError::OperationCancelled)),
        unfinished,
        move_source_retained,
    }
}

/// 出所 FS へ削除を頼んだトップレベル（呼び出しをまたいで連結）。
fn deleted(src: &MockFileSystem) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = src
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(paths) => Some(paths),
            _ => None,
        })
        .flatten()
        .collect();
    out.sort();
    out
}

/// 宛先を読み直したか（照合が走ったか）。
fn read_back(dest: &MockFileSystem) -> bool {
    dest.get_calls()
        .iter()
        .any(|c| matches!(c, CallLog::OpenRead(_)))
}

/// 単独ファイルの宛先が壊れていたら、その出所は消さない。一致したフォルダーは消す。
///
/// 照合の結果で削除を絞らない変異（今までどおり運べた全部を消す）で落ちる。一覧には
/// 「不一致」の行が載り、出所が残ったことを Undo の材料にも印す（可逆 Move として記録しない）。
#[test]
fn move_verify_mismatch_keeps_the_source() {
    let src = source();
    let dest = dest(&["C:\\dest\\solo.txt"]);
    let ran = run(&move_job(&src, &dest, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&src), vec![PathBuf::from("C:\\src\\dir")]);
    let rows: Vec<(PathBuf, UnfinishedKind)> = ran
        .unfinished
        .iter()
        .map(|u| (u.src.clone(), u.kind.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![(
            PathBuf::from("C:\\src\\solo.txt"),
            UnfinishedKind::VerifyMismatch
        )]
    );
    assert!(
        ran.move_source_retained,
        "出所を残したのに可逆 Move として記録しうる"
    );
}

/// すべて一致すれば、今までの移動と同じく全部の出所を消し、一覧は空。
#[test]
fn move_verify_match_deletes_the_source() {
    let src = source();
    let dest = dest(&[]);
    let ran = run(&move_job(&src, &dest, true), false);

    assert!(ran.ok);
    assert!(read_back(&dest), "検証 ON なのに照合していない");
    assert_eq!(
        deleted(&src),
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt")
        ]
    );
    assert!(ran.unfinished.is_empty(), "{:?}", ran.unfinished);
    assert!(!ran.move_source_retained);
}

/// フォルダーの子が 1 件でも不一致なら、一致した兄弟ごとフォルダーの出所を残す。
///
/// 削除はトップレベル単位なので、問題の行をファイル単位でしか見ない変異（子の不一致を
/// トップレベルへ結ばない）で、壊れた子を含むフォルダーが消える。
#[test]
fn move_verify_keeps_the_whole_folder_when_one_child_mismatches() {
    let src = source();
    let dest = dest(&["C:\\dest\\dir\\b.txt"]);
    let ran = run(&move_job(&src, &dest, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&src), vec![PathBuf::from("C:\\src\\solo.txt")]);
    assert_eq!(ran.unfinished.len(), 1, "{:?}", ran.unfinished);
    assert_eq!(ran.unfinished[0].src, PathBuf::from("C:\\src\\dir\\b.txt"));
    assert_eq!(ran.unfinished[0].top_src, PathBuf::from("C:\\src\\dir"));
    assert!(ran.move_source_retained);
}

/// 照合の途中でキャンセルしたら、照合を終えていない項目の出所は 1 件も消さない。
///
/// キャンセルを「問題なし」と読む変異（`verified` を見ない）で、照合していない出所が消える。
#[test]
fn move_verify_cancelled_keeps_unverified_sources() {
    let src = source();
    let dest = dest(&[]);
    let ran = run(&move_job(&src, &dest, true), true);

    assert!(ran.cancelled);
    assert!(deleted(&src).is_empty(), "{:?}", deleted(&src));
    assert!(ran.move_source_retained);
}

/// 検証 OFF の移動は今までどおり: 宛先を読み直さず、壊れていても全部の出所を消す。
#[test]
fn move_without_verify_is_unchanged() {
    let src = source();
    let dest = dest(&["C:\\dest\\solo.txt"]);
    let ran = run(&move_job(&src, &dest, false), false);

    assert!(ran.ok);
    assert!(!read_back(&dest), "検証しないのに宛先を読んだ");
    assert_eq!(
        deleted(&src),
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt")
        ]
    );
    assert!(ran.unfinished.is_empty());
}

fn issue(src: &str, top: &str) -> UnfinishedItem {
    UnfinishedItem {
        src: PathBuf::from(src),
        name: String::new(),
        top_src: PathBuf::from(top),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::VerifyMismatch,
        landed_name: None,
    }
}

/// 問題の行は `top_src` でトップレベルへ結ぶ（パスの包含では結ばない）。
///
/// フラット id 系では子 `gdrive://CHILD` が親 `gdrive://PARENT` の下に見えないので、
/// `src` の包含で探す変異はフォルダーを消す側へ倒れる。
#[test]
fn sources_cleared_by_verify_ties_rows_by_top_src() {
    let copied = vec![
        PathBuf::from("gdrive://PARENT"),
        PathBuf::from("gdrive://SOLO"),
    ];
    let (clear, keep) = super::super::jobs::sources_cleared_by_verify_for_test(
        copied,
        &[issue("gdrive://CHILD", "gdrive://PARENT")],
        true,
    );
    assert_eq!(clear, vec![PathBuf::from("gdrive://SOLO")]);
    assert_eq!(keep, vec![PathBuf::from("gdrive://PARENT")]);
}

/// 照合を終えていなければ全部残す。
#[test]
fn sources_cleared_by_verify_keeps_everything_when_unverified() {
    let copied = vec![PathBuf::from("C:\\a"), PathBuf::from("C:\\b")];
    let (clear, keep) =
        super::super::jobs::sources_cleared_by_verify_for_test(copied.clone(), &[], false);
    assert!(clear.is_empty());
    assert_eq!(keep, copied);
}

/// ネイティブ転送の腕（出所と宛先が同じインスタンス）。`C:\src\{a,b}.txt` を `C:\dest` へ。
/// `rewrites` はボリュームをまたぐか、`corrupt` は読み直すと違う中身を返す着地。
fn native_fs(rewrites: bool, reports_pairs: bool, corrupt: &[&str]) -> Arc<MockFileSystem> {
    // 着地を返す（ローカル FS のシェル転送の捕捉相当）。返さないと「着いた」項目が 0 件になる。
    let fs = Arc::new(
        MockFileSystem::new(vec!["C:\\src\\a.txt", "C:\\src\\b.txt", "C:\\dest"])
            .capture_transfer_dests(),
    );
    *fs.native_move_rewrites.lock().unwrap() = rewrites;
    *fs.reports_verify_pairs.lock().unwrap() = reports_pairs;
    for p in ["C:\\src\\a.txt", "C:\\src\\b.txt"] {
        fs.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    for p in ["C:\\dest\\a.txt", "C:\\dest\\b.txt"] {
        let data: &[u8] = if corrupt.contains(&p) {
            b"datx"
        } else {
            b"data"
        };
        fs.set_read_data(PathBuf::from(p), data.to_vec());
    }
    fs
}

fn native_move_job(fs: &Arc<MockFileSystem>, verify: bool) -> MoveJob {
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let items = [("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")]
        .into_iter()
        .map(|(path, name)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from(path),
            name: name.to_string(),
            fs: fs_dyn.clone(),
            rel_dir: Vec::new(),
        })
        .collect();
    MoveJob {
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_dyn,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify,
    }
}

/// `(コピーを頼んだか, 移動を頼んだか)`。
fn native_calls(fs: &MockFileSystem) -> (bool, bool) {
    let calls = fs.get_calls();
    (
        calls.iter().any(|c| matches!(c, CallLog::CopyItems(..))),
        calls.iter().any(|c| matches!(c, CallLog::MoveItems(..))),
    )
}

/// ボリュームをまたぐネイティブ移動を検証つきで行うと、シェルの移動へ渡さずに
/// 「コピー → 照合 → 一致した出所だけ削除」に割る。
///
/// 割らない変異（`move_items` へ渡す）では照合の前に出所が消え、不一致の `b.txt` も消える。
#[test]
fn rewriting_native_move_routes_through_copy_verify_delete() {
    let fs = native_fs(true, true, &["C:\\dest\\b.txt"]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(native_calls(&fs), (true, false), "コピーに割っていない");
    assert_eq!(deleted(&fs), vec![PathBuf::from("C:\\src\\a.txt")]);
    let rows: Vec<(PathBuf, UnfinishedKind)> = ran
        .unfinished
        .iter()
        .map(|u| (u.src.clone(), u.kind.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![(
            PathBuf::from("C:\\src\\b.txt"),
            UnfinishedKind::VerifyMismatch
        )]
    );
    assert!(ran.move_source_retained);
}

/// 同じボリュームの中の移動は中身を書き直さないので、検証つきでもシェルの移動のまま
/// （照合しない）。
#[test]
fn native_move_within_a_volume_is_not_verified() {
    let fs = native_fs(false, true, &["C:\\dest\\b.txt"]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(native_calls(&fs), (false, true));
    assert!(!read_back(&fs), "付け替えなのに照合した");
}

/// 検証 OFF なら、ボリュームをまたいでも今までどおりシェルの移動へ渡す。
#[test]
fn rewriting_native_move_without_verify_is_unchanged() {
    let fs = native_fs(true, true, &[]);
    let ran = run(&native_move_job(&fs, false), false);

    assert!(ran.ok);
    assert_eq!(native_calls(&fs), (false, true));
    assert!(deleted(&fs).is_empty(), "シェルの移動に任せず自分で消した");
}

/// 対を控えられなかったら照合できない——全部を「未検証」として出所を残す（安全側）。
///
/// `None` を「問題なし」と読む変異で、照合していない出所が消える。
#[test]
fn rewriting_native_move_without_pairs_keeps_every_source() {
    let fs = native_fs(true, false, &[]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert!(deleted(&fs).is_empty(), "{:?}", deleted(&fs));
    assert_eq!(ran.unfinished.len(), 2, "{:?}", ran.unfinished);
    assert!(
        ran.unfinished
            .iter()
            .all(|u| u.kind == UnfinishedKind::NotVerified)
    );
    assert!(ran.move_source_retained);
}

/// シェルのコピーが項目別に「運ばれなかった」と返した頂点（フォルダーの子のスキップ等）は、
/// 照合が通っても出所を消さない。
///
/// 運ばれなかった行で絞らない変異で、子をスキップしたフォルダーの出所が消える（スキップした
/// 子は宛先に無いので、出所と一緒に失われる）。
#[test]
fn rewriting_native_move_keeps_a_top_with_an_untransferred_child() {
    let fs = native_fs(true, true, &[]);
    fs.copy_unfinished.lock().unwrap().push(UnfinishedItem {
        src: PathBuf::from("C:\\src\\b.txt\\child"),
        name: "child".into(),
        top_src: PathBuf::from("C:\\src\\b.txt"),
        rel_dir: vec!["b.txt".into()],
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    });
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&fs), vec![PathBuf::from("C:\\src\\a.txt")]);
    assert!(ran.move_source_retained);
}

/// 着地にも運ばれなかった行にも現れない頂点（無人モードが宛先の同名フォルダーへ降りた）は、
/// 出所を残したことを印し、一覧に出す（PR#2621 セルフレビュー）。
///
/// 着いた頂点だけを見る変異では、出所が丸ごと残ったのにジョブは「成功・一覧なし」で終わる。
#[test]
fn rewriting_native_move_reports_a_descended_top() {
    let fs = native_fs(true, true, &[]);
    *fs.copy_dests_override.lock().unwrap() = Some(vec![
        crate::domain::file_system::TransferDest {
            src: PathBuf::from("C:\\src\\a.txt"),
            dest: PathBuf::from("C:\\dest\\a.txt"),
            overwrote: false,
        },
        crate::domain::file_system::TransferDest {
            src: PathBuf::from("C:\\src\\b.txt\\child"),
            dest: PathBuf::from("C:\\dest\\b.txt\\child"),
            overwrote: false,
        },
    ]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&fs), vec![PathBuf::from("C:\\src\\a.txt")]);
    assert!(
        ran.unfinished.iter().any(
            |u| u.src.as_path() == std::path::Path::new("C:\\src\\b.txt")
                && u.kind == UnfinishedKind::NotVerified
        ),
        "{:?}",
        ran.unfinished
    );
    assert!(ran.move_source_retained);
}

/// シェルのコピーが失敗したら 1 件も消さず、ジョブは失敗で返る。
#[test]
fn rewriting_native_move_copy_failure_deletes_nothing() {
    let fs = native_fs(true, true, &[]);
    fs.set_error(PathBuf::from("C:\\src\\b.txt"), "boom".into());
    let ran = run(&native_move_job(&fs, true), false);

    assert!(!ran.ok);
    assert!(deleted(&fs).is_empty(), "{:?}", deleted(&fs));
}

/// ストリーミングの移動は**グループごとに**照合してから消す。後ろのグループの転送が失敗しても、
/// 先のグループの照合済みの出所は消えている。
///
/// 照合と削除をループの外（全グループの後）へ出す変異では、グループ 2 の失敗の `?` で
/// グループ 1 の出所を消す時機が無くなる。
#[test]
fn streaming_move_verifies_and_deletes_per_group() {
    let src1 = Arc::new(MockFileSystem::new(vec!["C:\\s1\\a.txt"]));
    src1.set_read_data(PathBuf::from("C:\\s1\\a.txt"), b"data".to_vec());
    let src2 = Arc::new(MockFileSystem::new(vec!["C:\\s2\\b.txt"]));
    src2.get_item_errors
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\s2\\b.txt"), "boom".into());
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    dest.set_read_data(PathBuf::from("C:\\dest\\a.txt"), b"data".to_vec());

    let source = |path: &str, name: &str, fs: &Arc<MockFileSystem>| {
        let fs: Arc<dyn FileSystem> = fs.clone();
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from(path),
            name: name.to_string(),
            fs,
            rel_dir: Vec::new(),
        }
    };
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
        items: vec![
            source("C:\\s1\\a.txt", "a.txt", &src1),
            source("C:\\s2\\b.txt", "b.txt", &src2),
        ],
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: true,
    };
    let ran = run(&job, false);

    assert!(!ran.ok, "グループ 2 の失敗が伝わっていない");
    assert!(read_back(&dest), "グループ 1 を照合していない");
    assert_eq!(deleted(&src1), vec![PathBuf::from("C:\\s1\\a.txt")]);
    assert!(deleted(&src2).is_empty(), "{:?}", deleted(&src2));
}
