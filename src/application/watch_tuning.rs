//! ディレクトリ監視（自動更新）のチューニング設定を解決する（#1375）。
//!
//! `[watch]` セクションの生の値（デバウンス時間・項目数閾値・除外パターン）を、監視を張る側が
//! そのまま使える形へ 1 度だけ解決して配る。**設定を配るのではなく解決器を配る**（#1502 と同じ形）：
//! 除外パターンの正規表現コンパイルもクランプも起動時と設定変更時にしか走らず、監視を張るたびに
//! 設定を読み直す経路が生まれない。
//!
//! 判定を使う側は presentation の `DirWatcherController::reattach_watcher` と
//! `TreeController::desired_tree_watch_paths` の 2 つだけで、入口（ナビゲーション・タブ切替・
//! ペイン増減・展開/折りたたみ）がいくつあってもガードはこの 2 か所に閉じる。入口ごとに書くと
//! 入口を足すたびに再発する（#1274）。

use crate::domain::config::AppConfig;
use crate::domain::path_patterns::PathPatterns;
use std::path::Path;
use std::time::Duration;

/// 変更検知後に追加の変更をまとめるデバウンス窓の既定値（ミリ秒）。
///
/// **現行挙動そのもの**（#536 以来の `DEBOUNCE_MS`）。設定を書かない利用者の体感を変えない
/// ための基準点で、ここを動かすと未設定の全利用者に影響する。
pub const DEFAULT_DEBOUNCE_MS: u32 = 150;

/// デバウンス窓の下限（ミリ秒）。
///
/// `0` を許すと変更 1 件ごとに通知が飛び、一括コピー中に per-item stat と差分適用が
/// イベントの数だけ走る——デバウンスを設定できるようにしたことで、まさに避けたかった
/// イベント嵐を設定から作れてしまう。合流の意味が残る最小値で下から止める。
pub const MIN_DEBOUNCE_MS: u32 = 10;

/// デバウンス窓の上限（ミリ秒）。これ以上は「自動更新が壊れている」と区別が付かないので、
/// 止めたい利用者には一時停止トグルか除外リストを使ってもらう。
pub const MAX_DEBOUNCE_MS: u32 = 10_000;

/// 監視を張るかどうかとデバウンス窓を決める解決器（#1375）。
///
/// [`AppConfig`] から [`Self::from_config`] で作り、設定変更のたびに作り直す。
#[derive(Debug, Clone)]
pub struct WatchTuning {
    debounce: Duration,
    /// 自動更新を止める項目数の閾値。`None` は無制限（既定）。
    max_items: Option<usize>,
    /// 除外パターン。照合規則（正規化・祖先への遡り）は [`PathPatterns`] が持つ
    /// （プレビューの除外 #1471 と共用）。
    excludes: PathPatterns,
}

impl Default for WatchTuning {
    /// 設定を書かない利用者の既定＝現行挙動（150ms・閾値なし・除外なし）。
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(DEFAULT_DEBOUNCE_MS as u64),
            max_items: None,
            excludes: PathPatterns::default(),
        }
    }
}

/// 等価判定は**設定由来の値だけ**で行う（コンパイル済み正規表現は入力から決まる）。
///
/// 設定変更（`on_settings_changed`）で監視を張り直すかの判定に使う。デバウンス窓は
/// 監視スレッド生成時に渡し切りなので、変わったのに張り直さないと次のナビゲーションまで
/// 古い窓のままになる。
impl PartialEq for WatchTuning {
    fn eq(&self, other: &Self) -> bool {
        self.debounce == other.debounce
            && self.max_items == other.max_items
            && self.excludes == other.excludes
    }
}

impl Eq for WatchTuning {}

impl WatchTuning {
    /// 設定から解決する。`[watch]` セクションが無ければ [`Default`]（現行挙動）。
    pub fn from_config(config: &AppConfig) -> Self {
        let Some(watch) = config.watch.as_ref() else {
            return Self::default();
        };
        let debounce = Duration::from_millis(u64::from(
            watch.debounce_ms.map_or(DEFAULT_DEBOUNCE_MS, |ms| {
                ms.clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS)
            }),
        ));
        // `0` は「閾値なし」の表明。`Option` と `0` の 2 通りで同じ意味を書けるのは、TOML から
        // 消さずに無効化したい利用者が `max_items = 0` と書くのが自然なため。
        let max_items = watch.max_items.filter(|n| *n > 0);
        let excludes = PathPatterns::new(watch.excludes.as_deref().unwrap_or_default());
        Self {
            debounce,
            max_items,
            excludes,
        }
    }

    /// 監視スレッドへ渡すデバウンス窓。
    pub fn debounce(&self) -> Duration {
        self.debounce
    }

    /// `path` が除外パターンに掛かるか。
    ///
    /// **パターンはフォルダーを指し、そのフォルダー自身と配下すべてを外す。** `path` 自身から
    /// 根まで遡って照合するので、`\\server\share` と 1 行書けば配下のどこを開いても監視は
    /// 張られない。配下だけを外したい（自身は監視する）という書き分けはできないが、
    /// 「不安定な場所を丸ごと触らない」という用途にその区別は要らない。
    ///
    /// 照合規則（UNC のサーバー単位の書き方・大文字小文字・ルートの区切り）は
    /// [`PathPatterns::matches_at_or_under`] を参照。
    pub fn is_excluded(&self, path: &Path) -> bool {
        self.excludes.matches_at_or_under(path)
    }

    /// `path` に監視を張ってよいか。
    ///
    /// `item_count` はそのフォルダーの項目数で、**分かっている場合だけ** `Some` を渡す。
    /// 一覧は表示中モデルの件数を知っているが、ツリーのノードは知らない（子として読み込んだ
    /// サブフォルダーの数はフォルダー全体の項目数ではない）。数え直すにはディレクトリ走査が
    /// 要り、それは閾値が避けようとしているコストそのものなので、**分からないときは張る**
    /// 側へ倒す。この非対称は `docs/dev/architecture/directory_watcher.md` に明記してある。
    pub fn allows(&self, path: &Path, item_count: Option<usize>) -> bool {
        if self.is_excluded(path) {
            return false;
        }
        match (self.max_items, item_count) {
            (Some(max), Some(count)) => count < max,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::WatchConfig;

    fn tuning(watch: WatchConfig) -> WatchTuning {
        WatchTuning::from_config(&AppConfig {
            watch: Some(watch),
            ..Default::default()
        })
    }

    fn excluding(patterns: &[&str]) -> WatchTuning {
        tuning(WatchConfig {
            excludes: Some(patterns.iter().map(|p| (*p).to_string()).collect()),
            ..Default::default()
        })
    }

    /// `[watch]` セクションが無い設定は現行挙動（150ms・閾値なし・除外なし）。
    #[test]
    fn missing_section_keeps_current_behavior() {
        let t = WatchTuning::from_config(&AppConfig::default());
        assert_eq!(
            t.debounce(),
            Duration::from_millis(DEFAULT_DEBOUNCE_MS as u64)
        );
        assert!(t.allows(Path::new(r"C:\any"), Some(usize::MAX)));
        assert_eq!(t, WatchTuning::default());
    }

    /// デバウンス窓は上下にクランプする。`0` を素通しすると変更 1 件ごとに通知が飛ぶ。
    #[test]
    fn debounce_is_clamped_at_both_ends() {
        let low = tuning(WatchConfig {
            debounce_ms: Some(0),
            ..Default::default()
        });
        assert_eq!(
            low.debounce(),
            Duration::from_millis(MIN_DEBOUNCE_MS as u64)
        );
        let high = tuning(WatchConfig {
            debounce_ms: Some(MAX_DEBOUNCE_MS + 1),
            ..Default::default()
        });
        assert_eq!(
            high.debounce(),
            Duration::from_millis(MAX_DEBOUNCE_MS as u64)
        );
        let mid = tuning(WatchConfig {
            debounce_ms: Some(500),
            ..Default::default()
        });
        assert_eq!(mid.debounce(), Duration::from_millis(500));
    }

    /// 閾値は「これ以上で止める」。境界の 1 件で挙動が変わることを両側から押さえる。
    #[test]
    fn item_count_threshold_stops_at_the_boundary() {
        let t = tuning(WatchConfig {
            max_items: Some(100),
            ..Default::default()
        });
        let p = Path::new(r"C:\big");
        assert!(t.allows(p, Some(99)));
        assert!(!t.allows(p, Some(100)));
        assert!(!t.allows(p, Some(101)));
    }

    /// 項目数が分からない呼び出し（ツリーのノード）では閾値を効かせない。
    #[test]
    fn unknown_item_count_is_allowed_even_with_a_threshold() {
        let t = tuning(WatchConfig {
            max_items: Some(1),
            ..Default::default()
        });
        assert!(t.allows(Path::new(r"C:\big"), None));
    }

    /// `max_items = 0` は「閾値なし」。TOML から行を消さずに無効化できる。
    #[test]
    fn zero_threshold_means_unlimited() {
        let t = tuning(WatchConfig {
            max_items: Some(0),
            ..Default::default()
        });
        assert!(t.allows(Path::new(r"C:\big"), Some(usize::MAX)));
    }

    /// 除外はパターンが指すフォルダー自身と配下すべてに効く。
    #[test]
    fn exclusion_covers_the_folder_itself_and_its_descendants() {
        let t = excluding(&[r"\\server\share"]);
        assert!(t.is_excluded(Path::new(r"\\server\share")));
        assert!(t.is_excluded(Path::new(r"\\server\share\deep\deeper")));
        assert!(!t.is_excluded(Path::new(r"\\server\other")));
    }

    /// サーバー単位で外すときのワイルドカード。祖先を遡っても `\\server` には届かないため、
    /// この書き方（パス自身への直接一致）が唯一の手段になる。
    #[test]
    fn a_whole_server_is_excluded_with_a_wildcard() {
        let t = excluding(&[r"\\server\*"]);
        assert!(t.is_excluded(Path::new(r"\\server\share\sub")));
        assert!(!t.is_excluded(Path::new(r"\\other\share\sub")));
        // 祖先を遡るだけでは届かないこと（＝このテストが守っている形）を対にして固定する。
        let bare = excluding(&[r"\\server"]);
        assert!(!bare.is_excluded(Path::new(r"\\server\share\sub")));
    }

    /// ドライブ全体を外す書き方は、末尾の `\` の有無もワイルドカードの有無も問わず効く。
    ///
    /// **ドライブルート自身も外れる**こと（`Z:\*` を「配下だけ」と読まない）を含めて固定する。
    /// ルートを表す文字列は経路によって `Z:\` だったり `Z:` だったりするため、片方だけで
    /// 照合すると、利用者から見て同じ意味の書き方の一部だけが黙って効かない。
    #[test]
    fn a_drive_root_pattern_excludes_the_whole_drive() {
        for pattern in [r"Z:\", "Z:", r"Z:\*"] {
            let t = excluding(&[pattern]);
            assert!(t.is_excluded(Path::new(r"Z:\work\a")), "パターン {pattern}");
            assert!(t.is_excluded(Path::new(r"Z:\")), "パターン {pattern}");
            assert!(
                !t.is_excluded(Path::new(r"C:\work\a")),
                "パターン {pattern}"
            );
        }
    }

    /// 末尾の区切りは照合前に落とす。
    ///
    /// `Path::parent()` はルートだけを区切り付きで返す（`\\server\share\deep` の親は
    /// `\\server\share\`）。落とさないと、利用者が自然に書く `\\server\share` がその共有の
    /// 配下に当たらず、**サーバーを外したつもりで外れていない**状態になる。
    #[test]
    fn a_trailing_separator_does_not_change_the_match() {
        let with = excluding(&[r"C:\work\"]);
        let without = excluding(&[r"C:\work"]);
        for t in [&with, &without] {
            assert!(t.is_excluded(Path::new(r"C:\work")));
            assert!(t.is_excluded(Path::new(r"C:\work\sub")));
            assert!(!t.is_excluded(Path::new(r"C:\workspace")));
        }
    }

    /// 大文字小文字は区別しない（Windows のパス）。
    #[test]
    fn exclusion_ignores_case() {
        let t = excluding(&[r"C:\Work\Temp"]);
        assert!(t.is_excluded(Path::new(r"c:\work\temp\x")));
    }

    /// 空要素・空白だけの行は読み飛ばす。落とさないと `^$` が全パスに当たりかねない。
    #[test]
    fn blank_patterns_are_dropped() {
        let t = excluding(&["", "   "]);
        assert!(!t.is_excluded(Path::new(r"C:\work")));
        assert_eq!(t, WatchTuning::default());
    }

    /// 除外は閾値より先に効く（項目数が分からなくても外れる）。
    #[test]
    fn exclusion_applies_regardless_of_item_count() {
        let t = tuning(WatchConfig {
            max_items: Some(1_000_000),
            excludes: Some(vec![r"Z:\*".to_string()]),
            ..Default::default()
        });
        assert!(!t.allows(Path::new(r"Z:\work"), None));
        assert!(!t.allows(Path::new(r"Z:\work"), Some(0)));
    }

    /// 等価判定は設定由来の値だけを見る。表記ゆれ（大文字小文字・前後空白）は同一とみなし、
    /// 意味が変わる差だけを不一致にする——設定変更で監視を張り直すかの判断がこれで決まる。
    #[test]
    fn equality_follows_the_configured_values() {
        assert_eq!(excluding(&[r"Z:\*"]), excluding(&[r"  z:\*  "]));
        assert_ne!(excluding(&[r"Z:\*"]), excluding(&[r"Y:\*"]));
        assert_ne!(
            tuning(WatchConfig {
                debounce_ms: Some(300),
                ..Default::default()
            }),
            WatchTuning::default()
        );
        assert_ne!(
            tuning(WatchConfig {
                max_items: Some(10),
                ..Default::default()
            }),
            WatchTuning::default()
        );
    }
}
