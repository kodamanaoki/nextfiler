use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::domain::config::TabDecorationEntry;
use crate::domain::tag::TagColor;
use crate::domain::virtual_path::location_match_key;

/// パス 1 件分のタブ装飾（色・名前）。両方 `None` の状態は
/// [`TabDecorationManager`] 内では持たない（そのパスのエントリごと削除する）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TabDecoration {
    pub color: Option<TagColor>,
    pub label: Option<String>,
}

/// 保持している 1 件。表示に使う [`TabDecoration`] に加え、**読めなかった色の原文**を持つ。
///
/// 未知の色（打ち間違い・新しいビルドで足された色）を `None` へ落としたまま保存すると、
/// 色を 1 つ変えただけで `config.toml` の原本からその行が消える（「既定へ落ちた設定は保存で
/// 原本を消す」, #1289 / #1446 と同じ型）。表示は無色のまま、書き戻しでは原文を返す。
/// 利用者がそのパスの色を選び直したときだけ捨てる。
#[derive(Debug, Clone, Default)]
struct Stored {
    /// 最後に書いた綴り（保存・書き戻し用）。マップのキーは照合用の
    /// [`location_match_key`] であり、綴りを保たないためこちらへ持つ。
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

/// タブの色分け・カスタム名（#1437）を、パス（`VirtualPath::to_canonical_url()`）単位で
/// 保持する。マップのキーは照合用の [`location_match_key`]（#2302）で、大小違いの綴りでも
/// 同じ場所として引ける。表示・保存に使う元の綴りは [`Stored::path`] に持ち、最後に
/// `set_label` / `set_color` された綴りへ更新する。同じ場所を開いているタブ全部へ同じ
/// 色・名前を適用する。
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

    /// 指定パスの装飾を返す。未登録は `None`。大小違いの綴り（`location_match_key`,
    /// #2302）でも同じ場所として引ける。
    pub fn get(&self, key: &str) -> Option<TabDecoration> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&location_match_key(key))
            .map(|stored| stored.decoration.clone())
    }

    /// 指定パスのカスタム名を設定する。前後空白を trim し、空になれば `None`（クリア）。
    /// 色・名前の両方が `None` になったエントリは削除する。既存エントリが大小違いの
    /// 別綴りで登録されていても同じ場所として引き当て、綴りは今回の `key` へ更新する。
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

    /// 指定パスの色を設定する。`None` はクリア。色・名前の両方が `None` になった
    /// エントリは削除する。既存エントリが大小違いの別綴りで登録されていても同じ場所と
    /// して引き当て、綴りは今回の `key` へ更新する。
    pub fn set_color(&self, key: &str, color: Option<TagColor>) {
        let match_key = location_match_key(key);
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(match_key.clone()).or_default();
        entry.path = key.to_string();
        entry.decoration.color = color;
        // 利用者が選び直した以上、読めなかった原文はもう守る対象ではない。
        entry.unknown_color = None;
        if entry.is_empty() {
            guard.remove(&match_key);
        }
    }

    /// 設定から状態を読み込む。既存の内容を置き換える。
    ///
    /// 色文字列は大文字小文字を区別せずに読む（手書きの `"Blue"` を救う）。それでも読めない
    /// 色は表示では無色として扱い、原文は [`Stored`] に残して [`to_config`](Self::to_config)
    /// で書き戻す。`label` は trim して空なら `None`。色も原文も名前も無いエントリは入れない。
    /// キーは `location_match_key`（#2302）。大小違いの複数エントリが同じ場所を指していれば
    /// 後の entry で置き換わり（後勝ち）、1 件にまとまる。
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

    /// 接続のユーザーを変えて接続し直したとき、その接続の場所の装飾を新しいユーザーの URL へ
    /// 引き継ぐ（#2886）。`f` に各エントリの元の綴り（[`Stored::path`]）を渡し、`Some(new_key)`
    /// を返したものを `new_key` へ移す（`None` は触らない）。色・名前・読めなかった色の原文は
    /// そのまま運ぶ。
    ///
    /// 移し先に同じ場所（`location_match_key` で照合）の別エントリが既にあるときは、移し先を
    /// 上書きせず元のエントリも残す（どちらの値も失わない）。1 件でも移したら `true`。
    pub fn rekey(&self, mut f: impl FnMut(&str) -> Option<String>) -> bool {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // 走査中にマップを変えないよう、移動候補を先に集める。
        let candidates: Vec<(String, String)> = guard
            .iter()
            .filter_map(|(map_key, stored)| {
                f(&stored.path).map(|new_key| (map_key.clone(), new_key))
            })
            .collect();
        let mut moved = false;
        for (old_map_key, new_key) in candidates {
            let new_map_key = location_match_key(&new_key);
            // 自分自身への移動（綴りだけの変更）は衝突ではない。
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

    /// 現在の状態を `Vec<TabDecorationEntry>` として返す（設定保存用）。`path`（元の綴り）
    /// 順に並べる。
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

        // 表示では無色（色だけの行は装飾が無いのと同じに見える）。
        assert_eq!(
            manager.get("file:///C:/unknown-only"),
            Some(TabDecoration::default())
        );
        // label は生きているのでエントリごと消えてはいけない。
        assert_eq!(
            manager.get("file:///C:/unknown-with-label"),
            Some(TabDecoration {
                color: None,
                label: Some("仕事".to_string()),
            })
        );
    }

    /// 読めなかった色は保存で原本から消えない（#1437 セルフレビュー medium）。別のパスの色を
    /// 変えて書き戻しても、未知色の行は原文のまま残る。選び直したときだけ置き換わる。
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
            .expect("未知色の行が保存で消えた");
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
            "選び直して「なし」にしたら原文ごと消える"
        );
    }

    /// 手書きの大文字表記（`"Blue"`）も色として読む。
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
        // path 順。
        assert_eq!(config[0].path, "file:///C:/a");
        assert_eq!(config[1].path, "file:///C:/b");

        let reloaded = TabDecorationManager::new();
        reloaded.load_state(&config);
        assert_eq!(reloaded.to_config(), config);
    }

    /// 大小違いの綴りでも同じ場所として引ける（#2302）。区別する FS（例: `gdrive://`）は
    /// 別のまま。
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

    /// 大小違いの旧綴りで登録した後、今の綴りで設定すると 1 件にまとまり、綴りは
    /// 最後に書いたものへ更新される（#2302）。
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

    /// 大小違いの複数エントリを読み込んだら、`location_match_key` で 1 件にまとまる
    /// （後勝ち, #2302）。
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

    /// 旧キーの装飾が新キーへ移り、旧キーでは引けなくなる（読めなかった色の原文も運ぶ）。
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

    /// 移し先に装飾が既にあれば上書きせず、元も残す。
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
