//! The metadata full-scan job (`MetadataScanJob`, #1385).
//!
//! What is checked is **behavior as a job** — notifying the results exactly once on completion,
//! putting items that failed to resolve into the results as "no value" too (otherwise they remain
//! unscanned and a rescan keeps being submitted at every completion), and **notifying nothing if
//! canceled**.

use super::super::*;
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue, ViewId};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileType, ProgressInfo};
use crate::domain::item_metadata::ItemMetadata;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A test `MetadataScanNotifier` that records notifications.
#[derive(Default)]
struct RecordingNotifier {
    seen: Mutex<Vec<MetadataScanCompletion>>,
}

impl MetadataScanNotifier for RecordingNotifier {
    fn notify_metadata_scanned(&self, completion: MetadataScanCompletion) {
        self.seen.lock().unwrap().push(completion);
    }
}

/// A resolver that decides the result from the name. `boom` fails to resolve. If `cancel_after` is
/// specified, the cancellation token is raised at the moment that name is resolved (creating a
/// cancellation midway through the scan).
struct ScriptedResolver {
    cancel_after: Option<&'static str>,
    token: Arc<AtomicBool>,
    asked: Mutex<Vec<(String, RoleKind)>>,
}

impl RoleResolver for ScriptedResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        self.asked.lock().unwrap().push((item.name.clone(), kind));
        if self.cancel_after == Some(item.name.as_str()) {
            self.token.store(true, Ordering::Relaxed);
        }
        if item.name == "boom" {
            return Err(AppError::OperationCancelled);
        }
        let meta = ItemMetadata {
            title: Some(item.name.clone()),
            ..Default::default()
        };
        Ok(RoleValue::Metadata(Some(Arc::new(meta))))
    }

    /// `busy` is in use by another program (#3384); anything else is the default.
    fn read_metadata(
        &self,
        item: &RoleItem,
    ) -> Result<Option<ItemMetadata>, crate::domain::item_metadata::FileInUse> {
        if item.name == "busy" {
            return Err(crate::domain::item_metadata::FileInUse);
        }
        Ok(match self.resolve(item, RoleKind::Metadata) {
            Ok(RoleValue::Metadata(value)) => value.map(|m| (*m).clone()),
            _ => None,
        })
    }
}

fn target(stable_id: usize, name: &str) -> MetadataScanTarget {
    MetadataScanTarget {
        stable_id,
        source_path: PathBuf::from(format!(r"C:\{name}")),
        item: RoleItem {
            index: stable_id,
            path: PathBuf::from(format!(r"C:\{name}")),
            file_type: FileType::File,
            name: name.to_string(),
            is_virtual: false,
            thumb_size: 0,
            entry_fs: None,
            remote_icon_mime: None,
        },
        modified: None,
    }
}

fn run(job: &dyn FileJob, token: &AtomicBool) -> Result<(), AppError> {
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &|_| {};
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(41),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

fn scan_job(
    token: &Arc<AtomicBool>,
    cancel_after: Option<&'static str>,
    names: &[&str],
) -> (
    MetadataScanJob,
    Arc<RecordingNotifier>,
    Arc<ScriptedResolver>,
) {
    let notifier = Arc::new(RecordingNotifier::default());
    let resolver = Arc::new(ScriptedResolver {
        cancel_after,
        token: token.clone(),
        asked: Mutex::new(Vec::new()),
    });
    let job = MetadataScanJob {
        view_id: ViewId(9),
        targets: names
            .iter()
            .enumerate()
            .map(|(i, n)| target(i + 10, n))
            .collect(),
        resolver: resolver.clone(),
        notifier: notifier.clone(),
    };
    (job, notifier, resolver)
}

/// Resolves every target with `RoleKind::Metadata` and notifies the results **exactly once on
/// completion**, in submission order. Failed items are included in the results as "no value" too.
/// It is read-only, so it is not put on the Concurrent lane or the generic route.
#[test]
fn scan_job_notifies_once_with_every_target_in_order() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, resolver) = scan_job(&token, None, &["a", "boom", "c"]);

    assert_eq!(job.op_type(), file_op::METADATA_SCAN);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::METADATA_SCAN),
        file_op::CompletionRoute::Dedicated,
        "on the generic route, completion would re-enumerate every pane and the scan would be resubmitted"
    );
    assert!(run(&job, &token).is_ok());

    let seen = notifier.seen.lock().unwrap();
    assert_eq!(
        seen.len(),
        1,
        "results are not distributed in pieces midway"
    );
    let done = &seen[0];
    assert_eq!(done.job_id, JobId::from_raw(41));
    assert_eq!(done.view_id, ViewId(9));
    let ids: Vec<usize> = done.results.iter().map(|r| r.stable_id).collect();
    assert_eq!(ids, vec![10, 11, 12], "stable IDs stay in submission order");
    let titles: Vec<Option<&str>> = done
        .results
        .iter()
        .map(|r| r.metadata.as_ref().and_then(|m| m.title.as_deref()))
        .collect();
    assert_eq!(
        titles,
        vec![Some("a"), None, Some("c")],
        "a failed item has no value (if not included in the results it remains unscanned)"
    );
    assert!(
        resolver
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|(_, kind)| *kind == RoleKind::Metadata)
    );
}

/// If canceled midway through the scan, nothing is notified. Cancellation is checked **per item**,
/// so items after the cancellation are not even resolved.
#[test]
fn a_cancelled_scan_notifies_nothing_and_stops_resolving() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, resolver) = scan_job(&token, Some("b"), &["a", "b", "c", "d"]);

    assert!(run(&job, &token).is_ok());

    assert!(
        notifier.seen.lock().unwrap().is_empty(),
        "distributing the results of a canceled scan would put values onto the listing after navigation"
    );
    let asked: Vec<String> = resolver
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|(n, _)| n.clone())
        .collect();
    assert_eq!(
        asked,
        vec!["a", "b"],
        "items after the cancellation are not read"
    );
}

/// Nothing is notified even if canceled during the resolution of the last item (the check after
/// leaving the loop). A scan canceled before execution resolves not a single item.
#[test]
fn a_scan_cancelled_during_the_last_item_or_before_start_notifies_nothing() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, _) = scan_job(&token, Some("z"), &["a", "z"]);
    assert!(run(&job, &token).is_ok());
    assert!(notifier.seen.lock().unwrap().is_empty());

    let token = Arc::new(AtomicBool::new(true));
    let (job, notifier, resolver) = scan_job(&token, None, &["a"]);
    assert!(run(&job, &token).is_ok());
    assert!(notifier.seen.lock().unwrap().is_empty());
    assert!(resolver.asked.lock().unwrap().is_empty());
}

// ─── InfoMetadataJob (Details tab, #1507) ────────────────────────────────────

#[derive(Default)]
struct InfoRecorder {
    seen: Mutex<Vec<InfoMetadataPayload>>,
}

impl InfoMetadataNotifier for InfoRecorder {
    fn notify_info_metadata(&self, payload: InfoMetadataPayload) {
        self.seen.lock().unwrap().push(payload);
    }
}

fn info_job(
    token: &Arc<AtomicBool>,
    cancel_after: Option<&'static str>,
    name: &str,
) -> (InfoMetadataJob, Arc<InfoRecorder>) {
    let notifier = Arc::new(InfoRecorder::default());
    let job = InfoMetadataJob {
        target: crate::application::preview::PreviewTarget(7),
        item: target(0, name).item,
        resolver: Arc::new(ScriptedResolver {
            cancel_after,
            token: token.clone(),
            asked: Mutex::new(Vec::new()),
        }),
        notifier: notifier.clone(),
    };
    (job, notifier)
}

/// The Details tab job is `INFO_METADATA` (Concurrent, dedicated route) and notifies the result
/// once together with a generation. Even on failure it notifies with "no value".
#[test]
fn info_metadata_job_notifies_with_generation() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier) = info_job(&token, None, "a");
    assert_eq!(job.op_type(), file_op::INFO_METADATA);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert!(run(&job, &token).is_ok());
    {
        let seen = notifier.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].job_id, JobId::from_raw(41));
        assert_eq!(
            seen[0].target,
            crate::application::preview::PreviewTarget(7)
        );
        assert_eq!(
            seen[0].metadata.as_ref().and_then(|m| m.title.as_deref()),
            Some("a")
        );
    }

    let (job, notifier) = info_job(&token, None, "boom");
    assert!(run(&job, &token).is_ok());
    let seen = notifier.seen.lock().unwrap();
    assert_eq!(
        seen.len(),
        1,
        "notifies even on failure (the details do not remain in the pre-load state)"
    );
    assert!(seen[0].metadata.is_none() && !seen[0].in_use);

    let (job, notifier) = info_job(&token, None, "busy");
    assert!(run(&job, &token).is_ok());
    let seen = notifier.seen.lock().unwrap();
    assert!(seen[0].metadata.is_none() && seen[0].in_use);
}

/// Completion of the Details tab job uses the dedicated route. On the generic route, completion
/// would loop through listing refetch → selection reset → resubmission (the same as #795).
#[test]
fn info_metadata_completion_route_is_dedicated() {
    assert_eq!(
        file_op::completion_route(file_op::INFO_METADATA),
        file_op::CompletionRoute::Dedicated
    );
}

/// Nothing is notified if canceled before execution or during resolution.
#[test]
fn a_cancelled_info_metadata_job_notifies_nothing() {
    let token = Arc::new(AtomicBool::new(true));
    let (job, notifier) = info_job(&token, None, "a");
    assert!(run(&job, &token).is_ok());
    assert!(notifier.seen.lock().unwrap().is_empty());

    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier) = info_job(&token, Some("a"), "a");
    assert!(run(&job, &token).is_ok());
    assert!(
        notifier.seen.lock().unwrap().is_empty(),
        "a result canceled during resolution is discarded"
    );
}

// ─── InfoLinksJob (Details tab, #3373) ───────────────────────────────────────

use crate::domain::link::{LinkInfo, LinkInfoReader, LinkPointer, LinkTargetState, PointerKind};

#[derive(Default)]
struct LinksRecorder {
    seen: Mutex<Vec<InfoLinksPayload>>,
}

impl InfoLinksNotifier for LinksRecorder {
    fn notify_info_links(&self, payload: InfoLinksPayload) {
        self.seen.lock().unwrap().push(payload);
    }
}

/// Answers `info`, and records how many notifications had been sent when the target was checked.
struct ScriptedLinks {
    info: Option<LinkInfo>,
    /// Cancels while the target is being checked.
    cancel: Option<Arc<AtomicBool>>,
    notifier: Arc<LinksRecorder>,
    notified_before_check: Mutex<Option<usize>>,
}

impl LinkInfoReader for ScriptedLinks {
    fn read(&self, _path: &std::path::Path) -> Option<LinkInfo> {
        self.info.clone()
    }
    fn target_state(&self, _path: &std::path::Path) -> LinkTargetState {
        *self.notified_before_check.lock().unwrap() =
            Some(self.notifier.seen.lock().unwrap().len());
        if let Some(token) = &self.cancel {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        LinkTargetState::Missing
    }
}

fn links_job(
    info: Option<LinkInfo>,
    cancel: Option<Arc<AtomicBool>>,
) -> (InfoLinksJob, Arc<LinksRecorder>, Arc<ScriptedLinks>) {
    let notifier = Arc::new(LinksRecorder::default());
    let reader = Arc::new(ScriptedLinks {
        info,
        cancel,
        notifier: notifier.clone(),
        notified_before_check: Mutex::new(None),
    });
    let job = InfoLinksJob {
        target: crate::application::preview::PreviewTarget(7),
        path: PathBuf::from(r"C:\link"),
        reader: reader.clone(),
        notifier: notifier.clone(),
    };
    (job, notifier, reader)
}

fn pointer_info() -> Option<LinkInfo> {
    Some(LinkInfo {
        pointer: Some(LinkPointer {
            kind: PointerKind::Junction,
            target: PathBuf::from(r"C:\target"),
            state: None,
        }),
        ..Default::default()
    })
}

/// The target of a link is told before it is checked (the check can take tens of seconds).
#[test]
fn info_links_job_reports_the_target_before_checking_it() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, reader) = links_job(pointer_info(), None);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(job.op_type()),
        file_op::CompletionRoute::Dedicated
    );
    assert!(run(&job, &token).is_ok());
    assert_eq!(*reader.notified_before_check.lock().unwrap(), Some(1));
    let seen = notifier.seen.lock().unwrap();
    let states: Vec<_> = seen
        .iter()
        .map(|p| {
            let pointer = p.info.as_ref().and_then(|i| i.pointer.as_ref());
            (p.finished, pointer.and_then(|p| p.state))
        })
        .collect();
    assert_eq!(
        states,
        [(false, None), (true, Some(LinkTargetState::Missing))]
    );
}

/// An item that points nowhere is notified once, without checking a target.
#[test]
fn info_links_job_without_a_target_notifies_once() {
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, reader) = links_job(None, None);
    assert!(run(&job, &token).is_ok());
    assert_eq!(*reader.notified_before_check.lock().unwrap(), None);
    let seen = notifier.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].finished && seen[0].info.is_none());
}

#[test]
fn a_cancelled_info_links_job_notifies_nothing() {
    let token = Arc::new(AtomicBool::new(true));
    let (job, notifier, _) = links_job(pointer_info(), None);
    assert!(run(&job, &token).is_ok());
    assert!(notifier.seen.lock().unwrap().is_empty());

    // Canceled while waiting for the target: nothing follows the first notification.
    let token = Arc::new(AtomicBool::new(false));
    let (job, notifier, _) = links_job(pointer_info(), Some(token.clone()));
    assert!(run(&job, &token).is_ok());
    assert_eq!(notifier.seen.lock().unwrap().len(), 1);
}
