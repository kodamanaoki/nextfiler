//! ユーザー定義外部コマンド（ランチャー）の引数テンプレート（#867）。
//!
//! 利用者が設定に登録した外部ツールを、選択中のファイルを引数にして起動する
//! （だいなファイラーの「外部コマンド」・あふw の `B` ランチャ相当）。ここが持つのは
//! **テンプレートの読み方**だけで、実際の値の差し込みとプロセス起動は
//! [`user_command_launch`](crate::infrastructure::user_command_launch) が行う。
//!
//! 分けているのは、差し込む値が Windows のパス（妥当な UTF-16 とは限らない `OsStr`）で、
//! コマンドラインを `String` を経由せず UTF-16 のまま組み立てる必要があるため（#877）。
//! テンプレートの解釈自体は文字列操作なのでここへ置き、表として検証できるようにする。
//!
//! # マクロ
//!
//! `$` で始まる綴りが差し込み位置を表す。`$$` は `$` そのもの。未知の綴り（`$Z` など）は
//! 差し込まずリテラルとして通す——外部ツールのオプションに `$` が現れることがあり、
//! そこでエラーにすると「NextFiler が知らない綴りは書けない」ことになるため。

/// マクロの綴り・意味の説明キー・多値かどうかを **1 か所** から生成する。
///
/// 一覧（[`CommandMacro::ALL`]）と綴りを別々に書くと、マクロを足したときに片方だけ更新して
/// も型検査を通ってしまう。ここに 1 行足せば、パーサー・設定ダイアログのマクロ凡例・
/// ドキュメント検査テストがすべて追随する。
macro_rules! command_macros {
    ($( $variant:ident => $spelling:literal, $desc_key:literal, $multi:literal, $doc:literal );* $(;)?) => {
        /// 引数テンプレートに書けるマクロ。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum CommandMacro {
            $( #[doc = $doc] $variant, )*
        }

        impl CommandMacro {
            /// 全マクロ（宣言順）。設定ダイアログの凡例もこの順で並べる。
            pub const ALL: &'static [CommandMacro] = &[ $( CommandMacro::$variant, )* ];

            /// テンプレートに書く綴り（`$` を含む）。
            pub const fn spelling(self) -> &'static str {
                match self { $( CommandMacro::$variant => $spelling, )* }
            }

            /// 意味の説明に使う i18n キー（`user-command-macro-*`）。
            ///
            /// domain は i18n を引かない（層の依存方向）ので、ここが持つのはキー文字列だけ。
            /// 実際の解決は表示側（設定ダイアログの凡例）が行う。
            pub const fn description_key(self) -> &'static str {
                match self { $( CommandMacro::$variant => $desc_key, )* }
            }

            /// 1 回の展開で**複数の値**へ広がるか（チェック項目の一覧）。
            ///
            /// 作業ディレクトリのように 1 つの値しか受け取れない場所では使えない。
            pub const fn is_multi_valued(self) -> bool {
                match self { $( CommandMacro::$variant => $multi, )* }
            }
        }
    };
}

command_macros! {
    FullPath  => "$F",  "user-command-macro-full-path",  false, "カーソル項目のフルパス。";
    Name      => "$N",  "user-command-macro-name",       false, "カーソル項目の名前（拡張子込み）。";
    Dir       => "$D",  "user-command-macro-dir",        false, "アクティブペインのカレントフォルダー。";
    Marked    => "$MF", "user-command-macro-marked",     true,  "チェック項目すべて（未チェックならカーソル項目）。";
    OtherPane => "$O",  "user-command-macro-other-pane", false, "逆ペインのカレントフォルダー。";
}

/// 引数テンプレートを読み解いた結果の 1 要素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// そのまま出す文字列（`$$` を `$` へ畳んだ後の形）。
    Literal(String),
    /// 値を差し込む位置。
    Macro(CommandMacro),
}

/// 引数テンプレートをトークン列へ分解する。
///
/// マクロの照合は**綴りが長いものを優先**する。現在の集合では `$MF` と `$M` のように
/// 一方が他方の接頭辞になる組み合わせは無いが、将来 `$M` を足したときに `$MF` が
/// 黙って `$M` + `F` に割れるのを防ぐ（[`ArchiveFormat::matched_extension`] と同じ理由）。
///
/// 綴りの大文字小文字は区別しない。登録は利用者が手で書くもので、`$f` と打ったときに
/// 静かにリテラルとして外部ツールへ渡るより、意図どおり差し込むほうが驚きが少ない。
///
/// [`ArchiveFormat::matched_extension`]: crate::domain::archive_format::ArchiveFormat::matched_extension
pub fn parse_template(template: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut literal = String::new();
    let mut rest = template;

    while let Some(dollar) = rest.find('$') {
        literal.push_str(&rest[..dollar]);
        let after = &rest[dollar..];

        if let Some(escaped) = after.strip_prefix("$$") {
            literal.push('$');
            rest = escaped;
            continue;
        }

        match matched_macro(after) {
            Some((command_macro, matched_len)) => {
                if !literal.is_empty() {
                    tokens.push(Token::Literal(std::mem::take(&mut literal)));
                }
                tokens.push(Token::Macro(command_macro));
                rest = &after[matched_len..];
            }
            None => {
                // 未知の綴りはリテラル。`$` 1 文字ぶんだけ進めて走査を続ける。
                literal.push('$');
                rest = &after[1..];
            }
        }
    }

    literal.push_str(rest);
    if !literal.is_empty() {
        tokens.push(Token::Literal(literal));
    }
    tokens
}

/// `text` の先頭に一致するマクロと、その綴りのバイト長。
///
/// **綴りの直後が識別子の続き（ASCII 英数字か `_`）なら一致とみなさない**（PR #1286 レビュー
/// P2）。接頭辞だけで確定すると、リテラルであるはずの `$FOO` が `$F` + `OO` に割れ、
/// `-D$FOO` が選択パスを含む別の引数へ静かに化ける（外部ツールが意図しない対象で動く）。
/// 逆に `$D$N` の連続や `$F.txt` のような区切りは、`$` も `.` も識別子の続きではないので
/// これまでどおり展開される。
fn matched_macro(text: &str) -> Option<(CommandMacro, usize)> {
    CommandMacro::ALL
        .iter()
        .copied()
        .filter_map(|command_macro| {
            let spelling = command_macro.spelling();
            let head = text.get(..spelling.len())?;
            if !head.eq_ignore_ascii_case(spelling) {
                return None;
            }
            let continues = text[spelling.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            (!continues).then_some((command_macro, spelling.len()))
        })
        .max_by_key(|(_, len)| *len)
}

/// トークン列が使っているマクロ（宣言順・重複なし）。
///
/// 起動前に「その値が今あるか」を確かめるために使う。使っていないマクロの値が無いことは
/// 妨げにならない（`$D` だけのコマンドはカーソル行が無くても実行できる）。
pub fn macros_used(tokens: &[Token]) -> Vec<CommandMacro> {
    CommandMacro::ALL
        .iter()
        .copied()
        .filter(|command_macro| {
            tokens
                .iter()
                .any(|token| matches!(token, Token::Macro(m) if m == command_macro))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(text: &str) -> Token {
        Token::Literal(text.to_string())
    }

    /// テンプレートの読み方を 1 つの表で押さえる（#867）。
    ///
    /// リテラルとマクロの境界・`$$` のエスケープ・未知の綴りの扱いは、どれか 1 つ壊れても
    /// 「外部ツールへ渡る引数が静かに変わる」形でしか現れない（起動自体は成功する）。
    #[test]
    fn templates_split_into_literals_and_macros() {
        // (説明, テンプレート, 期待するトークン列)
        let cases: Vec<(&str, &str, Vec<Token>)> = vec![
            ("空テンプレートは空", "", vec![]),
            (
                "マクロだけ",
                "$F",
                vec![Token::Macro(CommandMacro::FullPath)],
            ),
            ("リテラルだけ", "--diff", vec![literal("--diff")]),
            (
                "オプションとマクロの組み合わせ",
                "-n $F",
                vec![literal("-n "), Token::Macro(CommandMacro::FullPath)],
            ),
            (
                "マクロが連続しても分かれる",
                "$D$N",
                vec![
                    Token::Macro(CommandMacro::Dir),
                    Token::Macro(CommandMacro::Name),
                ],
            ),
            (
                "複数値マクロも 1 トークン",
                "$MF",
                vec![Token::Macro(CommandMacro::Marked)],
            ),
            ("$$ は $ 1 文字へ畳む", "$$F", vec![literal("$F")]),
            (
                "$$ の直後のマクロは生きる",
                "$$ $F",
                vec![literal("$ "), Token::Macro(CommandMacro::FullPath)],
            ),
            (
                "未知の綴りはリテラルとして通す",
                "-D$JAVA_HOME",
                vec![literal("-D$JAVA_HOME")],
            ),
            // 既知マクロの綴りで**始まる**未知語（PR #1286 レビュー P2）。接頭辞だけで
            // 確定すると `$F` + `OO` に割れ、`-D$FOO` が選択パス入りの別の引数に化ける。
            (
                "既知マクロで始まる未知語も丸ごとリテラル",
                "$FOO",
                vec![literal("$FOO")],
            ),
            ("$FILE も同じ", "-D$FILE", vec![literal("-D$FILE")]),
            ("$DIR も同じ", "$DIR", vec![literal("$DIR")]),
            ("複数文字綴りの続きも同じ", "$MFX", vec![literal("$MFX")]),
            ("数字が続く場合も未知語", "$F1", vec![literal("$F1")]),
            ("`_` も識別子の続き", "$D_TMP", vec![literal("$D_TMP")]),
            (
                "未知語の後ろのマクロは生きる",
                "$FOO $D",
                vec![literal("$FOO "), Token::Macro(CommandMacro::Dir)],
            ),
            (
                "識別子でない文字が続けば展開する（拡張子の付与）",
                "$F.bak",
                vec![Token::Macro(CommandMacro::FullPath), literal(".bak")],
            ),
            (
                "日本語が続く場合も展開する",
                "$F を開く",
                vec![Token::Macro(CommandMacro::FullPath), literal(" を開く")],
            ),
            ("末尾の裸の $ もリテラル", "a$", vec![literal("a$")]),
            (
                "小文字綴りも同じマクロ",
                "$f",
                vec![Token::Macro(CommandMacro::FullPath)],
            ),
            (
                "リテラルは連結して 1 トークンにまとめる",
                "a$$b$F",
                vec![literal("a$b"), Token::Macro(CommandMacro::FullPath)],
            ),
        ];

        for (desc, template, expected) in cases {
            assert_eq!(parse_template(template), expected, "{desc}");
        }
    }

    /// マルチバイト文字を含むテンプレートでも境界を壊さない。
    ///
    /// `$` の位置をバイト単位で扱うため、直前が日本語だと `&rest[..dollar]` が文字境界を
    /// 割りうる（割れば panic するので、静かな誤りではなく落ちる形で現れる）。
    #[test]
    fn multibyte_literals_survive() {
        assert_eq!(
            parse_template("説明 $F を開く"),
            vec![
                literal("説明 "),
                Token::Macro(CommandMacro::FullPath),
                literal(" を開く"),
            ]
        );
    }

    /// 綴りが接頭辞で重なっても長いほうが勝つ（`$MF` が `$M` + `F` に割れない）。
    ///
    /// 現在の集合に `$M` は無いため、この性質は照合方式そのものを見る形でしか確かめられない。
    /// 各マクロの綴りを「他のどれかの接頭辞になっていないか」ではなく、**実際に最長一致で
    /// 引けるか**で見る。
    #[test]
    fn the_longest_spelling_wins() {
        for command_macro in CommandMacro::ALL {
            let matched = matched_macro(command_macro.spelling());
            assert_eq!(
                matched.map(|(m, _)| m),
                Some(*command_macro),
                "{} が自分自身として引けるべき",
                command_macro.spelling()
            );
        }
    }

    /// 綴りは重複せず、必ず `$` で始まる。
    #[test]
    fn spellings_are_unique_and_prefixed() {
        let mut seen: Vec<&str> = Vec::new();
        for command_macro in CommandMacro::ALL {
            let spelling = command_macro.spelling();
            assert!(spelling.starts_with('$'), "{spelling} は $ で始まるべき");
            assert!(!seen.contains(&spelling), "綴り {spelling} が重複している");
            seen.push(spelling);
        }
    }

    /// 使っているマクロだけを宣言順で返す（重複は畳む）。
    #[test]
    fn macros_used_lists_each_macro_once_in_declaration_order() {
        let tokens = parse_template("$O $F $F $D");
        assert_eq!(
            macros_used(&tokens),
            vec![
                CommandMacro::FullPath,
                CommandMacro::Dir,
                CommandMacro::OtherPane,
            ]
        );
        assert!(macros_used(&parse_template("--all")).is_empty());
    }
}
