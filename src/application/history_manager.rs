use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use crate::domain::config::HistoryConfig;
use crate::domain::error::AppError;

const MAX_HISTORY: usize = 10;

pub struct HistoryManager {
    input_history: Mutex<VecDeque<String>>, // Past entries for input (e.g. dialogs)
    navigation_history: Mutex<(Vec<String>, usize)>, // Navigation stack for main window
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
        }
    }

    fn lock_input(&self) -> Result<MutexGuard<'_, VecDeque<String>>, AppError> {
        self.input_history
            .lock()
            .map_err(|_| AppError::InternalError(crate::fl!("error-mutex-poison-history")))
    }

    fn lock_nav(&self) -> Result<MutexGuard<'_, (Vec<String>, usize)>, AppError> {
        self.navigation_history
            .lock()
            .map_err(|_| AppError::InternalError(crate::fl!("error-mutex-poison-nav-history")))
    }

    pub fn add_history(&self, path: String) -> Result<(), AppError> {
        let mut hist = self.lock_input()?;
        // Remove if exists to move to top
        if let Some(pos) = hist.iter().position(|x| *x == path) {
            hist.remove(pos);
        }
        hist.push_front(path);
        if hist.len() > MAX_HISTORY {
            hist.pop_back();
        }
        Ok(())
    }

    pub fn get_history(&self) -> Result<Vec<String>, AppError> {
        let hist = self.lock_input()?;
        Ok(hist.iter().cloned().collect())
    }

    pub fn save_navigation_history(
        &self,
        history: Vec<String>,
        current_index: usize,
    ) -> Result<(), AppError> {
        let mut nav_hist = self.lock_nav()?;
        *nav_hist = (history, current_index);
        Ok(())
    }

    pub fn get_navigation_history(&self) -> Result<(Vec<String>, usize), AppError> {
        let nav_hist = self.lock_nav()?;
        Ok(nav_hist.clone())
    }

    // For dialog navigation
    // We might need an iterator-like state, but usually the UI handles the index.
    // The manager just provides the data.

    pub fn load_state(&self, config: &HistoryConfig) -> Result<(), AppError> {
        {
            let mut hist = self.lock_input()?;
            hist.clear();
            for item in &config.input_history {
                hist.push_back(item.clone());
            }
        } // release lock

        {
            let mut nav_hist = self.lock_nav()?;
            *nav_hist = (config.history.clone(), config.current_index);
        }
        Ok(())
    }

    pub fn to_config(&self) -> Result<HistoryConfig, AppError> {
        let input_hist = self.lock_input()?;
        let nav_hist = self.lock_nav()?;

        Ok(HistoryConfig {
            history: nav_hist.0.clone(),
            current_index: nav_hist.1,
            input_history: input_hist.iter().cloned().collect(),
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
        // 初期状態では履歴が空であることを確認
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
        // load_state を2回呼んだとき、2回目の内容で完全に置き換わる（追記にならない）
        let manager = HistoryManager::new();

        let first = HistoryConfig {
            input_history: vec!["old/1".to_string(), "old/2".to_string()],
            history: vec!["nav/old".to_string()],
            current_index: 0,
        };
        manager.load_state(&first).unwrap();

        let second = HistoryConfig {
            input_history: vec!["new/1".to_string()],
            history: vec!["nav/new".to_string()],
            current_index: 0,
        };
        manager.load_state(&second).unwrap();

        let history = manager.get_history().unwrap();
        assert_eq!(history.len(), 1, "2回目のload_stateで1件になるはず");
        assert_eq!(history[0], "new/1");
    }

    #[test]
    fn test_load_state_preserves_input_history_order() {
        // load_state 後に get_history でエントリの順序が保持される
        let manager = HistoryManager::new();
        let config = HistoryConfig {
            input_history: vec![
                "z/path".to_string(),
                "a/path".to_string(),
                "m/path".to_string(),
            ],
            history: vec![],
            current_index: 0,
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
        // save_navigation_history で保存したインデックスが to_config で正しく取得できる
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
}
