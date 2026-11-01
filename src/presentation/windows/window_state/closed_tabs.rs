//! The record of closed tabs (#1343).
//!
//! It lives in [`super::pane_manager::PaneManager`] (per window) and is not held by a pane — if a
//! pane is collapsed (`set_dual_mode(false)` / the last tab removed by a band click leaves one
//! tab), the record would disappear with the pane, and the tabs that were open right before could
//! not be restored.

use super::tab::{SelectionRestore, Tab};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::PaneId;

/// The upper limit of the records kept. The oldest are dropped first (#1343). In-session only; it
/// is not saved to the config.
pub const CLOSED_TAB_HISTORY_LIMIT: usize = 20;

/// The record of one closed tab (#1343).
///
/// Restoring reuses as it is the mechanism of `TabSeed` →
/// `NavigationController::open_path_in_new_tab` that the tab duplication of #1993 uses. What is
/// held here is that set of material: the 3 things the duplication carries over (the history, the
/// current position in the history, the display state), plus `pane_id` / `tab_index` for deciding
/// the restore destination.
pub struct ClosedTab {
    /// The identity of the pane the tab was in when it was closed. Used to decide to put it back
    /// at its original position when the restore destination is the same pane. It is not the pane
    /// number because closing the last tab of the left pane promotes the right pane to number 0,
    /// and rebuilding from 1 pane to 2 panes makes a different pane use the same number (see the
    /// documentation of [`PaneId`]).
    pub pane_id: PaneId,
    /// The display index the tab was at when it was closed.
    pub tab_index: usize,
    /// The location when it was closed.
    pub path: VirtualPath,
    /// The tab name when it was closed ([`Tab::get_name`](super::tab::Tab::get_name) = the folder
    /// name). It is for display, shown in the list by the tab list popup (#1392) before restoring,
    /// and is copied here so that the `Tab` need not be rebuilt. The custom name (#1437) is not
    /// copied here — the list looks it up from `path` every time it is displayed, and this is used
    /// only as a substitute when none is registered (#2301).
    pub name: String,
    /// The navigation history (stack) when it was closed.
    pub history: Vec<VirtualPath>,
    /// The current position in the history stack. `history[history_index]` matches `path`.
    pub history_index: usize,
    /// The display state restored after the re-listing (cursor, marks, scroll position).
    pub selection: SelectionRestore,
}

impl ClosedTab {
    /// Takes a record from the `tab` **before** it is closed (the `tab_index`-th tab of the pane
    /// `pane_id`).
    pub fn capture(pane_id: PaneId, tab_index: usize, tab: &Tab) -> Self {
        let (history, history_index) = tab.navigator.get_history();
        Self {
            pane_id,
            tab_index,
            path: tab.navigator.get_current_path().clone(),
            name: tab.get_name(),
            history: history.to_vec(),
            history_index,
            selection: SelectionRestore::capture(tab),
        }
    }
}

/// The LIFO history of closed tabs (#1343). Restored starting from the most recently closed.
#[derive(Default)]
pub struct ClosedTabHistory {
    entries: Vec<ClosedTab>,
}

impl ClosedTabHistory {
    /// Pushes one record. If it exceeds the limit ([`CLOSED_TAB_HISTORY_LIMIT`]), the oldest (the
    /// first) is dropped.
    pub fn push(&mut self, tab: ClosedTab) {
        self.entries.push(tab);
        if self.entries.len() > CLOSED_TAB_HISTORY_LIMIT {
            self.entries.remove(0);
        }
    }

    /// Takes out the most recently closed record (LIFO).
    pub fn pop(&mut self) -> Option<ClosedTab> {
        self.entries.pop()
    }

    /// Enumerates the records **newest first** (from the end) (the tab list popup, #1392). The
    /// returned `usize` is the index in `entries` — it can be passed as it is to
    /// [`remove`](Self::remove) or
    /// [`PaneManager::remove_closed_tab`](super::pane_manager::PaneManager::remove_closed_tab).
    pub fn iter_recent_first(&self) -> impl Iterator<Item = (usize, &ClosedTab)> {
        self.entries.iter().enumerate().rev()
    }

    /// Takes out the record at position `index` (reopening by specifying it directly from the tab
    /// list popup, #1392). `None` if out of range.
    pub fn remove(&mut self, index: usize) -> Option<ClosedTab> {
        if index < self.entries.len() {
            Some(self.entries.remove(index))
        } else {
            None
        }
    }

    /// Applies `f` to each element of the `path` and `history` of all records and replaces those
    /// for which it returned `Some` (#2886). `history_index` is not changed. When the user of a
    /// connection is switched, this keeps the restore destination of a closed tab from remaining
    /// with the old user.
    pub fn rewrite_paths(&mut self, mut f: impl FnMut(&VirtualPath) -> Option<VirtualPath>) {
        for entry in &mut self.entries {
            if let Some(new) = f(&entry.path) {
                entry.path = new;
            }
            for p in &mut entry.history {
                if let Some(new) = f(p) {
                    *p = new;
                }
            }
        }
    }

    /// The number of records.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is not a single record.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A minimal record for tests. It is identified by `tab_index` alone as the marker.
    fn dummy(tab_index: usize) -> ClosedTab {
        ClosedTab {
            pane_id: PaneId(0),
            tab_index,
            path: VirtualPath::from_physical(PathBuf::from(format!("D:\\{tab_index}"))),
            name: format!("dummy{tab_index}"),
            history: Vec::new(),
            history_index: 0,
            selection: SelectionRestore::default(),
        }
    }

    /// If more than the limit is pushed, the oldest records drop first.
    #[test]
    fn the_history_keeps_only_the_newest_entries() {
        let mut history = ClosedTabHistory::default();
        for i in 0..21 {
            history.push(dummy(i));
        }
        assert_eq!(history.len(), CLOSED_TAB_HISTORY_LIMIT);

        let mut popped = Vec::new();
        for _ in 0..CLOSED_TAB_HISTORY_LIMIT {
            popped.push(history.pop().unwrap().tab_index);
        }
        assert!(
            !popped.contains(&0),
            "the record pushed first (tab_index=0) should have dropped over the limit"
        );
    }

    /// Restored starting from the most recently closed (LIFO).
    #[test]
    fn pop_returns_the_most_recently_closed_first() {
        let mut history = ClosedTabHistory::default();
        history.push(dummy(1));
        history.push(dummy(2));
        history.push(dummy(3));

        assert_eq!(history.pop().unwrap().tab_index, 3);
        assert_eq!(history.pop().unwrap().tab_index, 2);
        assert_eq!(history.pop().unwrap().tab_index, 1);
        assert!(history.pop().is_none());
    }

    /// `remove` takes out only the record at the specified index, and the neighboring records
    /// remain (the tab list popup, #1392). The order of `iter_recent_first` (newest first = from
    /// the last entries index) is also pinned here.
    #[test]
    fn remove_takes_exactly_that_entry() {
        let mut history = ClosedTabHistory::default();
        history.push(dummy(1));
        history.push(dummy(2));
        history.push(dummy(3));

        let recent_first: Vec<usize> = history
            .iter_recent_first()
            .map(|(_, closed)| closed.tab_index)
            .collect();
        assert_eq!(
            recent_first,
            vec![3, 2, 1],
            "they should be in newest-first order (from the end)"
        );

        // entries are in push order [dummy(1), dummy(2), dummy(3)], so index 1 is dummy(2).
        let removed = history.remove(1).expect("index 1 should exist");
        assert_eq!(
            removed.tab_index, 2,
            "the record at the specified index should be returned"
        );
        assert_eq!(history.len(), 2, "only the one taken out should decrease");

        let remaining: Vec<usize> = history
            .iter_recent_first()
            .map(|(_, closed)| closed.tab_index)
            .collect();
        assert_eq!(
            remaining,
            vec![3, 1],
            "the neighboring records (dummy(1) and dummy(3)) should remain"
        );

        assert!(
            history.remove(5).is_none(),
            "an out-of-range index should return None"
        );
    }

    /// All elements of `path` and `history` are rewritten, and `history_index` does not move
    /// (#2886).
    #[test]
    fn rewrite_paths_rewrites_path_and_history_of_every_record() {
        let old = |n: &str| VirtualPath::from_string(&format!("sftp://alice@nas.local/{n}"));
        let new = |n: &str| VirtualPath::from_string(&format!("sftp://bob@nas.local/{n}"));
        let mut history = ClosedTabHistory::default();
        for (i, n) in ["a", "b"].into_iter().enumerate() {
            let mut tab = dummy(i);
            tab.path = old(n);
            tab.history = vec![old("root"), old(n)];
            tab.history_index = 1;
            history.push(tab);
        }

        history.rewrite_paths(|p| p.with_connection_user("bob"));

        let got: Vec<_> = history.iter_recent_first().map(|(_, t)| t).collect();
        assert_eq!(got.len(), 2);
        for (t, n) in [(got[0], "b"), (got[1], "a")] {
            assert_eq!(t.path, new(n));
            assert_eq!(t.history, vec![new("root"), new(n)]);
            assert_eq!(t.history_index, 1);
        }
    }
}
