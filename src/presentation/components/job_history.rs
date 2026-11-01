//! The in-session history of completed jobs (#2020).
//!
//! The progress dialog closes on completion, and the `JobManager` registry also removes the entry
//! **before** the notification (#450; the design is that it tracks only running jobs and keeps
//! no finished state), so there was no way to look back at the result of a completed job. This
//! is a separate ring buffer, in the same shape as the notification history
//! (`notification_history`), owned by the UI side
//! ([`UIState`](crate::presentation::windows::window_state::state::UIState)), and the merge
//! point of completion notifications (`FileOperationController::handle_file_op_complete`) stacks
//! entries into it one at a time.
//!
//! # The registry does not get the finished state back
//!
//! `JobManager` / `job_manager.rs` are not touched. To avoid breaking the intent with which #450
//! kept the registry for running jobs only (at the moment a completion notification is observed,
//! `job_status` reliably returns `None`), the history is held entirely as a record on the UI
//! side.
//!
//! # The container is the lower part of the job list
//!
//! The place that shows it is the "Completed jobs" section of
//! [`job_list_dialog`](crate::presentation::dialogs::job_list_dialog), and its rows are rebuilt
//! by the 400ms timer together with the rows of running and waiting jobs. This module holds only
//! the pure parts: [`JobHistory`], its row building ([`history_rows`]) and the building of the
//! detail text ([`detail_text`]) (the same shape as `transfer_report_controller` / `job_list`).
//!
//! # Relation to the notification history (#1411)
//!
//! A failed job may also get into the notification history (when its severity flows to a toast),
//! but **it stays in both**. The latter is "a note of the toasts that went away" and has neither
//! a `JobId` nor a target; the former is the record of "how an operation on what ended", and
//! also holds successes and cancellations. The purposes differ, so neither is folded into the
//! other.

use std::collections::VecDeque;

use chrono::{DateTime, Local};

use crate::application::job_manager::JobId;
use crate::domain::error::AppError;
use crate::domain::suspicious_name::display_safe;
use crate::presentation::windows::window_state::transfer_report_controller::ReportRow;

/// The maximum number of completed jobs kept.
///
/// Twice the notification history (50). Small operations such as creating a new folder or a
/// single rename also get into the history one entry each, so it fills faster than notifications.
pub const JOB_HISTORY_CAPACITY: usize = 100;

/// The format of the time shown in the list. Same as the notification history — a session can
/// span days, so it goes down to the seconds.
const TIME_FORMAT: &str = "%Y/%m/%d %H:%M:%S";

/// The cap on the "items not carried" listed in the details. Beyond it, items are not listed
/// individually; only the count is appended.
pub const MAX_DETAIL_ITEMS: usize = 200;

/// The outcome of a completed job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    /// It succeeded, and there was nothing to report either.
    Succeeded,
    /// It succeeded, but some items were not carried (a partial success of a transfer).
    Incomplete,
    /// It ended in failure.
    Failed,
    /// It was canceled by the user or by policy.
    Cancelled,
}

/// One completed job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedJob {
    /// The `JobId` that was the target of cancellation. It can no longer be canceled, but it is
    /// kept as an identity.
    pub id: JobId,
    /// The kind (such as "Copy"). **Frozen in the locale at the time of recording** — handled
    /// the same as the notification history.
    pub operation: String,
    /// A summary of the target. Empty for an operation that has none.
    pub target: String,
    pub outcome: JobOutcome,
    /// The error text plus the list of items not carried. Empty if there is none.
    pub detail: String,
    /// The completion time.
    pub at: DateTime<Local>,
}

/// A ring buffer that keeps the latest [`JOB_HISTORY_CAPACITY`] completed jobs.
///
/// Not persisted (within the session only).
#[derive(Default)]
pub struct JobHistory {
    /// Oldest first. When the capacity is exceeded, entries are dropped from the front (the
    /// oldest).
    entries: VecDeque<CompletedJob>,
}

impl JobHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a completed job.
    pub fn push(&mut self, record: CompletedJob) {
        // When the capacity is reached, drop from the oldest. It is a `while` so that even if a
        // change lowers the capacity, the overflow is drained in one go (the same reason as
        // `notification_history`).
        while self.entries.len() >= JOB_HISTORY_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(record);
    }

    /// Iterates newest first (the order of the list).
    pub fn newest_first(&self) -> impl DoubleEndedIterator<Item = &CompletedJob> {
        self.entries.iter().rev()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The display names of the outcomes. The caller resolves the i18n and passes the result here
/// (the same shape as `transfer_report_controller::ReportLabels` /
/// `notification_history::KindLabels`).
pub struct OutcomeLabels<'a> {
    pub succeeded: &'a str,
    pub incomplete: &'a str,
    pub failed: &'a str,
    pub cancelled: &'a str,
}

impl OutcomeLabels<'_> {
    /// The display name for an outcome.
    pub fn of(&self, outcome: JobOutcome) -> &str {
        match outcome {
            JobOutcome::Succeeded => self.succeeded,
            JobOutcome::Incomplete => self.incomplete,
            JobOutcome::Failed => self.failed,
            JobOutcome::Cancelled => self.cancelled,
        }
    }
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedRow {
    /// The target used to open the details and to identify the original.
    pub id: JobId,
    pub operation: String,
    pub target: String,
    pub finished: String,
    pub outcome: String,
    pub detail: String,
}

/// Builds the rows of the list **newest first**.
///
/// It is a pure function separated from the dialog body so that the order and the format can be
/// pinned in unit tests without creating Win32 controls (the same shape as
/// `notification_history::history_rows`).
pub fn history_rows(history: &JobHistory, labels: &OutcomeLabels<'_>) -> Vec<CompletedRow> {
    history
        .newest_first()
        .map(|record| CompletedRow {
            id: record.id,
            operation: record.operation.clone(),
            target: record.target.clone(),
            finished: record.at.format(TIME_FORMAT).to_string(),
            outcome: labels.of(record.outcome).to_string(),
            detail: record.detail.clone(),
        })
        .collect()
}

/// Derives the outcome from the job's result and whether there is a report.
///
/// - `Ok` with no report → [`JobOutcome::Succeeded`]
/// - `Ok` with a report (there are items not carried) → [`JobOutcome::Incomplete`]
/// - `Err(AppError::OperationCancelled)` → [`JobOutcome::Cancelled`]
/// - any other `Err` → [`JobOutcome::Failed`]
///
/// The argument is `Result<(), &AppError>` so that the caller can substitute a **failure other
/// than the job's result** (the save failure of `APPLY_VIEW_PROPS`) and pass it in. `AppError` is
/// not `Clone` (it contains `Io`), so it cannot be built from an owned value.
pub fn outcome_of(result: Result<(), &AppError>, has_report: bool) -> JobOutcome {
    match result {
        Ok(()) if has_report => JobOutcome::Incomplete,
        Ok(()) => JobOutcome::Succeeded,
        Err(AppError::OperationCancelled) => JobOutcome::Cancelled,
        Err(_) => JobOutcome::Failed,
    }
}

/// A pure function that builds the body of the details.
///
/// - If there is an `error`, its text is placed as is on the first line.
/// - If there are `items`, the `heading` line is placed (with a blank line in between if there is
///   an `error`), followed by one line per item, `"{name}: {reason}"`. If `detail`
///   ([`ReportRow::detail`]) is non-empty, `" ({detail})"` is appended to the end of the line.
///   **If the source ([`ReportRow::location`]) is non-empty, `" [{location}]"` is inserted right
///   after the name** — several leaves with the same name can line up, so the name alone does
///   not say which one is meant (the same reason the transfer report dialog has a "Location"
///   column; this is a place to look back at after the list is closed, so if it were dropped
///   the distinction could never be made again). On file systems with flat IDs `location` is
///   empty (the convention of `location_of`), so only the name appears then.
/// - If `items` exceeds [`MAX_DETAIL_ITEMS`], the excess is not listed individually, and one
///   line, `more_label(remaining count)`, is added at the end.
/// - The line separator is `"\r\n"` (to feed it as is to a Win32 EDIT control).
/// - If there is neither `error` nor `items`, the result is an empty string.
/// - **Names and sources are passed through [`display_safe`]** (#1987). `UnfinishedItem::name`
///   is a raw display name, including ones from the cloud, and may contain bidirectional control
///   characters such as `U+202E`. Fed to the EDIT as is, `photo<U+202E>gnp.exe` makes even the
///   extension and the following reason look reversed, and **an item can be forged on the screen
///   meant for checking errors**. The reason and the detail are our own text, so they are not
///   passed through.
///
/// **`fl!` is not looked up inside this function** (the caller passes resolved strings or
/// closures; the same reason as `report_rows` / `job_rows`; #1663).
pub fn detail_text(
    error: Option<&str>,
    items: &[ReportRow],
    heading: &str,
    more_label: &dyn Fn(usize) -> String,
) -> String {
    let mut lines: Vec<String> = Vec::new();

    if let Some(error) = error {
        lines.push(error.to_string());
    }

    if !items.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(heading.to_string());
        let shown = items.len().min(MAX_DETAIL_ITEMS);
        for item in &items[..shown] {
            let mut line = display_safe(&item.name).into_owned();
            if !item.location.is_empty() {
                line.push_str(&format!(" [{}]", display_safe(&item.location)));
            }
            line.push_str(&format!(": {}", item.reason));
            if !item.detail.is_empty() {
                line.push_str(&format!(" ({})", item.detail));
            }
            lines.push(line);
        }
        let remaining = items.len() - shown;
        if remaining > 0 {
            lines.push(more_label(remaining));
        }
    }

    lines.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// A fixed time for tests. With `Local::now()` the format check would depend on the time of
    /// the run.
    fn at(second: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 9, 12, 10, 30, second)
            .single()
            .expect("the fixed date and time are not unique in local time")
    }

    fn labels() -> OutcomeLabels<'static> {
        OutcomeLabels {
            succeeded: "成功",
            incomplete: "一部未完了",
            failed: "失敗",
            cancelled: "中止",
        }
    }

    fn job(id: u64, operation: &str, at: DateTime<Local>) -> CompletedJob {
        CompletedJob {
            id: JobId::from_raw(id),
            operation: operation.to_string(),
            target: String::new(),
            outcome: JobOutcome::Succeeded,
            detail: String::new(),
            at,
        }
    }

    /// Nothing is dropped up to the capacity.
    #[test]
    fn it_keeps_every_entry_up_to_the_capacity() {
        let mut history = JobHistory::new();
        for index in 0..JOB_HISTORY_CAPACITY {
            history.push(job(index as u64, &format!("{index}"), at(0)));
        }
        assert_eq!(history.len(), JOB_HISTORY_CAPACITY);
        let rows = history_rows(&history, &labels());
        // The oldest ("0") is still there = nothing is dropped at exactly the capacity.
        assert_eq!(rows.last().map(|r| r.operation.as_str()), Some("0"));
    }

    /// Once the capacity is exceeded, entries drop **from the oldest**. The count does not grow.
    #[test]
    fn it_drops_the_oldest_entry_once_the_capacity_is_exceeded() {
        let mut history = JobHistory::new();
        for index in 0..=JOB_HISTORY_CAPACITY {
            history.push(job(index as u64, &format!("{index}"), at(0)));
        }
        assert_eq!(history.len(), JOB_HISTORY_CAPACITY);
        let operations: Vec<String> = history_rows(&history, &labels())
            .into_iter()
            .map(|r| r.operation)
            .collect();
        assert!(
            !operations.contains(&"0".to_string()),
            "the oldest entry was not dropped: {operations:?}"
        );
        assert!(
            operations.contains(&JOB_HISTORY_CAPACITY.to_string()),
            "the newest entry is missing: {operations:?}"
        );
    }

    /// The list is newest first.
    #[test]
    fn rows_are_listed_newest_first() {
        let mut history = JobHistory::new();
        history.push(job(1, "1 番目", at(1)));
        history.push(job(2, "2 番目", at(2)));
        history.push(job(3, "3 番目", at(3)));

        let rows = history_rows(&history, &labels());
        let operations: Vec<&str> = rows.iter().map(|r| r.operation.as_str()).collect();
        assert_eq!(operations, vec!["3 番目", "2 番目", "1 番目"]);
    }

    /// Four outcomes can be derived from the result and the presence of a report.
    #[test]
    fn outcome_is_derived_from_the_result_and_the_report() {
        assert_eq!(outcome_of(Ok(()), false), JobOutcome::Succeeded);
        assert_eq!(outcome_of(Ok(()), true), JobOutcome::Incomplete);
        assert_eq!(
            outcome_of(Err(&AppError::OperationCancelled), false),
            JobOutcome::Cancelled
        );
        assert_eq!(
            outcome_of(Err(&AppError::Io(std::io::Error::other("x"))), false),
            JobOutcome::Failed
        );
    }

    fn row(name: &str, reason: &str, detail: &str) -> ReportRow {
        ReportRow {
            name: name.to_string(),
            location: String::new(),
            reason: reason.to_string(),
            detail: detail.to_string(),
        }
    }

    fn row_at(location: &str, name: &str, reason: &str) -> ReportRow {
        ReportRow {
            location: location.to_string(),
            ..row(name, reason, "")
        }
    }

    /// The error text is the first line, followed by the heading and the item lines. Only an item
    /// whose `detail` is non-empty gets `(...)` appended.
    #[test]
    fn detail_text_keeps_the_error_body_and_lists_the_unfinished_items() {
        let items = vec![
            row("a.txt", "スキップ", ""),
            row("b.txt", "失敗", "アクセス拒否"),
        ];
        let text = detail_text(
            Some("何かがおかしい"),
            &items,
            "運ばれなかった項目:",
            &|n| format!("ほか {n} 件"),
        );
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[0], "何かがおかしい");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "運ばれなかった項目:");
        assert_eq!(lines[3], "a.txt: スキップ");
        assert_eq!(lines[4], "b.txt: 失敗 (アクセス拒否)");
        assert_eq!(lines.len(), 5);
    }

    /// **Leaves with the same name can be told apart by their source.**
    ///
    /// When both `D:\A\report.txt` and `D:\B\report.txt` fail, listing only the names gives two
    /// lines of `report.txt: 失敗` (`report.txt: Failed`), and it cannot be told which item is
    /// in which folder. The transfer report dialog can tell them apart with its "Location"
    /// column, but that one is modal and disappears when closed — if it were dropped here, the
    /// place to look back at, the distinction could never be made again. An item whose source is
    /// empty (flat IDs) gets only the name.
    #[test]
    fn detail_text_tells_same_named_items_apart_by_their_location() {
        let items = vec![
            row_at("D:\\A", "report.txt", "失敗"),
            row_at("D:\\B", "report.txt", "失敗"),
            row_at("", "report.txt", "スキップ"),
        ];
        let text = detail_text(None, &items, "見出し", &|n| format!("ほか {n} 件"));
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[1], "report.txt [D:\\A]: 失敗");
        assert_eq!(lines[2], "report.txt [D:\\B]: 失敗");
        assert_eq!(lines[3], "report.txt: スキップ");
    }

    /// **Bidirectional control characters in names and sources are neutralized when shown.**
    ///
    /// Fed as is to the EDIT, `photo<U+202E>gnp.exe` makes even the following reason look
    /// reversed, so the forgery of "making an exe look like a png" works on the screen meant for
    /// checking errors (the same type as #1987). `display_safe` replaces the control character
    /// with a visible one, so this checks that no `U+202E` remains in the output while the
    /// spelling of the original name does.
    #[test]
    fn detail_text_neutralises_bidi_controls_in_names_and_locations() {
        let items = vec![row_at("D:\\in\u{202E}box", "photo\u{202E}gnp.exe", "失敗")];
        let text = detail_text(None, &items, "見出し", &|n| format!("ほか {n} 件"));
        assert!(
            !text.contains('\u{202E}'),
            "the bidirectional control character remains as is: {text:?}"
        );
        assert!(
            text.contains("photo") && text.contains("gnp.exe"),
            "the spelling of the name was lost: {text:?}"
        );
        assert!(
            text.contains("box"),
            "the spelling of the source was lost: {text:?}"
        );
        let expected_name = display_safe("photo\u{202E}gnp.exe");
        assert!(
            text.contains(expected_name.as_ref()),
            "the name is not in the display_safe form: {text:?}"
        );
    }

    /// When the item count exceeds the cap, the excess is not listed and becomes a line with only
    /// the count.
    #[test]
    fn detail_text_caps_the_item_list() {
        let items: Vec<ReportRow> = (0..201)
            .map(|i| row(&format!("f{i}.txt"), "スキップ", ""))
            .collect();
        let text = detail_text(None, &items, "見出し", &|n| format!("ほか {n} 件"));
        let lines: Vec<&str> = text.split("\r\n").collect();
        // 1 heading line + 200 items + 1 line for the remaining count
        assert_eq!(lines.len(), 1 + MAX_DETAIL_ITEMS + 1);
        assert_eq!(lines.last(), Some(&"ほか 1 件"));
    }

    /// With neither an error nor items, the result is an empty string.
    #[test]
    fn detail_text_is_empty_when_there_is_nothing_to_say() {
        assert_eq!(detail_text(None, &[], "見出し", &|n| format!("{n}")), "");
    }

    /// All four outcomes map to separate labels.
    #[test]
    fn every_outcome_maps_to_its_own_label() {
        let labels = labels();
        let mapped: Vec<&str> = [
            JobOutcome::Succeeded,
            JobOutcome::Incomplete,
            JobOutcome::Failed,
            JobOutcome::Cancelled,
        ]
        .into_iter()
        .map(|outcome| labels.of(outcome))
        .collect();
        assert_eq!(mapped, vec!["成功", "一部未完了", "失敗", "中止"]);
    }

    /// The time goes down to the seconds.
    #[test]
    fn the_time_column_carries_seconds() {
        let mut history = JobHistory::new();
        history.push(job(1, "コピー", at(7)));

        let rows = history_rows(&history, &labels());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].finished, "2026/09/12 10:30:07");
    }
}
