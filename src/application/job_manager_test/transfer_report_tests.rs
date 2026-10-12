//! 運ばれなかった項目が完了通知まで届くこと（#1904）。
//!
//! Issue が守りたいのは「無人モードは確認で止まらない代わりに、後からまとめて確認できる」。
//! そこが成立しているかは**ジョブの中の変数**では測れない——通知に載って初めて UI が
//! 一覧を出せるので、`JobContext` の出力枠と `notify_complete` の両方で見る。

use super::super::{
    CopyJob, FileJob, JobContext, JobManager, MoveJob, TransferBehavior, TransferSource,
};
use crate::domain::file_system::{FileSystem, ProgressInfo, UnfinishedKind};
use crate::domain::job_ui::{OverwriteChoice, UnattendedPolicy};
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn srcs(items: Vec<(PathBuf, String, Arc<dyn FileSystem>)>) -> Vec<TransferSource> {
    items
        .into_iter()
        .map(|(path, name, fs)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path,
            name,
            fs,
            rel_dir: Vec::new(),
        })
        .collect()
}

/// ジョブを 1 本走らせ、`(成功したか, 一覧)` を返す。
fn run(job: Box<dyn FileJob>, choice: OverwriteChoice) -> (bool, Vec<(PathBuf, UnfinishedKind)>) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(choice);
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
        .borrow()
        .clone()
        .expect("転送ジョブは一覧の枠を必ず書き出すこと（空でも `Some`）");
    let items = report
        .unfinished
        .into_iter()
        .map(|u| (u.src, u.kind))
        .collect();
    (res.is_ok(), items)
}

/// 出所に 2 件、宛先には片方だけが既にある状態を組む（＝そこだけ衝突する）。
fn conflicting_pair() -> (Arc<dyn FileSystem>, Arc<dyn FileSystem>, PathBuf, PathBuf) {
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\dest\\dup.txt"]));

    let src_inner = MockFileSystem::new(vec![]);
    let dup = PathBuf::from("C:\\src\\dup.txt");
    let fresh = PathBuf::from("C:\\src\\fresh.txt");
    src_inner.set_read_data(dup.clone(), b"dup".to_vec());
    src_inner.set_read_data(fresh.clone(), b"fresh".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    (src_fs, dest_fs, dup, fresh)
}

fn copy_job(
    src_fs: &Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    dup: PathBuf,
    fresh: PathBuf,
) -> CopyJob {
    CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (dup, "dup.txt".into(), src_fs.clone()),
            (fresh, "fresh.txt".into(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        verify: false,
    }
}

/// **スキップした項目が一覧に載る。** ここが空だと「まとめて確認できる」という約束を、
/// いちばん起きやすい場面（衝突してスキップ）で裏切る。
#[test]
fn a_skipped_item_reaches_the_report() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = copy_job(&src_fs, dest_fs, dup.clone(), fresh);
    let (ok, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(ok, "スキップは失敗ではない");
    assert_eq!(
        items,
        vec![(dup, UnfinishedKind::Skipped)],
        "スキップした項目だけが載ること"
    );
}

/// **運べた項目は載らない。** 全部載せると一覧が転送のログになり、「運ばれなかったもの」
/// という一覧の意味が消える。
#[test]
fn a_transferred_item_is_absent_from_the_report() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = copy_job(&src_fs, dest_fs, dup, fresh.clone());
    let (_, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(
        !items.iter().any(|(src, _)| src == &fresh),
        "運べた項目が一覧に混ざっている: {items:?}"
    );
}

/// **上書きした転送でも一覧の枠は出る。** Undo の記録（`transfer_undo`）は上書きが 1 件でも
/// あれば非可逆として落ちるので、そちらに相乗りさせていると一覧まで道連れになる。
/// 枠の有無は `run` の `expect` が測っている。
#[test]
fn overwriting_does_not_suppress_the_report() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = copy_job(&src_fs, dest_fs, dup, fresh);
    let (ok, items) = run(Box::new(job), OverwriteChoice::Overwrite);
    assert!(ok);
    assert!(items.is_empty(), "全部運べたなら一覧は空: {items:?}");
}

/// move でも同じように載る。**コピーだけに配線して移動を忘れる**のがこの手の追加でいちばん
/// 起きる漏れで、移動は「出所が残ったのか消えたのか」が絡むぶん一覧の必要性が高い。
#[test]
fn a_move_reports_its_skipped_items_too() {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let job = MoveJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (dup.clone(), "dup.txt".into(), src_fs.clone()),
            (fresh, "fresh.txt".into(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };
    let (ok, items) = run(Box::new(job), OverwriteChoice::Skip);
    assert!(ok);
    assert_eq!(items, vec![(dup, UnfinishedKind::Skipped)]);
}

/// 完了通知まで運ぶ。**`JobContext` に書けていることは、届いていることの証明にならない**
/// ——`run_job` が取り出して通知へ載せるところまで見る（在ること≠届くこと）。
///
/// 方針は無人モードで与える（確認ダイアログを出さずに答えが決まる）。**この Issue が
/// 支えている経路そのもの**で、確認で止まらない代わりに外した項目が後から確認できなければ
/// ならない。
fn reports_for(
    policy: UnattendedPolicy,
) -> Vec<Option<crate::application::job_manager::TransferReport>> {
    let (src_fs, dest_fs, dup, fresh) = conflicting_pair();
    let notifier = Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new());
    let manager = JobManager::new(notifier.clone());
    manager.request_copy_items(
        srcs(vec![
            (dup, "dup.txt".into(), src_fs.clone()),
            (fresh, "fresh.txt".into(), src_fs.clone()),
        ]),
        PathBuf::from("C:\\dest"),
        dest_fs,
        None,
        TransferBehavior {
            unattended: Some(policy),
            ..Default::default()
        },
    );
    notifier.wait_for_completion_count(1);
    let reports = notifier.transfer_reports.lock().unwrap();
    reports.clone()
}

/// **報せることがある転送は通知に載る。** ここが届かないと、ジョブが集めた一覧は
/// どこにも出ないまま捨てられる。
#[test]
fn a_non_empty_report_reaches_the_notifier() {
    let reports = reports_for(UnattendedPolicy::Skip);
    assert_eq!(reports.len(), 1);
    let report = reports[0]
        .as_ref()
        .expect("スキップがあった転送は通知に一覧を載せること");
    assert_eq!(
        report
            .unfinished
            .iter()
            .map(|u| u.src.clone())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("C:\\src\\dup.txt")]
    );
}

/// **空の一覧は完了通知に載らない。** 受け取り側が「`Some` なら一覧を出す」と書けるように、
/// 報せることが無い転送は `None` で届く——ここが `Some(空)` だと、**衝突が 1 件も無い
/// ふつうのコピーのたびに空のダイアログが出る**。
#[test]
fn an_empty_report_is_not_delivered_to_the_notifier() {
    let reports = reports_for(UnattendedPolicy::Overwrite);
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].is_none(),
        "運ばれなかった項目が無い転送は通知に一覧を載せないこと"
    );
}
