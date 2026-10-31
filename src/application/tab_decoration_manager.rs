use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::domain::config::TabDecorationEntry;
use crate::domain::tag::TagColor;
use crate::domain::virtual_path::location_match_key;

/// Tab decoration (color and name) for one path. The state where both are `None` is
/// not held inside [`TabDecorationManager`] (the entry for that path is deleted altogether).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TabDecoration {
    pub color: Option<TagColor>,
    pub label: Option<String>,
}

/// One held entry. In addition to the [`TabDecoration`] used for display, it holds **the original
/// text of a color that could not be read**.
///
/// If an unknown color (a typo, or a color added by a newer build) were saved while left dropped to
/// `None`, changing just one color would make that line disappear from the original of
/// `config.toml` (the same pattern as "a setting that fell back to its default erases the original
/// on save", #1289 / #1446). The display stays colorless, and the write-back returns the original
/// text. It is discarded only when the user picks that path's color again.
#[derive(Debug, Clone, Default)]
struct Stored {
    /// The spelling written last (for saving and writing back). The map's key is the matching
    /// [`location_match_key`], which does not keep the spelling, so it is held here.
    path: String,
    decoration: TabDecoration,
    unknown_color: Option<String>,
}

impl Stored {
    fn is_empty(&self) -> bool {
        self.decoration.color.is_none()
            && self.unknown_color.is_none()
            && self.decoration.label.is_none()
    }
}

/// Holds the tab color coding and custom name (#1437) per path (`VirtualPath::to_canonical_url()`).
/// The map's key is the matching [`location_match_key`] (#2302), so even a spelling that differs in
/// case can be looked up as the same location. The original spelling used for display and saving is
/// held in [`Stored::path`], and is updated to the spelling given to `set_label` / `set_color`
/// last. The same color and name are applied to all tabs that have the same location open.
pub struct TabDecorationManager {
    entries: Mutex<BTreeMap<String, Stored>>,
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

    /// Returns the decoration of the given path. `None` if unregistered. Even a spelling that
    /// differs in case (`location_match_key`, #2302) can be looked up as the same location.
    pub fn get(&self, key: &str) -> Option<TabDecoration> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&location_match_key(key))
            .map(|stored| stored.decoration.clone())
    }

    /// Sets the custom name of the given path. Leading and trailing whitespace is trimmed, and if
    /// it becomes empty it is `None` (cleared). An entry whose color and name both become `None` is
    /// deleted. Even if an existing entry is registered under a different spelling that differs in
    /// case, it is matched as the same location, and the spelling is updated to this time's `key`.
    pub fn set_label(&self, key: &str, label: Option<String>) {
        let label = label
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let match_key = location_match_key(key);
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(match_key.clone()).or_default();
        entry.path = key.to_string();
        entry.decoration.label = label;
        if entry.is_empty() {
            guard.remove(&match_key);
        }
    }

    /// Sets the color of the given path. `None` clears it. An entry whose color and name both
    /// become `None` is deleted. Even if an existing entry is registered under a different spelling
    /// that differs in case, it is matched as the same location, and the spelling is updated to
    /// this time's `key`.
    pub fn set_color(&self, key: &str, color: Option<TagColor>) {
        let match_key = location_match_key(key);
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(match_key.clone()).or_default();
        entry.path = key.to_string();
        entry.decoration.color = color;
        // Since the user picked again, the original text that could not be read is no longer
        // something to protect.
        entry.unknown_color = None;
        if entry.is_empty() {
            guard.remove(&match_key);
        }
    }

    /// Loads the state from settings. Replaces the existing contents.
    ///
    /// Color strings are read without regard to case (this rescues a hand-written `"Blue"`). A
    /// color that still cannot be read is treated as colorless in display, and the original text is
    /// kept in [`Stored`] and written back by [`to_config`](Self::to_config). `label` is trimmed
    /// and is `None` if empty. An entry with no color, no original text and no name is not put in.
    /// The key is `location_match_key` (#2302). If several entries that differ in case point to the
    /// same location, the later entry replaces the earlier (last wins) and they are gathered into
    /// one.
    pub fn load_state(&self, entries: &[TabDecorationEntry]) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        for entry in entries {
            let raw = entry
                .color
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let color = raw.and_then(|s| TagColor::parse(&s.to_ascii_lowercase()));
            let unknown_color = match (raw, color) {
                (Some(raw), None) => Some(raw.to_string()),
                _ => None,
            };
            let label = entry
                .label
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let stored = Stored {
                path: entry.path.clone(),
                decoration: TabDecoration { color, label },
                unknown_color,
            };
            if stored.is_empty() {
                continue;
            }
            guard.insert(location_match_key(&entry.path), stored);
        }
    }

    /// When a connection is reconnected with a changed user, carries the decoration of that
    /// connection's location over to the new user's URL (#2886). Passes `f` the original spelling
    /// of each entry ([`Stored::path`]), and moves the ones for which it returns `Some(new_key)` to
    /// `new_key` (`None` is left alone). The color, name and original text of an unreadable color
    /// are carried over as they are.
    ///
    /// When the destination already has another entry for the same location (matched by
    /// `location_match_key`), the destination is not overwritten and the original entry is also
    /// kept (neither value is lost). `true` if even one was moved.
    pub fn rekey(&self, mut f: impl FnMut(&str) -> Option<String>) -> bool {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // Collect the move candidates first so that the map is not changed during the scan.
        let candidates: Vec<(String, String)> = guard
            .iter()
            .filter_map(|(map_key, stored)| {
                f(&stored.path).map(|new_key| (map_key.clone(), new_key))
            })
            .collect();
        let mut moved = false;
        for (old_map_key, new_key) in candidates {
            let new_map_key = location_match_key(&new_key);
            // A move onto itself (a change of spelling only) is not a collision.
            if new_map_key != old_map_key && guard.contains_key(&new_map_key) {
                continue;
            }
            let Some(mut stored) = guard.remove(&old_map_key) else {
                continue;
            };
            stored.path = new_key;
            guard.insert(new_map_key, stored);
            moved = true;
        }
        moved
    }

    /// Returns the current state as a `Vec<TabDecorationEntry>` (for saving settings). Sorted
    /// by `path` (the original spelling).
    pub fn to_config(&self) -> Vec<TabDecorationEntry> {
        let mut result: Vec<TabDecorationEntry> = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|stored| TabDecorationEntry {
                path: stored.path.clone(),
                color: stored
                    .decoration
                    .color
                    .map(|c| c.as_str().to_string())
                    .or_else(|| stored.unknown_color.clone()),
                label: stored.decoration.label.clone(),
            })
            .collect();
        result.sort_by(|a, b| a.path.cmp(&b.path));
        result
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

        // Colorless in display (a color-only line looks the same as having no decoration).
        assert_eq!(
            manager.get("file:///C:/unknown-only"),
            Some(TabDecoration::default())
        );
        // The label is alive, so the entry must not disappear altogether.
        assert_eq!(
            manager.get("file:///C:/unknown-with-label"),
            Some(TabDecoration {
                color: None,
                label: Some("仕事".to_string()),
            })
        );
    }

    /// A color that could not be read does not disappear from the original on save (#1437
    /// self-review medium). Even if the color of another path is changed and written back, the line
    /// of the unknown color stays as the original text. It is replaced only when picked again.
    #[test]
    fn unknown_color_survives_save_until_replaced() {
        let manager = TabDecorationManager::new();
        manager.load_state(&[TabDecorationEntry {
            path: "file:///C:/future".to_string(),
            color: Some("teal".to_string()),
            label: None,
        }]);
        manager.set_color("file:///C:/other", Some(TagColor::Red));

        let saved = manager.to_config();
        let future = saved
            .iter()
            .find(|e| e.path == "file:///C:/future")
            .expect("the line of the unknown color disappeared on save");
        assert_eq!(future.color.as_deref(), Some("teal"));

        manager.set_color("file:///C:/future", Some(TagColor::Blue));
        let saved = manager.to_config();
        let future = saved
            .iter()
            .find(|e| e.path == "file:///C:/future")
            .unwrap();
        assert_eq!(future.color.as_deref(), Some("blue"));

        manager.set_color("file:///C:/future", None);
        assert!(
            manager
                .to_config()
                .iter()
                .all(|e| e.path != "file:///C:/future"),
            "picking again and choosing None drops the original text too"
        );
    }

    /// A hand-written uppercase form (`"Blue"`) is also read as a color.
    #[test]
    fn color_parse_is_case_insensitive() {
        let manager = TabDecorationManager::new();
        manager.load_state(&[TabDecorationEntry {
            path: "file:///C:/a".to_string(),
            color: Some(" Blue ".to_string()),
            label: None,
        }]);
        assert_eq!(
            manager.get("file:///C:/a").and_then(|d| d.color),
            Some(TagColor::Blue)
        );
        assert_eq!(manager.to_config()[0].color.as_deref(), Some("blue"));
    }

    #[test]
    fn to_config_roundtrips_through_load_state() {
        let manager = TabDecorationManager::new();
        manager.set_color("file:///C:/b", Some(TagColor::Green));
        manager.set_label("file:///C:/a", Some("あ".to_string()));
        manager.set_color("file:///C:/a", Some(TagColor::Red));

        let config = manager.to_config();
        assert_eq!(config.len(), 2);
        // In path order.
        assert_eq!(config[0].path, "file:///C:/a");
        assert_eq!(config[1].path, "file:///C:/b");

        let reloaded = TabDecorationManager::new();
        reloaded.load_state(&config);
        assert_eq!(reloaded.to_config(), config);
    }

    /// Even a spelling that differs in case can be looked up as the same location (#2302). A
    /// distinguishing FS (e.g. `gdrive://`) stays separate.
    #[test]
    fn lookup_ignores_case() {
        let manager = TabDecorationManager::new();
        manager.set_color("file:///C:/work/Foo", Some(TagColor::Blue));
        assert_eq!(
            manager.get("file:///C:/Work/foo").and_then(|d| d.color),
            Some(TagColor::Blue)
        );

        manager.set_color("gdrive://A", Some(TagColor::Red));
        assert_eq!(manager.get("gdrive://a"), None);
    }

    /// After registering under an old spelling that differs in case, setting with the current
    /// spelling gathers into one entry, and the spelling is updated to the one written last
    /// (#2302).
    #[test]
    fn set_rekeys_to_latest_spelling() {
        let manager = TabDecorationManager::new();
        manager.set_color("file:///C:/Work/FOO", Some(TagColor::Blue));
        manager.set_label("file:///C:/work/foo", Some("仕事".to_string()));

        let config = manager.to_config();
        assert_eq!(config.len(), 1);
        assert_eq!(config[0].path, "file:///C:/work/foo");
        assert_eq!(config[0].color.as_deref(), Some("blue"));
        assert_eq!(config[0].label.as_deref(), Some("仕事"));
    }

    /// Loading several entries that differ in case gathers them into one by `location_match_key`
    /// (last wins, #2302).
    #[test]
    fn load_state_merges_case_variants() {
        let manager = TabDecorationManager::new();
        manager.load_state(&[
            TabDecorationEntry {
                path: "file:///C:/Work/FOO".to_string(),
                color: Some("red".to_string()),
                label: None,
            },
            TabDecorationEntry {
                path: "file:///C:/work/foo".to_string(),
                color: Some("blue".to_string()),
                label: Some("仕事".to_string()),
            },
        ]);

        let config = manager.to_config();
        assert_eq!(config.len(), 1);
        assert_eq!(config[0].path, "file:///C:/work/foo");
        assert_eq!(config[0].color.as_deref(), Some("blue"));
        assert_eq!(config[0].label.as_deref(), Some("仕事"));
    }

    fn alice_to_bob(key: &str) -> Option<String> {
        key.contains("alice@")
            .then(|| key.replace("alice@", "bob@"))
    }

    /// The decoration of the old key moves to the new key and can no longer be looked up by the old
    /// key (the original text of an unreadable color is also carried).
    #[test]
    fn rekey_moves_the_decoration_to_the_new_key() {
        let manager = TabDecorationManager::new();
        manager.load_state(&[
            TabDecorationEntry {
                path: "sftp://alice@nas:22/home".to_string(),
                color: Some("red".to_string()),
                label: Some("仕事".to_string()),
            },
            TabDecorationEntry {
                path: "sftp://alice@nas:22/odd".to_string(),
                color: Some("chartreuse".to_string()),
                label: None,
            },
        ]);

        assert!(manager.rekey(alice_to_bob));

        assert_eq!(manager.get("sftp://alice@nas:22/home"), None);
        assert_eq!(
            manager.get("sftp://bob@nas:22/home"),
            Some(TabDecoration {
                color: Some(TagColor::Red),
                label: Some("仕事".to_string()),
            })
        );
        let config = manager.to_config();
        assert_eq!(config.len(), 2);
        assert_eq!(config[0].path, "sftp://bob@nas:22/home");
        assert_eq!(config[1].path, "sftp://bob@nas:22/odd");
        assert_eq!(config[1].color.as_deref(), Some("chartreuse"));
    }

    /// If the destination already has a decoration, it is not overwritten and the original is also
    /// kept.
    #[test]
    fn rekey_keeps_both_when_the_new_key_already_has_a_decoration() {
        let manager = TabDecorationManager::new();
        manager.set_color("sftp://alice@nas:22/home", Some(TagColor::Red));
        manager.set_color("sftp://bob@nas:22/home", Some(TagColor::Blue));

        assert!(!manager.rekey(alice_to_bob));

        assert_eq!(
            manager.get("sftp://alice@nas:22/home").unwrap().color,
            Some(TagColor::Red)
        );
        assert_eq!(
            manager.get("sftp://bob@nas:22/home").unwrap().color,
            Some(TagColor::Blue)
        );
        assert_eq!(manager.to_config().len(), 2);
    }
}
