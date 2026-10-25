//! 取り消し履歴の一覧の行モデル（#1463）。
//!
//! `UndoState::undo_stack`（古い順）を、一覧ダイアログが並べる行（新しい順）へ写す純粋関数。
//! 文言はすべて呼び出し側が解決して渡す（[`UndoHistoryLabels`]）——`notification_history` /
//! `job_history` と同じ形で、ここでは `fl!` を呼ばない。
//!
//! # 判定の置き場
//!
//! 「単独で取り消せるか」の規則は `selective::undo_blockers` が持つ。ここはその結果を行の
//! 添字へ写し替えるだけで、規則を二重に書かない。ダイアログが選択変更のたびに呼ぶ
//! [`selection_verdict`] は、確定時の `plan_selective_undo` と同じ規則を**行の上で**判定する
//! もの（表示用）。実際に取り消すかどうかは、確定時に id で履歴を引き直して `plan_selective_undo`
//! が決める。

use crate::presentation::windows::window_state::undo_controller::selective::undo_blockers;
use crate::presentation::windows::window_state::undo_controller::{HistoryEntry, OperationRecord};
use std::path::Path;

/// 一覧に出す時刻の書式（時刻のみ。履歴はセッション内なので日付は要らない）。
const TIME_FORMAT: &str = "%H:%M:%S";

/// 解決済みの文言（呼び出し側が現在のロケールで引く）。
pub struct UndoHistoryLabels<'a> {
    /// 操作種別（`file_op::*`）から操作名を引く。
    pub operation: &'a dyn Fn(usize) -> String,
    /// 「{first} ほか {count} 件」。`count` は総数。
    pub more: &'a dyn Fn(&str, usize) -> String,
}

/// 行の取り消せる状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    /// 単独で取り消せる。
    Ready,
    /// 取り消せない記録。
    NotReversible,
    /// 可逆だが、より新しい操作が同じ項目を変えている。
    Blocked,
}

/// 一覧の 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoHistoryRow {
    /// 履歴の段の同一性（確定時にこれで引き直す）。
    pub id: u64,
    pub time: String,
    pub operation: String,
    pub target: String,
    pub location: String,
    pub status: RowStatus,
    /// 記録として取り消せるか（`is_undoable`）。
    pub undoable: bool,
    /// この行を単独で取り消すのに一緒に選ぶ必要がある行の添字（**返した行の添字**）。
    pub blockers: Vec<usize>,
}

/// 名前の並びを 1 つの表示へ畳む。2 件以上は先頭名と総数。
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
        // 宛先の境界パスの末尾は ID になりうる（Google Drive / Box / MEGA）ので記録の名前から（#2789）。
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

/// 履歴（`stack` は古い順）を一覧の行へ写す。**新しい順**に返す。
pub fn history_rows(stack: &[HistoryEntry], labels: &UndoHistoryLabels<'_>) -> Vec<UndoHistoryRow> {
    let blockers = undo_blockers(stack);
    let last = stack.len().saturating_sub(1);
    // stack の添字 i は、返す行では `last - i`。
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

/// 選択に対する判定（ダイアログの要約行とボタンの有効状態に使う）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionVerdict {
    NoneSelected,
    /// 取り消せる。`count` は選んだ行数。
    Ready {
        count: usize,
    },
    /// 取り消せない行を含む（`row` は rows の添字）。
    NotReversible {
        row: usize,
    },
    /// 行 `row` を取り消すには、選ばれていない行 `by` も要る。
    BlockedBy {
        row: usize,
        by: usize,
    },
    /// 行 `row` は、それより新しい**取り消せない**行 `by` に塞がれている。`by` を選んでも
    /// 解けないので、[`BlockedBy`](Self::BlockedBy) と分ける——同じ文言で「`by` も選んで
    /// ください」と案内すると、言われたとおり選んだ利用者が今度は「取り消せません」に当たる。
    BlockedByIrreversible {
        row: usize,
        by: usize,
    },
}

/// 選択行（`rows` の添字）を判定する。`plan_selective_undo` と同じ規則——取り消せない行が
/// あれば最初のものを、なければ**最も古い行**から見て選ばれていない阻害元を返す。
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
    // 行は新しい順なので、添字が大きいほど古い。
    let mut oldest_first = selected.clone();
    oldest_first.sort_unstable_by(|a, b| b.cmp(a));
    // 取り消せない阻害元は選んでも解けないので、選ぶよう案内する前に見る。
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

    #[test]
    fn history_rows_newest_first_with_time_and_status() {
        // 古い順: 0 = a→b 改名、1 = Opaque、2 = 無関係な改名。
        let stack = vec![
            entry(10, 5, rename(r"C:\w\a", r"C:\w\b")),
            entry(11, 6, OperationRecord::Opaque { op_type: 7 }),
            entry(12, 7, rename(r"C:\w\x", r"C:\w\y")),
        ];
        let rows = history_rows(&stack, &labels());
        // 新しい順。
        assert_eq!(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![12, 11, 10]
        );
        assert_eq!(rows[0].time, "03:04:07");
        assert_eq!(rows[2].time, "03:04:05");
        assert_eq!(rows[1].operation, "op7");
        assert_eq!(rows[1].target, "");
        assert_eq!(rows[1].location, "");
        // 最新の改名: 自分より新しい段が無いので阻害元なし。
        assert_eq!(rows[0].status, RowStatus::Ready);
        assert!(rows[0].blockers.is_empty());
        // Opaque は取り消せない。
        assert_eq!(rows[1].status, RowStatus::NotReversible);
        assert!(!rows[1].undoable);
        // 最古の改名: Opaque（stack 1 → 行 1）と、Opaque でなくても重ならない stack 2 は含まない。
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

    /// ID 型の宛先（Google Drive / Box / MEGA。境界パスの末尾が ID）へのコピー・移動の対象列は、
    /// 記録した出所での名前（#2789）。
    ///
    /// 落ちる条件: 対象列を宛先パスの末尾から作る（`abc123` が出る）。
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
        // 古い順: 0 = a→b、1 = 無関係、2 = b の移動（0 を塞ぐ）、3 = Opaque。
        let stack = vec![
            entry(1, 0, rename(r"C:\w\a", r"C:\w\b")),
            entry(2, 1, rename(r"C:\w\x", r"C:\w\y")),
            entry(3, 2, mv(r"C:\w\b", r"C:\w\sub\b")),
            entry(4, 3, OperationRecord::Opaque { op_type: 0 }),
        ];
        let rows = history_rows(&stack, &labels());
        // 行: 0 = Opaque、1 = 移動、2 = x→y、3 = a→b。
        assert_eq!(
            selection_verdict(&rows, &[]),
            SelectionVerdict::NoneSelected
        );
        assert_eq!(
            selection_verdict(&rows, &[0]),
            SelectionVerdict::NotReversible { row: 0 }
        );
        // 移動は Opaque（行 0）に塞がれる。Opaque は選んでも解けないので「選んで」とは言わない。
        assert_eq!(
            selection_verdict(&rows, &[1]),
            SelectionVerdict::BlockedByIrreversible { row: 1, by: 0 }
        );
        // a→b は移動（取り消せる）と Opaque の両方に塞がれる。取り消せない方を先に示す。
        assert_eq!(
            selection_verdict(&rows, &[3]),
            SelectionVerdict::BlockedByIrreversible { row: 3, by: 0 }
        );
        // Opaque を選んでも取り消せない行が先に見つかる。
        assert_eq!(
            selection_verdict(&rows, &[1, 0]),
            SelectionVerdict::NotReversible { row: 0 }
        );

        // Opaque を除くと: a→b は移動を一緒に選ばないと取り消せない。
        let rows = history_rows(&stack[..3], &labels());
        // 行: 0 = 移動、1 = x→y、2 = a→b。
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
