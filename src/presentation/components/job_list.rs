//! Building the rows of the job list (#2019).
//!
//! The pure part that makes one row of the list by matching the descriptors returned by
//! [`JobManager::list_jobs`] (#2018) with the operation labels ([`OpLabel`]) the UI side noted at
//! submission. Filtering, order and format can be pinned by unit tests without creating Win32
//! controls (the same shape as `notification_history::history_rows`).
//!
//! The container is [`job_list_dialog`](crate::presentation::dialogs::job_list_dialog).
//!
//! # Internal read jobs are not listed
//!
//! `list_jobs()` returns **all unfinished jobs**, so it includes read jobs the user did not
//! start: directory listing, tree expansion, role resolution, background sorting and preview
//! generation. They come and go on every navigation, so listing them as they are would fill the
//! list with rows that spring up and vanish every few hundred ms, and the list would lose its
//! purpose of showing "what am I waiting for right now".
//!
//! [`is_user_visible`] decides the filtering from [`completion_route`] alone. **It does not
//! enumerate op types** — `define_file_ops!` is the single source that declares how a completion
//! notification is handled, so deriving from it classifies a new op automatically (if an
//! enumeration were written, an added op would silently drop out without falling into either
//! class). The boundary is [`CompletionRoute::Dedicated`] (those that carry their result in a
//! dedicated message and use neither the progress dialog nor the processing count), which is
//! also the complement of the set that `processing_tasks_count` counts.
//!
//! [`JobManager::list_jobs`]: crate::application::job_manager::JobManager::list_jobs
//! [`completion_route`]: crate::application::job_manager::file_op::completion_route

use std::collections::HashMap;

use chrono::{DateTime, Local};

use crate::application::job_manager::file_op::{CompletionRoute, completion_route};
use crate::application::job_manager::{JobDescriptor, JobId, JobStatus};
use crate::presentation::components::job_history::CompletedRow;
use crate::presentation::windows::window_state::OpLabel;

/// The format of the submission time.
///
/// Whereas the notification history (`notification_history`) uses `%Y/%m/%d %H:%M:%S`, this one
/// uses **the time only**. The list shows unfinished jobs — only ones a few seconds to a few
/// minutes past submission — so the date is always the same value, takes up column width and
/// distinguishes nothing.
const TIME_FORMAT: &str = "%H:%M:%S";

/// One row shown in the list.
///
/// All strings are resolved. To detect a rebuild with the same content and skip the re-paste
/// ([`PartialEq`]), the container compares for equality with the previous rows before touching
/// the ListView.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRow {
    /// The target of cancellation. **The selection is restored with this, not with the row
    /// number** — rows are swapped on every update, so remembering by number could cancel a
    /// different job.
    pub id: JobId,
    /// The kind ("Copy", "Delete", …).
    pub operation: String,
    /// A summary of the target ("report.txt and 3 more → D:\backup"). Empty for an operation
    /// that has none.
    pub target: String,
    /// The submission time ([`TIME_FORMAT`]).
    pub submitted: String,
    /// Whether it is waiting or running.
    pub status: String,
}

/// Everything the list receives in one update (#2020).
///
/// The running/waiting section and the completed section have **different material** — the
/// former comes from `JobManager::list_jobs()` and `pending_op_labels`, the latter from
/// `UIState::job_history` — but the container fetches both with a single 400ms timer, so they
/// are carried together as one value. The container compares each section with the previous one
/// for equality and re-pastes only the ListView that changed (so that the selection among the
/// running jobs does not jump just because one completed job was added).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct JobListSnapshot {
    /// Running and waiting (in submission order).
    pub active: Vec<JobRow>,
    /// Completed (newest first).
    pub completed: Vec<CompletedRow>,
}

/// The display names of the status column. The caller resolves the i18n and passes the result
/// here (the same shape as `notification_history::KindLabels`).
pub struct JobListLabels<'a> {
    pub queued: &'a str,
    pub running: &'a str,
    /// A job whose cancellation was requested but has not finished yet. It is **an axis separate
    /// from the two values of `status`**, so it has its own text (see the doc of [`job_rows`]).
    pub cancelling: &'a str,
}

/// Whether this operation type is shown in the list.
///
/// The decision is left to [`completion_route`] alone (see the module comment). An unknown value
/// is treated as `Generic` per the default of `completion_route` and falls to the **shown**
/// side — an op that was forgotten in the classification is easier to fix when it shows up as an
/// extra than when it silently disappears.
pub fn is_user_visible(op_type: usize) -> bool {
    !matches!(completion_route(op_type), CompletionRoute::Dedicated)
}

/// Builds the rows of the list from the descriptors and the operation labels.
///
/// The order is exactly that of `jobs`. [`JobManager::list_jobs`] returns it in ascending
/// `JobId` = submission order, so it is not re-sorted here (if re-sorted by `submitted_at`, the
/// order of two jobs submitted at the same time would wobble depending on the resolution of the
/// system clock).
///
/// The status column has three values, and **a cancellation request takes priority**.
/// `JobStatus` has only waiting or running, and `request_cancel` only raises the token without
/// changing the registry, so unless the flag is checked first, a row whose cancellation was
/// requested stays "waiting" for hours (until the transfer at the head finishes).
///
/// A job without a label (one submitted by a route that carries no [`OpLabel`]) is not dropped
/// either. The kind can be looked up from `op_type`
/// ([`FileOperationLogic::get_operation_name`]), and **showing just the name is better than
/// vanishing from the list** — this list is the only entrance to cancellation.
///
/// **The resolution of text is received as an argument** (the same shape as `report_rows`). If
/// `fl!` were looked up inside this function, then when tests that call `i18n::init` run in
/// parallel in the same test binary, the loader would be swapped between two calls and different
/// rows would come from the same input (the same type as #1663;
/// `rows_compare_equal_when_nothing_changed` occasionally failed in the full `cargo test`). Pass
/// [`FileOperationLogic::get_operation_name`] as `operation_name_of` in production, and a pure
/// closure in tests.
///
/// [`JobManager::list_jobs`]: crate::application::job_manager::JobManager::list_jobs
/// [`FileOperationLogic::get_operation_name`]: crate::presentation::windows::window_state::file_operation_logic::FileOperationLogic::get_operation_name
pub fn job_rows(
    jobs: &[JobDescriptor],
    labels: &HashMap<JobId, OpLabel>,
    status_labels: &JobListLabels,
    operation_name_of: &dyn Fn(usize) -> String,
) -> Vec<JobRow> {
    jobs.iter()
        .filter(|job| is_user_visible(job.op_type))
        .map(|job| {
            let label = labels.get(&job.id);
            let operation = label
                .map(|l| l.operation.clone())
                .filter(|op| !op.is_empty())
                .unwrap_or_else(|| operation_name_of(job.op_type));
            let target = label.and_then(|l| l.target.clone()).unwrap_or_default();
            let submitted = DateTime::<Local>::from(job.submitted_at)
                .format(TIME_FORMAT)
                .to_string();
            // A cancellation request is **outside** the two values of `status`. Even if a waiting
            // job is canceled, the registry stays `Queued` (nothing happens until a worker takes
            // it out), so unless the flag is checked first here, it becomes "a button that does
            // nothing when pressed".
            let status = if job.cancel_requested {
                status_labels.cancelling
            } else {
                match job.status {
                    JobStatus::Queued => status_labels.queued,
                    JobStatus::Running => status_labels.running,
                }
            }
            .to_string();
            JobRow {
                id: job.id,
                operation,
                target,
                submitted,
                status,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::JobLane;
    use crate::application::job_manager::file_op as op;

    fn labels() -> JobListLabels<'static> {
        JobListLabels {
            queued: "待機中",
            running: "実行中",
            cancelling: "中止しています",
        }
    }

    /// The kind name for a job without a label. Keep it a pure mapping that **does not look up
    /// i18n** — if looked up with `fl!`, the expected value would wobble with the progress of the
    /// tests that call `i18n::init` in the same binary. It includes `op_type` in its spelling, so
    /// which kind it was looked up from can also be read.
    fn op_name(op_type: usize) -> String {
        format!("op#{op_type}")
    }

    fn build_rows(jobs: &[JobDescriptor], op_labels: &HashMap<JobId, OpLabel>) -> Vec<JobRow> {
        job_rows(jobs, op_labels, &labels(), &op_name)
    }

    fn descriptor(raw_id: u64, op_type: usize, status: JobStatus) -> JobDescriptor {
        JobDescriptor {
            id: JobId::from_raw(raw_id),
            status,
            lane: JobLane::Exclusive,
            op_type,
            submitted_at: std::time::SystemTime::UNIX_EPOCH,
            cancel_requested: false,
        }
    }

    fn cancelling(raw_id: u64, op_type: usize, status: JobStatus) -> JobDescriptor {
        JobDescriptor {
            cancel_requested: true,
            ..descriptor(raw_id, op_type, status)
        }
    }

    /// Read jobs that the user did not start do not appear in the list.
    ///
    /// If this loosens, the list fills with rows that spring up and vanish on every navigation,
    /// scroll and selection change, and "what am I waiting for right now" can no longer be read.
    #[test]
    fn dedicated_jobs_are_not_listed() {
        for op_type in [
            op::LIST_DIR,
            op::TREE_EXPAND,
            op::ROLE_RESOLVE,
            op::SORT,
            op::PREVIEW,
            op::RESOLVE_SHORTCUT,
            op::RESOLVE_DUPLICATE_NAME,
            op::FOLDER_SIZE,
        ] {
            assert!(
                !is_user_visible(op_type),
                "op_type={op_type} is an internal read job and must not be listed"
            );
        }

        let jobs = vec![
            descriptor(1, op::LIST_DIR, JobStatus::Running),
            descriptor(2, op::COPY_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());
        assert_eq!(rows.len(), 1, "an internal job remains as a row: {rows:?}");
        assert_eq!(rows[0].id, JobId::from_raw(2));
    }

    /// Operations the user started appear in the list, including those that run in the
    /// Concurrent lane.
    ///
    /// `HASH_FILES` / `FIND_DUPLICATES` / `SYNC_SCAN` / `APPLY_VIEW_PROPS` are Concurrent but use
    /// the progress dialog and cancellation = things the user waits for, so filtering by lane
    /// fails.
    #[test]
    fn user_visible_jobs_are_listed() {
        for op_type in [
            op::COPY_ITEMS,
            op::MOVE_ITEMS,
            op::DELETE_ITEMS,
            op::COMPRESS_ITEMS,
            op::EXTRACT_ITEMS,
            op::BATCH_RENAME,
            op::HASH_FILES,
            op::CREATE_CHECKSUM,
            op::CREATE_FILES_FROM_TEMPLATE,
            op::VERIFY_CHECKSUMS,
            op::ANALYZE_TEXT,
            op::CONVERT_TEXT,
            op::ROTATE_IMAGES,
            op::DISCARD_VIRTUAL_TRASH,
            op::FIND_DUPLICATES,
            op::SYNC_SCAN,
            op::APPLY_VIEW_PROPS,
            op::COLLECT_FILTERED_DELETE,
            op::EXPORT_LIST,
            op::COPY_DIR_TREE,
            op::COMPARE_CONTENT,
            op::FETCH_FOR_DIFF,
            op::FETCH_FOR_EDIT,
            op::FETCH_FOR_OPEN,
            op::EDIT_WRITE_BACK,
        ] {
            assert!(
                is_user_visible(op_type),
                "op_type={op_type} is an operation the user started, so it must be listed"
            );
        }
    }

    /// **The filtering is derived from `completion_route`.**
    ///
    /// If it goes back to an implementation that enumerates op types by hand, it disagrees on
    /// values outside the declared range (= ops added in the future). An unknown value of
    /// `completion_route` is `Generic`, so an enumerating implementation falls to the "not shown"
    /// side there and fails.
    ///
    /// Two positive controls are placed — that the scanned range covers every declared op (if
    /// the upper bound is below `FIND_DUPLICATES`, it stays green even when everything in the
    /// range has the same classification), and that **both classes appear** in the covered range
    /// (if only one side exists, nothing is being distinguished).
    #[test]
    fn the_filter_is_derived_from_completion_route() {
        const UPPER: usize = 64;
        // The declared ops fit in the scanned range. `define_file_ops!` numbers in declaration
        // order, so if the last declared op is below the upper bound, all of them are inside. It
        // is a comparison of constants, so it is checked at compile time (an op added without
        // widening the range stops at this line).
        const { assert!(op::DISCARD_VIRTUAL_TRASH < UPPER) };

        let mut visible = 0usize;
        let mut hidden = 0usize;
        for op_type in 0..UPPER {
            let expected = !matches!(completion_route(op_type), CompletionRoute::Dedicated);
            assert_eq!(
                is_user_visible(op_type),
                expected,
                "the classification of op_type={op_type} disagrees with completion_route \
                 (are the op types enumerated by hand?)"
            );
            if expected {
                visible += 1;
            } else {
                hidden += 1;
            }
        }
        assert!(
            visible > 0 && hidden > 0,
            "only one class appears in the scanned range (visible={visible}, hidden={hidden})"
        );
    }

    /// **The filtering does not enumerate op types.**
    ///
    /// [`the_filter_is_derived_from_completion_route`] can catch an implementation that
    /// enumerates the "shown side", but **an implementation that enumerates the "hidden side"
    /// slips through** — it returns the same answer as `completion_route` for today's
    /// declarations. What breaks when it slips through is *the next `Dedicated` op that gets
    /// added*, and then internal jobs leak into this list. A future op cannot be written as a
    /// value, so this binds **how it is written**.
    ///
    /// [`the_filter_is_derived_from_completion_route`]: Self::the_filter_is_derived_from_completion_route
    #[test]
    fn the_filter_does_not_enumerate_op_types() {
        // `source_of!` normalizes line breaks to LF (#2039).
        let source = crate::source_of!("job_list.rs");
        let source: &str = &source;
        const HEAD: &str = "pub fn is_user_visible(op_type: usize) -> bool {";

        let start = source
            .find(HEAD)
            .expect("is_user_visible definition not found (update this if the signature changes)");
        let body = &source[start + HEAD.len()..];
        let end = body
            .find("\n}\n")
            .expect("the end of the is_user_visible body was not found");
        let body = &body[..end];

        assert!(
            body.contains("completion_route"),
            "is_user_visible does not look up completion_route: {body:?}"
        );
        for forbidden in ["op::", "file_op::", "LIST_DIR", "PREVIEW", "COPY_ITEMS"] {
            assert!(
                !body.contains(forbidden),
                "is_user_visible names an op type ({forbidden}). \
                 If enumerated, the next op to be added silently drops out without falling into \
                 either class: {body:?}"
            );
        }
    }

    /// Even a job submitted without a label shows its kind, looked up from `op_type`.
    ///
    /// If the row were dropped, **the entrance to cancellation would vanish with it** — since
    /// this list is the only entrance.
    #[test]
    fn rows_fall_back_to_the_op_name_without_a_label() {
        let jobs = vec![descriptor(1, op::DELETE_ITEMS, JobStatus::Running)];
        let rows = build_rows(&jobs, &HashMap::new());

        assert_eq!(rows.len(), 1, "the row without a label was dropped");
        assert_eq!(
            rows[0].operation,
            op_name(op::DELETE_ITEMS),
            "the kind was not looked up from op_type"
        );
        assert!(rows[0].target.is_empty(), "the target is not empty");
    }

    /// An empty-string label is also treated as "has none".
    ///
    /// Even if routes that put an empty string in through `unwrap_or_default()` of
    /// `build_operation_label` remain (the 9 routes before #2018 filled them in), at least the
    /// kind column is not left empty.
    #[test]
    fn an_empty_operation_label_falls_back_to_the_op_name() {
        let mut map = HashMap::new();
        map.insert(JobId::from_raw(1), OpLabel::new(String::new()));
        let jobs = vec![descriptor(1, op::COPY_ITEMS, JobStatus::Running)];

        let rows = build_rows(&jobs, &map);

        assert_eq!(
            rows[0].operation,
            op_name(op::COPY_ITEMS),
            "the empty-string label appears as is in the kind column"
        );
    }

    /// The verb and the target of the label land split into their own columns.
    #[test]
    fn rows_split_the_label_into_operation_and_target() {
        let mut map = HashMap::new();
        map.insert(
            JobId::from_raw(7),
            OpLabel::new("コピー".to_string()).with_target("report.txt → D:\\backup".to_string()),
        );
        let jobs = vec![descriptor(7, op::COPY_ITEMS, JobStatus::Running)];

        let rows = build_rows(&jobs, &map);

        assert_eq!(rows[0].operation, "コピー");
        assert_eq!(rows[0].target, "report.txt → D:\\backup");
    }

    /// The order stays as `list_jobs()` returned it (= submission order).
    ///
    /// If re-sorted by `submitted_at`, the order of two jobs submitted at the same time would
    /// wobble with the clock resolution. Here all three are given the same time, and the test
    /// checks that the order is still kept.
    #[test]
    fn rows_keep_the_submission_order() {
        let jobs = vec![
            descriptor(3, op::COPY_ITEMS, JobStatus::Running),
            descriptor(5, op::MOVE_ITEMS, JobStatus::Queued),
            descriptor(9, op::DELETE_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());

        let ids: Vec<u64> = rows.iter().map(|r| r.id.to_raw()).collect();
        assert_eq!(ids, vec![3, 5, 9]);
    }

    /// The status texts are filled in as the caller specified (they are not swapped).
    #[test]
    fn status_labels_are_resolved_by_the_caller() {
        let jobs = vec![
            descriptor(1, op::COPY_ITEMS, JobStatus::Running),
            descriptor(2, op::COPY_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());

        assert_eq!(rows[0].status, "実行中");
        assert_eq!(rows[1].status, "待機中");
    }

    /// **A row whose cancellation was requested looks different even though its status has not
    /// changed.**
    ///
    /// Even if a waiting job is canceled, the registry stays `Queued` — nothing happens until a
    /// worker takes that job out. If it is drawn from `status` alone without looking at the flag,
    /// the cancel button becomes **a button that does nothing when pressed** (that is how it
    /// looked in the in-app verification of 2026-09-09).
    #[test]
    fn a_cancelled_job_is_shown_as_cancelling_even_while_it_is_still_queued() {
        let jobs = vec![cancelling(1, op::COPY_ITEMS, JobStatus::Queued)];
        let rows = build_rows(&jobs, &HashMap::new());

        assert_eq!(
            rows.len(),
            1,
            "the row whose cancellation was requested vanished (it is still in the queue)"
        );
        assert_eq!(rows[0].status, "中止しています");
    }

    /// The same for a running job (this is the state right after pressing the cancel button of
    /// the progress dialog).
    #[test]
    fn a_cancelled_running_job_is_shown_as_cancelling() {
        let jobs = vec![cancelling(1, op::COPY_ITEMS, JobStatus::Running)];
        let rows = build_rows(&jobs, &HashMap::new());
        assert_eq!(rows[0].status, "中止しています");
    }

    /// Rows without the flag must not become "cancelling" too (so that an implementation that
    /// ignores the flag and makes everything the same does not stay green, rows with the flag
    /// raised and rows without it are mixed in the same list).
    #[test]
    fn only_the_cancelled_rows_change_their_status() {
        let jobs = vec![
            descriptor(1, op::COPY_ITEMS, JobStatus::Running),
            cancelling(2, op::COPY_ITEMS, JobStatus::Queued),
            descriptor(3, op::COPY_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());

        let statuses: Vec<&str> = rows.iter().map(|r| r.status.as_str()).collect();
        assert_eq!(statuses, vec!["実行中", "中止しています", "待機中"]);
    }

    /// Rows are equal when the content is the same. The container skips the re-paste with this
    /// equality comparison (so the selection does not jump).
    #[test]
    fn rows_compare_equal_when_nothing_changed() {
        let jobs = vec![descriptor(1, op::COPY_ITEMS, JobStatus::Running)];
        let first = build_rows(&jobs, &HashMap::new());
        let second = build_rows(&jobs, &HashMap::new());
        assert_eq!(first, second);

        let moved = vec![descriptor(1, op::COPY_ITEMS, JobStatus::Queued)];
        assert_ne!(
            first,
            build_rows(&moved, &HashMap::new()),
            "judged equal even though the status changed (the list would stop updating)"
        );
    }
}
