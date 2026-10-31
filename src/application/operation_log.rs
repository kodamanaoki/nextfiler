//! The type of the "target of an operation" recorded in the persistent operation log (#1449).
//!
//! The job itself declares it with
//! [`FileJob::log_subjects`](crate::application::job_manager::FileJob::log_subjects) and carries it
//! to the UI in the completion notification. The UI label holds only a summary (`a.txt ほか 3 件`,
//! meaning "a.txt and 3 others"), and jobs submitted by Undo/Redo do not pass through the merge
//! point of the label, so the target is taken from the job.
//!
//! Only pure types of the application layer are placed here (no I/O, and no `fl!`).

use std::path::Path;

/// The upper bound of the items recorded for one operation. Anything beyond it is not held
/// individually; only the count (total) remains.
pub const MAX_SUBJECT_ITEMS: usize = 1000;

/// One item that is the target of an operation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SubjectItem {
    /// The display name. **Not derived from the path** (on flat-id FSs the path is the id.
    /// The same convention as `UnfinishedItem::name`). If the job has a name, it is used,
    /// and if not it is substituted with the lossy form of `path.file_name()`.
    pub name: String,
    /// The path in FS boundary form, as a string from `to_string_lossy()`.
    pub path: String,
    /// `Some` (the path after the rename) only for operations like rename where "the one
    /// destination item" is determined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

impl SubjectItem {
    /// Built from a name and a path.
    pub fn of(name: impl Into<String>, path: &Path) -> Self {
        Self {
            name: name.into(),
            path: path.to_string_lossy().into_owned(),
            to: None,
        }
    }

    /// An item without a name. The name is the lossy form of `file_name()`, or the whole path if
    /// there is none.
    pub fn named_by_path(path: &Path) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        Self::of(name, path)
    }

    /// Rename (from to to).
    pub fn renamed(name: impl Into<String>, from: &Path, to: &Path) -> Self {
        Self {
            to: Some(to.to_string_lossy().into_owned()),
            ..Self::of(name, from)
        }
    }
}

/// The full set of targets of one operation.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OperationSubjects {
    /// Up to [`MAX_SUBJECT_ITEMS`] items from the head.
    pub items: Vec<SubjectItem>,
    /// The number of items before truncation.
    pub total: usize,
    /// The destination folder (the output destination of copy, move and extraction, the archive
    /// path of compression, etc.). `None` for operations without one.
    pub destination: Option<String>,
}

impl OperationSubjects {
    /// Counts the items while cutting at the upper bound.
    pub fn new(items: impl IntoIterator<Item = SubjectItem>, destination: Option<&Path>) -> Self {
        let mut kept = Vec::new();
        let mut total = 0usize;
        for item in items {
            total += 1;
            if kept.len() < MAX_SUBJECT_ITEMS {
                kept.push(item);
            }
        }
        Self {
            items: kept,
            total,
            destination: destination.map(|d| d.to_string_lossy().into_owned()),
        }
    }

    /// Re-confirms the destination with the results (the `(source, landing)` of
    /// `TransferUndoInfo::items`).
    ///
    /// **Do not leave it as the planned value.** The declaration is the value before the job runs,
    /// and with the collision avoidance of a rename (the shell makes it land at `b (2).txt`, #2353)
    /// or the copy's "keep both", the actual landing differs from the plan. If the planned value
    /// were recorded, the screen that looks up "where the vanished file went" would point to **a
    /// different existing file**.
    ///
    /// Matching is done only by exact match of the original path (no inference). Results whose left
    /// side matches none of the items (the `(parent, created thing)` of create-type operations,
    /// items under a descended directory, etc.) are not touched.
    pub fn apply_landed(&mut self, landed: &[(std::path::PathBuf, std::path::PathBuf)]) {
        if landed.is_empty() {
            return;
        }
        let by_source: std::collections::HashMap<String, &std::path::PathBuf> = landed
            .iter()
            .rev()
            .map(|(from, to)| (from.to_string_lossy().into_owned(), to))
            .collect();
        for item in &mut self.items {
            if let Some(to) = by_source.get(&item.path)
                && to.to_string_lossy() != item.path
            {
                item.to = Some(to.to_string_lossy().into_owned());
            }
        }
    }
}

/// The origin of a recorded operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogOrigin {
    Forward,
    Undo,
    Redo,
}

/// The outcome of a recorded operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogOutcome {
    Succeeded,
    Incomplete,
    Failed,
    Cancelled,
}

/// One entry of the persistent operation log. It becomes one line of `operation_log.jsonl`.
///
/// chrono is built without the serde feature, so the time is held as a string.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OperationLogEntry {
    /// The completion time. RFC 3339 (with the local offset. `chrono::Local::now().to_rfc3339()`).
    pub at: String,
    /// The kind (a noun frozen in the locale at recording time. E.g. `コピー`, meaning "Copy").
    pub operation: String,
    pub origin: LogOrigin,
    pub outcome: LogOutcome,
    /// The summary of the target (derived from the label). Empty if none.
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub items: Vec<SubjectItem>,
    /// The number of items before truncation.
    #[serde(default)]
    pub total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// The error text and the items that were not carried (CRLF-separated). Empty if none.
    #[serde(default)]
    pub detail: String,
}

impl OperationLogEntry {
    /// Reads `at` as a time. `None` if it cannot be interpreted.
    pub fn at_local(&self) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        chrono::DateTime::parse_from_rfc3339(&self.at).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_round_trips_through_json() {
        let mut e = OperationLogEntry {
            at: chrono::Local::now().to_rfc3339(),
            operation: "コピー".into(),
            origin: LogOrigin::Undo,
            outcome: LogOutcome::Incomplete,
            target: "a.txt ほか 1 件".into(),
            items: vec![SubjectItem::named_by_path(Path::new("C:\\a\\a.txt"))],
            total: 2,
            destination: None,
            detail: "x\r\ny".into(),
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(!json.contains("destination"));
        assert!(!json.contains('\n'));
        assert_eq!(serde_json::from_str::<OperationLogEntry>(&json).unwrap(), e);
        assert!(e.at_local().is_some());
        e.destination = Some("D:\\dst".into());
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("destination"));
        assert_eq!(serde_json::from_str::<OperationLogEntry>(&json).unwrap(), e);
    }

    #[test]
    fn subjects_cap_items_but_keep_the_total() {
        let items = (0..MAX_SUBJECT_ITEMS + 1)
            .map(|i| SubjectItem::of(format!("f{i}"), Path::new(&format!("C:\\d\\f{i}"))));
        let s = OperationSubjects::new(items, None);
        assert_eq!(s.items.len(), MAX_SUBJECT_ITEMS);
        assert_eq!(s.total, MAX_SUBJECT_ITEMS + 1);
    }

    /// If the landing of a rename differs from the plan, the destination becomes the actual result.
    /// A landing is added to copy items. A result that does not match (the
    /// `(parent, created thing)` of create-type operations) changes nothing.
    #[test]
    fn landed_paths_replace_the_planned_destination() {
        use std::path::PathBuf;
        let mut s = OperationSubjects::new(
            [
                SubjectItem::renamed(
                    "b.txt",
                    Path::new("C:\\w\\a.txt"),
                    Path::new("C:\\w\\b.txt"),
                ),
                SubjectItem::of("c.txt", Path::new("C:\\w\\c.txt")),
                SubjectItem::of("d.txt", Path::new("C:\\w\\d.txt")),
            ],
            None,
        );
        s.apply_landed(&[
            (
                PathBuf::from("C:\\w\\a.txt"),
                PathBuf::from("C:\\w\\b (2).txt"),
            ),
            (
                PathBuf::from("C:\\w\\c.txt"),
                PathBuf::from("D:\\dst\\c.txt"),
            ),
            (PathBuf::from("C:\\w"), PathBuf::from("C:\\w\\new")),
        ]);
        assert_eq!(s.items[0].to.as_deref(), Some("C:\\w\\b (2).txt"));
        assert_eq!(s.items[1].to.as_deref(), Some("D:\\dst\\c.txt"));
        assert_eq!(s.items[2].to, None);
    }

    #[test]
    fn subjects_keep_the_destination_text() {
        let s = OperationSubjects::new(
            [SubjectItem::named_by_path(Path::new("C:\\a\\x.txt"))],
            Some(Path::new("D:\\dst")),
        );
        assert_eq!(s.destination.as_deref(), Some("D:\\dst"));
        assert_eq!(s.items[0].name, "x.txt");
        assert_eq!(s.total, 1);
    }
}
