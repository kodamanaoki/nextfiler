//! Verification of `DuplicateNameResolveJob` (#1087).
//!
//! The unique-name resolution for duplicates has been moved off the UI thread. The decision
//! (`name_exists`) becomes a synchronous HTTP call via `block_on_async` on a cloud FS, and it is a
//! search that rules out the existing `foo~1`, `foo~2` … one at a time, so the more often the same
//! item is duplicated, the more round trips it takes. Here we check that the job
//!
//! - numbers names with the decision matching the FS capability (`exists` for hierarchical ones,
//!   `resolve_existing` for flat-ID ones)
//! - does not notify for a stale (already cancelled) request
//!
//! The name generation rules themselves are covered by the tests of `application::unique_name`.

use crate::application::job_manager::{
    DuplicateNameResolveJob, DuplicateNameResolveRequest, DuplicateNameResolvedNotifier,
    DuplicateNameResolvedPayload, FileJob, JobContext, JobId, JobLane, file_op,
};
use crate::application::roles_updater::ViewId;
use crate::domain::job_ui::NoopJobUiDelegate;
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// A `DuplicateNameResolvedNotifier` that receives the completion notification.
#[derive(Default)]
struct CapturingNotifier(Mutex<Vec<DuplicateNameResolvedPayload>>);

impl DuplicateNameResolvedNotifier for CapturingNotifier {
    fn notify_duplicate_name_resolved(&self, payload: DuplicateNameResolvedPayload) {
        self.0.lock().unwrap().push(payload);
    }
}

fn noop_progress(_: crate::domain::file_system::ProgressInfo) {}

/// Runs the job on its own (without going through a worker thread) and returns the payloads that
/// reached the UI.
fn run_job(
    fs: Arc<dyn crate::domain::FileSystem>,
    dest_dir: &str,
    display_name: &str,
    cancelled: bool,
) -> Vec<DuplicateNameResolvedPayload> {
    let token = AtomicBool::new(cancelled);
    run_job_with_token(fs, dest_dir, &[display_name], &token)
}

/// Runs the job with a cancellation token prepared by the caller (to create the situation where it
/// is cancelled **midway through** the resolution). Multiple targets can be passed (#1427). A thin
/// wrapper for the case where all items share the same `dest_dir`.
fn run_job_with_token(
    fs: Arc<dyn crate::domain::FileSystem>,
    dest_dir: &str,
    display_names: &[&str],
    token: &AtomicBool,
) -> Vec<DuplicateNameResolvedPayload> {
    run_job_multi_dest(
        fs,
        &display_names
            .iter()
            .map(|name| (dest_dir, *name))
            .collect::<Vec<_>>(),
        token,
    )
}

/// Runs the job giving each item a different `dest_dir` (#2261). `items` is
/// `(duplicate destination, display name)`.
fn run_job_multi_dest(
    fs: Arc<dyn crate::domain::FileSystem>,
    items: &[(&str, &str)],
    token: &AtomicBool,
) -> Vec<DuplicateNameResolvedPayload> {
    let notifier = Arc::new(CapturingNotifier::default());
    let job = DuplicateNameResolveJob {
        request: DuplicateNameResolveRequest {
            pane_index: 0,
            view_id: ViewId(1),
            items: items
                .iter()
                .map(|(dest_dir, name)| {
                    (
                        PathBuf::from(dest_dir).join(name),
                        name.to_string(),
                        crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(
                            dest_dir,
                        )),
                    )
                })
                .collect(),
            fs,
            series: None,
        },
        duplicate_name_notifier: notifier.clone(),
    };
    assert_eq!(job.op_type(), file_op::RESOLVE_DUPLICATE_NAME);
    // A read-only kind that comes with no progress dialog. If it were put on the Exclusive lane, the
    // input dialog would not open until a running copy or the like finished.
    assert_eq!(job.lane(), JobLane::Concurrent);

    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(7),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    assert!(job.execute(&ctx).is_ok());
    let mut captured = notifier.0.lock().unwrap();
    std::mem::take(&mut *captured)
}

#[test]
fn resolves_next_free_name_on_hierarchical_fs() {
    // Hierarchical ones (local/Dropbox/SMB) are decided with `exists`. The existing `foo~1.txt` must
    // be avoided.
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir\\foo.txt",
        "C:\\dir\\foo~1.txt",
    ]));
    let payloads = run_job(fs, "C:\\dir", "foo.txt", false);
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].items.len(), 1);
    assert!(
        payloads[0].approved_listing.is_none(),
        "normal mode must not mark it as approved"
    );
    assert_eq!(payloads[0].items[0].new_name, "foo~2.txt");
    // The submitter's identifier and the duplicate destination are carried as is (needed by the
    // receiver for the staleness check and for submission).
    assert_eq!(payloads[0].job_id, JobId::from_raw(7));
    assert_eq!(payloads[0].view_id, ViewId(1));
    assert_eq!(
        payloads[0].items[0].dest_dir,
        crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\dir"))
    );
    assert_eq!(payloads[0].items[0].display_name, "foo.txt");
    assert_eq!(
        payloads[0].items[0].source,
        PathBuf::from("C:\\dir").join("foo.txt")
    );
}

/// #2677: Sequence mode expands one item into as many names as the duplicate count, and carries the
/// list as of approval.
#[test]
fn series_mode_expands_one_item_into_count_names_and_is_pre_approved() {
    use crate::application::job_manager::DuplicateSeries;
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir\\a~1.txt",
        "C:\\dir\\a~2.txt",
    ]));
    let notifier = Arc::new(CapturingNotifier::default());
    let dest = crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\dir"));
    let job = DuplicateNameResolveJob {
        request: DuplicateNameResolveRequest {
            pane_index: 0,
            view_id: ViewId(1),
            items: vec![(
                PathBuf::from("C:\\dir").join("a.txt"),
                "a.txt".to_string(),
                dest.clone(),
            )],
            fs,
            series: Some(DuplicateSeries {
                first_name: "a~1.txt".to_string(),
                count: 3,
                listing: dest.clone(),
            }),
        },
        duplicate_name_notifier: notifier.clone(),
    };
    let progress: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) =
        &noop_progress;
    let ui = NoopJobUiDelegate;
    let token = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: JobId::from_raw(7),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    assert!(job.execute(&ctx).is_ok());
    let payloads = notifier.0.lock().unwrap();
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        payloads[0].approved_listing.as_ref(),
        Some(&dest),
        "the sequence result is approved and carries the list as of approval"
    );
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(names, vec!["a~1.txt", "a~3.txt", "a~4.txt"]);
    for item in &payloads[0].items {
        assert_eq!(item.source, PathBuf::from("C:\\dir").join("a.txt"));
        assert_eq!(item.display_name, "a.txt");
        assert_eq!(item.dest_dir, dest);
    }
}

/// #1427: The names of multiple targets must be resolved together **in a single request** and
/// returned in the same order as the request.
///
/// It also checks that names do not collide within the batch — `foo.txt` and `foo~1.txt` both
/// exist, so resolving each independently would give both `foo~2.txt` (removing the reserved set
/// for numbering turns this red).
#[test]
fn resolves_all_requested_names_in_order_without_collision() {
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir\\foo.txt",
        "C:\\dir\\foo~1.txt",
        "C:\\dir\\bar.txt",
    ]));
    let token = AtomicBool::new(false);
    let payloads = run_job_with_token(fs, "C:\\dir", &["foo.txt", "foo~1.txt", "bar.txt"], &token);
    assert_eq!(
        payloads.len(),
        1,
        "the notification must be consolidated into one"
    );
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(names, vec!["foo~2.txt", "foo~3.txt", "bar~1.txt"]);
    // The display names and duplicate sources must be returned corresponding to those of the request
    // as is (if the correspondence shifts, a different item gets duplicated).
    let sources: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.display_name.as_str())
        .collect();
    assert_eq!(sources, vec!["foo.txt", "foo~1.txt", "bar.txt"]);
}

#[test]
fn resolves_name_on_flat_id_cloud_via_resolve_existing() {
    // #774: On flat-ID ones (Box/GD), the synthetic path does not become a valid id and `exists`
    // always returns false. Going through `name_exists`, an existing item of the same name must be
    // detected via `resolve_existing` so that numbering works (before #1087 the same decision was
    // copied into the presentation side).
    let fs = Arc::new(
        MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["foo.txt", "foo~1.txt"]),
    );
    let payloads = run_job(fs, "box://0", "foo.txt", false);
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].items[0].new_name, "foo~2.txt");
}

/// An FS that raises cancellation on the first `exists` and counts the number of queries.
///
/// A device for deterministically creating the situation where "the user navigated away **midway
/// through** the resolution".
struct CancelOnFirstExists {
    inner: MockFileSystem,
    token: Arc<AtomicBool>,
    calls: std::sync::atomic::AtomicUsize,
}

impl crate::domain::FileSystem for CancelOnFirstExists {
    fn list_directory(
        &self,
        path: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), crate::domain::error::AppError> {
        self.inner.list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &std::path::Path) -> bool {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.token.store(true, std::sync::atomic::Ordering::Relaxed);
        self.inner.exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
        self.inner.list_drives()
    }

    fn get_item(
        &self,
        path: &std::path::Path,
    ) -> Result<crate::domain::FileItem, crate::domain::error::AppError> {
        self.inner.get_item(path)
    }

    fn open_read(
        &self,
        path: &std::path::Path,
    ) -> Result<Box<dyn std::io::Read + Send>, crate::domain::error::AppError> {
        self.inner.open_read(path)
    }

    /// Makes it be treated as a hierarchical-path kind (takes the route where `name_exists` falls
    /// through to `exists`).
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        None
    }
}

#[test]
fn cancellation_stops_further_probes_mid_search() {
    // Numbering rules out `foo~1`, `foo~2` … one at a time until a free number is found. If
    // cancellation were checked only at the start, a discarded job would keep running the remaining
    // round trips (synchronous HTTP on the cloud) to the very end. Once cancellation is raised at
    // the first query, the search must stop right there.
    let token = Arc::new(AtomicBool::new(false));
    let fs = Arc::new(CancelOnFirstExists {
        inner: MockFileSystem::new(vec![
            "C:\\dir\\foo.txt",
            "C:\\dir\\foo~1.txt",
            "C:\\dir\\foo~2.txt",
            "C:\\dir\\foo~3.txt",
            "C:\\dir\\foo~4.txt",
        ]),
        token: token.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let payloads = run_job_with_token(fs.clone(), "C:\\dir", &["foo.txt"], &token);

    assert_eq!(
        fs.calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "must not continue querying after cancellation (must not keep ruling out numbers until a free one)"
    );
    assert!(
        payloads.is_empty(),
        "must not notify the result of an aborted search"
    );
}

#[test]
fn cancelled_request_notifies_nothing() {
    // If the user navigates elsewhere during resolution, the result is discarded. If it were
    // notified, the duplicate dialog for an item unrelated to the current location would suddenly
    // open later.
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir\\foo.txt"]));
    let payloads = run_job(fs, "C:\\dir", "foo.txt", true);
    assert!(
        payloads.is_empty(),
        "a cancelled request should not be notified"
    );
}

#[test]
fn resolution_runs_on_the_job_not_the_caller() {
    // Check from the call record that the decision reached the FS (i.e. that the resolution happened
    // inside the job). If this is empty, the resolution was done somewhere else (the UI thread).
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir\\foo.txt"]));
    let calls_before = fs.get_calls().len();
    let payloads = run_job(fs.clone(), "C:\\dir", "foo.txt", false);
    assert_eq!(payloads.len(), 1);
    assert!(
        fs.get_calls().len() > calls_before,
        "the unique-name decision should involve queries to the FS"
    );
}

/// #2261: Items with different destinations must hold **separate** reserved sets. If folded into a
/// single reserved set, same-named items in different folders would avoid each other and one of
/// them would be numbered unnecessarily (both `a.txt` should become `a~1.txt`, but only one ends up
/// as `a~2.txt`).
#[test]
fn names_are_resolved_per_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir1\\a.txt",
        "C:\\dir2\\a.txt",
    ]));
    let token = AtomicBool::new(false);
    let payloads = run_job_multi_dest(fs, &[("C:\\dir1", "a.txt"), ("C:\\dir2", "a.txt")], &token);

    assert_eq!(payloads.len(), 1);
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["a~1.txt", "a~1.txt"],
        "different destinations must not avoid each other's numbering"
    );
}

/// #2261: The existing-name decision (`name_exists`) must be made against **that item's own**
/// duplicate destination. If another item's destination were used for the decision, the numbering
/// of existing items would bleed into a destination that still has nothing in it.
#[test]
fn existence_is_asked_against_each_items_own_parent() {
    // dir1 already has `a.txt` and `a~1.txt` (next is `a~2.txt`).
    // dir2 has only `a.txt` (next is `a~1.txt`).
    let fs = Arc::new(MockFileSystem::new(vec![
        "C:\\dir1\\a.txt",
        "C:\\dir1\\a~1.txt",
        "C:\\dir2\\a.txt",
    ]));
    let token = AtomicBool::new(false);
    let payloads = run_job_multi_dest(fs, &[("C:\\dir1", "a.txt"), ("C:\\dir2", "a.txt")], &token);

    assert_eq!(payloads.len(), 1);
    let names: Vec<&str> = payloads[0]
        .items
        .iter()
        .map(|i| i.new_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["a~2.txt", "a~1.txt"],
        "each item must be numbered by looking only at its own duplicate destination"
    );
}
