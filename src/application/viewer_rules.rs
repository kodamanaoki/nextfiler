//! `V`（閲覧）の拡張子別振り分けの解決（#1384）。
//!
//! 設定 [`ViewerConfig`](crate::domain::config::ViewerConfig) は生の値を運ぶだけで、
//! 「どのパターンをどう読むか」「どの順に評価するか」「不完全な行をどう扱うか」はこの型が
//! 単独で持つ（[`IconTuning`](crate::application::icon_tuning::IconTuning) と同じ方針）。
//! 解釈が config 側と実行側に散ると、設定パネルが書いた値と `V` が読む値の食い違いが
//! 静かに入る。
//!
//! # パターンの読み方は即時フィルターと同じ
//!
//! 照合は [`NameMatcher`] をそのまま使う——`;` 区切りの複数マスクを OR で見て、`*` / `?` を
//! 含めばファイル名**全体**に対するマスク、含まなければ部分一致になる。ここだけ独自の読み方を
//! 作ると、同じ `img[0-9]?.txt` が絞り込み（`/`）・一括マーク・振り分けで違う意味を持つ。
//!
//! **代償は明示しておく:** `log` のようにワイルドカードを含まない登録は部分一致なので
//! `catalog.txt` にも当たる。拡張子だけに効かせたいなら `*.log` と書く（docs にもこの形で
//! 載せてある）。同じ理由で **`;` が区切りとして効くのもマスクのときだけ**——`"log;txt"` は
//! `log;txt` という並びの部分一致になり、事実上どのファイルにも当たらない。即時フィルターなら
//! 0 件表示で気付けるが、振り分けは黙ってフォールバックへ落ちるので、文言と docs でそこを補う。
//!
//! # 評価順とフォールバック
//!
//! 登録順に先頭から見て**最初に一致した行**で起動する。どれにも一致しなければ
//! [`AppConfig::viewer_command`] へ落ちる。「一致した行が無く、フォールバックも未登録」は
//! [`resolve`](ViewerDispatch::resolve) が `None` を返し、呼び出し側が**未登録とは別の理由**で
//! 断る（同じ理由に畳むと、ルールを登録している利用者へ「ビューアーが未登録です」という
//! 事実と違う案内が出る）。

use crate::application::name_matcher::NameMatcher;
use crate::domain::config::AppConfig;

/// 解決済みの振り分け表（#1384）。
///
/// パターンは構築時に 1 度だけコンパイルする。`V` は打鍵のたびに 1 回しか引かないので
/// 速度のためではなく、**読めないパターンの扱いを 1 か所に閉じる**ため——
/// [`NameMatcher::parse`] が `None` を返す行（空白のみ）はここで落ちきり、照合の側には
/// 「使える行」だけが残る。
pub struct ViewerDispatch {
    /// (照合器, 前置き)。config の登録順のまま。
    rules: Vec<(NameMatcher, String)>,
    /// どれにも一致しなかったときの前置き（`[viewer] command`）。
    fallback: Option<String>,
}

impl ViewerDispatch {
    /// 設定から振り分け表を組む。
    pub fn from_config(config: &AppConfig) -> Self {
        let rules = config
            .viewer_rules()
            .into_iter()
            .filter_map(|rule| {
                // `viewer_rules()` が空欄の行を落としているので、ここで `None` になるのは
                // 事実上ないが、照合器の生成に成功した行だけを残す形は保っておく。
                let matcher = NameMatcher::parse(rule.patterns()?)?;
                Some((matcher, rule.command()?.to_string()))
            })
            .collect();
        Self {
            rules,
            fallback: config.viewer_command().map(str::to_string),
        }
    }

    /// 振り分けもフォールバックも 1 件も無いか（＝ビューアーが未登録）。
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.fallback.is_none()
    }

    /// `file_name` を開く前置き。一致する行もフォールバックも無ければ `None`。
    ///
    /// 引数は**表示名**（`FileItem::name`）で、大文字小文字は無視する。フルパスを渡しては
    /// いけない——`*.txt` のようなマスクは全体一致なので、`C:\dir\a.txt` を渡すと当たらない。
    pub fn resolve(&self, file_name: &str) -> Option<&str> {
        let name_lower = file_name.to_lowercase();
        self.rules
            .iter()
            .find(|(matcher, _)| matcher.matches(&name_lower))
            .map(|(_, command)| command.as_str())
            .or(self.fallback.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{ViewerConfig, ViewerRuleConfig};

    /// `[viewer]` セクションを組む。`rules` は (パターン, 前置き) の並び。
    fn config(command: Option<&str>, rules: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            viewer: Some(ViewerConfig {
                command: command.map(str::to_string),
                rules: (!rules.is_empty()).then(|| {
                    rules
                        .iter()
                        .map(|(patterns, command)| ViewerRuleConfig {
                            patterns: Some((*patterns).to_string()),
                            command: Some((*command).to_string()),
                        })
                        .collect()
                }),
            }),
            ..Default::default()
        }
    }

    /// `[viewer]` セクションごと無い旧 config は「振り分けなし・未登録」（#1384 以前と同じ）。
    #[test]
    fn a_config_without_the_viewer_section_dispatches_nothing() {
        let dispatch = ViewerDispatch::from_config(&AppConfig::default());

        assert!(dispatch.is_empty());
        assert_eq!(dispatch.resolve("a.txt"), None);
    }

    /// ルールが 1 件も無ければ、どのファイルでもフォールバックが出る（#855 の挙動そのまま）。
    #[test]
    fn without_rules_every_file_falls_back_to_the_single_command() {
        let dispatch = ViewerDispatch::from_config(&config(Some("v.exe"), &[]));

        assert!(!dispatch.is_empty());
        assert_eq!(dispatch.resolve("a.txt"), Some("v.exe"));
        assert_eq!(dispatch.resolve("b.bin"), Some("v.exe"));
    }

    /// 先頭から最初に一致した行で決まる。後ろの行が同じ名前に当たっても勝たない。
    #[test]
    fn the_first_matching_rule_wins() {
        let dispatch = ViewerDispatch::from_config(&config(
            Some("fallback.exe"),
            &[("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")],
        ));

        assert_eq!(dispatch.resolve("app.log"), Some("tail.exe"));
        // 1 行目に当たらない名前は 2 行目で拾われる。
        assert_eq!(dispatch.resolve("readme.txt"), Some("editor.exe"));
    }

    /// `;` 区切りは OR。大文字小文字は無視する（パターン側・名前側のどちらも）。
    #[test]
    fn semicolon_separated_masks_match_case_insensitively() {
        let dispatch = ViewerDispatch::from_config(&config(None, &[("*.BIN;*.dat", "hex.exe")]));

        assert_eq!(dispatch.resolve("dump.bin"), Some("hex.exe"));
        assert_eq!(dispatch.resolve("DUMP.DAT"), Some("hex.exe"));
        assert_eq!(dispatch.resolve("dump.txt"), None);
    }

    /// マスクは**名前全体**に当てる。複合拡張子もそのまま書ける。
    #[test]
    fn masks_are_anchored_to_the_whole_name() {
        let dispatch = ViewerDispatch::from_config(&config(None, &[("*.tar.gz", "arc.exe")]));

        assert_eq!(dispatch.resolve("backup.tar.gz"), Some("arc.exe"));
        assert_eq!(dispatch.resolve("backup.gz"), None);
    }

    /// ワイルドカードを含まない登録は**部分一致**（即時フィルターと同じ規則）。
    ///
    /// 拡張子だけに効かせたいなら `*.log` と書く必要がある、という規約をここで固定する。
    #[test]
    fn a_pattern_without_wildcards_matches_as_a_substring() {
        let dispatch = ViewerDispatch::from_config(&config(None, &[("log", "tail.exe")]));

        assert_eq!(dispatch.resolve("app.log"), Some("tail.exe"));
        assert_eq!(
            dispatch.resolve("catalog.txt"),
            Some("tail.exe"),
            "部分一致なので名前の途中に含まれても当たる（#1384 の既知の代償）"
        );
    }

    /// **`;` が区切りとして効くのはマスクのときだけ**（`NameMatcher` の規約）。
    ///
    /// これは実装の副作用ではなく規約なので、ここで固定して文書と対にしておく。`"log;txt"`
    /// は「`log` または `txt`」ではなく `log;txt` という並びの部分一致で、事実上どのファイル
    /// にも当たらない。即時フィルターなら 0 件表示で即座に気付けるが、振り分けは**黙って
    /// フォールバックへ落ちる**ので、書き方を誤ったことに画面から気付けない。
    #[test]
    fn a_semicolon_is_a_separator_only_inside_a_mask() {
        let dispatch =
            ViewerDispatch::from_config(&config(Some("fallback.exe"), &[("log;txt", "tail.exe")]));

        assert_eq!(
            dispatch.resolve("app.log"),
            Some("fallback.exe"),
            "`;` が区切りとして扱われていない（当たらずフォールバックへ落ちる）"
        );
        assert_eq!(dispatch.resolve("readme.txt"), Some("fallback.exe"));
        // 書いたとおりの並びを含む名前になら当たる。
        assert_eq!(dispatch.resolve("a log;txt b"), Some("tail.exe"));

        // 同じ意図はマスクで書けば通る。
        let masked = ViewerDispatch::from_config(&config(
            Some("fallback.exe"),
            &[("*.log;*.txt", "tail.exe")],
        ));
        assert_eq!(masked.resolve("app.log"), Some("tail.exe"));
        assert_eq!(masked.resolve("readme.txt"), Some("tail.exe"));
    }

    /// 未マッチはフォールバックへ落ちる。フォールバックが無ければ `None`。
    #[test]
    fn an_unmatched_name_falls_back_and_then_gives_up() {
        let with_fallback =
            ViewerDispatch::from_config(&config(Some("v.exe"), &[("*.log", "tail.exe")]));
        assert_eq!(with_fallback.resolve("a.png"), Some("v.exe"));

        let without_fallback = ViewerDispatch::from_config(&config(None, &[("*.log", "tail.exe")]));
        assert!(
            !without_fallback.is_empty(),
            "ルールがあるので「未登録」ではない"
        );
        assert_eq!(
            without_fallback.resolve("a.png"),
            None,
            "一致もフォールバックも無い場合は未登録とは別の理由で断らせる"
        );
    }

    /// パターンか前置きを欠く行は振り分けに効かない（`AppConfig::viewer_rules` が落とす）。
    #[test]
    fn incomplete_rules_are_dropped() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: None,
                rules: Some(vec![
                    ViewerRuleConfig {
                        patterns: Some("  ".to_string()),
                        command: Some("blank-pattern.exe".to_string()),
                    },
                    ViewerRuleConfig {
                        patterns: Some("*.log".to_string()),
                        command: Some("   ".to_string()),
                    },
                    ViewerRuleConfig {
                        patterns: None,
                        command: None,
                    },
                    ViewerRuleConfig {
                        patterns: Some("*.log".to_string()),
                        command: Some("tail.exe".to_string()),
                    },
                ]),
            }),
            ..Default::default()
        };
        let dispatch = ViewerDispatch::from_config(&config);

        assert_eq!(
            dispatch.resolve("app.log"),
            Some("tail.exe"),
            "前置きが空白のみの行は飛ばして、その後ろの完全な行が当たる"
        );
        assert_eq!(dispatch.resolve("other.txt"), None);
    }

    /// パターンと前置きの前後の空白は落とす（間の空白は引数の区切りなので残す）。
    #[test]
    fn surrounding_blanks_are_trimmed_but_inner_ones_are_kept() {
        let dispatch =
            ViewerDispatch::from_config(&config(None, &[("  *.log  ", "  v.exe -a -b  ")]));

        assert_eq!(dispatch.resolve("app.log"), Some("v.exe -a -b"));
    }
}
