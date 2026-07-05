//! 左ペイン「ピン留め」セクション（#657）のピン一覧を保持する管理。
//!
//! 登録フォルダー（[`RegisteredFolderManager`](super::registered_folder_manager)）とは
//! 独立した別機能で、Explorer のクイックアクセスとも非連動。ピンは `VirtualPath` の正規 URL
//! 文字列（[`RegisteredFolder`] を流用）で保持するため、ローカルパスもクラウドパス
//! （`gdrive://` 等）も同列に扱える。挿入順（＝ツリー/ListView の表示順）を保つ。
//!
//! 実体は `Mutex<Vec<RegisteredFolder>>` の薄いラッパー。並べ替え（move_up/down）や巡回
//! カーソルは MVP では持たない（登録フォルダーと違い順送りナビの用途がないため）。

use std::sync::Mutex;

use crate::domain::config::RegisteredFolder;

pub struct PinnedFolderManager {
    folders: Mutex<Vec<RegisteredFolder>>,
}

impl Default for PinnedFolderManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PinnedFolderManager {
    pub fn new() -> Self {
        Self {
            folders: Mutex::new(Vec::new()),
        }
    }

    /// ピンを末尾へ追加する。同一パスが既にあれば追加しない。追加できたら `true`。
    pub fn add(&self, path: String) -> bool {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        if folders.iter().any(|f| f.path == path) {
            return false;
        }
        folders.push(RegisteredFolder::new(path));
        true
    }

    /// 指定パスのピンを解除する。解除できたら `true`。
    pub fn remove(&self, path: &str) -> bool {
        let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        let before = folders.len();
        folders.retain(|f| f.path != path);
        folders.len() != before
    }

    /// 指定パスがピン留め済みか。
    pub fn contains(&self, path: &str) -> bool {
        self.folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|f| f.path == path)
    }

    /// ピン一覧を返す（挿入順）。
    pub fn get(&self) -> Vec<RegisteredFolder> {
        self.folders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 設定から状態を読み込む。既存の内容を置き換える。
    pub fn load_state(&self, folders: &[RegisteredFolder]) {
        let mut guard = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.extend_from_slice(folders);
    }

    /// 設定（`config.pinned_folders`）から初期化する。
    ///
    /// - `Some(list)` … その一覧をそのまま読み込む（空リストも尊重＝全解除状態を保つ）。
    /// - `None` … 一度も初期化されていない状態なので、既定セットを seed する。
    ///
    /// 戻り値は「seed を行ったか」。呼び出し側は seed 時に即保存して次回以降 `Some` にする。
    pub fn load_state_or_seed(
        &self,
        config: Option<&[RegisteredFolder]>,
        defaults: Vec<String>,
    ) -> bool {
        match config {
            Some(list) => {
                self.load_state(list);
                false
            }
            None => {
                let mut guard = self.folders.lock().unwrap_or_else(|e| e.into_inner());
                guard.clear();
                for path in defaults {
                    if !guard.iter().any(|f| f.path == path) {
                        guard.push(RegisteredFolder::new(path));
                    }
                }
                true
            }
        }
    }

    /// 現在の状態を `Vec<RegisteredFolder>` として返す（設定保存用）。
    pub fn to_vec(&self) -> Vec<RegisteredFolder> {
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
        // 重複は追加しない。
        assert!(!m.add("C:\\a".to_string()));
        let pins = m.get();
        assert_eq!(pins.len(), 2);
        assert_eq!(pins[0].path, "C:\\a");
        assert_eq!(pins[1].path, "gdrive://root");
    }

    #[test]
    fn test_contains_and_remove() {
        let m = PinnedFolderManager::new();
        m.add("C:\\a".to_string());
        assert!(m.contains("C:\\a"));
        assert!(m.remove("C:\\a"));
        assert!(!m.contains("C:\\a"));
        // 存在しないパスの解除は false。
        assert!(!m.remove("C:\\nope"));
    }

    #[test]
    fn test_load_state_replaces() {
        let m = PinnedFolderManager::new();
        m.add("C:\\old".to_string());
        m.load_state(&[
            RegisteredFolder::new("C:\\new1".to_string()),
            RegisteredFolder::new("C:\\new2".to_string()),
        ]);
        let pins = m.get();
        assert_eq!(pins.len(), 2);
        assert_eq!(pins[0].path, "C:\\new1");
    }

    #[test]
    fn test_seed_only_when_config_none() {
        // None のときだけ既定を seed し、seeded=true を返す。
        let m = PinnedFolderManager::new();
        let seeded = m.load_state_or_seed(
            None,
            vec!["C:\\Desktop".to_string(), "C:\\Docs".to_string()],
        );
        assert!(seeded);
        assert_eq!(m.get().len(), 2);

        // Some([]) は全解除状態として尊重し、seed しない。
        let m2 = PinnedFolderManager::new();
        let seeded2 = m2.load_state_or_seed(Some(&[]), vec!["C:\\Desktop".to_string()]);
        assert!(!seeded2);
        assert!(m2.get().is_empty());

        // Some(list) はそのまま読み込む。
        let m3 = PinnedFolderManager::new();
        let seeded3 = m3.load_state_or_seed(
            Some(&[RegisteredFolder::new("C:\\x".to_string())]),
            vec!["C:\\Desktop".to_string()],
        );
        assert!(!seeded3);
        assert_eq!(m3.get()[0].path, "C:\\x");
    }
}
