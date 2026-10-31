use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use crate::domain::config::{HistoryConfig, SavedCursorPosition};
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::virtual_path::location_match_key;

const MAX_HISTORY: usize = 10;

/// 除外パターンの入力履歴（#1406）の上限。パスの入力履歴より長いのは、除外セットが
/// 用途ごとに少数を使い回す形になりやすいため（保存機能の代わりを兼ねる）。
const MAX_EXCLUDE_HISTORY: usize = 20;

/// フォルダーごとの最後のカーソル位置（#1405）をメモリ上に記憶する LRU の上限件数。
const MAX_CURSOR_MEMORY: usize = 256;

pub struct HistoryManager {
    input_history: Mutex<VecDeque<String>>, // Past entries for input (e.g. dialogs)
    navigation_history: Mutex<(Vec<String>, usize)>, // Navigation stack for main window
    /// 除外してコピー / 移動（#1406）の入力履歴。パスの入力履歴とは混ぜない（↑↓ で
    /// パスを選ぶ欄に `*.tmp` が出てくると邪魔になる）。先頭が最新。
    exclude_patterns: Mutex<Vec<String>>,
    /// ドライブごとの最終訪問ディレクトリ（#1350）。キーは大文字化したドライブ文字。
    drive_dirs: Mutex<BTreeMap<char, String>>,
    /// フォルダーごとの最後のカーソル位置（#1405）を記憶する LRU。先頭が最新、キーは
    /// `VirtualPath::to_canonical_url()`。上限（[`MAX_CURSOR_MEMORY`]）を超えたら末尾を落とす。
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

    /// ドライブ `drive`（大小文字は区別しない）の最終訪問ディレクトリを記録する（#1350）。
    pub fn record_drive_dir(&self, drive: char, path: String) -> Result<(), AppError> {
        let key = drive.to_ascii_uppercase();
        self.with_drive_dirs_lock(|dirs| {
            dirs.insert(key, path);
        })
    }

    /// ドライブ `drive`（大小文字は区別しない）の最終訪問ディレクトリ（#1350）。
    pub fn drive_dir(&self, drive: char) -> Option<String> {
        let key = drive.to_ascii_uppercase();
        self.with_drive_dirs_lock(|dirs| dirs.get(&key).cloned())
            .ok()
            .flatten()
    }

    /// ドライブ `drive`（大小文字は区別しない）の記録が**まだ `expected` のときだけ**消す
    /// （#1350）。消したら `true`。
    ///
    /// 失敗した入場（`expected` へ向かった列挙）を片付ける側はこちらを使う。列挙の最中に
    /// 別のタブが同じドライブの別の場所へ移って記録を更新していることがあり、無条件に消すと
    /// その新しい有効な記録まで失う。比較と消去は同じロックの中で行う。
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

    /// フォルダー `key`（`VirtualPath::to_canonical_url()`）の最後のカーソル位置（#1405）を
    /// 記憶する。同じキーが既にあれば取り除いてから先頭へ積み直す（最新扱い）。上限
    /// （[`MAX_CURSOR_MEMORY`]）を超えたら末尾（最も古い）を落とす。大小違いの旧綴りキー
    /// （`location_match_key`、#2302）が残っていれば、それも取り除いて今回の綴りへ差し替える。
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

    /// フォルダー `key` の最後のカーソル位置（#1405）。参照のみで LRU の順序は動かさない。
    /// 大小違いの綴り（`location_match_key`、#2302）でも同じ場所として引ける。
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

    /// 接続のユーザーを変えて接続し直したとき、その接続の場所のカーソル記憶を新しいユーザーの
    /// URL へ引き継ぐ（#2886）。`f` に各エントリの元の綴りのキーを渡し、`Some(new_key)` を返した
    /// ものはキーだけ `new_key` へ差し替える（`None` は触らない）。位置の値と LRU 上の順序は
    /// そのまま。
    ///
    /// 移し先に同じ場所（`location_match_key` で照合）の別エントリが既にあるときは、移し先を
    /// 上書きせず元のエントリも残す（どちらの値も失わない）。1 件でも移したら `true`。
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

    /// `keys` のうち記憶にあるものだけを返す（#1405）。終了時に開いているタブの場所の
    /// ぶんだけ `config.toml` へ書き出すために使う（[`Self::to_config`] は空を返すので、
    /// 呼び出し側がこちらの結果を `HistoryConfig::cursor_positions` へ入れる）。照合は
    /// `location_match_key`（#2302）で行うが、返す map のキーは `keys` 側（今の綴り）を使う。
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

        // キーは大文字1文字のドライブ文字のみ有効。それ以外（不正な設定ファイルの手編集等）
        // は読み捨てる（#1350）。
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

        // 起動時の LRU 初期値として読み込む（#1405）。保存されているのは「終了時に開いていた
        // タブの場所」のぶんだけなので上限は超えないはずだが、手編集等に備えて切り詰める。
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

        // カーソル記憶（#1405）はここでは書き出さない（常に空）。LRU 全体（最大 256 件）を
        // 毎回 config へ落とすと、開いてすらいないフォルダーの記憶で config.toml が肥大化する。
        // 実際に書くのは「終了時に開いているタブの場所」のぶんだけで、呼び出し側が
        // `cursor_positions_for` の結果を `HistoryConfig::cursor_positions` へ差し込む。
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
        // load_state を2回呼んだとき、2回目の内容で完全に置き換わる（追記にならない）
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

    /// ドライブごとの最終訪問ディレクトリ（#1350）の記録と取得。
    #[test]
    fn drive_dir_records_and_returns() {
        let manager = HistoryManager::new();
        manager
            .record_drive_dir('C', "C:\\Windows".to_string())
            .unwrap();

        assert_eq!(manager.drive_dir('C'), Some("C:\\Windows".to_string()));
    }

    /// キーは大小文字を区別しない——`c` で記録しても `C` で引ける。
    #[test]
    fn drive_dir_is_case_insensitive() {
        let manager = HistoryManager::new();
        manager
            .record_drive_dir('c', "C:\\Windows".to_string())
            .unwrap();

        assert_eq!(manager.drive_dir('C'), Some("C:\\Windows".to_string()));
        assert_eq!(manager.drive_dir('c'), Some("C:\\Windows".to_string()));
    }

    /// 記録が期待した値のときだけ消す。別の値へ更新済みなら残す（PR#2287 P2——失敗した
    /// 古い入場の片付けが、別のタブが記録した新しい有効な値を消さない）。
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

    /// 未記録のドライブは `None`。
    #[test]
    fn drive_dir_unset_returns_none() {
        let manager = HistoryManager::new();
        assert_eq!(manager.drive_dir('Z'), None);
    }

    /// `to_config` → `load_state` の往復で `drive_last_dirs` が残る。
    ///
    /// 落ちる条件: `to_config` が `drive_last_dirs` を運ばず終了時の保存で記録が消える。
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

    /// 1 文字・ASCII 英字でないキー（手編集で壊れた設定）は読み捨てる。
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

    /// 上限（[`MAX_CURSOR_MEMORY`]）を超えて記録すると、最も古いものから落ちる（#1405）。
    /// これが無いと LRU が上限なく肥大化し続ける。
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

        // 最初に記録した (index 0) は上限超過で落ちているはず
        assert_eq!(manager.remembered_cursor("nf://local/C:/dir0"), None);
        // 最後に記録したものは残っている
        assert_eq!(
            manager
                .remembered_cursor(&format!("nf://local/C:/dir{}", MAX_CURSOR_MEMORY))
                .map(|p| p.name),
            Some(format!("file{}.txt", MAX_CURSOR_MEMORY))
        );
    }

    /// 大小違いの綴りでも同じ場所として引ける（`location_match_key`, #2302）。記録し直すと
    /// 旧綴りのエントリは消え、1 件だけが残る。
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

        // 旧綴りのエントリは record_cursor の retain で取り除かれているはずなので、
        // どちらの綴りで引いても更新後の値（"b.txt"）になる（古い値が別エントリとして
        // 残っていれば、旧綴りでの参照だけ "a.txt" のままになる）。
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

    /// 同じキーを再度記録すると先頭（最新）へ移る（#1405）。これが無いと、頻繁に訪れる
    /// フォルダーでも古いままの位置に留まり、上限超過で不当に落ちうる。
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

    /// `cursor_positions_for` は指定した keys のうち記憶にあるものだけを返す（#1405）。
    /// これが無いと、終了時の保存が「開いていないタブ」の記憶まで書き出してしまう。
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

    /// `load_state` は `config.cursor_positions` を LRU の初期値として読み込む（#1405）。
    /// これが無いと、起動直後は保存済みのカーソル記憶が一切復元されない。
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

    /// `to_config` は LRU 全体を書き出さず、`cursor_positions` は常に空（#1405）。
    /// これが無いと、開いてすらいないフォルダーの記憶まで含めて config.toml が
    /// 最大 256 件ぶん肥大化し続ける。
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

    /// 写像で選んだキーだけが新キーへ移り、値と LRU の順序は変わらない。移し先に既に記憶が
    /// あれば何も変えない（#2886）。
    #[test]
    fn rekey_cursor_memory_moves_the_position_and_keeps_the_order() {
        let manager = HistoryManager::new();
        // record_cursor は先頭へ積むので、記録の逆順が LRU の並び（c, b, a）。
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

        // 移し先が既にある場合は false で何も変わらない。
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
