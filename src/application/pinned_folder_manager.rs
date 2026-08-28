//! 左ペイン「ピン留め」セクション（#657）のピン一覧を保持する管理。
//!
//! 登録フォルダー（[`RegisteredFolderManager`](super::registered_folder_manager)）とは
//! 独立した別機能で、Explorer のクイックアクセスとも非連動。ピンは `VirtualPath` の正規 URL
//! 文字列で保持するため、ローカルパスもクラウドパス（`gdrive://` 等）も同列に扱える。
//! 挿入順（＝ツリー/ListView の表示順）を保つ。
//!
//! ピンはラベルを持たない（表示名はパスから解決する）ため、保持・保存とも単純な
//! `Vec<String>`（正規 URL の配列）。config.toml でも `pinned_folders = ["...", "..."]` の
//! 配列 1 個にまとまる（登録フォルダーの `[[registered_folders]]` テーブル配列とは別形式）。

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

    /// ピンを末尾へ追加する。同一パスが既にあれば追加しない。追加できたら `true`。
    pub fn add(&self, path: String) -> bool {
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        if paths.iter().any(|p| p == &path) {
            return false;
        }
        paths.push(path);
        true
    }

    /// 指定パスのピンを解除する。解除できたら `true`。
    pub fn remove(&self, path: &str) -> bool {
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        let before = paths.len();
        paths.retain(|p| p != path);
        paths.len() != before
    }

    /// 指定パスがピン留め済みか。
    pub fn contains(&self, path: &str) -> bool {
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|p| p == path)
    }

    /// ピン一覧（正規 URL）を返す（挿入順）。
    pub fn get(&self) -> Vec<String> {
        self.paths.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `path` のピンを、現在の並びで `slot` 番目の要素の**手前**へ移す（`slot == len` は末尾）。
    /// 並びが実際に変わったら `true`。
    ///
    /// `RegisteredFolderManager` の `move_up` / `move_down` に倣わず挿入位置指定の 1 本にしたのは、
    /// これを駆動するのが D&D（#1899）で、ドロップが生む情報が**行と行の間**＝挿入位置そのもの
    /// だから。1 段ずつの入れ替えへ翻訳すると、離れた位置への移動が複数回の入れ替えに化けて
    /// 途中経過が config へ書かれる。
    ///
    /// **`slot` は「取り除く前」の並びで数える。** 呼び出し側（ドロップ位置）が見ているのは
    /// 移動前の並びなので、取り除いてから `insert(slot)` すると前方への移動だけ 1 つずれる。
    /// その調整はここに閉じ込めてある。
    ///
    /// 動かない `slot`（自分の位置と、その次＝取り除いて入れ直しても同じ場所）は `false` を返す。
    /// 未登録のパス・空の一覧も `false`。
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

    /// 設定から状態を読み込む。既存の内容を置き換える。
    ///
    /// config は手編集で生ネイティブパス（`C:\Users\foo`）など正規化の固定点でない
    /// 文字列も入りうる（`from_string` は生パスも受理する, #663）。ここで各文字列を
    /// `VirtualPath::from_string(s).to_canonical_url()` で正規 URL へ揃え、以後の解除
    /// （`to_canonical_url()` 一致比較）が保存文字列と確実に一致するようにする。重複も
    /// ここで排除（挿入順は保つ）。正規化結果は次回保存時に config へ書き戻される。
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

    /// 設定（`config.pinned_folders`）から初期化する。
    ///
    /// - `Some(list)` … その一覧をそのまま読み込む（空リストも尊重＝全解除状態を保つ）。
    /// - `None` … 一度も初期化されていない状態なので、既定セットを seed する。
    ///
    /// 戻り値は「seed を行ったか」。呼び出し側は seed 時に即保存して次回以降 `Some` にする。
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

    /// 現在の状態を `Vec<String>` として返す（設定保存用）。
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
        // 重複は追加しない。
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
        // 存在しないパスの解除は false。
        assert!(!m.remove("C:\\nope"));
    }

    /// `slot` は「取り除く前」の並びで数えた挿入位置（#1899）。後方へ動かすときだけ index が
    /// 1 つ詰まるので、素の `remove` → `insert(slot)` では前方への移動が 1 つずれる。
    #[test]
    fn test_reorder_moves_to_slot_in_both_directions() {
        let seed = || {
            let m = PinnedFolderManager::new();
            for p in ["a", "b", "c", "d"] {
                m.add(p.to_string());
            }
            m
        };

        // 後方へ: a を c の手前（slot=2）へ → b, a, c, d。取り除くと c は index 1 なので、
        // `slot` をそのまま insert に渡すと b, c, a, d になってしまう。
        let m = seed();
        assert!(m.reorder("a", 2));
        assert_eq!(m.get(), vec!["b", "a", "c", "d"]);

        // 前方へ: d を b の手前（slot=1）へ → a, d, b, c。こちらは調整不要。
        let m = seed();
        assert!(m.reorder("d", 1));
        assert_eq!(m.get(), vec!["a", "d", "b", "c"]);

        // 末尾へ: a を slot=len（=4）へ → b, c, d, a。
        let m = seed();
        assert!(m.reorder("a", 4));
        assert_eq!(m.get(), vec!["b", "c", "d", "a"]);

        // 先頭へ: c を slot=0 へ → c, a, b, d。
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
        // 自分の位置と、その次（取り除いて入れ直しても同じ場所）はどちらも動かない。
        // 呼び出し側はこの `false` で config 保存・ツリー更新を丸ごと省く。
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
        // 未登録のパスは何もしない。
        assert!(!m.reorder("zzz", 0));
        // 範囲外の slot は末尾へ丸める（`len` と同じ）。
        assert!(m.reorder("a", 99));
        assert_eq!(m.get(), vec!["b", "a"]);
        // 空の一覧でも落ちない。
        let empty = PinnedFolderManager::new();
        assert!(!empty.reorder("a", 0));
    }

    #[test]
    fn test_load_state_replaces() {
        let m = PinnedFolderManager::new();
        m.add("C:\\old".to_string());
        // load_state は正規 URL へ揃える（生パスは file:/// 化される, #663）。
        m.load_state(&["C:\\new1".to_string(), "C:\\new2".to_string()]);
        assert_eq!(
            m.get(),
            vec!["file:///C:/new1".to_string(), "file:///C:/new2".to_string(),]
        );
    }

    #[test]
    fn test_load_state_normalizes_raw_native_path() {
        // config 手編集で入りうる生ネイティブパスは正規 URL へ正規化される（#663）。
        let m = PinnedFolderManager::new();
        m.load_state(&["C:\\Users\\foo".to_string()]);
        assert_eq!(m.get(), vec!["file:///C:/Users/foo".to_string()]);
    }

    #[test]
    fn test_load_state_normalizes_legacy_empty_user_sftp() {
        // 空ユーザー SFTP の旧正規 URL（`sftp://@host:port/path`）も読み込み時に
        // 現行表記へ揃う。これが成り立つため、config の v1→v2 migration
        // （`infrastructure::config_migration`）は pinned_folders を対象外にしている（#1232）。
        let m = PinnedFolderManager::new();
        m.load_state(&["sftp://@example.com:22/home".to_string()]);
        assert_eq!(m.get(), vec!["sftp://example.com:22/home".to_string()]);
    }

    #[test]
    fn test_load_state_dedups_raw_and_canonical() {
        // 生パスと正規形が両方あっても正規化後に 1 件へ排除。挿入順は保つ（#663）。
        // クラウドパスも from_string→to_canonical_url で固定点へ揃う（gdrive ルートは
        // 表示名付き `gdrive://root:Google%20Drive` が正規形）。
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
        // 生パスで保存されたピンを、ツリーノード由来の正規 URL で解除できる（#663 再現→解消）。
        let m = PinnedFolderManager::new();
        m.load_state(&["C:\\Users\\foo".to_string()]);
        // ツリーノードは VirtualPath を to_canonical_url() した文字列で remove を呼ぶ。
        let node_url = VirtualPath::from_string("C:\\Users\\foo").to_canonical_url();
        assert!(m.contains(&node_url));
        assert!(m.remove(&node_url));
        assert!(m.get().is_empty());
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

        // Some(list) はそのまま読み込む（load_state 経由で正規 URL へ揃う, #663）。
        let m3 = PinnedFolderManager::new();
        let seeded3 = m3.load_state_or_seed(
            Some(&["C:\\x".to_string()]),
            vec!["C:\\Desktop".to_string()],
        );
        assert!(!seeded3);
        assert_eq!(m3.get(), vec!["file:///C:/x".to_string()]);
    }
}
