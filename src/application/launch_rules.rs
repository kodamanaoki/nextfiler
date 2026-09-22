//! 「どのファイル名をどの前置きで開くか」の表（#1384 / #1358 / #1919）。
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
//!
//! # 1 行が持つ開き先は 1 件とは限らない（#1919）
//!
//! [`resolve`](LaunchRules::resolve) が返すのは**並び**で、2 件以上なら呼び出し側が実行時に
//! 選択メニューを出す。「最初に一致した行が勝つ」という評価順は #1358 のまま変えていない
//! ——理由は [`resolve`](LaunchRules::resolve) の doc に書いた。

use crate::domain::config::LaunchRuleConfig;
use crate::domain::name_matcher::NameMatcher;

/// 解決済みの振り分け表（#1384 / #1358）。
///
/// パターンは構築時に 1 度だけコンパイルする。振り分けは打鍵のたびに 1 回しか引かないので
/// 速度のためではなく、**読めないパターンの扱いを 1 か所に閉じる**ため——
/// [`NameMatcher::parse`] が `None` を返す行（空白のみ）はここで落ちきり、照合の側には
/// 「使える行」だけが残る。
pub struct LaunchRules {
    /// (照合器, 前置きの並び)。config の登録順のまま＝評価順。
    ///
    /// 1 行が持つ前置きは**1 件とは限らない**（#1919）。並びは空にならない
    /// （[`from_rules`](LaunchRules::from_rules) が 0 件の行を落とす）ので、
    /// 「一致した行がある」なら必ず開き先が 1 件以上ある。
    rules: Vec<(NameMatcher, Vec<String>)>,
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
                // 前置きが 1 件も無い行は表に載せない。載せると「一致はしたが開き先が無い」
                // という、呼び出し側がどう扱うか決めようのない状態が表の中に残る。
                let commands: Vec<String> =
                    rule.commands().into_iter().map(str::to_string).collect();
                (!commands.is_empty()).then_some((matcher, commands))
            })
            .collect();
        Self { rules }
    }

    /// 使える行が 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// `file_name` に**最初に一致した行**の前置きの並び。どれにも一致しなければ `None`。
    ///
    /// 返る並びは**空にならない**。2 件以上なら呼び出し側が実行時に選択メニューを出す
    /// （#1919）。
    ///
    /// # 「最初に一致した行」のままにしてある理由（#1919）
    ///
    /// 「同じ名前に複数の開くアプリ」は**1 行が複数の前置きを持つ**形で表し、**一致した行を
    /// 全部集める形にはしない**。パターンはワイルドカードを含まなければ**部分一致**なので
    /// （モジュール doc 参照）、`log` の行と `*.txt` の行のように**互いに無関係な 2 行が同じ
    /// 名前に当たる**ことが普通に起きる——集める形にすると、`catalog.txt` を開くたびに
    /// 書いた覚えのない 2 択が出る。行の中に並べる形なら、選ばせたい組み合わせを書いた
    /// ときだけメニューが出る。
    ///
    /// 引数は**表示名**（`FileItem::name`）で、大文字小文字は無視する。フルパスを渡しては
    /// いけない——`*.txt` のようなマスクは全体一致なので、`C:\dir\a.txt` を渡すと当たらない。
    pub fn resolve(&self, file_name: &str) -> Option<&[String]> {
        let name_lower = file_name.to_lowercase();
        self.rules
            .iter()
            .find(|(matcher, _)| matcher.matches(file_name, &name_lower))
            .map(|(_, commands)| commands.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (パターン, 前置き) の並びから表を組む。前置きは 1 件。
    fn rules(entries: &[(&str, &str)]) -> LaunchRules {
        let configs: Vec<LaunchRuleConfig> = entries
            .iter()
            .map(|(patterns, command)| LaunchRuleConfig {
                patterns: Some((*patterns).to_string()),
                command: Some((*command).to_string()),
                commands: None,
            })
            .collect();
        LaunchRules::from_rules(configs.iter())
    }

    /// 解決結果を `&str` の並びで見る。`Option<&[String]>` のまま比較すると、期待値の
    /// `String` 化がテストの本題を覆い隠す。
    fn resolved<'a>(table: &'a LaunchRules, file_name: &str) -> Option<Vec<&'a str>> {
        table
            .resolve(file_name)
            .map(|commands| commands.iter().map(String::as_str).collect())
    }

    /// 空の表はどの名前にも当たらない。
    #[test]
    fn an_empty_table_matches_nothing() {
        let table = rules(&[]);

        assert!(table.is_empty());
        assert_eq!(resolved(&table, "a.txt"), None);
    }

    /// 先頭から最初に一致した行で決まる。後ろの行が同じ名前に当たっても勝たない。
    #[test]
    fn the_first_matching_rule_wins() {
        let table = rules(&[("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")]);

        assert_eq!(resolved(&table, "app.log"), Some(vec!["tail.exe"]));
        // 1 行目に当たらない名前は 2 行目で拾われる。
        assert_eq!(resolved(&table, "readme.txt"), Some(vec!["editor.exe"]));
    }

    /// `;` 区切りは OR。大文字小文字は無視する（パターン側・名前側のどちらも）。
    #[test]
    fn semicolon_separated_masks_match_case_insensitively() {
        let table = rules(&[("*.BIN;*.dat", "hex.exe")]);

        assert_eq!(resolved(&table, "dump.bin"), Some(vec!["hex.exe"]));
        assert_eq!(resolved(&table, "DUMP.DAT"), Some(vec!["hex.exe"]));
        assert_eq!(resolved(&table, "dump.txt"), None);
    }

    /// マスクは**名前全体**に当てる。複合拡張子もそのまま書ける。
    #[test]
    fn masks_are_anchored_to_the_whole_name() {
        let table = rules(&[("*.tar.gz", "arc.exe")]);

        assert_eq!(resolved(&table, "backup.tar.gz"), Some(vec!["arc.exe"]));
        assert_eq!(resolved(&table, "backup.gz"), None);
    }

    /// ワイルドカードを含まない登録は**部分一致**（即時フィルターと同じ規則）。
    ///
    /// 拡張子だけに効かせたいなら `*.log` と書く必要がある、という規約をここで固定する。
    #[test]
    fn a_pattern_without_wildcards_matches_as_a_substring() {
        let table = rules(&[("log", "tail.exe")]);

        assert_eq!(resolved(&table, "app.log"), Some(vec!["tail.exe"]));
        assert_eq!(
            resolved(&table, "catalog.txt"),
            Some(vec!["tail.exe"]),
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

        assert_eq!(resolved(&table, "app.log"), None);
        assert_eq!(resolved(&table, "readme.txt"), None);
        // 書いたとおりの並びを含む名前になら当たる。
        assert_eq!(resolved(&table, "a log;txt b"), Some(vec!["tail.exe"]));

        // 同じ意図はマスクで書けば通る。
        let masked = rules(&[("*.log;*.txt", "tail.exe")]);
        assert_eq!(resolved(&masked, "app.log"), Some(vec!["tail.exe"]));
        assert_eq!(resolved(&masked, "readme.txt"), Some(vec!["tail.exe"]));
    }

    /// `m/…/` は正規表現として照合する（即時フィルターと同じ読み方、`NameMatcher::parse`
    /// 経由の入口はすべてこれを継承する）。
    #[test]
    fn a_regex_pattern_resolves_like_the_quick_filter() {
        let table = rules(&[(r"m/\.log$/", "tail.exe")]);

        assert_eq!(resolved(&table, "a.log"), Some(vec!["tail.exe"]));
        assert_eq!(resolved(&table, "a.logx"), None);
    }

    /// 照合器を作れない行（空白のみのパターン）は表から落ちる。
    ///
    /// 前置きだけ欠く行を落とすのは config 側（`viewer_rules()` / `open_rules()`）だが、
    /// ここでも開き先を 1 件も持たない行は残さない——表に載る行は必ず起動先を持つ。
    #[test]
    fn rules_without_a_usable_pattern_or_command_are_dropped() {
        let configs = [
            LaunchRuleConfig {
                patterns: Some("  ".to_string()),
                command: Some("blank-pattern.exe".to_string()),
                commands: None,
            },
            LaunchRuleConfig {
                patterns: Some("*.log".to_string()),
                command: Some("   ".to_string()),
                commands: None,
            },
            LaunchRuleConfig {
                patterns: None,
                command: None,
                commands: None,
            },
            LaunchRuleConfig {
                patterns: Some("*.log".to_string()),
                command: Some("tail.exe".to_string()),
                commands: None,
            },
        ];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "app.log"),
            Some(vec!["tail.exe"]),
            "前置きが空白のみの行は飛ばして、その後ろの完全な行が当たる"
        );
        assert_eq!(resolved(&table, "other.txt"), None);
    }

    /// パターンと前置きの前後の空白は落とす（間の空白は引数の区切りなので残す）。
    #[test]
    fn surrounding_blanks_are_trimmed_but_inner_ones_are_kept() {
        let table = rules(&[("  *.log  ", "  v.exe -a -b  ")]);

        assert_eq!(resolved(&table, "app.log"), Some(vec!["v.exe -a -b"]));
    }

    /// 1 行に複数の前置きを書くと、**書いた順のまま**並びで返る（#1919）。
    ///
    /// `command` が常に先頭で、`commands` がその後ろへ続く。並びはそのままメニューの並びに
    /// なるので、ここが入れ替わると利用者が「1 つ目」と思って書いたものが 2 番目に出る。
    #[test]
    fn a_rule_can_carry_several_commands_in_written_order() {
        let configs = [LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("marktext.exe".to_string()),
            commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
        }];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "readme.md"),
            Some(vec!["marktext.exe", "code.exe", "notepad.exe"])
        );
    }

    /// **複数の前置きを持つ行でも「最初に一致した行が勝つ」は変わらない**（#1919）。
    ///
    /// 一致した行を全部集める形にはしていないので、後ろの行の前置きは並びに混ざらない
    /// ——混ざると、ワイルドカードなしの部分一致（`log`）で偶然当たった無関係な行が
    /// メニューに現れる。
    #[test]
    fn commands_of_later_matching_rules_are_not_collected() {
        let configs = [
            LaunchRuleConfig {
                patterns: Some("log".to_string()),
                command: Some("tail.exe".to_string()),
                commands: Some(vec!["hex.exe".to_string()]),
            },
            LaunchRuleConfig {
                patterns: Some("*.txt".to_string()),
                command: Some("editor.exe".to_string()),
                commands: None,
            },
        ];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "catalog.txt"),
            Some(vec!["tail.exe", "hex.exe"]),
            "両方の行に当たる名前でも、勝つのは先頭の行だけ"
        );
    }

    /// `command` を空にして `commands` にだけ書いた行も表に載る（#1919）。
    ///
    /// 落とすと「保存できたのに効かない」になる。空白のみの要素は落ちる。
    #[test]
    fn a_rule_with_only_extra_commands_is_still_usable() {
        let configs = [LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("  ".to_string()),
            commands: Some(vec![
                "  code.exe  ".to_string(),
                "   ".to_string(),
                "notepad.exe".to_string(),
            ]),
        }];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "readme.md"),
            Some(vec!["code.exe", "notepad.exe"])
        );
    }

    /// 使える前置きが 1 件も無い行は、パターンが読めても表から落ちる（#1919）。
    #[test]
    fn a_rule_whose_commands_are_all_blank_is_dropped() {
        let configs = [LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: None,
            commands: Some(vec!["   ".to_string(), String::new()]),
        }];
        let table = LaunchRules::from_rules(configs.iter());

        assert!(table.is_empty());
        assert_eq!(resolved(&table, "readme.md"), None);
    }
}
