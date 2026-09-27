use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::domain::config::TabDecorationEntry;
use crate::domain::tag::TagColor;

/// パス 1 件分のタブ装飾（色・名前）。両方 `None` の状態は
/// [`TabDecorationManager`] 内では持たない（そのパスのエントリごと削除する）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TabDecoration {
    pub color: Option<TagColor>,
    pub label: Option<String>,
}

/// タブの色分け・カスタム名（#1437）を、パス（`VirtualPath::to_canonical_url()`）単位で
/// 保持する。`folder_views` と同じ流儀でキーはパスの完全一致とし、同じパスを開いている
/// タブ全部へ同じ色・名前を適用する。
pub struct TabDecorationManager {
    entries: Mutex<BTreeMap<String, TabDecoration>>,
}

impl Default for TabDecorationManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TabDecorationManager {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// 指定パスの装飾を返す。未登録は `None`。
    pub fn get(&self, key: &str) -> Option<TabDecoration> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    /// 指定パスのカスタム名を設定する。前後空白を trim し、空になれば `None`（クリア）。
    /// 色・名前の両方が `None` になったエントリは削除する。
    pub fn set_label(&self, key: &str, label: Option<String>) {
        let label = label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(key.to_string()).or_default();
        entry.label = label;
        if entry.color.is_none() && entry.label.is_none() {
            guard.remove(key);
        }
    }

    /// 指定パスの色を設定する。`None` はクリア。色・名前の両方が `None` になった
    /// エントリは削除する。
    pub fn set_color(&self, key: &str, color: Option<TagColor>) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(key.to_string()).or_default();
        entry.color = color;
        if entry.color.is_none() && entry.label.is_none() {
            guard.remove(key);
        }
    }

    /// 設定から状態を読み込む。既存の内容を置き換える。
    ///
    /// 未知の色文字列は `None`（無色）として扱う（[`TagColor::parse`]）。`label` は trim
    /// して空なら `None`。結果として色・名前の両方が `None` になったエントリは入れない。
    pub fn load_state(&self, entries: &[TabDecorationEntry]) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        for entry in entries {
            let color = entry.color.as_deref().and_then(TagColor::parse);
            let label = entry
                .label
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if color.is_none() && label.is_none() {
                continue;
            }
            guard.insert(entry.path.clone(), TabDecoration { color, label });
        }
    }

    /// 現在の状態を `Vec<TabDecorationEntry>` として返す（設定保存用）。キー順。
    pub fn to_config(&self) -> Vec<TabDecorationEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(path, decoration)| TabDecorationEntry {
                path: path.clone(),
                color: decoration.color.map(|c| c.as_str().to_string()),
                label: decoration.label.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_unregistered_path_is_none() {
        let manager = TabDecorationManager::new();
        assert_eq!(manager.get("file:///C:/a"), None);
    }

    #[test]
    fn set_color_then_get() {
        let manager = TabDecorationManager::new();
        manager.set_color("file:///C:/a", Some(TagColor::Red));
        assert_eq!(
            manager.get("file:///C:/a"),
            Some(TabDecoration {
                color: Some(TagColor::Red),
                label: None,
            })
        );
    }

    #[test]
    fn set_label_then_get() {
        let manager = TabDecorationManager::new();
        manager.set_label("file:///C:/a", Some("仕事".to_string()));
        assert_eq!(
            manager.get("file:///C:/a"),
            Some(TabDecoration {
                color: None,
                label: Some("仕事".to_string()),
            })
        );
    }

    #[test]
    fn clearing_both_fields_removes_entry() {
        let manager = TabDecorationManager::new();
        manager.set_color("file:///C:/a", Some(TagColor::Red));
        manager.set_label("file:///C:/a", Some("仕事".to_string()));
        manager.set_color("file:///C:/a", None);
        manager.set_label("file:///C:/a", None);
        assert_eq!(manager.get("file:///C:/a"), None);
        assert!(manager.to_config().is_empty());
    }

    #[test]
    fn blank_label_is_none() {
        let manager = TabDecorationManager::new();
        manager.set_color("file:///C:/a", Some(TagColor::Blue));
        manager.set_label("file:///C:/a", Some("   ".to_string()));
        let decoration = manager.get("file:///C:/a").expect("entry should remain");
        assert_eq!(decoration.label, None);
    }

    #[test]
    fn load_state_ignores_unknown_color() {
        let manager = TabDecorationManager::new();
        manager.load_state(&[
            TabDecorationEntry {
                path: "file:///C:/unknown-only".to_string(),
                color: Some("mauve".to_string()),
                label: None,
            },
            TabDecorationEntry {
                path: "file:///C:/unknown-with-label".to_string(),
                color: Some("mauve".to_string()),
                label: Some("仕事".to_string()),
            },
        ]);

        // 色だけで、しかも未知色なら装飾として無意味なので入らない。
        assert_eq!(manager.get("file:///C:/unknown-only"), None);
        // label は生きているのでエントリごと消えてはいけない。
        assert_eq!(
            manager.get("file:///C:/unknown-with-label"),
            Some(TabDecoration {
                color: None,
                label: Some("仕事".to_string()),
            })
        );
    }

    #[test]
    fn to_config_roundtrips_through_load_state() {
        let manager = TabDecorationManager::new();
        manager.set_color("file:///C:/b", Some(TagColor::Green));
        manager.set_label("file:///C:/a", Some("あ".to_string()));
        manager.set_color("file:///C:/a", Some(TagColor::Red));

        let config = manager.to_config();
        assert_eq!(config.len(), 2);
        // BTreeMap のキー順。
        assert_eq!(config[0].path, "file:///C:/a");
        assert_eq!(config[1].path, "file:///C:/b");

        let reloaded = TabDecorationManager::new();
        reloaded.load_state(&config);
        assert_eq!(reloaded.to_config(), config);
    }
}
