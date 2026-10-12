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
