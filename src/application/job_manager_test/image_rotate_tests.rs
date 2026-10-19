//! 画像回転ジョブ（#2016）。WIC は使わず、`ImageRotator` のスタブで振り分けと集計を見る。

use super::super::*;
use crate::application::image_rotate::{ImageRotator, QuarterTurn, RotateMode, RotateResult};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// パスごとに返す結果を決められ、呼ばれた (path, turn, mode) を記録するスタブ。
struct StubRotator {
    results: Mutex<HashMap<PathBuf, Result<RotateResult, String>>>,
    calls: Mutex<Vec<(PathBuf, QuarterTurn, RotateMode)>>,
}

impl StubRotator {
    fn new(results: Vec<(&str, Result<RotateResult, String>)>) -> Arc<Self> {
        Arc::new(Self {
            results: Mutex::new(
                results
                    .into_iter()
                    .map(|(p, r)| (PathBuf::from(p), r))
                    .collect(),
            ),
            calls: Mutex::new(Vec::new()),
        })
    }
}

impl ImageRotator for StubRotator {
    fn rotate(
        &self,
        path: &Path,
        turn: QuarterTurn,
        mode: RotateMode,
    ) -> Result<RotateResult, AppError> {
        self.calls
            .lock()
            .unwrap()
            .push((path.to_path_buf(), turn, mode));
        match self.results.lock().unwrap().get(path).cloned() {
            Some(Ok(r)) => Ok(r),
            Some(Err(m)) => Err(AppError::ImageRotateFailed(m)),
            None => panic!("スタブに結果が無い: {}", path.display()),
        }
    }
}

fn target(name: &str) -> RotateTarget {
    RotateTarget {
        path: PathBuf::from(format!("C:/pics/{name}")),
        name: name.to_string(),
    }
}

fn rotated() -> Result<RotateResult, String> {
    Ok(RotateResult::Rotated { reencoded: false })
}

fn job(
    rotator: &Arc<StubRotator>,
    names: &[&str],
    mode: RotateMode,
) -> (RotateImagesJob, Arc<Mutex<RotateImagesOutcome>>) {
    let outcome = Arc::new(Mutex::new(RotateImagesOutcome::default()));
    let job = RotateImagesJob {
        items: names.iter().map(|n| target(n)).collect(),
        turn: QuarterTurn::Clockwise,
        mode,
        rotator: rotator.clone(),
        outcome: outcome.clone(),
    };
    (job, outcome)
}

/// ジョブを実行し、完了通知へ載せる `TransferUndoInfo` も返す。
fn run_with(
    job: &dyn FileJob,
    token: &AtomicBool,
    on_progress: &(dyn Fn(&ProgressInfo) + Send + Sync),
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let record = |info: ProgressInfo| on_progress(&info);
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    let info = ctx.transfer_undo.borrow().clone();
    (result, info)
}

fn run(job: &dyn FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    run_with(job, &AtomicBool::new(false), &|_| {})
}

/// 落ちる条件: 回したパスを入力順に記録しない／turn・mode を投入どおりに渡さない／
/// `TransferUndoInfo.items` が回したパスの対でない。
#[test]
fn rotates_each_item_and_records_rotated_paths() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", rotated()),
        ("C:/pics/b.png", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.png"], RotateMode::LosslessOnly);
    let (result, info) = run(&job);
    result.expect("全件成功");

    let expected = vec![
        PathBuf::from("C:/pics/a.jpg"),
        PathBuf::from("C:/pics/b.png"),
    ];
    assert_eq!(outcome.lock().unwrap().rotated, expected);
    let calls = r.calls.lock().unwrap();
    assert_eq!(
        *calls,
        vec![
            (
                expected[0].clone(),
                QuarterTurn::Clockwise,
                RotateMode::LosslessOnly
            ),
            (
                expected[1].clone(),
                QuarterTurn::Clockwise,
                RotateMode::LosslessOnly
            ),
        ]
    );
    let info = info.expect("TransferUndoInfo");
    assert!(info.changed_any && info.clean);
    assert_eq!(
        info.items,
        expected
            .iter()
            .map(|p| (p.clone(), p.clone()))
            .collect::<Vec<_>>()
    );
}

/// 落ちる条件: NeedsReencode / Unsupported を失敗扱いにする（UI が別に件数を出せなくなる）。
#[test]
fn needs_reencode_and_unsupported_are_not_failures() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", Ok(RotateResult::NeedsReencode)),
        ("C:/pics/b.gif", Ok(RotateResult::Unsupported)),
        ("C:/pics/c.png", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.gif", "c.png"], RotateMode::LosslessOnly);
    let (result, info) = run(&job);
    result.expect("振り分けは失敗でない");

    let o = outcome.lock().unwrap();
    assert_eq!(o.needs_reencode, vec![target("a.jpg")]);
    assert_eq!(o.unsupported, vec!["b.gif"]);
    assert_eq!(o.rotated, vec![PathBuf::from("C:/pics/c.png")]);
    assert!(info.unwrap().clean);
}

/// 落ちる条件: 部分失敗で `changed_any` を立てない（履歴に積まれず、直後の Z が無関係な操作を
/// 取り消す）／失敗した項目で後続を止める／回せた分を `items` に載せない。
#[test]
fn a_failure_is_skipped_and_reported_with_changed_any() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", Err("broken".into())),
        ("C:/pics/b.png", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.png"], RotateMode::LosslessOnly);
    let (result, info) = run(&job);

    match result.expect_err("部分失敗") {
        AppError::ImageNotRotated { names, cause, .. } => {
            assert_eq!(names, "a.jpg");
            assert!(
                matches!(*cause, AppError::ImageRotateFailed(_)),
                "{cause:?}"
            );
        }
        other => panic!("ImageNotRotated を期待: {other:?}"),
    }
    assert_eq!(
        outcome.lock().unwrap().rotated,
        vec![PathBuf::from("C:/pics/b.png")],
        "2 件目は回っている"
    );
    let info = info.expect("TransferUndoInfo");
    assert!(info.changed_any);
    assert!(!info.clean);
    assert_eq!(
        info.items,
        vec![(
            PathBuf::from("C:/pics/b.png"),
            PathBuf::from("C:/pics/b.png")
        )]
    );
}

/// 落ちる条件: 再エンコードした項目を `reencoded` に積まない／`rotated` から外す。
#[test]
fn reencoded_items_are_listed() {
    let r = StubRotator::new(vec![
        (
            "C:/pics/a.jpg",
            Ok(RotateResult::Rotated { reencoded: true }),
        ),
        ("C:/pics/b.png", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.png"], RotateMode::AllowReencode);
    run(&job).0.expect("成功");

    let o = outcome.lock().unwrap();
    assert_eq!(o.reencoded, vec!["a.jpg"]);
    assert_eq!(o.rotated.len(), 2, "再エンコードしたものも回した実体");
    assert_eq!(r.calls.lock().unwrap()[0].2, RotateMode::AllowReencode);
}

/// 落ちる条件: キャンセル後の項目に触れる／キャンセルで `Err(OperationCancelled)` を返さない。
#[test]
fn cancellation_stops_before_the_next_item() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", rotated()),
        ("C:/pics/b.jpg", rotated()),
        ("C:/pics/c.jpg", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.jpg", "c.jpg"], RotateMode::LosslessOnly);
    let token = AtomicBool::new(false);
    // 2 件目（添字 1）の着手の進捗でキャンセルする。着手済みの 2 件目までは回り、3 件目は触れない。
    let (result, info) = run_with(&job, &token, &|info| {
        if info.processed_items == 1 {
            token.store(true, Ordering::Relaxed);
        }
    });

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert_eq!(r.calls.lock().unwrap().len(), 2, "3 件目に触れた");
    assert_eq!(outcome.lock().unwrap().rotated.len(), 2);
    let info = info.unwrap();
    assert!(info.changed_any && !info.clean);
}
