use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use crate::domain::config::{HistoryConfig, SavedCursorPosition};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::virtual_path::location_match_key;

const MAX_HISTORY: usize = 10;

/// The upper bound of the input history of exclusion patterns (#1406). It is longer than the input
/// history of paths because exclusion sets tend to be a few reused per purpose (it doubles as a
/// substitute for a save feature).
const MAX_EXCLUDE_HISTORY: usize = 20;

/// The upper bound on the number of entries of the LRU that remembers in memory the last cursor
/// position per folder (#1405).
const MAX_CURSOR_MEMORY: usize = 256;

pub struct HistoryManager {
    input_history: Mutex<VecDeque<String>>, // Past entries for input (e.g. dialogs)
    navigation_history: Mutex<(Vec<String>, usize)>, // Navigation stack for main window
    /// The input history of copy / move with exclusion (#1406). It is not mixed with the input
    /// history of paths (if `*.tmp` came up in a field where you pick paths with Up/Down it would
    /// be a nuisance). The head is the newest.
    exclude_patterns: Mutex<Vec<String>>,
    /// The last visited directory per drive (#1350). The key is the uppercased drive letter.
    drive_dirs: Mutex<BTreeMap<char, String>>,
    /// An LRU that remembers the last cursor position per folder (#1405). The head is the newest,
    /// and the key is `VirtualPath::to_canonical_url()`. When it exceeds the upper bound
    /// ([`MAX_CURSOR_MEMORY`]), the tail is dropped.
    cursor_memory: Mutex<VecDeque<(String, SavedCursorPosition)>>,
}

impl Default for HistoryManager {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryManager {
    pub fn new() -> Self {
        Self {
            input_history: Mutex::new(VecDeque::new()),
            navigation_history: Mutex::new((Vec::new(), 0)),
            exclude_patterns: Mutex::new(Vec::new()),
            drive_dirs: Mutex::new(BTreeMap::new()),
            cursor_memory: Mutex::new(VecDeque::new()),
        }
    }

    fn with_input_lock<F, R>(&self, f: F) -> Result<R, AppError>
    where
        F: FnOnce(&mut VecDeque<String>) -> R,
    {
        let mut hist = self
            .input_history
            .lock()
            .map_err(|_| AppError::InternalError(ErrorDetail::key("error-mutex-poison-history")))?;
        Ok(f(&mut hist))
    }

    fn with_nav_lock<F, R>(&self, f: F) -> Result<R, AppError>
    where
        F: FnOnce(&mut (Vec<String>, usize)) -> R,
    {
        let mut nav = self.navigation_history.lock().map_err(|_| {
            AppError::InternalError(ErrorDetail::key("error-mutex-poison-nav-history"))
        })?;
        Ok(f(&mut nav))
    }

    pub fn add_history(&self, path: String) -> Result<(), AppError> {
        self.with_input_lock(|hist| {
            // Remove if exists to move to top
            if let Some(pos) = hist.iter().position(|x| *x == path) {
                hist.remove(pos);
            }
            hist.push_front(path);
            if hist.len() > MAX_HISTORY {
                hist.pop_back();
            }
        })
    }

    pub fn get_history(&self) -> Result<Vec<String>, AppError> {
        self.with_input_lock(|hist| hist.iter().cloned().collect())
    }

    /// Pushes `entry` onto the exclusion pattern history (#1406). If the same string
    /// (case-sensitive, exact match) exists, it is moved to the head, and if not it is added at the
    /// head. The tail beyond the upper bound is dropped.
    pub fn add_exclude_pattern(&self, entry: &str) -> Result<(), AppError> {
        self.with_exclude_lock(|hist| {
            hist.retain(|existing| existing != entry);
            hist.insert(0, entry.to_string());
            hist.truncate(MAX_EXCLUDE_HISTORY);
        })
    }

    /// The exclusion pattern history (#1406). The head is the newest.
    pub fn get_exclude_patterns(&self) -> Result<Vec<String>, AppError> {
        self.with_exclude_lock(|hist| hist.clone())
    }

    fn with_exclude_lock<F, R>(&self, f: F) -> Result<R, AppError>
    where
        F: FnOnce(&mut Vec<String>) -> R,
    {
        let mut hist = self
            .exclude_patterns
            .lock()
            .map_err(|_| AppError::InternalError(ErrorDetail::key("error-mutex-poison-history")))?;
        Ok(f(&mut hist))
    }

    pub fn save_navigation_history(
        &self,
        history: Vec<String>,
        current_index: usize,
    ) -> Result<(), AppError> {
        self.with_nav_lock(|nav| {
            *nav = (history, current_index);
        })
    }

    pub fn get_navigation_history(&self) -> Result<(Vec<String>, usize), AppError> {
        self.with_nav_lock(|nav| nav.clone())
    }

    // For dialog navigation
    // We might need an iterator-like state, but usually the UI handles the index.
    // The manager just provides the data.

    fn with_drive_dirs_lock<F, R>(&self, f: F) -> Result<R, AppError>
    where
        F: FnOnce(&mut BTreeMap<char, String>) -> R,
    {
        let mut dirs = self
            .drive_dirs
            .lock()
            .map_err(|_| AppError::InternalError(ErrorDetail::key("error-mutex-poison-history")))?;
        Ok(f(&mut dirs))
    }

    /// Records the last visited directory of drive `drive` (case-insensitive) (#1350).
    pub fn record_drive_dir(&self, drive: char, path: String) -> Result<(), AppError> {
        let key = drive.to_ascii_uppercase();
        self.with_drive_dirs_lock(|dirs| {
            dirs.insert(key, path);
        })
    }

    /// The last visited directory of drive `drive` (case-insensitive) (#1350).
    pub fn drive_dir(&self, drive: char) -> Option<String> {
        let key = drive.to_ascii_uppercase();
        self.with_drive_dirs_lock(|dirs| dirs.get(&key).cloned())
            .ok()
            .flatten()
    }

    /// Removes the record of drive `drive` (case-insensitive) **only while it is still `expected`**
    /// (#1350). `true` if removed.
    ///
    /// The side that cleans up a failed entry (an enumeration heading to `expected`) uses this one.
    /// During the enumeration, another tab may have moved to a different place on the same drive
    /// and updated the record, and removing it unconditionally would lose that new valid record as
    /// well. The comparison and the removal are done inside the same lock.
    pub fn forget_drive_dir_if(&self, drive: char, expected: &str) -> bool {
        let key = drive.to_ascii_uppercase();
        self.with_drive_dirs_lock(|dirs| {
            if dirs.get(&key).is_some_and(|current| current == expected) {
                dirs.remove(&key);
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
    }

    fn with_cursor_memory_lock<F, R>(&self, f: F) -> Result<R, AppError>
    where
        F: FnOnce(&mut VecDeque<(String, SavedCursorPosition)>) -> R,
    {
        let mut memory = self
            .cursor_memory
            .lock()
            .map_err(|_| AppError::InternalError(ErrorDetail::key("error-mutex-poison-history")))?;
        Ok(f(&mut memory))
    }

    /// Remembers the last cursor position (#1405) of folder `key`
    /// (`VirtualPath::to_canonical_url()`). If the same key already exists, it is removed and then
    /// pushed to the head again (treated as the newest). When it exceeds the upper bound
    /// ([`MAX_CURSOR_MEMORY`]), the tail (the oldest) is dropped. If an old-spelling key differing
    /// only in case (`location_match_key`, #2302) remains, it is also removed and replaced with the
    /// current spelling.
    pub fn record_cursor(&self, key: String, pos: SavedCursorPosition) {
        let _ = self.with_cursor_memory_lock(|memory| {
            let query_key = location_match_key(&key);
            memory.retain(|(existing_key, _)| location_match_key(existing_key) != query_key);
            memory.push_front((key, pos));
            if memory.len() > MAX_CURSOR_MEMORY {
                memory.pop_back();
            }
        });
    }

    /// The last cursor position (#1405) of folder `key`. Reference only; it does not move the order
    /// of the LRU. It can be looked up as the same place even with a spelling differing in case
    /// (`location_match_key`, #2302).
    pub fn remembered_cursor(&self, key: &str) -> Option<SavedCursorPosition> {
        let query_key = location_match_key(key);
        self.with_cursor_memory_lock(|memory| {
            memory
                .iter()
                .find(|(existing_key, _)| location_match_key(existing_key) == query_key)
                .map(|(_, pos)| pos.clone())
        })
        .ok()
        .flatten()
    }

    /// When a connection is reconnected with a different user, carries over the cursor memory of
    /// that connection's place to the new user's URL (#2886). Passes `f` the key of each entry's
    /// original spelling, and for those it returns `Some(new_key)` for only the key is replaced
    /// with `new_key` (`None` is left untouched). The position value and the order in the LRU stay
    /// as they are.
    ///
    /// When the destination already has a different entry for the same place (matched by
    /// `location_match_key`), the destination is not overwritten and the original entry is also
    /// kept (neither value is lost). `true` if even one was moved.
    pub fn rekey_cursor_memory(&self, mut f: impl FnMut(&str) -> Option<String>) -> bool {
        self.with_cursor_memory_lock(|memory| {
            let mut moved = false;
            for i in 0..memory.len() {
                let Some(new_key) = f(&memory[i].0) else {
                    continue;
                };
                let new_match = location_match_key(&new_key);
                let collides = memory
                    .iter()
                    .enumerate()
                    .any(|(j, (k, _))| j != i && location_match_key(k) == new_match);
                if collides {
                    continue;
                }
                memory[i].0 = new_key;
                moved = true;
            }
            moved
        })
        .unwrap_or(false)
    }

    /// Returns only those of `keys` that are in memory (#1405). Used to write out to `config.toml`
    /// only the places of the tabs open at exit ([`Self::to_config`] returns empty, so the caller
    /// puts this result into `HistoryConfig::cursor_positions`). Matching is done by
    /// `location_match_key` (#2302), but the keys of the returned map use the `keys` side (the
    /// current spelling).
    pub fn cursor_positions_for(&self, keys: &[String]) -> BTreeMap<String, SavedCursorPosition> {
        self.with_cursor_memory_lock(|memory| {
            keys.iter()
                .filter_map(|key| {
                    let query_key = location_match_key(key);
                    memory
                        .iter()
                        .find(|(existing_key, _)| location_match_key(existing_key) == query_key)
                        .map(|(_, pos)| (key.clone(), pos.clone()))
                })
                .collect()
        })
        .unwrap_or_default()
    }

    pub fn load_state(&self, config: &HistoryConfig) -> Result<(), AppError> {
        self.with_input_lock(|hist| {
            hist.clear();
            for item in &config.input_history {
                hist.push_back(item.clone());
            }
        })?;

        self.with_nav_lock(|nav| {
            *nav = (config.history.clone(), config.current_index);
        })?;

        self.with_exclude_lock(|hist| {
            *hist = config.exclude_patterns.clone();
            hist.truncate(MAX_EXCLUDE_HISTORY);
        })?;

        // Only keys that are a single uppercase drive letter are valid. Anything else (a
        // hand-edited, invalid settings file, etc.) is discarded (#1350).
        self.with_drive_dirs_lock(|dirs| {
            dirs.clear();
            for (key, path) in &config.drive_last_dirs {
                let mut chars = key.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    continue;
                };
                if !c.is_ascii_alphabetic() {
                    continue;
                }
                dirs.insert(c.to_ascii_uppercase(), path.clone());
            }
        })?;

        // Loaded as the initial value of the LRU at startup (#1405). What is saved is only the
        // places of the "tabs that were open at exit", so the upper bound should not be exceeded,
        // but it is truncated in case of hand editing and the like.
        self.with_cursor_memory_lock(|memory| {
            memory.clear();
            for (key, pos) in &config.cursor_positions {
                memory.push_back((key.clone(), pos.clone()));
            }
            memory.truncate(MAX_CURSOR_MEMORY);
        })?;

        Ok(())
    }

    pub fn to_config(&self) -> Result<HistoryConfig, AppError> {
        let input_history =
            self.with_input_lock(|hist| hist.iter().cloned().collect::<Vec<_>>())?;
        let (history, current_index) = self.with_nav_lock(|nav| nav.clone())?;
        let exclude_patterns = self.get_exclude_patterns()?;

        let drive_last_dirs = self.with_drive_dirs_lock(|dirs| {
            dirs.iter()
                .map(|(drive, path)| (drive.to_string(), path.clone()))
                .collect()
        })?;

        // The cursor memory (#1405) is not written out here (always empty). If the whole LRU (up to
        // 256 entries) were dumped to the config every time, config.toml would bloat with memory of
        // folders that were never even opened. What is actually written is only "the places of the
        // tabs open at exit", and the caller inserts the result of `cursor_positions_for` into
        // `HistoryConfig::cursor_positions`.
        Ok(HistoryConfig {
            history,
            current_index,
            input_history,
            exclude_patterns,
            drive_last_dirs,
            cursor_positions: BTreeMap::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_history_limit() {
        let manager = HistoryManager::new();
        for i in 0..MAX_HISTORY + 5 {
            manager.add_history(format!("path/{}", i)).unwrap();
        }

        let history = manager.get_history().unwrap();
        assert_eq!(history.len(), MAX_HISTORY);
        assert_eq!(history[0], format!("path/{}", MAX_HISTORY + 4));
    }

    #[test]
    fn test_history_no_trailing_backslash_duplicates() {
        // Because it is registered after address_bar_path() has normalized the trailing \,
        // confirm that the same path is not duplicated by the presence or absence of a trailing \
        let manager = HistoryManager::new();
        manager
            .add_history("C:\\Users\\folder".to_string())
            .unwrap();
        manager
            .add_history("C:\\Users\\folder".to_string()) // register the same path again
            .unwrap();

        let history = manager.get_history().unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0], "C:\\Users\\folder");
    }

    #[test]
    fn test_history_duplication() {
        let manager = HistoryManager::new();
        manager.add_history("path/a".to_string()).unwrap();
        manager.add_history("path/b".to_string()).unwrap();
        manager.add_history("path/a".to_string()).unwrap(); // Duplicate

        let history = manager.get_history().unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0], "path/a");
        assert_eq!(history[1], "path/b");
    }

    #[test]
    fn test_history_empty_initially() {
        // Confirm that the history is empty in the initial state
        let manager = HistoryManager::new();
        let history = manager.get_history().unwrap();
        assert!(history.is_empty());
    }

    #[test]
    fn test_history_order_preserved() {
        let manager = HistoryManager::new();
        // Add a, then b, then c.
        // Expect: c, b, a
        manager.add_history("path/a".to_string()).unwrap();
        manager.add_history("path/b".to_string()).unwrap();
        manager.add_history("path/c".to_string()).unwrap();

        let history = manager.get_history().unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[0], "path/c");
        assert_eq!(history[1], "path/b");
        assert_eq!(history[2], "path/a");
    }

    #[test]
    fn test_load_and_export_state() {
        let manager = HistoryManager::new();
        let config = HistoryConfig {
            input_history: vec!["path/1".to_string(), "path/2".to_string()],
            history: vec!["nav/1".to_string()],
            current_index: 0,
            exclude_patterns: Vec::new(),
            drive_last_dirs: Default::default(),
            cursor_positions: Default::default(),
        };

        manager.load_state(&config).unwrap();

        let history = manager.get_history().unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0], "path/1");
        assert_eq!(history[1], "path/2");

        let exported = manager.to_config().unwrap();
        assert_eq!(exported.input_history.len(), 2);
        assert_eq!(exported.history.len(), 1);
        assert_eq!(exported.history[0], "nav/1");
    }

    #[test]
    fn test_load_state_replaces_existing_entries() {
        // When load_state is called twice, the second content replaces everything completely (it
        // does not append)
        let manager = HistoryManager::new();

        let first = HistoryConfig {
            input_history: vec!["old/1".to_string(), "old/2".to_string()],
            history: vec!["nav/old".to_string()],
            current_index: 0,
            exclude_patterns: Vec::new(),
            drive_last_dirs: Default::default(),
            cursor_positions: Default::default(),
        };
        manager.load_state(&first).unwrap();

        let second = HistoryConfig {
            input_history: vec!["new/1".to_string()],
            history: vec!["nav/new".to_string()],
            current_index: 0,
            exclude_patterns: Vec::new(),
            drive_last_dirs: Default::default(),
            cursor_positions: Default::default(),
        };
        manager.load_state(&second).unwrap();

        let history = manager.get_history().unwrap();
        assert_eq!(
            history.len(),
            1,
            "the second load_state should leave 1 entry"
        );
        assert_eq!(history[0], "new/1");
    }

    #[test]
    fn test_load_state_preserves_input_history_order() {
        // After load_state, the order of entries is preserved by get_history
        let manager = HistoryManager::new();
        let config = HistoryConfig {
            input_history: vec![
                "z/path".to_string(),
                "a/path".to_string(),
                "m/path".to_string(),
            ],
            history: vec![],
            current_index: 0,
            exclude_patterns: Vec::new(),
            drive_last_dirs: Default::default(),
            cursor_positions: Default::default(),
        };
        manager.load_state(&config).unwrap();

        let history = manager.get_history().unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[0], "z/path");
        assert_eq!(history[1], "a/path");
        assert_eq!(history[2], "m/path");
    }

    #[test]
    fn test_to_config_navigation_index_roundtrip() {
        // Confirm that the index saved with save_navigation_history can be obtained correctly with
        // to_config
        let manager = HistoryManager::new();
        let nav = vec![
            "C:\\a".to_string(),
            "C:\\b".to_string(),
            "C:\\c".to_string(),
        ];
        manager.save_navigation_history(nav.clone(), 2).unwrap();

        let config = manager.to_config().unwrap();
        assert_eq!(config.history, nav);
        assert_eq!(config.current_index, 2);
    }

    /// The exclusion pattern history (#1406) round-trips through `load_state` -> `to_config`.
    ///
    /// Failure condition: `to_config` returns empty without holding the exclusion history -- the
    /// `save_config` at exit replaces `[history]` wholesale, so the confirmed history would vanish
    /// every time (self-review high).
    #[test]
    fn exclude_patterns_round_trip_through_config() {
        let manager = HistoryManager::new();
        manager
            .load_state(&HistoryConfig {
                exclude_patterns: vec!["*.tmp".to_string()],
                ..Default::default()
            })
            .unwrap();
        manager.add_exclude_pattern("node_modules/").unwrap();

        assert_eq!(
            manager.to_config().unwrap().exclude_patterns,
            vec!["node_modules/".to_string(), "*.tmp".to_string()]
        );
    }

    /// The same input moves to the head, and the tail beyond the upper bound (20 entries) is
    /// dropped.
    ///
    /// Failure condition: a duplicate becomes 2 rows / it keeps growing without an upper bound.
    #[test]
    fn exclude_patterns_move_to_front_dedupe_and_cap() {
        let manager = HistoryManager::new();
        for i in 0..21 {
            manager.add_exclude_pattern(&format!("p{i}")).unwrap();
        }
        manager.add_exclude_pattern("p5").unwrap();

        let hist = manager.get_exclude_patterns().unwrap();
        assert_eq!(hist.len(), MAX_EXCLUDE_HISTORY);
        assert_eq!(hist[0], "p5");
        assert_eq!(hist.iter().filter(|p| *p == "p5").count(), 1);
        assert!(!hist.contains(&"p0".to_string()), "the oldest is dropped");
    }

    /// Recording and retrieval of the last visited directory per drive (#1350).
    #[test]
    fn drive_dir_records_and_returns() {
        let manager = HistoryManager::new();
        manager
            .record_drive_dir('C', "C:\\Windows".to_string())
            .unwrap();

        assert_eq!(manager.drive_dir('C'), Some("C:\\Windows".to_string()));
    }

    /// The key is case-insensitive -- recording with `c` can be looked up with `C`.
    #[test]
    fn drive_dir_is_case_insensitive() {
        let manager = HistoryManager::new();
        manager
            .record_drive_dir('c', "C:\\Windows".to_string())
            .unwrap();

        assert_eq!(manager.drive_dir('C'), Some("C:\\Windows".to_string()));
        assert_eq!(manager.drive_dir('c'), Some("C:\\Windows".to_string()));
    }

    /// Removes only when the record is the expected value. If it has been updated to a different
    /// value, it stays (PR#2287 P2 -- the cleanup of a failed old entry does not remove the new
    /// valid value that another tab recorded).
    #[test]
    fn drive_dir_forget_if_removes_only_the_expected_value() {
        let manager = HistoryManager::new();
        manager
            .record_drive_dir('D', "D:\\Projects".to_string())
            .unwrap();

        assert!(!manager.forget_drive_dir_if('d', "D:\\Old"));
        assert_eq!(manager.drive_dir('D'), Some("D:\\Projects".to_string()));

        assert!(manager.forget_drive_dir_if('d', "D:\\Projects"));
        assert_eq!(manager.drive_dir('D'), None);
    }

    /// An unrecorded drive is `None`.
    #[test]
    fn drive_dir_unset_returns_none() {
        let manager = HistoryManager::new();
        assert_eq!(manager.drive_dir('Z'), None);
    }

    /// `drive_last_dirs` survives the round trip `to_config` -> `load_state`.
    ///
    /// Failure condition: `to_config` does not carry `drive_last_dirs` and the record vanishes in
    /// the save at exit.
    #[test]
    fn drive_last_dirs_round_trip_through_config() {
        let manager = HistoryManager::new();
        manager
            .record_drive_dir('C', "C:\\Windows".to_string())
            .unwrap();
        manager
            .record_drive_dir('D', "D:\\Projects".to_string())
            .unwrap();

        let config = manager.to_config().unwrap();
        assert_eq!(
            config.drive_last_dirs.get("C"),
            Some(&"C:\\Windows".to_string())
        );
        assert_eq!(
            config.drive_last_dirs.get("D"),
            Some(&"D:\\Projects".to_string())
        );

        let manager2 = HistoryManager::new();
        manager2.load_state(&config).unwrap();
        assert_eq!(manager2.drive_dir('C'), Some("C:\\Windows".to_string()));
        assert_eq!(manager2.drive_dir('D'), Some("D:\\Projects".to_string()));
    }

    /// Keys that are not a single ASCII letter (settings broken by hand editing) are discarded.
    #[test]
    fn drive_last_dirs_discards_invalid_keys_on_load() {
        let manager = HistoryManager::new();
        let mut drive_last_dirs = std::collections::BTreeMap::new();
        drive_last_dirs.insert("CD".to_string(), "C:\\Bogus".to_string());
        drive_last_dirs.insert("1".to_string(), "C:\\Bogus2".to_string());
        drive_last_dirs.insert("E".to_string(), "E:\\Data".to_string());

        manager
            .load_state(&HistoryConfig {
                drive_last_dirs,
                ..Default::default()
            })
            .unwrap();

        assert_eq!(manager.drive_dir('C'), None);
        assert_eq!(manager.drive_dir('E'), Some("E:\\Data".to_string()));
    }

    /// Recording beyond the upper bound ([`MAX_CURSOR_MEMORY`]) drops from the oldest (#1405).
    /// Without this the LRU would keep bloating without an upper bound.
    #[test]
    fn cursor_memory_evicts_oldest_beyond_limit() {
        let manager = HistoryManager::new();
        for i in 0..MAX_CURSOR_MEMORY + 1 {
            manager.record_cursor(
                format!("nf://local/C:/dir{i}"),
                SavedCursorPosition {
                    name: format!("file{i}.txt"),
                    index: Some(i as i32),
                    scroll_offset: None,
                },
            );
        }

        // The first one recorded (index 0) should have been dropped by exceeding the upper bound
        assert_eq!(manager.remembered_cursor("nf://local/C:/dir0"), None);
        // The last one recorded remains
        assert_eq!(
            manager
                .remembered_cursor(&format!("nf://local/C:/dir{}", MAX_CURSOR_MEMORY))
                .map(|p| p.name),
            Some(format!("file{}.txt", MAX_CURSOR_MEMORY))
        );
    }

    /// It can be looked up as the same place even with a spelling differing in case
    /// (`location_match_key`, #2302). When recorded again, the entry of the old spelling disappears
    /// and only 1 entry remains.
    #[test]
    fn remembered_cursor_ignores_case() {
        let manager = HistoryManager::new();
        manager.record_cursor(
            "file:///C:/Work/Foo".to_string(),
            SavedCursorPosition {
                name: "a.txt".to_string(),
                index: Some(0),
                scroll_offset: None,
            },
        );

        assert_eq!(
            manager
                .remembered_cursor("file:///C:/work/foo")
                .map(|p| p.name),
            Some("a.txt".to_string())
        );

        manager.record_cursor(
            "file:///C:/work/foo".to_string(),
            SavedCursorPosition {
                name: "b.txt".to_string(),
                index: Some(1),
                scroll_offset: None,
            },
        );

        // The entry of the old spelling should have been removed by the retain of record_cursor, so
        // looking up with either spelling gives the updated value ("b.txt") (if the old value
        // remained as a separate entry, only the lookup with the old spelling would stay "a.txt").
        assert_eq!(
            manager
                .remembered_cursor("file:///C:/Work/Foo")
                .map(|p| p.name),
            Some("b.txt".to_string())
        );
        assert_eq!(
            manager
                .remembered_cursor("file:///C:/WORK/FOO")
                .map(|p| p.name),
            Some("b.txt".to_string())
        );
        assert_eq!(
            manager
                .cursor_positions_for(&["file:///C:/work/foo".to_string()])
                .get("file:///C:/work/foo")
                .map(|p| p.name.clone()),
            Some("b.txt".to_string())
        );
    }

    /// Recording the same key again moves it to the head (the newest) (#1405). Without this, even a
    /// frequently visited folder would stay at an old position and could be dropped unfairly when
    /// the upper bound is exceeded.
    #[test]
    fn recording_again_moves_to_front() {
        let manager = HistoryManager::new();
        manager.record_cursor(
            "nf://local/C:/a".to_string(),
            SavedCursorPosition {
                name: "old.txt".to_string(),
                index: Some(0),
                scroll_offset: None,
            },
        );
        manager.record_cursor(
            "nf://local/C:/a".to_string(),
            SavedCursorPosition {
                name: "new.txt".to_string(),
                index: Some(1),
                scroll_offset: Some(5),
            },
        );

        let positions = manager.cursor_positions_for(&["nf://local/C:/a".to_string()]);
        assert_eq!(positions.len(), 1);
        assert_eq!(positions["nf://local/C:/a"].name, "new.txt");
    }

    /// `cursor_positions_for` returns only those of the specified keys that are in memory (#1405).
    /// Without this, the save at exit would write out even the memory of "tabs that are not open".
    #[test]
    fn cursor_positions_for_returns_only_requested_keys() {
        let manager = HistoryManager::new();
        manager.record_cursor(
            "nf://local/C:/a".to_string(),
            SavedCursorPosition {
                name: "a.txt".to_string(),
                index: Some(0),
                scroll_offset: None,
            },
        );
        manager.record_cursor(
            "nf://local/C:/b".to_string(),
            SavedCursorPosition {
                name: "b.txt".to_string(),
                index: Some(1),
                scroll_offset: None,
            },
        );

        let positions = manager.cursor_positions_for(&[
            "nf://local/C:/a".to_string(),
            "nf://local/C:/not-remembered".to_string(),
        ]);

        assert_eq!(positions.len(), 1);
        assert!(positions.contains_key("nf://local/C:/a"));
        assert!(!positions.contains_key("nf://local/C:/b"));
    }

    /// `load_state` loads `config.cursor_positions` as the initial value of the LRU (#1405).
    /// Without this, immediately after startup none of the saved cursor memory is restored.
    #[test]
    fn load_state_seeds_cursor_memory() {
        let manager = HistoryManager::new();
        let mut cursor_positions = std::collections::BTreeMap::new();
        cursor_positions.insert(
            "nf://local/C:/a".to_string(),
            SavedCursorPosition {
                name: "a.txt".to_string(),
                index: Some(2),
                scroll_offset: Some(10),
            },
        );

        manager
            .load_state(&HistoryConfig {
                cursor_positions,
                ..Default::default()
            })
            .unwrap();

        assert_eq!(
            manager.remembered_cursor("nf://local/C:/a"),
            Some(SavedCursorPosition {
                name: "a.txt".to_string(),
                index: Some(2),
                scroll_offset: Some(10),
            })
        );
    }

    /// `to_config` does not write out the whole LRU, and `cursor_positions` is always empty
    /// (#1405). Without this, config.toml would keep bloating by up to 256 entries, including the
    /// memory of folders that were never even opened.
    #[test]
    fn to_config_does_not_write_the_whole_cursor_memory() {
        let manager = HistoryManager::new();
        manager.record_cursor(
            "nf://local/C:/a".to_string(),
            SavedCursorPosition {
                name: "a.txt".to_string(),
                index: Some(0),
                scroll_offset: None,
            },
        );

        let exported = manager.to_config().unwrap();
        assert!(exported.cursor_positions.is_empty());
    }

    fn cursor_pos(name: &str, index: i32) -> SavedCursorPosition {
        SavedCursorPosition {
            name: name.to_string(),
            index: Some(index),
            scroll_offset: None,
        }
    }

    /// Only the keys chosen by the mapping move to the new key, and the value and the order in the
    /// LRU do not change. If the destination already has a memory, nothing is changed (#2886).
    #[test]
    fn rekey_cursor_memory_moves_the_position_and_keeps_the_order() {
        let manager = HistoryManager::new();
        // record_cursor pushes to the head, so the reverse of the recording order is the order of
        // the LRU (c, b, a).
        manager.record_cursor("sftp://alice@nas:22/a".to_string(), cursor_pos("a.txt", 1));
        manager.record_cursor("sftp://alice@nas:22/b".to_string(), cursor_pos("b.txt", 2));
        manager.record_cursor("sftp://carol@nas:22/c".to_string(), cursor_pos("c.txt", 3));

        let moved =
            manager.rekey_cursor_memory(|k| k.ends_with("/b").then(|| k.replace("alice@", "bob@")));
        assert!(moved);

        assert_eq!(manager.remembered_cursor("sftp://alice@nas:22/b"), None);
        assert_eq!(
            manager.remembered_cursor("sftp://bob@nas:22/b"),
            Some(cursor_pos("b.txt", 2))
        );
        assert_eq!(
            manager.remembered_cursor("sftp://alice@nas:22/a"),
            Some(cursor_pos("a.txt", 1))
        );
        let order: Vec<String> = manager
            .cursor_memory
            .lock()
            .unwrap()
            .iter()
            .map(|(k, _)| k.clone())
            .collect();
        assert_eq!(
            order,
            [
                "sftp://carol@nas:22/c",
                "sftp://bob@nas:22/b",
                "sftp://alice@nas:22/a"
            ]
        );

        // When the destination already exists, it is false and nothing changes.
        manager.record_cursor("sftp://bob@nas:22/a".to_string(), cursor_pos("x.txt", 9));
        let before: Vec<(String, SavedCursorPosition)> = manager
            .cursor_memory
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect();
        assert!(!manager.rekey_cursor_memory(|k| {
            k.ends_with("alice@nas:22/a")
                .then(|| k.replace("alice@", "bob@"))
        }));
        let after: Vec<(String, SavedCursorPosition)> = manager
            .cursor_memory
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect();
        assert_eq!(before, after);
    }
}
