//! The pure, UI-side part of the persistent operation log (#1449).
//!
//! One entry is built from the same material as the in-session history of completed jobs (#2020,
//! [`job_history`](super::job_history)) ([`CompletedJob`]), plus the subjects the job itself
//! declared ([`OperationSubjects`]; the completion notification carries them) and the origin
//! (Normal / Undo / Redo). There are exactly two recording points, and
//! `tests/operation_log_record_point_test.rs` pins both:
//!
//! - `FileOperationController::handle_file_op_complete` — every job that went through
//!   `JobManager` ([`entry_from`]).
//! - `FileOperationController::run_recycle_bin_shell_op` — the three Recycle Bin operations the
//!   shell runs synchronously on the UI thread (restore and delete of the selection, emptying;
//!   #3030, [`shell_op_entry`]). They have no job and so no completion notification, but they all
//!   merge in that one function (#3047), so one more point covers them.
//!
//! # Relation to the in-session history
//!
//! Jobs stay in both. The latter is the "latest result" tied to a `JobId` in the lower part of the
//! job list; the former is the record of "what went where" that survives restarts. The sets that
//! get in also differ — the former takes only the jobs whose `log_subjects()` is `Some` (those
//! that can change real entities) and leaves out hash calculation and duplicate search.
//!
//! # What does not get in
//!
//! Other operations that do not go through `JobManager` (verbs of the shell's right-click menu,
//! operations performed by other apps), and a Recycle Bin operation that changed nothing and
//! reported no error (the shell's confirmation was cancelled, or there was nothing to empty — the
//! same as a job whose confirmation is cancelled before it is submitted).

use crate::application::operation_log::{
    LogOrigin, LogOutcome, OperationLogEntry, OperationSubjects,
};
use crate::presentation::components::job_history::{CompletedJob, JobOutcome};
use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

/// Decides the origin from the Undo context of a completed job.
///
/// **Read it before the context is consumed** (`UndoController::handle_completion` removes it).
/// A job with no context (permanent deletion, compression, and so on — outside the scope of Undo)
/// is a normal operation.
pub fn origin_of(context: Option<&JobHistoryContext>) -> LogOrigin {
    match context {
        Some(JobHistoryContext::Undo(_)) => LogOrigin::Undo,
        Some(JobHistoryContext::Redo(_)) => LogOrigin::Redo,
        _ => LogOrigin::Forward,
    }
}

/// Maps the outcome of the in-session history to the value that is persisted.
pub fn log_outcome(outcome: JobOutcome) -> LogOutcome {
    match outcome {
        JobOutcome::Succeeded => LogOutcome::Succeeded,
        JobOutcome::Incomplete => LogOutcome::Incomplete,
        JobOutcome::Failed => LogOutcome::Failed,
        JobOutcome::Cancelled => LogOutcome::Cancelled,
    }
}

/// Builds one record. The time is the same completion time as the in-session history.
pub fn entry_from(
    record: &CompletedJob,
    origin: LogOrigin,
    subjects: OperationSubjects,
) -> OperationLogEntry {
    OperationLogEntry {
        at: record.at.to_rfc3339(),
        operation: record.operation.clone(),
        origin,
        outcome: log_outcome(record.outcome),
        target: record.target.clone(),
        items: subjects.items,
        total: subjects.total,
        destination: subjects.destination,
        detail: record.detail.clone(),
    }
}

/// Builds one record of a Recycle Bin operation the shell ran synchronously (#3030), or `None`
/// when there is nothing to record.
///
/// The shell returns `Ok` even when its confirmation is cancelled, so the outcome is decided from
/// the results and the error together. `changed` is "at least one item changed"; `all_confirmed`
/// is "every item is confirmed to have changed". Deleting and restoring the selection confirm item
/// by item (an item passed over in the shell's own dialog, or whose check failed, is not
/// confirmed); emptying names no items and passes `true`.
///
/// | changed | all confirmed | error | recorded as |
/// | --- | --- | --- | --- |
/// | yes | yes | none | Succeeded |
/// | yes | no | none | Incomplete (an item was skipped or could not be confirmed) |
/// | yes | either | some | Incomplete (part of it went through, #1764) |
/// | no | either | some | Failed |
/// | no | either | none | not recorded (cancelled at the shell's confirmation, or nothing to do) |
///
/// The origin is always "Normal": these operations cannot be undone (`Opaque` in the Undo
/// history), so no Undo / Redo ever reruns them. The target summary is left empty — the list then
/// names the first item and the count of the rest — and the detail is the error text.
pub fn shell_op_entry(
    operation: String,
    changed: bool,
    all_confirmed: bool,
    error: Option<String>,
    subjects: OperationSubjects,
    at: chrono::DateTime<chrono::Local>,
) -> Option<OperationLogEntry> {
    let outcome = match (changed, all_confirmed, error.is_some()) {
        (true, true, false) => LogOutcome::Succeeded,
        (true, _, _) => LogOutcome::Incomplete,
        (false, _, true) => LogOutcome::Failed,
        (false, _, false) => return None,
    };
    Some(OperationLogEntry {
        at: at.to_rfc3339(),
        operation,
        origin: LogOrigin::Forward,
        outcome,
        target: String::new(),
        items: subjects.items,
        total: subjects.total,
        destination: subjects.destination,
        detail: error.unwrap_or_default(),
    })
}

/// Records one entry in the persistent operation log (it only posts to the writer thread).
///
/// The **only entrance** called from the two recording points (`handle_file_op_complete` and
/// `run_recycle_bin_shell_op`), and the only place that calls the writer's `record_configured`
/// (`tests/operation_log_record_point_test.rs`). Tests stack the entries with
/// [`capture_records`] in place of the writer, to see what a recording point built.
pub fn record_completed_job(entry: OperationLogEntry) {
    #[cfg(test)]
    if CAPTURED.with(|c| {
        let mut c = c.borrow_mut();
        match c.as_mut() {
            Some(list) => {
                list.push(entry.clone());
                true
            }
            None => false,
        }
    }) {
        return;
    }
    crate::infrastructure::operation_log_repository::OperationLogWriter::global()
        .record_configured(entry);
}

#[cfg(test)]
thread_local! {
    static CAPTURED: std::cell::RefCell<Option<Vec<OperationLogEntry>>> =
        const { std::cell::RefCell::new(None) };
}

/// For tests: collects what was recorded during `f` without sending it to the writer, and returns
/// it (this thread only).
#[cfg(test)]
pub fn capture_records(f: impl FnOnce()) -> Vec<OperationLogEntry> {
    CAPTURED.with(|c| *c.borrow_mut() = Some(Vec::new()));
    f();
    CAPTURED.with(|c| c.borrow_mut().take().unwrap_or_default())
}

/// The text used by the list, the details and the export. The caller resolves the i18n and passes
/// it here (the same shape as `job_history::OutcomeLabels`; `fl!` is not looked up inside this
/// group of functions).
pub struct LogLabels<'a> {
    pub forward: &'a str,
    pub undo: &'a str,
    pub redo: &'a str,
    pub succeeded: &'a str,
    pub incomplete: &'a str,
    pub failed: &'a str,
    pub cancelled: &'a str,
    /// For an operation without a summary of its target, appends "and N more" to the first item
    /// name (`(first, N)`).
    pub target_many: &'a dyn Fn(&str, usize) -> String,
    /// The "Destination: …" line of the details.
    pub destination: &'a dyn Fn(&str) -> String,
    /// The "Items (N):" heading of the details.
    pub items_heading: &'a dyn Fn(usize) -> String,
    /// The line with the number of items not recorded because of the cap.
    pub truncated: &'a dyn Fn(usize) -> String,
}

impl LogLabels<'_> {
    fn origin(&self, origin: LogOrigin) -> &str {
        match origin {
            LogOrigin::Forward => self.forward,
            LogOrigin::Undo => self.undo,
            LogOrigin::Redo => self.redo,
        }
    }

    fn outcome(&self, outcome: LogOutcome) -> &str {
        match outcome {
            LogOutcome::Succeeded => self.succeeded,
            LogOutcome::Incomplete => self.incomplete,
            LogOutcome::Failed => self.failed,
            LogOutcome::Cancelled => self.cancelled,
        }
    }
}

/// One row of the list (it also holds the body of the details and of the export).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRow {
    pub time: String,
    pub operation: String,
    pub origin: String,
    pub outcome: String,
    pub target: String,
    /// The body fed to the EDIT of the details (CRLF-separated).
    pub detail: String,
    /// The full text matched by the search, lowercased. It is built only once, when the row is
    /// built, so that not every row is rebuilt on every keystroke (up to 100000 entries are kept,
    /// and one entry's details hold up to 1000 paths).
    search_text: String,
}

/// The format of the time shown in the list. Down to the seconds, like the in-session history
/// and the notification history.
const TIME_FORMAT: &str = "%Y/%m/%d %H:%M:%S";

/// Builds up to `max` rows, **newest first**, from the records (oldest first).
///
/// The writer thread rewrites the file only after the cap is exceeded a little (to avoid
/// rewriting every time), so the file may hold more than the cap. What is shown is trimmed to
/// the count in the settings.
pub fn newest_rows(
    entries: &[OperationLogEntry],
    max: usize,
    labels: &LogLabels<'_>,
) -> Vec<LogRow> {
    entries
        .iter()
        .rev()
        .take(max)
        .map(|entry| row_of(entry, labels))
        .collect()
}

fn row_of(entry: &OperationLogEntry, labels: &LogLabels<'_>) -> LogRow {
    use crate::domain::suspicious_name::display_safe;

    let time = entry
        .at_local()
        .map(|at| at.format(TIME_FORMAT).to_string())
        .unwrap_or_else(|| entry.at.clone());
    // The summary is what the label built through `display_safe`. For an operation without one
    // (deletion, attribute change, and so on) it is built from the first item name — the name is
    // raw, so it is passed through here (#1987).
    let target = if !entry.target.is_empty() {
        entry.target.clone()
    } else {
        match entry.items.first() {
            Some(first) if entry.total > 1 => {
                (labels.target_many)(&display_safe(&first.name), entry.total - 1)
            }
            Some(first) => display_safe(&first.name).into_owned(),
            None => String::new(),
        }
    };
    let mut row = LogRow {
        time,
        operation: entry.operation.clone(),
        origin: labels.origin(entry.origin).to_string(),
        outcome: labels.outcome(entry.outcome).to_string(),
        target,
        detail: detail_text(entry, labels),
        search_text: String::new(),
    };
    row.search_text = [
        row.time.as_str(),
        row.operation.as_str(),
        row.origin.as_str(),
        row.outcome.as_str(),
        row.target.as_str(),
        row.detail.as_str(),
    ]
    .join("\n")
    .to_lowercase();
    row
}

/// The body of the details. In order: the destination, the full paths of the targets (a rename is
/// `before → after`; `name — path` when the path does not end in the item's name, #3030), the
/// number of items not recorded, and the error text.
///
/// **Paths are passed through [`display_safe`](crate::domain::suspicious_name::display_safe)**
/// (#1987). If `U+202E` remains in a name or path, the following lines also look reversed inside
/// the EDIT, and the destination can be forged on the screen meant for checking "where the
/// vanished file went".
fn detail_text(entry: &OperationLogEntry, labels: &LogLabels<'_>) -> String {
    use crate::domain::suspicious_name::display_safe;

    let mut lines: Vec<String> = Vec::new();
    if let Some(dest) = &entry.destination {
        lines.push((labels.destination)(&display_safe(dest)));
    }
    if !entry.items.is_empty() {
        lines.push((labels.items_heading)(entry.total.max(entry.items.len())));
        for item in &entry.items {
            // When the path does not end in the display name — a Recycle Bin item (`$R…`, #3030)
            // or a flat-id cloud (the path is the id) — the path alone does not say which file
            // it was, so the name goes in front. The search and the export are built from this
            // text, so the name becomes searchable too.
            // A rename records the new name, which the `to` path ends in.
            let ends_in_name = |path: &str| {
                std::path::Path::new(path)
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy() == item.name.as_str())
            };
            let named_by_path =
                ends_in_name(&item.path) || item.to.as_deref().is_some_and(ends_in_name);
            let mut line = if named_by_path || item.name.is_empty() {
                display_safe(&item.path).into_owned()
            } else {
                format!(
                    "{} \u{2014} {}",
                    display_safe(&item.name),
                    display_safe(&item.path)
                )
            };
            if let Some(to) = &item.to {
                line.push_str(" \u{2192} ");
                line.push_str(&display_safe(to));
            }
            lines.push(line);
        }
        let dropped = entry.total.saturating_sub(entry.items.len());
        if dropped > 0 {
            lines.push((labels.truncated)(dropped));
        }
    }
    if !entry.detail.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        // The error text contains the names of the items that were not carried (built by the
        // in-session history's `detail_text`). Neutralize bidirectional control characters just
        // as for names — records are read across restarts, so do not rely on how the version
        // that wrote them built the text.
        lines.push(display_safe(&entry.detail).into_owned());
    }
    lines.join("\r\n")
}

/// Whether a row matches the search words. A row that contains **all** of the whitespace-separated
/// words (AND), ignoring case. What is matched is the columns visible in the list and the full
/// text of the details (full paths, destination, error text) — the aim is to look up a "vanished
/// file" by its name or folder, so looking only at the summary in the list is not enough.
pub fn matches(row: &LogRow, query: &str) -> bool {
    query
        .split_whitespace()
        .all(|word| row.search_text.contains(&word.to_lowercase()))
}

/// The indices of the rows that match the search words (the order is kept). An empty query
/// matches everything.
pub fn filter_indices(rows: &[LogRow], query: &str) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| matches(row, query))
        .map(|(index, _)| index)
        .collect()
}

/// The body of the export. One entry is written as a tab-separated heading line (time,
/// operation, origin, result, target) followed by the details indented one level, and entries
/// are separated by a blank line. Line breaks are CRLF (so that Notepad reads it as is). The
/// details are what [`detail_text`] produced after `display_safe`.
pub fn export_text(rows: &[&LogRow]) -> String {
    let mut out = String::new();
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            out.push_str("\r\n");
        }
        out.push_str(
            &[
                row.time.as_str(),
                row.operation.as_str(),
                row.origin.as_str(),
                row.outcome.as_str(),
                row.target.as_str(),
            ]
            .join("\t"),
        );
        out.push_str("\r\n");
        for line in row.detail.split("\r\n").filter(|l| !l.is_empty()) {
            out.push('\t');
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::JobId;
    use crate::application::operation_log::SubjectItem;
    use chrono::{Local, TimeZone};
    use std::path::Path;

    fn completed(outcome: JobOutcome) -> CompletedJob {
        CompletedJob {
            id: JobId::from_raw(7),
            operation: "削除".to_string(),
            target: "a.txt ほか 1 件".to_string(),
            outcome,
            detail: "理由".to_string(),
            at: Local
                .with_ymd_and_hms(2026, 10, 18, 9, 5, 3)
                .single()
                .expect("the fixed date and time are not unique in local time"),
        }
    }

    /// A shell-run Recycle Bin operation is decided by its results and its error together (#3030).
    ///
    /// **Fails when**: a cancel at the shell's confirmation (no change, no error) is recorded, a
    /// partial run is recorded as a plain success or failure, or the subjects / error text do not
    /// reach the entry.
    #[test]
    fn shell_op_entry_maps_results_and_error_to_the_outcome() {
        let at = Local
            .with_ymd_and_hms(2026, 11, 15, 10, 0, 0)
            .single()
            .expect("the fixed date and time are not unique in local time");
        let subjects = || {
            OperationSubjects::new(
                [SubjectItem::of(
                    "a.txt",
                    Path::new("C:\\$Recycle.Bin\\S-1\\$R1.txt"),
                )],
                None,
            )
        };
        let entry_of = |changed, all_confirmed, error: Option<&str>| {
            shell_op_entry(
                "Restore".to_string(),
                changed,
                all_confirmed,
                error.map(str::to_string),
                subjects(),
                at,
            )
        };

        let entry = |changed, error| entry_of(changed, true, error);

        assert_eq!(entry(false, None), None, "a cancel must not be recorded");
        assert_eq!(entry_of(false, false, None), None);
        let outcome = |changed, all, error| entry_of(changed, all, error).map(|e| e.outcome);
        assert_eq!(outcome(true, true, None), Some(LogOutcome::Succeeded));
        assert_eq!(
            outcome(true, false, None),
            Some(LogOutcome::Incomplete),
            "an item that was not confirmed gone must not read as a success"
        );
        assert_eq!(
            outcome(true, true, Some("gone")),
            Some(LogOutcome::Incomplete)
        );
        assert_eq!(outcome(false, true, Some("gone")), Some(LogOutcome::Failed));

        let full = entry(true, Some("gone")).expect("recorded");
        assert_eq!(full.operation, "Restore");
        assert_eq!(full.origin, LogOrigin::Forward);
        assert_eq!(full.at, at.to_rfc3339());
        assert_eq!(full.items, subjects().items);
        assert_eq!(full.total, 1);
        assert_eq!(full.destination, None);
        assert_eq!(full.detail, "gone");
        assert_eq!(full.target, "");
    }

    /// A job with no context (permanent deletion, etc.) and a forward context are "Normal".
    #[test]
    fn jobs_without_an_undo_context_are_forward() {
        assert_eq!(origin_of(None), LogOrigin::Forward);
    }

    /// Undo and Redo contexts each name their own origin, and a forward context is "Normal".
    #[test]
    fn undo_and_redo_contexts_name_their_origin() {
        use crate::presentation::windows::window_state::undo_controller::{
            HistoryEntry, OperationRecord,
        };
        let entry = || HistoryEntry::from(OperationRecord::Opaque { op_type: 0 });
        assert_eq!(
            origin_of(Some(&JobHistoryContext::Undo(entry()))),
            LogOrigin::Undo
        );
        assert_eq!(
            origin_of(Some(&JobHistoryContext::Redo(entry()))),
            LogOrigin::Redo
        );
        assert_eq!(
            origin_of(Some(&JobHistoryContext::Forward(OperationRecord::Opaque {
                op_type: 0
            }))),
            LogOrigin::Forward
        );
    }

    /// One entry carries the targets, the destination, the outcome and the time, all of them.
    #[test]
    fn entry_carries_the_subjects_and_the_record() {
        let subjects = OperationSubjects::new(
            [
                SubjectItem::of("a.txt", Path::new("C:\\w\\a.txt")),
                SubjectItem::of("b.txt", Path::new("C:\\w\\b.txt")),
            ],
            Some(Path::new("D:\\dst")),
        );
        let entry = entry_from(&completed(JobOutcome::Failed), LogOrigin::Undo, subjects);
        assert_eq!(entry.operation, "削除");
        assert_eq!(entry.origin, LogOrigin::Undo);
        assert_eq!(entry.outcome, LogOutcome::Failed);
        assert_eq!(entry.target, "a.txt ほか 1 件");
        assert_eq!(entry.items.len(), 2);
        assert_eq!(entry.items[1].path, "C:\\w\\b.txt");
        assert_eq!(entry.total, 2);
        assert_eq!(entry.destination.as_deref(), Some("D:\\dst"));
        assert_eq!(entry.detail, "理由");
        let at = entry.at_local().expect("cannot be read back as RFC 3339");
        assert_eq!(
            at.format("%Y/%m/%d %H:%M:%S").to_string(),
            "2026/10/18 09:05:03"
        );
    }

    /// All four outcomes map to separate values.
    #[test]
    fn every_outcome_maps_to_its_own_log_value() {
        let mapped: Vec<LogOutcome> = [
            JobOutcome::Succeeded,
            JobOutcome::Incomplete,
            JobOutcome::Failed,
            JobOutcome::Cancelled,
        ]
        .into_iter()
        .map(log_outcome)
        .collect();
        assert_eq!(
            mapped,
            vec![
                LogOutcome::Succeeded,
                LogOutcome::Incomplete,
                LogOutcome::Failed,
                LogOutcome::Cancelled
            ]
        );
    }

    fn labels() -> LogLabels<'static> {
        LogLabels {
            forward: "通常",
            undo: "取り消し",
            redo: "やり直し",
            succeeded: "成功",
            incomplete: "一部未転送",
            failed: "失敗",
            cancelled: "中止",
            target_many: &|first, n| format!("{first} ほか {n} 件"),
            destination: &|path| format!("宛先: {path}"),
            items_heading: &|n| format!("対象（{n} 件）:"),
            truncated: &|n| format!("ほか {n} 件は記録していません。"),
        }
    }

    fn entry(at: &str, operation: &str, items: &[(&str, &str)]) -> OperationLogEntry {
        OperationLogEntry {
            at: at.to_string(),
            operation: operation.to_string(),
            origin: LogOrigin::Forward,
            outcome: LogOutcome::Succeeded,
            target: String::new(),
            items: items
                .iter()
                .map(|(name, path)| SubjectItem::of(*name, Path::new(path)))
                .collect(),
            total: items.len(),
            destination: None,
            detail: String::new(),
        }
    }

    /// Rows are newest first, and older ones beyond the cap are not shown.
    #[test]
    fn rows_are_newest_first_and_capped() {
        let entries = vec![
            entry("2026-10-18T09:00:01+09:00", "1", &[]),
            entry("2026-10-18T09:00:02+09:00", "2", &[]),
            entry("2026-10-18T09:00:03+09:00", "3", &[]),
        ];
        let rows = newest_rows(&entries, 2, &labels());
        let ops: Vec<&str> = rows.iter().map(|r| r.operation.as_str()).collect();
        assert_eq!(ops, vec!["3", "2"]);
        assert_eq!(rows[0].time, "2026/10/18 09:00:03");
    }

    /// An operation without a summary (deletion, etc.) shows its target as the first item name
    /// and the number of the rest.
    #[test]
    fn target_falls_back_to_the_first_item() {
        let one = entry("x", "削除", &[("a.txt", "C:\\w\\a.txt")]);
        let many = entry(
            "x",
            "削除",
            &[("a.txt", "C:\\w\\a.txt"), ("b.txt", "C:\\w\\b.txt")],
        );
        let rows = newest_rows(&[one, many], 10, &labels());
        assert_eq!(rows[0].target, "a.txt ほか 1 件");
        assert_eq!(rows[1].target, "a.txt");
        // A time that cannot be read is shown as is (the row is not dropped).
        assert_eq!(rows[0].time, "x");
    }

    /// The details hold the destination, the full paths (a rename is before → after), the number
    /// of items not recorded, and the error text.
    #[test]
    fn detail_lists_full_paths_and_what_was_left_out() {
        let mut e = entry("x", "改名", &[]);
        e.items = vec![SubjectItem::renamed(
            "new.txt",
            Path::new("C:\\w\\old.txt"),
            Path::new("C:\\w\\new.txt"),
        )];
        e.total = 3;
        e.destination = Some("D:\\dst".to_string());
        e.detail = "アクセスが拒否されました".to_string();
        let row = &newest_rows(&[e], 10, &labels())[0];
        let lines: Vec<&str> = row.detail.split("\r\n").collect();
        assert_eq!(
            lines,
            vec![
                "宛先: D:\\dst",
                "対象（3 件）:",
                "C:\\w\\old.txt \u{2192} C:\\w\\new.txt",
                "ほか 2 件は記録していません。",
                "",
                "アクセスが拒否されました",
            ]
        );
    }

    /// Bidirectional control characters in paths and names are neutralized when shown (this
    /// prevents forging the destination; #1987).
    #[test]
    fn detail_and_target_neutralise_bidi_controls() {
        let e = entry(
            "x",
            "削除",
            &[(
                "photo\u{202E}gnp.exe",
                "C:\\in\u{202E}box\\photo\u{202E}gnp.exe",
            )],
        );
        let row = &newest_rows(&[e], 10, &labels())[0];
        assert!(!row.detail.contains('\u{202E}'), "{:?}", row.detail);
        assert!(!row.target.contains('\u{202E}'), "{:?}", row.target);
        assert!(
            row.detail.contains("gnp.exe"),
            "the spelling was lost: {:?}",
            row.detail
        );
    }

    /// The search also matches the full paths of the details, ignores case, and treats
    /// whitespace-separated words as AND.
    #[test]
    fn search_matches_paths_case_insensitively_with_and_semantics() {
        let entries = vec![
            entry("x", "削除", &[("Report.TXT", "C:\\Work\\Report.TXT")]),
            entry("x", "コピー", &[("other.txt", "D:\\x\\other.txt")]),
        ];
        let rows = newest_rows(&entries, 10, &labels());
        let hit = |q: &str| -> Vec<String> {
            filter_indices(&rows, q)
                .into_iter()
                .map(|i| rows[i].operation.clone())
                .collect()
        };
        assert_eq!(hit("c:\\work"), vec!["削除"]);
        assert_eq!(hit("report 削除"), vec!["削除"]);
        assert!(hit("report コピー").is_empty());
        assert_eq!(hit("  ").len(), 2, "an empty query matches all rows");
    }

    /// When a path does not end in the item's name (a Recycle Bin `$R…` path, #3030; a flat-id
    /// cloud), every item's name is shown in the details, and so can be searched and exported —
    /// the list's target names only the first. A name equal to the path's file name is not
    /// repeated.
    ///
    /// **Fails when**: the details show only the paths (the second original name cannot be found
    /// by search, nor read in the details or the export).
    #[test]
    fn names_that_the_path_does_not_carry_are_shown_and_searchable() {
        let entries = vec![entry(
            "x",
            "削除",
            &[
                ("a.txt", "C:\\$Recycle.Bin\\S-1\\$RAAAAAA.txt"),
                ("report.txt", "C:\\$Recycle.Bin\\S-1\\$RBBBBBB.txt"),
            ],
        )];
        let rows = newest_rows(&entries, 10, &labels());
        assert_eq!(filter_indices(&rows, "report.txt"), vec![0]);
        assert!(
            rows[0]
                .detail
                .contains("report.txt \u{2014} C:\\$Recycle.Bin\\S-1\\$RBBBBBB.txt"),
            "{:?}",
            rows[0].detail
        );
        assert!(export_text(&[&rows[0]]).contains("report.txt"));

        let plain = vec![entry("x", "削除", &[("a.txt", "C:\\w\\a.txt")])];
        let rows = newest_rows(&plain, 10, &labels());
        assert!(
            !rows[0].detail.contains('\u{2014}'),
            "a name the path already ends in is repeated: {:?}",
            rows[0].detail
        );
    }

    /// The export has, per entry, a tab-separated heading and the indented details, a blank line
    /// between entries, and CRLF.
    #[test]
    fn export_writes_one_block_per_row() {
        let entries = vec![
            entry(
                "2026-10-18T09:00:01+09:00",
                "削除",
                &[("a.txt", "C:\\w\\a.txt")],
            ),
            entry("2026-10-18T09:00:02+09:00", "作成", &[]),
        ];
        let rows = newest_rows(&entries, 10, &labels());
        let refs: Vec<&LogRow> = rows.iter().collect();
        let text = export_text(&refs);
        assert_eq!(
            text,
            "2026/10/18 09:00:02\t作成\t通常\t成功\t\r\n\
             \r\n\
             2026/10/18 09:00:01\t削除\t通常\t成功\ta.txt\r\n\
             \t対象（1 件）:\r\n\
             \tC:\\w\\a.txt\r\n"
        );
    }
}
