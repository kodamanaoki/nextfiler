use std::collections::VecDeque;
use std::sync::Mutex;

use crate::domain::config::HistoryConfig;
use crate::domain::error::{AppError, ErrorDetail};

const MAX_HISTORY: usize = 10;

/// 除外パターンの入力履歴（#1406）の上限。パスの入力履歴より長いのは、除外セットが
/// 用途ごとに少数を使い回す形になりやすいため（保存機能の代わりを兼ねる）。
const MAX_EXCLUDE_HISTORY: usize = 20;

pub struct HistoryManager {
    input_history: Mutex<VecDeque<String>>, // Past entries for input (e.g. dialogs)
    navigation_history: Mutex<(Vec<String>, usize)>, // Navigation stack for main window
    /// 除外してコピー / 移動（#1406）の入力履歴。パスの入力履歴とは混ぜない（↑↓ で
    /// パスを選ぶ欄に `*.tmp` が出てくると邪魔になる）。先頭が最新。
    exclude_patterns: Mutex<Vec<String>>,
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

    /// 除外パターンの履歴（#1406）へ `entry` を積む。同じ文字列（大小文字区別・完全一致）が
    /// あれば先頭へ移し、無ければ先頭に足す。上限を超えた末尾は落とす。
    pub fn add_exclude_pattern(&self, entry: &str) -> Result<(), AppError> {
        self.with_exclude_lock(|hist| {
            hist.retain(|existing| existing != entry);
            hist.insert(0, entry.to_string());
            hist.truncate(MAX_EXCLUDE_HISTORY);
        })
    }

    /// 除外パターンの履歴（#1406）。先頭が最新。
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

        Ok(())
    }

    pub fn to_config(&self) -> Result<HistoryConfig, AppError> {
        let input_history =
            self.with_input_lock(|hist| hist.iter().cloned().collect::<Vec<_>>())?;
        let (history, current_index) = self.with_nav_lock(|nav| nav.clone())?;
        let exclude_patterns = self.get_exclude_patterns()?;

        Ok(HistoryConfig {
            history,
            current_index,
            input_history,
            exclude_patterns,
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
        // address_bar_path() が末尾 \ を正規化した後に登録されるため、
        // 同一パスが末尾 \ の有無で重複しないことを確認する
        let manager = HistoryManager::new();
        manager
            .add_history("C:\\Users\\folder".to_string())
            .unwrap();
        manager
            .add_history("C:\\Users\\folder".to_string()) // 同じパスを再登録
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
            exclude_patterns: Vec::new(),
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
            exclude_patterns: Vec::new(),
        };
        manager.load_state(&first).unwrap();

        let second = HistoryConfig {
            input_history: vec!["new/1".to_string()],
            history: vec!["nav/new".to_string()],
            current_index: 0,
            exclude_patterns: Vec::new(),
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
            exclude_patterns: Vec::new(),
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

    /// 除外パターンの履歴（#1406）は `load_state` → `to_config` で往復する。
    ///
    /// 落ちる条件: `to_config` が除外履歴を持たずに空で返す——終了時の `save_config` が
    /// `[history]` を丸ごと差し替えるので、確定した履歴が毎回消える（セルフレビュー high）。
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

    /// 同じ入力は先頭へ移り、上限（20 件）を超えた末尾は落ちる。
    ///
    /// 落ちる条件: 重複が 2 行になる／上限なしで伸び続ける。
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
        assert!(!hist.contains(&"p0".to_string()), "最古は落ちる");
    }
}
