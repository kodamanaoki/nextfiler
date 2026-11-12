//! The row model of the Undo history list (#1463).
//!
//! A pure function that maps `UndoState::undo_stack` (oldest first) to the rows the list dialog
//! shows (newest first). Every piece of text is resolved by the caller and passed in
//! ([`UndoHistoryLabels`]) — the same shape as `notification_history` / `job_history`; `fl!` is
//! not called here.
//!
//! # Where the verdict lives
//!
//! The rule for "can it be undone on its own" belongs to `selective::undo_blockers`. This module
//! only maps its result onto row indices and does not write the rule a second time.
//! [`selection_verdict`], which the dialog calls on every selection change, judges **on the
//! rows** by the same rule as `plan_selective_undo` at confirmation (for display). Whether
//! anything is actually undone is decided by `plan_selective_undo`, which looks the history up
//! again by id at confirmation.

use crate::presentation::windows::window_state::undo_controller::selective::undo_blockers;
use crate::presentation::windows::window_state::undo_controller::{HistoryEntry, OperationRecord};
use std::path::Path;

/// The format of the time shown in the list (time only; the history lives within a session, so
/// no date is needed).
const TIME_FORMAT: &str = "%H:%M:%S";

/// Resolved text (the caller looks it up in the current locale).
pub struct UndoHistoryLabels<'a> {
    /// Looks up the operation name from the operation type (`file_op::*`).
    pub operation: &'a dyn Fn(usize) -> String,
    /// "{first} (+{count} total)". `count` is the total.
    pub more: &'a dyn Fn(&str, usize) -> String,
}

/// Whether a row can be undone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    /// It can be undone on its own.
    Ready,
    /// A record that cannot be undone.
    NotReversible,
    /// Reversible, but a newer operation changes the same item.
    Blocked,
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoHistoryRow {
    /// The identity of the history entry (used to look it up again at confirmation).
    pub id: u64,
    pub time: String,
    pub operation: String,
    pub target: String,
    pub location: String,
    pub status: RowStatus,
    /// Whether the record can be undone (`is_undoable`).
    pub undoable: bool,
    /// The indices of the rows that must be selected together to undo this row on its own
    /// (**indices of the returned rows**).
    pub blockers: Vec<usize>,
}

/// Merges a sequence of names into one display. Two or more become the first name and the total.
fn names_text(names: Vec<String>, labels: &UndoHistoryLabels<'_>) -> String {
    match names.len() {
        0 => String::new(),
        1 => names.into_iter().next().unwrap_or_default(),
        n => (labels.more)(&names[0], n),
    }
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn target_text(record: &OperationRecord, labels: &UndoHistoryLabels<'_>) -> String {
    let names: Vec<String> = match record {
        OperationRecord::Rename {
            old_name, new_name, ..
        } => vec![format!("{old_name} → {new_name}")],
        OperationRecord::BatchRename { undo, .. } => undo
            .entries
            .iter()
            .map(|e| format!("{} → {}", e.old_name, e.new_name))
            .collect(),
        OperationRecord::Create { name, .. } => vec![name.clone()],
        OperationRecord::Delete { names, .. } => names.clone(),
        // The tail of the destination's boundary path can be an ID (Google Drive / Box / MEGA),
        // so take the name from the record (#2789).
        record @ (OperationRecord::Copy { .. } | OperationRecord::Move { .. }) => {
            record.transfer_dest_names().unwrap_or_default()
        }
        OperationRecord::Duplicate { items, .. } => {
            items.iter().map(|i| i.item.new_name.clone()).collect()
        }
        OperationRecord::CreateDirs { created_roots, .. } => {
            created_roots.iter().map(|p| file_name_of(p)).collect()
        }
        OperationRecord::CreateFiles { created, .. } => {
            created.iter().map(|p| file_name_of(p)).collect()
        }
        OperationRecord::Shortcut { items, .. } => {
            items.iter().map(|(_, lnk)| file_name_of(lnk)).collect()
        }
        OperationRecord::Link { items, .. } => {
            items.iter().map(|i| file_name_of(&i.link)).collect()
        }
        OperationRecord::SetAttributes { items, .. } => {
            items.iter().map(|i| file_name_of(&i.path)).collect()
        }
        OperationRecord::UpdateTimestamps { items, .. } => {
            items.iter().map(|i| i.name.clone()).collect()
        }
        OperationRecord::RotateImages { items, .. } => {
            items.iter().map(|p| file_name_of(p)).collect()
        }
        OperationRecord::Opaque { .. } => Vec::new(),
    };
    names_text(names, labels)
}

fn location_text(record: &OperationRecord) -> String {
    match record {
        OperationRecord::Copy { dest_dir, .. } | OperationRecord::Move { dest_dir, .. } => {
            dest_dir.to_string_lossy().into_owned()
        }
        _ => record
            .mutated_paths()
            .and_then(|paths| {
                paths
                    .first()
                    .and_then(|p| p.parent().map(Path::to_path_buf))
            })
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

/// Maps the history (`stack` is oldest first) to list rows. Returns them **newest first**.
pub fn history_rows(stack: &[HistoryEntry], labels: &UndoHistoryLabels<'_>) -> Vec<UndoHistoryRow> {
    let blockers = undo_blockers(stack);
    let last = stack.len().saturating_sub(1);
    // Index i of the stack is `last - i` among the returned rows.
    stack
        .iter()
        .enumerate()
        .rev()
        .map(|(i, entry)| {
            let undoable = entry.is_undoable();
            let row_blockers: Vec<usize> = blockers[i].iter().map(|&j| last - j).collect();
            let status = if !undoable {
                RowStatus::NotReversible
            } else if row_blockers.is_empty() {
                RowStatus::Ready
            } else {
                RowStatus::Blocked
            };
            UndoHistoryRow {
                id: entry.meta.id,
                time: entry
                    .meta
                    .recorded_at
                    .map(|t| t.format(TIME_FORMAT).to_string())
                    .unwrap_or_default(),
                operation: (labels.operation)(entry.record.op_type()),
                target: target_text(&entry.record, labels),
                location: location_text(&entry.record),
                status,
                undoable,
                blockers: row_blockers,
            }
        })
        .collect()
}

/// The verdict on a selection (used for the dialog's summary line and the enabled state of the
/// buttons).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionVerdict {
    NoneSelected,
    /// It can be undone. `count` is the number of selected rows.
    Ready {
        count: usize,
    },
    /// The selection contains a row that cannot be undone (`row` is an index into rows).
    NotReversible {
        row: usize,
    },
    /// To undo row `row`, the unselected row `by` is needed as well.
    BlockedBy {
        row: usize,
        by: usize,
    },
    /// Row `row` is blocked by a newer row `by` that **cannot be undone**. Selecting `by` does
    /// not clear it, so this is kept apart from [`BlockedBy`](Self::BlockedBy) — if the same
    /// text told the user to "select `by` too", the user who did as told would then run into
    /// "cannot be undone".
    BlockedByIrreversible {
        row: usize,
        by: usize,
    },
}

/// Judges the selected rows (indices into `rows`). Same rule as `plan_selective_undo` — if there
/// is a row that cannot be undone, it returns the first one; otherwise it returns the unselected
/// blocker, looking from the **oldest row**.
pub fn selection_verdict(rows: &[UndoHistoryRow], selected: &[usize]) -> SelectionVerdict {
    let mut selected: Vec<usize> = selected
        .iter()
        .copied()
        .filter(|&r| r < rows.len())
        .collect();
    if selected.is_empty() {
        return SelectionVerdict::NoneSelected;
    }
    if let Some(&row) = selected.iter().find(|&&r| !rows[r].undoable) {
        return SelectionVerdict::NotReversible { row };
    }
    // Rows are newest first, so a larger index is older.
    let mut oldest_first = selected.clone();
    oldest_first.sort_unstable_by(|a, b| b.cmp(a));
    // A blocker that cannot be undone is not cleared by selecting it, so check for it before
    // telling the user to select anything.
    for &row in &oldest_first {
        if let Some(&by) = rows[row].blockers.iter().find(|&&b| !rows[b].undoable) {
            return SelectionVerdict::BlockedByIrreversible { row, by };
        }
    }
    for &row in &oldest_first {
        if let Some(&by) = rows[row].blockers.iter().find(|b| !selected.contains(b)) {
            return SelectionVerdict::BlockedBy { row, by };
        }
    }
    selected.sort_unstable();
    selected.dedup();
    SelectionVerdict::Ready {
        count: selected.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileSystem;
    use crate::presentation::windows::window_state::undo_controller::EntryMeta;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use chrono::TimeZone;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]).shell_actionable())
    }

    fn labels() -> UndoHistoryLabels<'static> {
        UndoHistoryLabels {
            operation: &|op| format!("op{op}"),
            more: &|first, count| format!("{first}+{count}"),
        }
    }

    fn entry(id: u64, sec: u32, record: OperationRecord) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta {
                id,
                recorded_at: chrono::Local
                    .with_ymd_and_hms(2026, 1, 2, 3, 4, sec)
                    .single(),
            },
            ..HistoryEntry::from(record)
        }
    }

    fn rename(from: &str, to: &str) -> OperationRecord {
        let name = |p: &str| {
            Path::new(p)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        OperationRecord::Rename {
            fs: fs(),
            old_path: PathBuf::from(from),
            old_name: name(from),
            new_path: PathBuf::from(to),
            new_name: name(to),
        }
    }

    fn mv(src: &str, dest: &str) -> OperationRecord {
        OperationRecord::Move {
            src_fs: fs(),
            dest_fs: fs(),
            dest_dir: PathBuf::from(dest).parent().unwrap().to_path_buf(),
            items: vec![(PathBuf::from(src), PathBuf::from(dest))],
            src_parent: PathBuf::from(src).parent().unwrap().to_path_buf(),
            placements: Default::default(),
            undo_placements: Default::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        }
    }

    /// `names_text` passes the total, so a catalog that words the number as "N others" reads one
    /// item too many (#2980): Japanese once wrote `ほか 3 件`, and English `(+3 total)`.
    ///
    /// The word that says "total" differs per language, so a new catalog is not checked until it
    /// adds its row here.
    #[test]
    fn undo_history_more_states_the_total_in_the_listed_catalogs() {
        use crate::presentation::dialogs::layout_constants::ftl_message;
        for (locale, total) in [
            ("en", "total"),
            ("ja", "計"),
            ("zh-CN", "共"),
            ("ko", "총"),
            ("de", "insgesamt"),
            ("es", "en total"),
            ("pt-BR", "no total"),
            ("fr", "au total"),
        ] {
            let text = ftl_message(locale, "undo-history-more");
            assert!(text.contains(total), "{locale}: {text}");
            assert!(!text.contains('+'), "{locale} reads as added items: {text}");
        }
    }

    #[test]
    fn history_rows_newest_first_with_time_and_status() {
        // Oldest first: 0 = rename a→b, 1 = Opaque, 2 = an unrelated rename.
        let stack = vec![
            entry(10, 5, rename(r"C:\w\a", r"C:\w\b")),
            entry(11, 6, OperationRecord::Opaque { op_type: 7 }),
            entry(12, 7, rename(r"C:\w\x", r"C:\w\y")),
        ];
        let rows = history_rows(&stack, &labels());
        // Newest first.
        assert_eq!(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![12, 11, 10]
        );
        assert_eq!(rows[0].time, "03:04:07");
        assert_eq!(rows[2].time, "03:04:05");
        assert_eq!(rows[1].operation, "op7");
        assert_eq!(rows[1].target, "");
        assert_eq!(rows[1].location, "");
        // The newest rename: no entry is newer than it, so there is no blocker.
        assert_eq!(rows[0].status, RowStatus::Ready);
        assert!(rows[0].blockers.is_empty());
        // Opaque cannot be undone.
        assert_eq!(rows[1].status, RowStatus::NotReversible);
        assert!(!rows[1].undoable);
        // The oldest rename: Opaque (stack 1 → row 1) is a blocker; stack 2, which does not
        // overlap even though it is not Opaque, is not included.
        assert_eq!(rows[2].status, RowStatus::Blocked);
        assert_eq!(rows[2].blockers, vec![1]);
        assert_eq!(rows[2].location, r"C:\w");
    }

    #[test]
    fn target_text_for_rename_and_multi_items() {
        let rows = history_rows(
            &[entry(1, 0, rename(r"C:\w\a.txt", r"C:\w\b.txt"))],
            &labels(),
        );
        assert_eq!(rows[0].target, "a.txt → b.txt");

        let delete = OperationRecord::Delete {
            virtual_trash: None,
            fs: fs(),
            paths: vec![
                PathBuf::from(r"C:\w\p"),
                PathBuf::from(r"C:\w\q"),
                PathBuf::from(r"C:\w\r"),
            ],
            names: vec!["p".into(), "q".into(), "r".into()],
            trash_paths: Vec::new(),
        };
        let rows = history_rows(&[entry(2, 0, delete)], &labels());
        assert_eq!(rows[0].target, "p+3");
        assert_eq!(rows[0].location, r"C:\w");

        let copy = OperationRecord::Copy {
            src_fs: fs(),
            dest_fs: fs(),
            dest_dir: PathBuf::from(r"D:\dest"),
            items: vec![(PathBuf::from(r"C:\w\one"), PathBuf::from(r"D:\dest\one"))],
            placements: Default::default(),
            descendant_landings: Default::default(),
            src_names: Default::default(),
        };
        let rows = history_rows(&[entry(3, 0, copy)], &labels());
        assert_eq!(rows[0].target, "one");
        assert_eq!(rows[0].location, r"D:\dest");
    }

    /// The target column of a copy or move to an ID-based destination (Google Drive / Box / MEGA;
    /// the tail of the boundary path is an ID) is the name at the source that was recorded
    /// (#2789).
    ///
    /// Fails when: the target column is built from the tail of the destination path (`abc123`
    /// appears).
    #[test]
    fn target_text_of_a_transfer_into_an_id_based_cloud_uses_the_recorded_name() {
        let cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let items = vec![(
            PathBuf::from(r"C:\w\report.pdf"),
            PathBuf::from("gdrive://abc123"),
        )];
        let src_names: std::collections::HashMap<PathBuf, String> =
            [(PathBuf::from(r"C:\w\report.pdf"), "report.pdf".to_string())].into();
        let copy = OperationRecord::Copy {
            src_fs: fs(),
            dest_fs: cloud.clone(),
            dest_dir: PathBuf::from("gdrive://root"),
            items: items.clone(),
            placements: Default::default(),
            descendant_landings: Default::default(),
            src_names: src_names.clone(),
        };
        let moved = OperationRecord::Move {
            src_fs: fs(),
            dest_fs: cloud,
            dest_dir: PathBuf::from("gdrive://root"),
            items,
            src_parent: PathBuf::from(r"C:\w"),
            placements: Default::default(),
            undo_placements: Default::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names,
            removed_dirs: Vec::new(),
        };
        let rows = history_rows(&[entry(1, 0, copy), entry(2, 0, moved)], &labels());
        assert_eq!(rows[0].target, "report.pdf");
        assert_eq!(rows[1].target, "report.pdf");
    }

    #[test]
    fn selection_verdict_requires_blockers() {
        // Oldest first: 0 = a→b, 1 = unrelated, 2 = a move of b (blocks 0), 3 = Opaque.
        let stack = vec![
            entry(1, 0, rename(r"C:\w\a", r"C:\w\b")),
            entry(2, 1, rename(r"C:\w\x", r"C:\w\y")),
            entry(3, 2, mv(r"C:\w\b", r"C:\w\sub\b")),
            entry(4, 3, OperationRecord::Opaque { op_type: 0 }),
        ];
        let rows = history_rows(&stack, &labels());
        // Rows: 0 = Opaque, 1 = move, 2 = x→y, 3 = a→b.
        assert_eq!(
            selection_verdict(&rows, &[]),
            SelectionVerdict::NoneSelected
        );
        assert_eq!(
            selection_verdict(&rows, &[0]),
            SelectionVerdict::NotReversible { row: 0 }
        );
        // The move is blocked by Opaque (row 0). Selecting Opaque does not clear it, so it does not
        // say "select it".
        assert_eq!(
            selection_verdict(&rows, &[1]),
            SelectionVerdict::BlockedByIrreversible { row: 1, by: 0 }
        );
        // a→b is blocked by both the move (which can be undone) and Opaque. The one that cannot be
        // undone is shown first.
        assert_eq!(
            selection_verdict(&rows, &[3]),
            SelectionVerdict::BlockedByIrreversible { row: 3, by: 0 }
        );
        // Even with Opaque selected, the row that cannot be undone is found first.
        assert_eq!(
            selection_verdict(&rows, &[1, 0]),
            SelectionVerdict::NotReversible { row: 0 }
        );

        // Without Opaque: a→b cannot be undone unless the move is selected with it.
        let rows = history_rows(&stack[..3], &labels());
        // Rows: 0 = move, 1 = x→y, 2 = a→b.
        assert_eq!(
            selection_verdict(&rows, &[2]),
            SelectionVerdict::BlockedBy { row: 2, by: 0 }
        );
        assert_eq!(
            selection_verdict(&rows, &[1]),
            SelectionVerdict::Ready { count: 1 }
        );
        assert_eq!(
            selection_verdict(&rows, &[2, 0]),
            SelectionVerdict::Ready { count: 2 }
        );
    }
}
