//! The rows of the Virtual Trash restore screen (#2714), and the mapping from a selection to
//! operations.
//!
//! The material is the snapshot of set-aside units ([`TrashEntry`]) that
//! [`list_entries`](crate::application::virtual_trash_catalog::list_entries) read. There is
//! **one row per set-aside item**; only a set-aside unit whose manifest cannot be read gets one
//! row per unit (its contents are unknown, so it cannot be split into items). A unit where only
//! the manifest remains (0 items) gets no row — but it is included in the targets of "Empty all"
//! ([`empty_all_targets`]).
//!
//! Only pure functions that do not touch Win32 live here. The screen is
//! `dialogs::virtual_trash_dialog`.

use crate::application::virtual_trash_catalog::TrashEntry;
use std::path::PathBuf;
use std::time::SystemTime;

/// The state of a row. It decides whether [Restore] can be pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    /// The original location is known and the item can be restored.
    Ready,
    /// A folder whose deletion at the source stopped halfway (only some of what was under it
    /// disappeared). Restoring it merges it with the folder left at the original location. It
    /// can be restored.
    Partial,
    /// The original location (the connection target) cannot be resolved (an item of a connection
    /// file system, in an old-format manifest).
    Unresolvable,
    /// A set-aside unit whose manifest is missing or unreadable. Its contents can only be
    /// inspected by hand with [Open folder].
    Unreadable,
}

impl RowStatus {
    pub fn is_restorable(self) -> bool {
        matches!(self, Self::Ready | Self::Partial)
    }
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualTrashRow {
    /// The set-aside unit (an index into `entries`).
    pub entry: usize,
    /// The item inside the set-aside unit (an index into `entries[entry].items`). `None` for the
    /// row of an unreadable unit.
    pub item: Option<usize>,
    pub time: String,
    pub name: String,
    /// The display of the original location (the parent folder).
    pub location: String,
    pub status: RowStatus,
}

/// Builds the rows from the snapshot of set-aside units. `format_time` renders the deletion time
/// (the caller owns the locale and the time zone).
pub fn trash_rows(
    entries: &[TrashEntry],
    format_time: &dyn Fn(Option<SystemTime>) -> String,
) -> Vec<VirtualTrashRow> {
    let mut rows = Vec::new();
    for (e, entry) in entries.iter().enumerate() {
        let time = format_time(entry.deleted_at);
        if entry.unreadable {
            rows.push(VirtualTrashRow {
                entry: e,
                item: None,
                time,
                name: entry
                    .dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                location: String::new(),
                status: RowStatus::Unreadable,
            });
            continue;
        }
        for (i, item) in entry.items.iter().enumerate() {
            let (location, status) = match &item.target {
                Some(target) => (
                    target
                        .parent()
                        .map(|p| p.address_bar_path())
                        .unwrap_or_default(),
                    if item.partial {
                        RowStatus::Partial
                    } else {
                        RowStatus::Ready
                    },
                ),
                None => (parent_text(&item.original), RowStatus::Unresolvable),
            };
            rows.push(VirtualTrashRow {
                entry: e,
                item: Some(i),
                time: time.clone(),
                name: item.name.clone(),
                location,
                status,
            });
        }
    }
    rows
}

/// The parent part of an original-path string (for display). Cuts at either `/` or `\`.
fn parent_text(original: &str) -> String {
    let trimmed = original.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(0) => trimmed[..1].to_string(),
        Some(i) => trimmed[..i].to_string(),
        None => String::new(),
    }
}

/// A unit to restore. Each set-aside unit (= one file system at the time of deletion) becomes one
/// job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreGroup {
    /// The location used to resolve the original file system (the restore destination of the
    /// first item of the unit).
    pub location: crate::domain::virtual_path::VirtualPath,
    /// `(boundary path in the original file system, local path of the set-aside destination)`.
    pub items: Vec<(PathBuf, PathBuf)>,
    /// The display names of the items (for error messages; in the same order as `items`).
    pub names: Vec<String>,
}

/// Builds the restore units from the selected rows. Rows that cannot be restored
/// ([`RowStatus::is_restorable`] is false) are left out. Units are in the order their rows first
/// appear.
pub fn restore_groups(
    entries: &[TrashEntry],
    rows: &[VirtualTrashRow],
    selected: &[usize],
) -> Vec<RestoreGroup> {
    let mut groups: Vec<(usize, RestoreGroup)> = Vec::new();
    for &r in selected {
        let Some(row) = rows.get(r) else { continue };
        if !row.status.is_restorable() {
            continue;
        }
        let Some(item) = row.item.and_then(|i| entries[row.entry].items.get(i)) else {
            continue;
        };
        let Some(target) = &item.target else { continue };
        let pair = (target.to_fs_path(), item.trash_path.clone());
        match groups.iter_mut().find(|(e, _)| *e == row.entry) {
            Some((_, g)) => {
                g.items.push(pair);
                g.names.push(item.name.clone());
            }
            None => groups.push((
                row.entry,
                RestoreGroup {
                    location: target.clone(),
                    items: vec![pair],
                    names: vec![item.name.clone()],
                },
            )),
        }
    }
    groups.into_iter().map(|(_, g)| g).collect()
}

/// The targets when the selected rows are permanently deleted. An item row targets the real entity
/// at the set-aside destination; the row of an unreadable unit targets the unit's folder. A unit
/// that became empty is cleaned up by the job. The names are shown in the confirmation dialog.
pub fn discard_targets(
    entries: &[TrashEntry],
    rows: &[VirtualTrashRow],
    selected: &[usize],
) -> (Vec<PathBuf>, Vec<String>) {
    let mut paths = Vec::new();
    let mut names = Vec::new();
    for &r in selected {
        let Some(row) = rows.get(r) else { continue };
        let entry = &entries[row.entry];
        let path = match row.item.and_then(|i| entry.items.get(i)) {
            Some(item) => item.trash_path.clone(),
            None => entry.dir.clone(),
        };
        if !paths.contains(&path) {
            paths.push(path);
            names.push(row.name.clone());
        }
    }
    (paths, names)
}

/// The targets of "Empty all". **Only the set-aside units in the snapshot taken when the screen
/// was opened** — units that another deletion created after it was opened, and things the user
/// put there (which are not in the snapshot), are not removed. The names are for the confirmation
/// dialog and list the names of the rows (item names and the names of unreadable units).
pub fn empty_all_targets(
    entries: &[TrashEntry],
    rows: &[VirtualTrashRow],
) -> (Vec<PathBuf>, Vec<String>) {
    let paths = entries.iter().map(|e| e.dir.clone()).collect();
    let names = rows.iter().map(|r| r.name.clone()).collect();
    (paths, names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::virtual_trash_catalog::TrashItem;
    use crate::domain::virtual_path::VirtualPath;

    fn sftp(path: &str) -> VirtualPath {
        VirtualPath::Sftp {
            host: "h".into(),
            port: 22,
            user: "u".into(),
            path: path.into(),
        }
    }

    fn item(dir: &str, name: &str, target: Option<VirtualPath>, partial: bool) -> TrashItem {
        TrashItem {
            trash_path: PathBuf::from(format!(r"{dir}\0\{name}")),
            name: name.into(),
            original: format!("/home/u/{name}"),
            target,
            partial,
        }
    }

    fn entries() -> Vec<TrashEntry> {
        let a = r"C:\vt\20261018-120000-00000001";
        let b = r"C:\vt\20261017-120000-00000002";
        vec![
            TrashEntry {
                dir: PathBuf::from(a),
                deleted_at: None,
                items: vec![
                    item(a, "a.txt", Some(sftp("/home/u/a.txt")), false),
                    item(a, "d", Some(sftp("/home/u/d")), true),
                    item(a, "old.txt", None, false),
                ],
                unreadable: false,
            },
            TrashEntry {
                dir: PathBuf::from(b),
                deleted_at: None,
                items: Vec::new(),
                unreadable: true,
            },
            // A unit where only the manifest remains. It gets no row, but it is included in
            // "Empty all".
            TrashEntry {
                dir: PathBuf::from(r"C:\vt\20261016-120000-00000003"),
                deleted_at: None,
                items: Vec::new(),
                unreadable: false,
            },
        ]
    }

    fn rows(entries: &[TrashEntry]) -> Vec<VirtualTrashRow> {
        trash_rows(entries, &|_| "t".into())
    }

    /// Fails when the states are mixed up (a partial deletion treated as normal, an unrestorable
    /// row treated as restorable) or when the row of an unreadable unit is missing.
    #[test]
    fn rows_show_status_for_partial_and_unresolvable() {
        let entries = entries();
        let rows = rows(&entries);
        let got: Vec<(&str, RowStatus, Option<usize>)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.status, r.item))
            .collect();
        assert_eq!(
            got,
            vec![
                ("a.txt", RowStatus::Ready, Some(0)),
                ("d", RowStatus::Partial, Some(1)),
                ("old.txt", RowStatus::Unresolvable, Some(2)),
                ("20261017-120000-00000002", RowStatus::Unreadable, None),
            ]
        );
        assert_eq!(rows[0].location, sftp("/home/u").address_bar_path());
        assert_eq!(
            rows[2].location, "/home/u",
            "unrestorable rows show the original location too"
        );
        assert!(!RowStatus::Unresolvable.is_restorable());
        assert!(!RowStatus::Unreadable.is_restorable());
        assert!(RowStatus::Partial.is_restorable());
    }

    /// Even with unrestorable rows mixed in, only the restorable rows are grouped per set-aside
    /// unit. Fails when the pairing of the original file system's boundary path and the
    /// set-aside destination breaks.
    #[test]
    fn restore_groups_by_entry_and_skips_unrestorable_rows() {
        let entries = entries();
        let rows = rows(&entries);
        let groups = restore_groups(&entries, &rows, &[0, 1, 2, 3]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].location, sftp("/home/u/a.txt"));
        assert_eq!(
            groups[0].items,
            vec![
                (
                    PathBuf::from("/home/u/a.txt"),
                    PathBuf::from(r"C:\vt\20261018-120000-00000001\0\a.txt")
                ),
                (
                    PathBuf::from("/home/u/d"),
                    PathBuf::from(r"C:\vt\20261018-120000-00000001\0\d")
                ),
            ]
        );
        assert_eq!(groups[0].names, vec!["a.txt", "d"]);
        assert!(restore_groups(&entries, &rows, &[2, 3]).is_empty());
    }

    /// An item row points at the real entity at the set-aside destination; the row of an
    /// unreadable unit points at the unit's folder.
    #[test]
    fn discard_targets_point_at_items_or_unreadable_entries() {
        let entries = entries();
        let rows = rows(&entries);
        let (paths, names) = discard_targets(&entries, &rows, &[2, 3]);
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\vt\20261018-120000-00000001\0\old.txt"),
                PathBuf::from(r"C:\vt\20261017-120000-00000002"),
            ]
        );
        assert_eq!(names, vec!["old.txt", "20261017-120000-00000002"]);
    }

    /// "Empty all" covers only the units in the snapshot (including units with only a manifest).
    #[test]
    fn empty_all_targets_only_snapshot_entries() {
        let entries = entries();
        let rows = rows(&entries);
        let (paths, names) = empty_all_targets(&entries, &rows);
        assert_eq!(
            paths,
            entries.iter().map(|e| e.dir.clone()).collect::<Vec<_>>()
        );
        assert_eq!(names.len(), rows.len());
    }

    #[test]
    fn parent_text_cuts_either_separator() {
        assert_eq!(parent_text("/home/u/a.txt"), "/home/u");
        assert_eq!(parent_text(r"C:\x\a.txt"), r"C:\x");
        assert_eq!(parent_text("/a.txt"), "/");
        assert_eq!(parent_text("a.txt"), "");
    }
}
