//! 「どのファイル名をどの前置きで開くか」の表（#1384 / #1358）。
//!
//! `V`（閲覧）の振り分け（[`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch)）と
//! `X` / Enter の振り分け（`[[open_rules]]`）が共有する。**器（config のセクション）は分ける
//! が、行の読み方は 1 つ**——どちらに書いても同じパターンが同じ意味になる、という利用者から
//! 見た一貫性はここが単独で持つ。
//!
//! 設定側（[`LaunchRuleConfig`]）は生の値を運ぶだけで、「どのパターンをどう読むか」「どの順に
//! 評価するか」「不完全な行をどう扱うか」はこの型が持つ
//! （[`IconTuning`](crate::application::icon_tuning::IconTuning) と同じ方針）。解釈が config 側と
//! 実行側に散ると、設定パネルが書いた値と実行が読む値の食い違いが静かに入る。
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
//! 0 件表示で気付けるが、振り分けは黙って未一致へ落ちるので、文言と docs でそこを補う。

use crate::application::name_matcher::NameMatcher;
use crate::domain::config::LaunchRuleConfig;

/// 解決済みの振り分け表（#1384 / #1358）。
///
/// パターンは構築時に 1 度だけコンパイルする。振り分けは打鍵のたびに 1 回しか引かないので
/// 速度のためではなく、**読めないパターンの扱いを 1 か所に閉じる**ため——
/// [`NameMatcher::parse`] が `None` を返す行（空白のみ）はここで落ちきり、照合の側には
/// 「使える行」だけが残る。
pub struct LaunchRules {
    /// (照合器, 前置き)。config の登録順のまま＝評価順。
    rules: Vec<(NameMatcher, String)>,
}

impl LaunchRules {
    /// `AppConfig::viewer_rules()` / `AppConfig::open_rules()` が返す行から表を組む。
    ///
    /// 引数が「絞り込み済みの参照の列」なのは、**不完全な行を落とすのは config 側の役目**
    /// だから（設定ダイアログは打ちかけの行もそのまま保存する）。ここは受け取った行のうち
    /// 照合器を作れたものだけを残す。
    pub fn from_rules<'a>(rules: impl IntoIterator<Item = &'a LaunchRuleConfig>) -> Self {
        let rules = rules
            .into_iter()
            .filter_map(|rule| {
                let matcher = NameMatcher::parse(rule.patterns()?)?;
                Some((matcher, rule.command()?.to_string()))
            })
            .collect();
        Self { rules }
    }

    /// 使える行が 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// `file_name` に**最初に一致した行**の前置き。どれにも一致しなければ `None`。
    ///
    /// 引数は**表示名**（`FileItem::name`）で、大文字小文字は無視する。フルパスを渡しては
    /// いけない——`*.txt` のようなマスクは全体一致なので、`C:\dir\a.txt` を渡すと当たらない。
    pub fn resolve(&self, file_name: &str) -> Option<&str> {
        let name_lower = file_name.to_lowercase();
        self.rules
            .iter()
            .find(|(matcher, _)| matcher.matches(&name_lower))
            .map(|(_, command)| command.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (パターン, 前置き) の並びから表を組む。
    fn rules(entries: &[(&str, &str)]) -> LaunchRules {
        let configs: Vec<LaunchRuleConfig> = entries
            .iter()
            .map(|(patterns, command)| LaunchRuleConfig {
                patterns: Some((*patterns).to_string()),
                command: Some((*command).to_string()),
            })
            .collect();
        LaunchRules::from_rules(configs.iter())
    }

    /// 空の表はどの名前にも当たらない。
    #[test]
    fn an_empty_table_matches_nothing() {
        let table = rules(&[]);

        assert!(table.is_empty());
        assert_eq!(table.resolve("a.txt"), None);
    }

    /// 先頭から最初に一致した行で決まる。後ろの行が同じ名前に当たっても勝たない。
    #[test]
    fn the_first_matching_rule_wins() {
        let table = rules(&[("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")]);

        assert_eq!(table.resolve("app.log"), Some("tail.exe"));
        // 1 行目に当たらない名前は 2 行目で拾われる。
        assert_eq!(table.resolve("readme.txt"), Some("editor.exe"));
    }

    /// `;` 区切りは OR。大文字小文字は無視する（パターン側・名前側のどちらも）。
    #[test]
    fn semicolon_separated_masks_match_case_insensitively() {
        let table = rules(&[("*.BIN;*.dat", "hex.exe")]);

        assert_eq!(table.resolve("dump.bin"), Some("hex.exe"));
        assert_eq!(table.resolve("DUMP.DAT"), Some("hex.exe"));
        assert_eq!(table.resolve("dump.txt"), None);
    }

    /// マスクは**名前全体**に当てる。複合拡張子もそのまま書ける。
    #[test]
    fn masks_are_anchored_to_the_whole_name() {
        let table = rules(&[("*.tar.gz", "arc.exe")]);

        assert_eq!(table.resolve("backup.tar.gz"), Some("arc.exe"));
        assert_eq!(table.resolve("backup.gz"), None);
    }

    /// ワイルドカードを含まない登録は**部分一致**（即時フィルターと同じ規則）。
    ///
    /// 拡張子だけに効かせたいなら `*.log` と書く必要がある、という規約をここで固定する。
    #[test]
    fn a_pattern_without_wildcards_matches_as_a_substring() {
        let table = rules(&[("log", "tail.exe")]);

        assert_eq!(table.resolve("app.log"), Some("tail.exe"));
        assert_eq!(
            table.resolve("catalog.txt"),
            Some("tail.exe"),
            "部分一致なので名前の途中に含まれても当たる（#1384 の既知の代償）"
        );
    }

    /// **`;` が区切りとして効くのはマスクのときだけ**（`NameMatcher` の規約）。
    ///
    /// これは実装の副作用ではなく規約なので、ここで固定して文書と対にしておく。`"log;txt"`
    /// は「`log` または `txt`」ではなく `log;txt` という並びの部分一致で、事実上どのファイル
    /// にも当たらない。即時フィルターなら 0 件表示で即座に気付けるが、振り分けは**黙って
    /// 未一致へ落ちる**ので、書き方を誤ったことに画面から気付けない。
    #[test]
    fn a_semicolon_is_a_separator_only_inside_a_mask() {
        let table = rules(&[("log;txt", "tail.exe")]);

        assert_eq!(table.resolve("app.log"), None);
        assert_eq!(table.resolve("readme.txt"), None);
        // 書いたとおりの並びを含む名前になら当たる。
        assert_eq!(table.resolve("a log;txt b"), Some("tail.exe"));

        // 同じ意図はマスクで書けば通る。
        let masked = rules(&[("*.log;*.txt", "tail.exe")]);
        assert_eq!(masked.resolve("app.log"), Some("tail.exe"));
        assert_eq!(masked.resolve("readme.txt"), Some("tail.exe"));
    }

    /// 照合器を作れない行（空白のみのパターン）は表から落ちる。
    ///
    /// 前置きだけ欠く行を落とすのは config 側（`viewer_rules()` / `open_rules()`）だが、
    /// ここでも `command()` が `None` の行は残さない——表に載る行は必ず起動先を持つ。
    #[test]
    fn rules_without_a_usable_pattern_or_command_are_dropped() {
        let configs = [
            LaunchRuleConfig {
                patterns: Some("  ".to_string()),
                command: Some("blank-pattern.exe".to_string()),
            },
            LaunchRuleConfig {
                patterns: Some("*.log".to_string()),
                command: Some("   ".to_string()),
            },
            LaunchRuleConfig {
                patterns: None,
                command: None,
            },
            LaunchRuleConfig {
                patterns: Some("*.log".to_string()),
                command: Some("tail.exe".to_string()),
            },
        ];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            table.resolve("app.log"),
            Some("tail.exe"),
            "前置きが空白のみの行は飛ばして、その後ろの完全な行が当たる"
        );
        assert_eq!(table.resolve("other.txt"), None);
    }

    /// パターンと前置きの前後の空白は落とす（間の空白は引数の区切りなので残す）。
    #[test]
    fn surrounding_blanks_are_trimmed_but_inner_ones_are_kept() {
        let table = rules(&[("  *.log  ", "  v.exe -a -b  ")]);

        assert_eq!(table.resolve("app.log"), Some("v.exe -a -b"));
    }
}
