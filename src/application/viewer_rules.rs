//! `V`（閲覧）の拡張子別振り分けの解決（#1384）。
//!
//! 表そのもの（パターンの読み方・評価順・不完全な行の扱い）は
//! [`LaunchRules`] が持ち、`X` / Enter の `[[open_rules]]`（#1358）と共有する。この型が足すのは
//! **`V` に固有の 2 段構え**だけ——どれにも一致しなければ [`AppConfig::viewer_command`] へ
//! フォールバックする、という [`ViewerConfig`](crate::domain::config::ViewerConfig) の構造である。
//!
//! 「一致した行が無く、フォールバックも未登録」は [`resolve`](ViewerDispatch::resolve) が
//! `None` を返し、呼び出し側が**未登録とは別の理由**で断る（同じ理由に畳むと、ルールを
//! 登録している利用者へ「ビューアーが未登録です」という事実と違う案内が出る）。

use crate::application::launch_rules::LaunchRules;
use crate::domain::config::AppConfig;

/// `V` の振り分け表とフォールバック（#1384）。
pub struct ViewerDispatch {
    /// `[[viewer.rules]]` を登録順に読んだ表。
    rules: LaunchRules,
    /// どれにも一致しなかったときの前置き（`[viewer] command`）。
    ///
    /// **表の側と同じ「並び」の形で持つ**（#1919）。`[viewer] command` は 1 本しか書けない
    /// ので中身は必ず 1 件だが、返り値の型を揃えておけば呼び出し側が「振り分けで決まったのか
    /// フォールバックなのか」で分岐せずに済む——分岐が要ると、選択メニューを出す判断が
    /// 2 か所に増える。
    fallback: Option<Vec<String>>,
}

impl ViewerDispatch {
    /// 設定から振り分け表を組む。
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            rules: LaunchRules::from_rules(config.viewer_rules()),
            fallback: config.viewer_command().map(|c| vec![c.to_string()]),
        }
    }

    /// 振り分けもフォールバックも 1 件も無いか（＝ビューアーが未登録）。
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.fallback.is_none()
    }

    /// `file_name` を開く前置きの**並び**。一致する行もフォールバックも無ければ `None`。
    ///
    /// 2 件以上なら `V` も実行時に選択メニューを出す（#1919）。**`X` / Enter 側と同じ意味に
    /// してある**のが要点で、同じ `LaunchRuleConfig` の行が器によって違う読まれ方をすると、
    /// 共有の編集ダイアログで 2 件目を足したのに `V` では黙って 1 つ目しか使われない、という
    /// 説明の付かない差が生まれる。
    ///
    /// 引数は**表示名**（`FileItem::name`）で、大文字小文字は無視する。フルパスを渡しては
    /// いけない——`*.txt` のようなマスクは全体一致なので、`C:\dir\a.txt` を渡すと当たらない。
    pub fn resolve(&self, file_name: &str) -> Option<&[String]> {
        self.rules.resolve(file_name).or(self.fallback.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{LaunchRuleConfig, ViewerConfig};

    /// `[viewer]` セクションを組む。`rules` は (パターン, 前置き) の並び。
    fn config(command: Option<&str>, rules: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            viewer: Some(ViewerConfig {
                command: command.map(str::to_string),
                rules: (!rules.is_empty()).then(|| {
                    rules
                        .iter()
                        .map(|(patterns, command)| LaunchRuleConfig {
                            patterns: Some((*patterns).to_string()),
                            command: Some((*command).to_string()),
                            commands: None,
                        })
                        .collect()
                }),
            }),
            ..Default::default()
        }
    }

    /// 解決結果を `&str` の並びで見る（表側のテストと同じ読み方）。
    fn resolved<'a>(dispatch: &'a ViewerDispatch, file_name: &str) -> Option<Vec<&'a str>> {
        dispatch
            .resolve(file_name)
            .map(|commands| commands.iter().map(String::as_str).collect())
    }

    /// `[viewer]` セクションごと無い旧 config は「振り分けなし・未登録」（#1384 以前と同じ）。
    #[test]
    fn a_config_without_the_viewer_section_dispatches_nothing() {
        let dispatch = ViewerDispatch::from_config(&AppConfig::default());

        assert!(dispatch.is_empty());
        assert_eq!(resolved(&dispatch, "a.txt"), None);
    }

    /// ルールが 1 件も無ければ、どのファイルでもフォールバックが出る（#855 の挙動そのまま）。
    #[test]
    fn without_rules_every_file_falls_back_to_the_single_command() {
        let dispatch = ViewerDispatch::from_config(&config(Some("v.exe"), &[]));

        assert!(!dispatch.is_empty());
        assert_eq!(resolved(&dispatch, "a.txt"), Some(vec!["v.exe"]));
        assert_eq!(resolved(&dispatch, "b.bin"), Some(vec!["v.exe"]));
    }

    /// `[[viewer.rules]]` が**登録順のまま**表へ渡っている（先頭一致が勝つ）。
    ///
    /// パターンの読み方そのものは [`LaunchRules`] のテストが縛る。ここが見ているのは
    /// 「`[viewer]` の行がその表へ正しく載っているか」で、配線が逆順・重複になっても
    /// 表側のテストは緑のままになる。
    #[test]
    fn viewer_rules_reach_the_table_in_order() {
        let dispatch = ViewerDispatch::from_config(&config(
            Some("fallback.exe"),
            &[("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")],
        ));

        assert_eq!(resolved(&dispatch, "app.log"), Some(vec!["tail.exe"]));
        assert_eq!(resolved(&dispatch, "readme.txt"), Some(vec!["editor.exe"]));
    }

    /// 未マッチはフォールバックへ落ちる。フォールバックが無ければ `None`。
    #[test]
    fn an_unmatched_name_falls_back_and_then_gives_up() {
        let with_fallback =
            ViewerDispatch::from_config(&config(Some("v.exe"), &[("*.log", "tail.exe")]));
        assert_eq!(resolved(&with_fallback, "a.png"), Some(vec!["v.exe"]));

        let without_fallback = ViewerDispatch::from_config(&config(None, &[("*.log", "tail.exe")]));
        assert!(
            !without_fallback.is_empty(),
            "ルールがあるので「未登録」ではない"
        );
        assert_eq!(
            resolved(&without_fallback, "a.png"),
            None,
            "一致もフォールバックも無い場合は未登録とは別の理由で断らせる"
        );
    }

    /// **`;` が区切りとして効かない書き方は黙ってフォールバックへ落ちる**（#1384 の代償）。
    ///
    /// 表の側は「当たらない」までしか言えないので、`V` から見たときに何が起きるか
    /// ——0 件表示ではなくフォールバック起動——はここで固定する。
    #[test]
    fn a_pattern_that_cannot_match_falls_back_silently() {
        let dispatch =
            ViewerDispatch::from_config(&config(Some("fallback.exe"), &[("log;txt", "tail.exe")]));

        assert_eq!(resolved(&dispatch, "app.log"), Some(vec!["fallback.exe"]));
        assert_eq!(
            resolved(&dispatch, "readme.txt"),
            Some(vec!["fallback.exe"])
        );
    }

    /// パターンか前置きを欠く行は振り分けに効かない（`AppConfig::viewer_rules` が落とす）。
    #[test]
    fn incomplete_rules_are_dropped() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: None,
                rules: Some(vec![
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
                ]),
            }),
            ..Default::default()
        };
        let dispatch = ViewerDispatch::from_config(&config);

        assert_eq!(
            resolved(&dispatch, "app.log"),
            Some(vec!["tail.exe"]),
            "前置きが空白のみの行は飛ばして、その後ろの完全な行が当たる"
        );
        assert_eq!(resolved(&dispatch, "other.txt"), None);
    }

    /// `[[viewer.rules]]` の行に 2 件目以降を書くと、`V` にもそのまま並びで届く（#1919）。
    ///
    /// **`X` / Enter 側と同じ意味**であることをここで固定する。器が違っても行の読み方は
    /// 1 つ、という共有型の前提が崩れると、同じ編集ダイアログで足した 2 件目が片方でしか
    /// 効かない。
    #[test]
    fn a_viewer_rule_can_carry_several_commands() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("fallback.exe".to_string()),
                rules: Some(vec![LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: Some(vec!["hex.exe".to_string()]),
                }]),
            }),
            ..Default::default()
        };
        let dispatch = ViewerDispatch::from_config(&config);

        assert_eq!(
            resolved(&dispatch, "app.log"),
            Some(vec!["tail.exe", "hex.exe"])
        );
        assert_eq!(
            resolved(&dispatch, "a.png"),
            Some(vec!["fallback.exe"]),
            "フォールバックは 1 件のまま（`[viewer] command` は 1 本しか書けない）"
        );
    }
}
