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
//!
//! `%NAME%` は環境変数参照（#1537）。展開は**テンプレートのリテラル部分だけ**で、マクロで
//! 差し込んだ値には掛けない——ファイル名に `%` を含むパスを壊さないため。`NAME` は `%` を
//! 含まない非空・空白と `$` なしの文字列で、満たさない `%`（`100%`・`50% off`）はリテラルのまま通す。
//! 未定義の変数は `%NAME%` のまま出る。
//!
//! # 右クリックメニューへの露出（#1440）
//!
//! 登録ごとに「どの右クリックメニューへ出すか」を [`ContextMenuScope`] で持つ。ここが持つのは
//! **スコープの語彙と設定文字列の読み方**だけで、実際の掲載はメニューを組む側が行う。

/// マクロの綴り・意味の説明キー・多値かどうかを **1 か所** から生成する。
///
/// 一覧（[`CommandMacro::ALL`]）と綴りを別々に書くと、マクロを足したときに片方だけ更新して
/// も型検査を通ってしまう。ここに 1 行足せば、パーサー・設定ダイアログのマクロ凡例・
/// ドキュメント検査テストがすべて追随する。
macro_rules! command_macros {
    ($( $variant:ident => $spelling:literal, $desc_key:literal, $multi:literal, $per_item:literal, $doc:literal );* $(;)?) => {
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
            /// 作業ディレクトリのように 1 つの値しか受け取れない場所では、**実際に 2 件以上へ
            /// 広がったとき**だけ使えない（#2395）。1 件に落ちる場面（チェックが 1 件以下の
            /// とき。`$MF` は `per_item` の各回・ツリー起点も）では正当な 1 つのパスになるので、
            /// 検査はこの属性ではなく値の件数で行う（`user_command_launch::working_dir_conflict`）。
            pub const fn is_multi_valued(self) -> bool {
                match self { $( CommandMacro::$variant => $multi, )* }
            }

            /// **一覧の項目**を指すマクロか（#1345）。場所（フォルダー）を指すものは偽。
            ///
            /// `per_item`（チェック項目ごとに 1 回ずつ起動する登録）が実際に反復するかは
            /// これで決まる。項目を指すマクロを 1 つも使っていない登録を N 回起動しても、
            /// どの起動もその項目と無関係で、同じプロセスが N 個並ぶだけになる。
            ///
            /// [`is_multi_valued`](Self::is_multi_valued) とは別の軸である。`$MF` は
            /// 「複数値へ広がる」かつ「項目を指す」、`$F` は「単一値」かつ「項目を指す」、
            /// `$D` はどちらでもない。片方を他方の言い換えとして使うと、`$MF` を書いた登録
            /// だけが反復しない（あるいは `$D` だけの登録が反復する）形で静かにずれる。
            pub const fn is_per_item(self) -> bool {
                match self { $( CommandMacro::$variant => $per_item, )* }
            }
        }
    };
}

command_macros! {
    FullPath  => "$F",  "user-command-macro-full-path",  false, true,  "カーソル項目のフルパス。";
    Name      => "$N",  "user-command-macro-name",       false, true,  "カーソル項目の名前（拡張子込み）。";
    Dir       => "$D",  "user-command-macro-dir",        false, false, "アクティブペインのカレントフォルダー。";
    Marked    => "$MF", "user-command-macro-marked",     true,  true,  "チェック項目すべて（未チェックならカーソル項目）。";
    OtherPane => "$O",  "user-command-macro-other-pane", false, false, "逆ペインのカレントフォルダー。";
    // 逆ペイン側の項目・入力・アプリ位置は per_item を全部偽にする。per_item が反復するのは
    // アクティブペインのチェック項目だけで、これらの値は反復しても据え置きのため。
    OtherFullPath => "$OF", "user-command-macro-other-full-path", false, false, "逆ペインのカーソル項目のフルパス（#1537）。";
    OtherName => "$OC", "user-command-macro-other-name", false, false, "逆ペインのカーソル項目の名前（拡張子込み, #1537）。";
    OtherStem => "$OX", "user-command-macro-other-stem", false, false, "逆ペインのカーソル項目の拡張子を除いた名前（#1537）。";
    OtherMarked => "$MO", "user-command-macro-other-marked", true, false, "逆ペインのチェック項目すべて（未チェックならカーソル項目, #1537）。";
    Input => "$I", "user-command-macro-input", false, false, "実行時に入力ダイアログで尋ねた文字列（#1537）。";
    AppDir => "$~", "user-command-macro-app-dir", false, false, "NextFiler の実行ファイルがあるフォルダー（#1537）。";
}

impl CommandMacro {
    /// 値が選択状態から来ず、**起動直前に利用者へ尋ねる**マクロか（#1537）。
    ///
    /// 尋ねる前は値が存在しないので、「値があるか」の可否判定（`has_value`）の対象から
    /// 外さなければならない。外さないと `$I` だけの登録が常に起動不可になる。
    pub const fn is_prompted(self) -> bool {
        matches!(self, CommandMacro::Input)
    }
}

/// 右クリックメニューのスコープを **1 か所** から生成する（#1440）。
///
/// マクロ（[`command_macros!`]）と同じ理由でマクロにしてある。設定に書く綴り・設定ダイアログの
/// チェックボックス・ドキュメント検査が、ここへ 1 行足すだけで追随する。別々に書くと
/// 「設定には書けるのにダイアログで選べない」スコープができる。
macro_rules! context_menu_scopes {
    ($( $variant:ident => $key:literal, $label_key:literal, $doc:literal );* $(;)?) => {
        /// ユーザーコマンドを出せる右クリックメニュー（#1440）。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ContextMenuScope {
            $( #[doc = $doc] $variant, )*
        }

        impl ContextMenuScope {
            /// 全スコープ（宣言順）。設定ダイアログのチェックボックスもこの順で並べる。
            pub const ALL: &'static [ContextMenuScope] = &[ $( ContextMenuScope::$variant, )* ];

            /// 設定（`context_menus`）に書く綴り。
            pub const fn config_key(self) -> &'static str {
                match self { $( ContextMenuScope::$variant => $key, )* }
            }

            /// 設定ダイアログのチェックボックスに出す i18n キー（`user-command-scope-*`）。
            ///
            /// domain は i18n を引かない（層の依存方向）ので、ここが持つのはキー文字列だけ。
            pub const fn label_key(self) -> &'static str {
                match self { $( ContextMenuScope::$variant => $label_key, )* }
            }

            /// 設定の綴りからスコープを引く。大文字小文字と前後の空白は無視する。
            pub fn from_config_key(value: &str) -> Option<ContextMenuScope> {
                let value = value.trim();
                ContextMenuScope::ALL
                    .iter()
                    .copied()
                    .find(|scope| value.eq_ignore_ascii_case(scope.config_key()))
            }
        }
    };
}

context_menu_scopes! {
    Item       => "item",       "user-command-scope-item",       "一覧の**項目**を右クリックしたときのメニュー。";
    Background => "background", "user-command-scope-background", "一覧の**余白**を右クリックしたときのメニュー。";
    Tree       => "tree",       "user-command-scope-tree",       "フォルダー**ツリー**を右クリックしたときのメニュー（#1735）。マクロの対象は一覧ではなく選択ノードになる。";
    Tab        => "tab",        "user-command-scope-tab",        "**タブ**を右クリックしたときのメニュー（#1734）。マクロの対象は押したタブのフォルダーで、アクティブタブとは限らない。";
}

/// 設定に書かれた綴りの列を、スコープの集合（宣言順・重複なし）へ読み替える（#1440）。
///
/// **未知の綴りは黙って落とす。** 設定の型を `Vec<ContextMenuScope>` にして serde に判定させる
/// と、綴りを 1 つ間違えただけで `config.toml` 全体の解析が落ち、既定へ落ちた設定が次の保存で
/// 原本を上書きする（#1446）。露出先が 1 つ減るのと設定が丸ごと消えるのでは重さが違う。
/// 綴りを覚えずに済ませる導線として設定ダイアログのチェックボックスがある。
pub fn parse_context_menus(values: &[String]) -> Vec<ContextMenuScope> {
    ContextMenuScope::ALL
        .iter()
        .copied()
        .filter(|scope| {
            values
                .iter()
                .any(|value| ContextMenuScope::from_config_key(value) == Some(*scope))
        })
        .collect()
}

/// 引数テンプレートを読み解いた結果の 1 要素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// そのまま出す文字列（`$$` を `$` へ畳んだ後の形）。
    Literal(String),
    /// 値を差し込む位置。
    Macro(CommandMacro),
    /// 環境変数参照 `%NAME%`（#1537）。NAME は `%` を含まない非空文字列。
    ///
    /// 定義されているかはここでは判断しない。解決は infrastructure が行い、未定義なら
    /// `%NAME%` をそのまま出す。
    Env(String),
}

/// `%` の直後の文字列から環境変数名を切り出す（`%NAME%` の `NAME`）。
///
/// 対の `%` までを NAME 候補にする。対が無い・空・空白入りなら環境変数とみなさない
/// （呼び出し側は先頭の `%` だけをリテラルにして次の `%` から走査し直す。`50% %PATH%` で
/// PATH を拾うため）。`$` 入りも環境変数とみなさない。`%$F%` の `$F` を NAME として
/// 飲み込まないため。
fn env_name(after_percent: &str) -> Option<&str> {
    after_percent
        .find('%')
        .map(|end| &after_percent[..end])
        .filter(|name| {
            !name.is_empty() && !name.contains(char::is_whitespace) && !name.contains('$')
        })
}

/// `%NAME%` だけを切り出す（`$` は解釈しない）。実行ファイルの欄のように、マクロを持たない
/// 文字列へ環境変数展開を掛けるために使う。切り出し規則は [`parse_template`] と同じ。
pub fn parse_env_only(text: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut literal = String::new();
    let mut rest = text;

    while let Some(at) = rest.find('%') {
        literal.push_str(&rest[..at]);
        let after_percent = &rest[at + 1..];
        match env_name(after_percent) {
            Some(name) => {
                if !literal.is_empty() {
                    tokens.push(Token::Literal(std::mem::take(&mut literal)));
                }
                tokens.push(Token::Env(name.to_string()));
                rest = &after_percent[name.len() + 1..];
            }
            None => {
                literal.push('%');
                rest = after_percent;
            }
        }
    }

    literal.push_str(rest);
    if !literal.is_empty() {
        tokens.push(Token::Literal(literal));
    }
    tokens
}

/// 引数テンプレートをトークン列へ分解する。
///
/// `%NAME%` は環境変数参照（[`Token::Env`]）として切り出す。
/// マクロの照合は**綴りが長いものを優先**する。`$O` と `$OF` / `$OC` / `$OX`（#1537）のように
/// 一方が他方の接頭辞になる綴りがあり、短いほうで確定すると `$OF` が `$O` + `F` に割れる
/// （実際には直後が識別子の続きなら不一致にする規則も効くので、どちらか一方が崩れても
/// もう一方が守る。[`ArchiveFormat::matched_extension`] と同じ理由）。
///
/// 綴りの大文字小文字は区別しない。登録は利用者が手で書くもので、`$f` と打ったときに
/// 静かにリテラルとして外部ツールへ渡るより、意図どおり差し込むほうが驚きが少ない。
///
/// [`ArchiveFormat::matched_extension`]: crate::domain::archive_format::ArchiveFormat::matched_extension
pub fn parse_template(template: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut literal = String::new();
    let mut rest = template;

    while let Some(at) = rest.find(['$', '%']) {
        literal.push_str(&rest[..at]);
        let after = &rest[at..];

        if let Some(after_percent) = after.strip_prefix('%') {
            let name = env_name(after_percent);
            match name {
                Some(name) => {
                    if !literal.is_empty() {
                        tokens.push(Token::Literal(std::mem::take(&mut literal)));
                    }
                    tokens.push(Token::Env(name.to_string()));
                    rest = &after_percent[name.len() + 1..];
                }
                None => {
                    literal.push('%');
                    rest = after_percent;
                }
            }
            continue;
        }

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
            (
                "$OF は逆ペインのフルパス",
                "$OF",
                vec![Token::Macro(CommandMacro::OtherFullPath)],
            ),
            (
                "小文字でも照合する",
                "$oc",
                vec![Token::Macro(CommandMacro::OtherName)],
            ),
            (
                "$OX は逆ペインの拡張子なし名",
                "$OX",
                vec![Token::Macro(CommandMacro::OtherStem)],
            ),
            (
                "$MO は逆ペインのチェック項目",
                "$MO",
                vec![Token::Macro(CommandMacro::OtherMarked)],
            ),
            ("$I は入力", "$I", vec![Token::Macro(CommandMacro::Input)]),
            (
                "$~ はアプリのフォルダー",
                "$~",
                vec![Token::Macro(CommandMacro::AppDir)],
            ),
            (
                "$~ の後ろのリテラルは続く",
                "$~\\tools",
                vec![Token::Macro(CommandMacro::AppDir), literal("\\tools")],
            ),
            (
                "$O の直後が空白なら $O 止まり",
                "$O F",
                vec![Token::Macro(CommandMacro::OtherPane), literal(" F")],
            ),
            ("$OFX は未知語", "$OFX", vec![literal("$OFX")]),
            ("$IN は未知語", "$IN", vec![literal("$IN")]),
            (
                "環境変数参照",
                "%PATH%",
                vec![Token::Env("PATH".to_string())],
            ),
            (
                "環境変数の前後のリテラル",
                "a%X%b",
                vec![literal("a"), Token::Env("X".to_string()), literal("b")],
            ),
            (
                "空白入りは環境変数でなく次の % から読み直す",
                "50% %PATH%",
                vec![literal("50% "), Token::Env("PATH".to_string())],
            ),
            ("%% は空の NAME でリテラル", "%%", vec![literal("%%")]),
            ("対の無い % はリテラル", "100%", vec![literal("100%")]),
            (
                "マクロの直後の % は識別子の続きでない",
                "$F%X%",
                vec![
                    Token::Macro(CommandMacro::FullPath),
                    Token::Env("X".to_string()),
                ],
            ),
            (
                "括弧入りの名前も拾う",
                "%ProgramFiles(x86)%",
                vec![Token::Env("ProgramFiles(x86)".to_string())],
            ),
            (
                "$ 入りは環境変数でなくマクロを生かす",
                "%$F%",
                vec![
                    literal("%"),
                    Token::Macro(CommandMacro::FullPath),
                    literal("%"),
                ],
            ),
            (
                "$$ の後の環境変数は生きる",
                "$$%X%",
                vec![literal("$"), Token::Env("X".to_string())],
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

    /// 綴りが接頭辞で重なっても長いほうが勝つ（`$OF` が `$O` + `F` に割れない, #1537）。
    ///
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

    // ===== 右クリックメニューのスコープ（#1440）=====

    fn keys(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    /// 設定の綴りをスコープへ読み替える（#1440）。
    ///
    /// **未設定・空配列は「どこにも出さない」**——従来の登録（`context_menus` を書いていない
    /// 設定ファイル）が右クリックメニューへ勝手に現れないことが、この既定の意味である。
    #[test]
    fn context_menu_keys_map_to_scopes() {
        use ContextMenuScope::{Background, Item, Tab, Tree};

        // (説明, 設定に書かれた綴り, 期待するスコープ)
        let cases: Vec<(&str, Vec<String>, Vec<ContextMenuScope>)> = vec![
            ("空配列はどこにも出さない", keys(&[]), vec![]),
            ("項目だけ", keys(&["item"]), vec![Item]),
            ("背景だけ", keys(&["background"]), vec![Background]),
            ("ツリーだけ", keys(&["tree"]), vec![Tree]),
            ("タブだけ", keys(&["tab"]), vec![Tab]),
            (
                "両方",
                keys(&["item", "background"]),
                vec![Item, Background],
            ),
            // 並びは書いた順ではなく**宣言順**。掲載順が設定の書き方で揺れない。
            (
                "書いた順に依らず宣言順",
                keys(&["tab", "tree", "background", "item"]),
                vec![Item, Background, Tree, Tab],
            ),
            ("重複は畳む", keys(&["item", "item"]), vec![Item]),
            // 手書きの設定を受けるので、綴りの揺れは吸収する。
            (
                "大文字小文字は無視",
                keys(&["Item", "BACKGROUND", "Tree", "TAB"]),
                vec![Item, Background, Tree, Tab],
            ),
            ("前後の空白は落とす", keys(&["  item  "]), vec![Item]),
            // 未知の綴りだけを落とし、残りは生かす。ここで解析ごと落とすと設定が丸ごと
            // 既定へ落ち、次の保存で原本を消す（#1446）。**綴りは今どこにも無いものを
            // 選ぶこと**——以前ここに置いていた `"tab"` は #1734 で既知になった
            // （未知の例が知らぬ間に既知へ変わると、この行は「未知を落とす」を測らなく
            // なる）。今の例は既知の `"tab"` の複数形で、綴りの規約が単数である限り
            // キーにならない。**照合が前方一致や曖昧一致に緩んでいないか**も同時に測る。
            ("未知の綴りは落とす", keys(&["tabs"]), vec![]),
            (
                "未知が混ざっても残りは生きる",
                keys(&["tabs", "item", "tree"]),
                vec![Item, Tree],
            ),
            ("空文字も落とす", keys(&["", "item"]), vec![Item]),
        ];

        for (desc, values, expected) in cases {
            assert_eq!(parse_context_menus(&values), expected, "{desc}");
        }
    }

    /// 綴りは重複せず、語形の規約（英小文字とハイフン）に沿う。
    ///
    /// スコープを足したときに、TOML へ書きにくい綴り（空白・大文字）が紛れ込むのを防ぐ。
    #[test]
    fn scope_keys_are_unique_and_well_formed() {
        let mut seen: Vec<&str> = Vec::new();
        for scope in ContextMenuScope::ALL {
            let key = scope.config_key();
            assert!(
                !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{key} は英小文字・数字・ハイフンで書くべき"
            );
            assert!(!seen.contains(&key), "綴り {key} が重複している");
            seen.push(key);
            // 自分自身の綴りで引けること（`from_config_key` と `config_key` の往復）。
            assert_eq!(ContextMenuScope::from_config_key(key), Some(*scope));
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

    /// 「項目を指すマクロ」の分類を全マクロぶん名指しで押さえる（#1345）。
    ///
    /// この値が `per_item` の反復の有無を決めるので、間違えると症状が両方向に出る——
    /// `$MF` を偽にすれば「`per_item` を書いたのに 1 回しか起動しない」、`$D` を真にすれば
    /// 「フォルダーを渡すだけの登録が N 回起動する」。どちらも起動自体は成功するので、
    /// 実機では「そういう仕様なのか」と区別が付かない。
    ///
    /// **`is_multi_valued` の言い換えではない**ことも同時に押さえる（`$F` は単一値だが
    /// 項目を指し、`$MF` は両方が真）。片方をもう片方で代用すると、`$F` だけを書いた
    /// 登録が黙って反復しなくなる。
    #[test]
    fn per_item_macros_are_the_ones_that_point_at_a_list_item() {
        // (マクロ, 項目を指すか, 複数値へ広がるか)
        let cases = [
            (CommandMacro::FullPath, true, false),
            (CommandMacro::Name, true, false),
            (CommandMacro::Dir, false, false),
            (CommandMacro::Marked, true, true),
            (CommandMacro::OtherPane, false, false),
            (CommandMacro::OtherFullPath, false, false),
            (CommandMacro::OtherName, false, false),
            (CommandMacro::OtherStem, false, false),
            (CommandMacro::OtherMarked, false, true),
            (CommandMacro::Input, false, false),
            (CommandMacro::AppDir, false, false),
        ];
        assert_eq!(
            cases.len(),
            CommandMacro::ALL.len(),
            "マクロを足したらこの表にも足すこと"
        );

        for (command_macro, per_item, multi) in cases {
            assert_eq!(
                command_macro.is_per_item(),
                per_item,
                "{} の is_per_item",
                command_macro.spelling()
            );
            assert_eq!(
                command_macro.is_multi_valued(),
                multi,
                "{} の is_multi_valued",
                command_macro.spelling()
            );
        }
    }

    /// 実行ファイル欄用の `parse_env_only` は、`$` を含まない入力について `parse_template` と
    /// **同じ切り出し**をする（#1537）。`%` 1 個ぶんの判定は `env_name` を共有しているが、
    /// トークンの積み方は 2 か所にあるので、ここで両者の一致を押さえる。
    #[test]
    fn env_only_parsing_matches_the_template_parser_without_dollars() {
        for text in [
            "",
            "plain",
            "%X%",
            "a%X%b",
            "50% %PATH%",
            "%%",
            "%%PATH%",
            "100%",
            "%ProgramFiles(x86)%\\x.exe",
            "%A%%B%",
            "% X %",
        ] {
            assert_eq!(parse_env_only(text), parse_template(text), "{text}");
        }
    }

    #[test]
    fn only_input_is_prompted() {
        for command_macro in CommandMacro::ALL {
            assert_eq!(
                command_macro.is_prompted(),
                *command_macro == CommandMacro::Input,
                "{} の is_prompted",
                command_macro.spelling()
            );
        }
    }
}
