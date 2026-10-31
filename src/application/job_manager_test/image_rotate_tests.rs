//! The image rotation job (#2016). WIC is not used; dispatching and tallying are checked with a
//! stub `ImageRotator`.

use super::super::*;
use crate::application::image_rotate::{ImageRotator, QuarterTurn, RotateMode, RotateResult};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A stub whose result can be set per path and which records the (path, turn, mode) it was called
/// with.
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
            None => panic!("the stub has no result: {}", path.display()),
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

/// Runs the job and also returns the `TransferUndoInfo` carried in the completion notification.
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

/// Fails when: the rotated paths are not recorded in input order / turn and mode are not passed as
/// submitted / `TransferUndoInfo.items` is not the pair of the rotated path.
#[test]
fn rotates_each_item_and_records_rotated_paths() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", rotated()),
        ("C:/pics/b.png", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.png"], RotateMode::LosslessOnly);
    let (result, info) = run(&job);
    result.expect("all items succeed");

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

/// Fails when: NeedsReencode / Unsupported is treated as a failure (the UI can no longer show the
/// counts separately).
#[test]
fn needs_reencode_and_unsupported_are_not_failures() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", Ok(RotateResult::NeedsReencode)),
        ("C:/pics/b.gif", Ok(RotateResult::Unsupported)),
        ("C:/pics/c.png", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.gif", "c.png"], RotateMode::LosslessOnly);
    let (result, info) = run(&job);
    result.expect("dispatching is not a failure");

    let o = outcome.lock().unwrap();
    assert_eq!(o.needs_reencode, vec![target("a.jpg")]);
    assert_eq!(o.unsupported, vec!["b.gif"]);
    assert_eq!(o.rotated, vec![PathBuf::from("C:/pics/c.png")]);
    assert!(info.unwrap().clean);
}

/// Fails when: `changed_any` is not set on a partial failure (nothing is pushed onto the history,
/// and an immediately following Z undoes an unrelated operation) / a failed item stops the
/// following ones / the items that could be rotated are not carried in `items`.
#[test]
fn a_failure_is_skipped_and_reported_with_changed_any() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", Err("broken".into())),
        ("C:/pics/b.png", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.png"], RotateMode::LosslessOnly);
    let (result, info) = run(&job);

    match result.expect_err("partial failure") {
        AppError::ImageNotRotated { names, cause, .. } => {
            assert_eq!(names, "a.jpg");
            assert!(
                matches!(*cause, AppError::ImageRotateFailed(_)),
                "{cause:?}"
            );
        }
        other => panic!("expected ImageNotRotated: {other:?}"),
    }
    assert_eq!(
        outcome.lock().unwrap().rotated,
        vec![PathBuf::from("C:/pics/b.png")],
        "the 2nd item was rotated"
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

/// Fails when: a re-encoded item is not pushed into `reencoded` / is dropped from `rotated`.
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
    run(&job).0.expect("success");

    let o = outcome.lock().unwrap();
    assert_eq!(o.reencoded, vec!["a.jpg"]);
    assert_eq!(
        o.rotated.len(),
        2,
        "re-encoded items are also entities that were rotated"
    );
    assert_eq!(r.calls.lock().unwrap()[0].2, RotateMode::AllowReencode);
}

/// Fails when: an item after cancellation is touched / cancellation does not return
/// `Err(OperationCancelled)`.
#[test]
fn cancellation_stops_before_the_next_item() {
    let r = StubRotator::new(vec![
        ("C:/pics/a.jpg", rotated()),
        ("C:/pics/b.jpg", rotated()),
        ("C:/pics/c.jpg", rotated()),
    ]);
    let (job, outcome) = job(&r, &["a.jpg", "b.jpg", "c.jpg"], RotateMode::LosslessOnly);
    let token = AtomicBool::new(false);
    // Cancel on the progress of starting the 2nd item (index 1). Up to the already-started 2nd item
    // is rotated, and the 3rd is not touched.
    let (result, info) = run_with(&job, &token, &|info| {
        if info.processed_items == 1 {
            token.store(true, Ordering::Relaxed);
        }
    });

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert_eq!(r.calls.lock().unwrap().len(), 2, "the 3rd item was touched");
    assert_eq!(outcome.lock().unwrap().rotated.len(), 2);
    let info = info.unwrap();
    assert!(info.changed_any && !info.clean);
}
