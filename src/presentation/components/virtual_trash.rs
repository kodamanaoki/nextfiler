//! 仮想ごみ箱の復元画面（#2714）の行と、選択から操作への写し。
//!
//! 材料は [`list_entries`](crate::application::virtual_trash_catalog::list_entries) が読んだ
//! 退避単位の写し（[`TrashEntry`]）。行は**退避した項目 1 つにつき 1 行**で、manifest が読めない
//! 退避単位だけは単位ごとに 1 行（中身が分からないので項目に割れない）。manifest だけが残った
//! 単位（項目 0 件）は行を出さない——「すべて空にする」の対象には入る（[`empty_all_targets`]）。
//!
//! Win32 に触れない純関数だけを置く。画面は `dialogs::virtual_trash_dialog`。

use crate::application::virtual_trash_catalog::TrashEntry;
use std::path::PathBuf;
use std::time::SystemTime;

/// 行の状態。［元に戻す］を押せるかはこれで決まる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    /// 元の場所が分かり、戻せる。
    Ready,
    /// 出所の削除が途中で止まったフォルダー（配下の一部だけ消えた）。戻すと元の場所に残った
    /// フォルダーとの結合になる。戻せる。
    Partial,
    /// 元の場所（接続先）を引き当てられない（旧形式の manifest で、接続型 FS の項目）。
    Unresolvable,
    /// manifest が無い／読めない退避単位。中身は［フォルダーを開く］で手で見るしかない。
    Unreadable,
}

impl RowStatus {
    pub fn is_restorable(self) -> bool {
        matches!(self, Self::Ready | Self::Partial)
    }
}

/// 一覧の 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualTrashRow {
    /// 退避単位（`entries` の添字）。
    pub entry: usize,
    /// 退避単位の中の項目（`entries[entry].items` の添字）。読めない単位の行は `None`。
    pub item: Option<usize>,
    pub time: String,
    pub name: String,
    /// 元の場所（親フォルダー）の表示。
    pub location: String,
    pub status: RowStatus,
}

/// 退避単位の写しから行を組む。`format_time` は削除時刻の表示（ロケール・時差は呼ぶ側）。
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

/// 元パスの文字列から親の部分（表示用）。`/` と `\` のどちらの区切りでも切る。
fn parent_text(original: &str) -> String {
    let trimmed = original.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(0) => trimmed[..1].to_string(),
        Some(i) => trimmed[..i].to_string(),
        None => String::new(),
    }
}

/// 戻す単位。退避単位 1 つ（＝削除のときの FS 1 つ）ごとに 1 本のジョブにする。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreGroup {
    /// 元の FS を引き当てる場所（その単位の最初の項目の戻し先）。
    pub location: crate::domain::virtual_path::VirtualPath,
    /// `(元の FS の境界パス, 退避先のローカルパス)`。
    pub items: Vec<(PathBuf, PathBuf)>,
    /// 項目の表示名（エラーの文言用。`items` と同順）。
    pub names: Vec<String>,
}

/// 選んだ行から戻す単位を組む。戻せない行（[`RowStatus::is_restorable`] が偽）は含めない。
/// 単位の順は行の出現順。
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

/// 選んだ行を完全に削除するときの対象。項目の行は退避先の実体、読めない単位の行は単位の
/// フォルダー。空になった単位はジョブが片付ける。名前は確認ダイアログに出す。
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

/// 「すべて空にする」の対象。**画面を開いたときの写しにある退避単位だけ**——開いた後に別の
/// 削除が作った単位や、利用者が置いた物（写しに入らない）は消さない。名前は確認ダイアログ用で、
/// 行の名前（項目名・読めない単位の名前）を並べる。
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
            is_dir: partial,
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
            // manifest だけが残った単位。行は出さないが「すべて空にする」には入る。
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

    /// 状態の取り違え（部分削除を通常扱い・戻せない行を戻せる扱い）と、読めない単位の行の
    /// 欠落で落ちる。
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
        assert_eq!(rows[2].location, "/home/u", "戻せない行も元の場所は見せる");
        assert!(!RowStatus::Unresolvable.is_restorable());
        assert!(!RowStatus::Unreadable.is_restorable());
        assert!(RowStatus::Partial.is_restorable());
    }

    /// 戻せない行を混ぜても、戻せる行だけが退避単位ごとにまとまる。元の FS の境界パスと
    /// 退避先の対が崩れると落ちる。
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

    /// 項目の行は退避先の実体、読めない単位の行は単位のフォルダーを指す。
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

    /// 「すべて空にする」は写しの単位だけ（manifest だけの単位も含む）。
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
