//! Management that holds the list of pins of the left pane's "Pinned" section (#657).
//!
//! A separate feature independent of bookmarks
//! ([`RegisteredFolderManager`](super::registered_folder_manager)), and not linked to Explorer's
//! Quick Access either. Pins are held as the canonical URL string of `VirtualPath`, so local paths
//! and cloud paths (`gdrive://` etc.) can be handled side by side. The insertion order (= the
//! display order of the tree / ListView) is kept.
//!
//! Pins have no label (the display name is resolved from the path), so both holding and saving use
//! a simple `Vec<String>` (an array of canonical URLs). In config.toml too, it is gathered into a
//! single array `pinned_folders = ["...", "..."]` (a different format from the
//! `[[registered_folders]]` table array of bookmarks).

use crate::domain::virtual_path::VirtualPath;
use std::sync::Mutex;

pub struct PinnedFolderManager {
    paths: Mutex<Vec<String>>,
}

impl Default for PinnedFolderManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PinnedFolderManager {
    pub fn new() -> Self {
        Self {
            paths: Mutex::new(Vec::new()),
        }
    }

    /// Appends a pin to the end. If the same path is already there, it is not added. `true` if it
    /// could be added.
    pub fn add(&self, path: String) -> bool {
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        if paths.iter().any(|p| p == &path) {
            return false;
        }
        paths.push(path);
        true
    }

    /// Removes the pin of the given path. `true` if it could be removed.
    pub fn remove(&self, path: &str) -> bool {
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        let before = paths.len();
        paths.retain(|p| p != path);
        paths.len() != before
    }

    /// Whether the given path is already pinned.
    pub fn contains(&self, path: &str) -> bool {
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|p| p == path)
    }

    /// Returns the list of pins (canonical URLs) (in insertion order).
    pub fn get(&self) -> Vec<String> {
        self.paths.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Moves the pin of `path` to **just before** the `slot`-th element of the current order (`slot
    /// == len` is the end). `true` if the order actually changed.
    ///
    /// The reason it is a single insertion-position-specifying method rather than following
    /// `move_up` / `move_down` of `RegisteredFolderManager` is that what drives it is drag and drop
    /// (#1899), and the information a drop produces is **between rows** = the insertion position
    /// itself. If it were translated into swaps one step at a time, a move to a distant position
    /// would turn into multiple swaps and the intermediate states would be written to config.
    ///
    /// **`slot` is counted in the order "before removal".** What the caller (the drop position)
    /// sees is the order before the move, so if it removes first and then does `insert(slot)`, only
    /// moves forward are off by one. That adjustment is confined here.
    ///
    /// A `slot` that does not move (its own position, and the next one = the same place even after
    /// removing and re-inserting) returns `false`. An unregistered path and an empty list are also
    /// `false`.
    pub fn reorder(&self, path: &str, slot: usize) -> bool {
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        let Some(from) = paths.iter().position(|p| p == path) else {
            return false;
        };
        let slot = slot.min(paths.len());
        if slot == from || slot == from + 1 {
            return false;
        }
        let item = paths.remove(from);
        let to = if slot > from { slot - 1 } else { slot };
        paths.insert(to, item);
        true
    }

    /// Loads the state from settings. Replaces the existing contents.
    ///
    /// In config, by hand editing, strings that are not fixed points of normalization, such as raw
    /// native paths (`C:\Users\foo`), can also get in (`from_string` accepts raw paths too, #663).
    /// Here each string is aligned to a canonical URL with
    /// `VirtualPath::from_string(s).to_canonical_url()`, so that later removal (a
    /// `to_canonical_url()` match comparison) reliably matches the saved string. Duplicates are
    /// also eliminated here (the insertion order is kept). The normalized result is written back to
    /// config at the next save.
    pub fn load_state(&self, paths: &[String]) {
        let mut guard = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        for s in paths {
            let canonical = VirtualPath::from_string(s).to_canonical_url();
            if !guard.iter().any(|p| p == &canonical) {
                guard.push(canonical);
            }
        }
    }

    /// Initializes from settings (`config.pinned_folders`).
    ///
    /// - `Some(list)` ... loads that list as it is (an empty list is respected = the state where
    ///   everything is unpinned is kept).
    /// - `None` ... a state never initialized, so the default set is seeded.
    ///
    /// The return value is "whether a seed was performed". When it seeds, the caller saves
    /// immediately so that it is `Some` from the next time on.
    pub fn load_state_or_seed(&self, config: Option<&[String]>, defaults: Vec<String>) -> bool {
        match config {
            Some(list) => {
                self.load_state(list);
                false
            }
            None => {
                let mut guard = self.paths.lock().unwrap_or_else(|e| e.into_inner());
                guard.clear();
                for path in defaults {
                    if !guard.iter().any(|p| p == &path) {
                        guard.push(path);
                    }
                }
                true
            }
        }
    }

    /// Returns the current state as a `Vec<String>` (for saving settings).
    pub fn to_vec(&self) -> Vec<String> {
        self.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_dedup_and_order() {
        let m = PinnedFolderManager::new();
        assert!(m.add("C:\\a".to_string()));
        assert!(m.add("gdrive://root".to_string()));
        // A duplicate is not added.
        assert!(!m.add("C:\\a".to_string()));
        assert_eq!(
            m.get(),
            vec!["C:\\a".to_string(), "gdrive://root".to_string()]
        );
    }

    #[test]
    fn test_contains_and_remove() {
        let m = PinnedFolderManager::new();
        m.add("C:\\a".to_string());
        assert!(m.contains("C:\\a"));
        assert!(m.remove("C:\\a"));
        assert!(!m.contains("C:\\a"));
        // Removing a nonexistent path is false.
        assert!(!m.remove("C:\\nope"));
    }

    /// `slot` is the insertion position counted in the order "before removal" (#1899). Only when
    /// moving backward does the index close up by one, so a plain `remove` → `insert(slot)` makes
    /// moves forward off by one.
    #[test]
    fn test_reorder_moves_to_slot_in_both_directions() {
        let seed = || {
            let m = PinnedFolderManager::new();
            for p in ["a", "b", "c", "d"] {
                m.add(p.to_string());
            }
            m
        };

        // Backward: a to just before c (slot=2) → b, a, c, d. After removal c is at index 1, so
        // passing `slot` to insert as it is would give b, c, a, d.
        let m = seed();
        assert!(m.reorder("a", 2));
        assert_eq!(m.get(), vec!["b", "a", "c", "d"]);

        // Forward: d to just before b (slot=1) → a, d, b, c. No adjustment is needed here.
        let m = seed();
        assert!(m.reorder("d", 1));
        assert_eq!(m.get(), vec!["a", "d", "b", "c"]);

        // To the end: a to slot=len (=4) → b, c, d, a.
        let m = seed();
        assert!(m.reorder("a", 4));
        assert_eq!(m.get(), vec!["b", "c", "d", "a"]);

        // To the front: c to slot=0 → c, a, b, d.
        let m = seed();
        assert!(m.reorder("c", 0));
        assert_eq!(m.get(), vec!["c", "a", "b", "d"]);
    }

    #[test]
    fn test_reorder_noop_slots_report_no_change() {
        let m = PinnedFolderManager::new();
        for p in ["a", "b", "c"] {
            m.add(p.to_string());
        }
        // Neither its own position nor the next one (the same place even after removing and
        // re-inserting) moves. With this `false` the caller skips the config save and the tree
        // update altogether.
        assert!(!m.reorder("b", 1));
        assert!(!m.reorder("b", 2));
        assert_eq!(m.get(), vec!["a", "b", "c"]);
    }

    #[test]
    fn test_reorder_unknown_path_and_out_of_range_slot() {
        let m = PinnedFolderManager::new();
        for p in ["a", "b"] {
            m.add(p.to_string());
        }
        // An unregistered path does nothing.
        assert!(!m.reorder("zzz", 0));
        // An out-of-range slot is clamped to the end (the same as `len`).
        assert!(m.reorder("a", 99));
        assert_eq!(m.get(), vec!["b", "a"]);
        // It does not fail even with an empty list.
        let empty = PinnedFolderManager::new();
        assert!(!empty.reorder("a", 0));
    }

    #[test]
    fn test_load_state_replaces() {
        let m = PinnedFolderManager::new();
        m.add("C:\\old".to_string());
        // load_state aligns to canonical URLs (a raw path becomes file:///, #663).
        m.load_state(&["C:\\new1".to_string(), "C:\\new2".to_string()]);
        assert_eq!(
            m.get(),
            vec!["file:///C:/new1".to_string(), "file:///C:/new2".to_string(),]
        );
    }

    #[test]
    fn test_load_state_normalizes_raw_native_path() {
        // Raw native paths that can get in by hand-editing config are normalized to canonical URLs
        // (#663).
        let m = PinnedFolderManager::new();
        m.load_state(&["C:\\Users\\foo".to_string()]);
        assert_eq!(m.get(), vec!["file:///C:/Users/foo".to_string()]);
    }

    #[test]
    fn test_load_state_normalizes_legacy_empty_user_sftp() {
        // The old canonical URL of an empty-user SFTP (`sftp://@host:port/path`) is also aligned to
        // the current notation at load time. Because this holds, the v1→v2 migration of config
        // (`infrastructure::config_migration`) excludes pinned_folders from its targets (#1232).
        let m = PinnedFolderManager::new();
        m.load_state(&["sftp://@example.com:22/home".to_string()]);
        assert_eq!(m.get(), vec!["sftp://example.com:22/home".to_string()]);
    }

    #[test]
    fn test_load_state_dedups_raw_and_canonical() {
        // Even if both a raw path and the canonical form are present, they are eliminated to one
        // after normalization. The insertion order is kept (#663). Cloud paths too are aligned to a
        // fixed point by from_string→to_canonical_url (the gdrive root's canonical form is
        // `gdrive://root:Google%20Drive`, which carries a display name).
        let m = PinnedFolderManager::new();
        m.load_state(&[
            "C:\\Users\\foo".to_string(),
            "gdrive://root:Google%20Drive".to_string(),
            "file:///C:/Users/foo".to_string(),
        ]);
        assert_eq!(
            m.get(),
            vec![
                "file:///C:/Users/foo".to_string(),
                "gdrive://root:Google%20Drive".to_string(),
            ]
        );
    }

    #[test]
    fn test_unpin_matches_after_load_normalization() {
        // A pin saved as a raw path can be removed with the canonical URL derived from a tree node
        // (#663 reproduced → resolved).
        let m = PinnedFolderManager::new();
        m.load_state(&["C:\\Users\\foo".to_string()]);
        // A tree node calls remove with the string of to_canonical_url() on its VirtualPath.
        let node_url = VirtualPath::from_string("C:\\Users\\foo").to_canonical_url();
        assert!(m.contains(&node_url));
        assert!(m.remove(&node_url));
        assert!(m.get().is_empty());
    }

    #[test]
    fn test_seed_only_when_config_none() {
        // Only for None is the default seeded, and seeded=true is returned.
        let m = PinnedFolderManager::new();
        let seeded = m.load_state_or_seed(
            None,
            vec!["C:\\Desktop".to_string(), "C:\\Docs".to_string()],
        );
        assert!(seeded);
        assert_eq!(m.get().len(), 2);

        // Some([]) is respected as the all-unpinned state and is not seeded.
        let m2 = PinnedFolderManager::new();
        let seeded2 = m2.load_state_or_seed(Some(&[]), vec!["C:\\Desktop".to_string()]);
        assert!(!seeded2);
        assert!(m2.get().is_empty());

        // Some(list) is loaded as it is (aligned to canonical URLs via load_state, #663).
        let m3 = PinnedFolderManager::new();
        let seeded3 = m3.load_state_or_seed(
            Some(&["C:\\x".to_string()]),
            vec!["C:\\Desktop".to_string()],
        );
        assert!(!seeded3);
        assert_eq!(m3.get(), vec!["file:///C:/x".to_string()]);
    }
}
