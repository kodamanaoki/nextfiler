//! Clipboard history (#1433).
//!
//! Remembers what NextFiler's own "copy / cut to the clipboard" (`IDM_CLIPBOARD_COPY` / `CUT`)
//! placed there, newest first, up to [`AppConfig::clipboard_history_size`] generations. Choosing
//! from the history **places that generation on the clipboard again** and then feeds it into the
//! ordinary paste (the chosen generation becomes the clipboard content, so it can be pasted into
//! Explorer too). Placing it again also goes through the same merge point for placing
//! (`FileOperationController::place_on_clipboard`), so the record here is made there as well.
//!
//! - **Only NextFiler's own placements are recorded.** Copies made by other apps are not taken in
//!   (taking them in would mean reading the other app's data on every `WM_CLIPBOARDUPDATE`, which
//!   triggers delayed rendering).
//! - **Placing the same set again moves it to the front instead of adding a row.** The kind
//!   (copy / cut) of the latest operation wins.
//! - **A cut generation is removed once NextFiler's paste has finished moving.** When the paste's
//!   move succeeds (`finish_paste_move`), the cut generation of the same set is removed with
//!   [`ClipboardHistory::consume_cut`]. A row that points at a place already moved from would
//!   only fail with "not found" when chosen.
//!   **When another app such as Explorer pasted and moved, it cannot be known, so the row stays**
//!   (choosing it makes the transfer fail with "not found". Checking the path at the moment of
//!   choosing is not done, because it would touch SMB on the UI thread).
//! - It is kept for the session only. A virtual source holds a file system instance
//!   (`Arc<dyn FileSystem>`), so it cannot be persisted, and a local path may no longer be valid
//!   after a restart.
//! - A virtual generation keeps holding its file system instance until the generation is evicted
//!   (even if the tab is closed). For a nested archive, the temporary directory it was extracted
//!   into also stays until then. It is cut off by the limit (default 15, at most 100), so this
//!   is accepted.
//! - When the number of generations is reduced, truncation happens at the next placement
//!   ([`ClipboardHistory::push`]) and when the list is opened ([`ClipboardHistory::truncate`]).
//!
//! The identity of a row is [`HistoryEntry::id`] (numbering increases monotonically). Even if the
//! history moves during the popup's modal loop (a generation is evicted, a cut is consumed),
//! looking it up again by id after the popup closes never mixes up the displayed row with
//! another generation (the same idea as the navigation history list, #1389).
//!
//! [`AppConfig::clipboard_history_size`]: crate::domain::config::AppConfig::clipboard_history_size

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

use super::VirtualClipboardSource;
use crate::presentation::itemviews::virtual_data_object::collect::SourceItem;

/// The content of one history generation.
#[derive(Clone)]
pub enum HistoryPayload {
    /// Local real paths (`CF_HDROP`). `cut` tells whether it is a cut.
    Local { paths: Vec<PathBuf>, cut: bool },
    /// Cloud / archive items (delayed rendering, #874). Copy only.
    Virtual(VirtualHistorySource),
}

/// A generation of virtual data. Placing it again needs the data object's descriptor set
/// (`EntrySet`), but it is **not kept; it is rebuilt from the top-level items**. The set from the
/// time of placement has its collection cut off once the clipboard is replaced by other content
/// (`Drop` of `VirtualFileDataObject`).
#[derive(Clone)]
pub struct VirtualHistorySource {
    /// The record used by a paste inside this instance (FS, top-level items, source key).
    pub source: VirtualClipboardSource,
    /// The top-level items (with kind and size) for rebuilding the descriptor set.
    pub top: Vec<SourceItem>,
}

impl HistoryPayload {
    /// Whether it is the same set (the order does not matter). The kind (copy / cut) is not
    /// looked at — cutting the same set again is treated as the kind of the same generation
    /// having changed.
    fn same_set(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local { paths: a, .. }, Self::Local { paths: b, .. }) => same_paths(a, b),
            (Self::Virtual(a), Self::Virtual(b)) => {
                std::ptr::addr_eq(
                    std::sync::Arc::as_ptr(&a.source.fs),
                    std::sync::Arc::as_ptr(&b.source.fs),
                ) && same_paths(
                    a.source.items.iter().map(|(p, _)| p.as_path()),
                    b.source.items.iter().map(|(p, _)| p.as_path()),
                )
            }
            _ => false,
        }
    }

    /// Whether it is a cut generation.
    pub fn is_cut(&self) -> bool {
        matches!(self, Self::Local { cut: true, .. })
    }

    /// The name of the first item shown on the row, and the count of the rest.
    pub fn display_names(&self) -> (String, usize) {
        let (first, len) = match self {
            Self::Local { paths, .. } => (
                paths
                    .first()
                    .map(|p| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.to_string_lossy().into_owned())
                    })
                    .unwrap_or_default(),
                paths.len(),
            ),
            Self::Virtual(v) => (
                v.source
                    .items
                    .first()
                    .map(|(_, n)| n.clone())
                    .unwrap_or_default(),
                v.source.items.len(),
            ),
        };
        (first, len.saturating_sub(1))
    }
}

/// Whether two path lists are equal as sets.
fn same_paths<A, B>(a: A, b: B) -> bool
where
    A: IntoIterator,
    A::Item: AsRef<Path>,
    B: IntoIterator,
    B::Item: AsRef<Path>,
{
    let a: HashSet<PathBuf> = a.into_iter().map(|p| p.as_ref().to_path_buf()).collect();
    let b: HashSet<PathBuf> = b.into_iter().map(|p| p.as_ref().to_path_buf()).collect();
    a == b
}

/// One row of the history.
#[derive(Clone)]
pub struct HistoryEntry {
    /// The identity of the generation. Unique within the history, and not reused after eviction.
    pub id: u64,
    pub payload: HistoryPayload,
    /// The time it was last placed.
    pub at: DateTime<Local>,
}

/// The history, newest first.
#[derive(Default)]
pub struct ClipboardHistory {
    /// The front is the newest.
    entries: Vec<HistoryEntry>,
    /// The id to hand out next.
    next_id: u64,
}

impl ClipboardHistory {
    /// Records the placed content at the front and returns the id of that generation. If `limit`
    /// is 0, nothing is recorded and `None` is returned (the remaining generations are dropped
    /// too — once the setting is 0, the history should be empty).
    ///
    /// If a generation of the same set already exists, it is taken out and put at the front again
    /// (a new id is assigned).
    pub fn push(
        &mut self,
        payload: HistoryPayload,
        at: DateTime<Local>,
        limit: usize,
    ) -> Option<u64> {
        if limit == 0 {
            self.entries.clear();
            return None;
        }
        self.entries.retain(|e| !e.payload.same_set(&payload));
        let id = self.next_id;
        self.next_id += 1;
        self.entries.insert(0, HistoryEntry { id, payload, at });
        self.entries.truncate(limit);
        Some(id)
    }

    /// Drops what exceeds `limit` generations in newest-first order (when the list is opened after
    /// the setting reduced the number of generations).
    pub fn truncate(&mut self, limit: usize) {
        self.entries.truncate(limit);
    }

    /// All rows, newest first.
    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// Whether the history is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The generation of `id`. `None` for a generation that was evicted or consumed.
    pub fn get(&self, id: u64) -> Option<&HistoryEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Removes the **cut** generation of the same set as `paths` (after the paste's move
    /// succeeded, #1433). Returns `true` if it removed one. The copy generation of the same set
    /// is not removed (copied content does not point at the original place after a move either,
    /// but in the first place the same set is already merged into one row for copy and cut).
    pub fn consume_cut(&mut self, paths: &[PathBuf]) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| match &e.payload {
            HistoryPayload::Local {
                paths: p,
                cut: true,
            } => !same_paths(p, paths),
            _ => true,
        });
        self.entries.len() != before
    }
}

/// The time shown on a row: `HH:MM` for today, `MM/DD HH:MM` otherwise.
pub fn time_label(at: &DateTime<Local>, now: &DateTime<Local>) -> String {
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%m/%d %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::tag_follow::TagSourceKeys;
    use crate::domain::FileSystem;
    use chrono::TimeZone;
    use std::sync::Arc;

    fn at(h: u32, m: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 10, 18, h, m, 0).unwrap()
    }

    fn local(paths: &[&str], cut: bool) -> HistoryPayload {
        HistoryPayload::Local {
            paths: paths.iter().map(PathBuf::from).collect(),
            cut,
        }
    }

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]))
    }

    fn virtual_of(fs: &Arc<dyn FileSystem>, paths: &[&str]) -> HistoryPayload {
        HistoryPayload::Virtual(VirtualHistorySource {
            source: VirtualClipboardSource {
                fs: fs.clone(),
                items: paths
                    .iter()
                    .map(|p| (PathBuf::from(p), p.trim_start_matches('/').to_string()))
                    .collect(),
                tag_keys: TagSourceKeys::default(),
            },
            top: Vec::new(),
        })
    }

    fn first_paths(h: &ClipboardHistory) -> Vec<Vec<PathBuf>> {
        h.entries()
            .iter()
            .map(|e| match &e.payload {
                HistoryPayload::Local { paths, .. } => paths.clone(),
                HistoryPayload::Virtual(v) => {
                    v.source.items.iter().map(|(p, _)| p.clone()).collect()
                }
            })
            .collect()
    }

    #[test]
    fn push_puts_newest_first() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\a"], false), at(9, 0), 15);
        h.push(local(&["C:\\b"], false), at(9, 1), 15);
        assert_eq!(
            first_paths(&h),
            vec![vec![PathBuf::from("C:\\b")], vec![PathBuf::from("C:\\a")]]
        );
    }

    #[test]
    fn same_set_moves_to_top_and_takes_latest_kind() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\a", "C:\\b"], false), at(9, 0), 15);
        h.push(local(&["C:\\c"], false), at(9, 1), 15);
        // The same set even if the order differs. It was cut again, so the kind becomes cut.
        h.push(local(&["C:\\b", "C:\\a"], true), at(9, 2), 15);
        assert_eq!(h.entries().len(), 2);
        assert!(h.entries()[0].payload.is_cut());
        assert_eq!(h.entries()[0].at, at(9, 2));
        assert!(!h.entries()[1].payload.is_cut());
    }

    #[test]
    fn limit_evicts_oldest() {
        let mut h = ClipboardHistory::default();
        for name in ["C:\\a", "C:\\b", "C:\\c"] {
            h.push(local(&[name], false), at(9, 0), 2);
        }
        assert_eq!(
            first_paths(&h),
            vec![vec![PathBuf::from("C:\\c")], vec![PathBuf::from("C:\\b")]]
        );
    }

    #[test]
    fn limit_zero_records_nothing() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\a"], false), at(9, 0), 15);
        assert_eq!(h.push(local(&["C:\\b"], false), at(9, 1), 0), None);
        assert!(h.is_empty());
    }

    /// Truncation after reducing the number of generations keeps the newer generations. With 0 it
    /// becomes empty.
    #[test]
    fn truncate_keeps_the_newest() {
        let mut h = ClipboardHistory::default();
        for name in ["C:\\a", "C:\\b", "C:\\c"] {
            h.push(local(&[name], false), at(9, 0), 15);
        }
        h.truncate(2);
        assert_eq!(
            first_paths(&h),
            vec![vec![PathBuf::from("C:\\c")], vec![PathBuf::from("C:\\b")]]
        );
        h.truncate(0);
        assert!(h.is_empty());
    }

    #[test]
    fn consume_cut_removes_only_matching_cut() {
        let mut h = ClipboardHistory::default();
        h.push(local(&["C:\\copy"], false), at(9, 0), 15);
        h.push(local(&["C:\\other"], true), at(9, 1), 15);
        h.push(local(&["C:\\a", "C:\\b"], true), at(9, 2), 15);

        assert!(h.consume_cut(&[PathBuf::from("C:\\b"), PathBuf::from("C:\\a")]));
        assert_eq!(
            first_paths(&h),
            vec![
                vec![PathBuf::from("C:\\other")],
                vec![PathBuf::from("C:\\copy")]
            ]
        );
        // A copy generation is not removed even for the same paths.
        assert!(!h.consume_cut(&[PathBuf::from("C:\\copy")]));
        assert_eq!(h.entries().len(), 2);
    }

    #[test]
    fn ids_stay_unique_after_eviction() {
        let mut h = ClipboardHistory::default();
        let a = h.push(local(&["C:\\a"], false), at(9, 0), 1).unwrap();
        let b = h.push(local(&["C:\\b"], false), at(9, 1), 1).unwrap();
        assert_ne!(a, b);
        // A generation that was evicted cannot be looked up by its id (it is not mixed up with
        // another generation).
        assert!(h.get(a).is_none());
        assert!(h.get(b).is_some());
        // Placing the same set again gives a new id.
        let b2 = h.push(local(&["C:\\b"], false), at(9, 2), 1).unwrap();
        assert_ne!(b, b2);
        assert!(h.get(b).is_none());
    }

    #[test]
    fn virtual_entries_dedupe_by_fs_and_paths() {
        let fs1 = mock_fs();
        let fs2 = mock_fs();
        let mut h = ClipboardHistory::default();
        h.push(virtual_of(&fs1, &["/a"]), at(9, 0), 15);
        // The same path on a different FS instance is a different generation.
        h.push(virtual_of(&fs2, &["/a"]), at(9, 1), 15);
        assert_eq!(h.entries().len(), 2);
        // The same set on the same FS is merged into one row.
        h.push(virtual_of(&fs1, &["/a"]), at(9, 2), 15);
        assert_eq!(h.entries().len(), 2);
        // It is not mixed up with a local path of the same name.
        h.push(local(&["/a"], false), at(9, 3), 15);
        assert_eq!(h.entries().len(), 3);
    }

    #[test]
    fn row_label_counts_others() {
        assert_eq!(
            local(&["C:\\dir\\report.docx"], false).display_names(),
            ("report.docx".to_string(), 0)
        );
        assert_eq!(
            local(&["C:\\x\\a.txt", "C:\\x\\b.txt", "C:\\x\\c"], true).display_names(),
            ("a.txt".to_string(), 2)
        );
        // A drive root has no name, so the path itself is shown.
        assert_eq!(
            local(&["C:\\"], false).display_names(),
            ("C:\\".to_string(), 0)
        );
        let fs = mock_fs();
        assert_eq!(
            virtual_of(&fs, &["/a", "/b"]).display_names(),
            ("a".to_string(), 1)
        );
    }

    #[test]
    fn time_label_adds_date_when_not_today() {
        let now = at(15, 0);
        assert_eq!(time_label(&at(9, 5), &now), "09:05");
        let yesterday = Local.with_ymd_and_hms(2026, 10, 17, 23, 59, 0).unwrap();
        assert_eq!(time_label(&yesterday, &now), "10/17 23:59");
    }
}
