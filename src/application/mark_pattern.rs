//! パターンマークの入力書式（#1487）。
//!
//! `G`（パターンでマーク）の入力欄 1 本に、**何を対象にするか**（種別限定）・**マークをどう
//! 動かすか**（付与 / 解除 / 反転）・**名前をどう読むか**（従来の照合規則 / 正規表現）の 3 つを
//! 載せる。書式は
//!
//! ```text
//! [スイッチ...] パターン
//! ```
//!
//! | スイッチ | 意味 |
//! | --- | --- |
//! | `-D` | フォルダーだけを対象にする |
//! | `-F` | ファイルだけを対象にする |
//! | `-U` | 該当行のマークを**外す** |
//! | `-!` | 該当行のマークを**各々反転する** |
//! | `--` | スイッチ区間をここで終える（以降は全部パターン） |
//!
//! パターンが `m/…/` の形なら正規表現として読む（あふw 由来）。それ以外は即時フィルターと
//! 共通の [`NameMatcher`] ——`*` / `?` を含めばマスクの全体一致、含まなければ部分一致。
//!
//! # スイッチと見分けが付かない名前
//!
//! スイッチとして食うのは**上表の綴りに丸ごと一致するトークンだけ**で、`-old*.txt` のような
//! 未知の綴りはそこでスイッチ区間を終わらせてパターンの先頭になる。`-D` という名前そのものを
//! 狙いたいときのために `--` を置いてある（`-- -D`）。「知らないスイッチは黙って無視する」形に
//! すると、綴りを 1 文字打ち間違えただけでスイッチが消え、**利用者は限定したつもりのまま全件へ
//! マークが走る**——落ちる方向を「パターンとして扱う（＝ほぼ何も該当しない）」側へ倒す。
//!
//! # 空とエラーを分ける
//!
//! 空入力（従来からある「何も適用せず畳む」経路）と、スイッチだけ書いてパターンが無い入力は
//! 別のものとして返す（[`MarkPatternError`]）。後者は利用者が**何か打った**のに一件も動かない
//! ので、黙って畳むと打ち間違いに気付けない。

use crate::application::name_matcher::NameMatcher;
use regex::{Regex, RegexBuilder};

/// 正規表現指定の前置き（あふw の `m/…/`）。
const REGEX_PREFIX: &str = "m/";
/// 正規表現指定の閉じ。
const REGEX_SUFFIX: char = '/';
/// スイッチ区間の明示終端。
const SWITCH_TERMINATOR: &str = "--";

/// 対象を種別で絞るか（`-D` / `-F`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindScope {
    /// 限定しない（スイッチ無しの既定）。
    #[default]
    All,
    /// フォルダーだけ（`-D`）。
    DirsOnly,
    /// ファイルだけ（`-F`）。
    FilesOnly,
}

impl KindScope {
    /// この種別の行を対象に含めるか。
    fn accepts(self, is_dir: bool) -> bool {
        match self {
            Self::All => true,
            Self::DirsOnly => is_dir,
            Self::FilesOnly => !is_dir,
        }
    }
}

/// 該当行のマークをどう動かすか（`-U` / `-!`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkAction {
    /// 付与する（スイッチ無しの既定, #860 からの挙動）。既存のマークは外さない。
    #[default]
    Mark,
    /// 外す（`-U`）。
    Unmark,
    /// 各行を個別に反転する（`-!`）。
    ///
    /// 「該当行が全部マーク済みなら解除、そうでなければ付与」という**集合**トグル
    /// （`mark-pattern-toggle`）とは別物である。こちらは行ごとに反転するので、半分マーク済みの
    /// 状態に当てると付いていた分と付いていなかった分が入れ替わる。
    Invert,
}

/// 名前の読み方。
enum MarkMatcher {
    /// 即時フィルターと共通の規則（[`NameMatcher`]）。
    Name(NameMatcher),
    /// 正規表現（`m/…/`, #1487）。**マークだけが持つ読み方**で、即時フィルターには無い。
    ///
    /// [`NameMatcher`] 側へ足さないのは、あちらの `matches` が**小文字化済みの名前**を受け取る
    /// 規約だから——正規表現を小文字化した名前に当てると `[A-Z]` がどの名前にも当たらず、
    /// `(?-i)` で大文字小文字を区別させることもできなくなる。即時フィルターのホットパスは
    /// 小文字化済みの名前を先に持っている（`SortKey::name_lower`）ので、そちらの規約を
    /// 変えずにこちらだけ元の名前を見る。
    Regex(Regex),
}

/// `G` の入力 1 本を解析した結果（#1487）。
pub struct MarkPatternSpec {
    scope: KindScope,
    action: MarkAction,
    matcher: MarkMatcher,
}

/// 入力を照合器にできなかった理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkPatternError {
    /// 入力が空白のみ。**利用者は何も打っていない**ので、呼び出し側は黙って畳んでよい
    /// （#860 からの既存動作）。
    Blank,
    /// スイッチだけでパターンが無い（`-D` だけ、`m//` など）。
    MissingPattern,
    /// `m/` で始まるのに閉じの `/` が無い。
    UnterminatedRegex,
    /// 正規表現としてコンパイルできない。中身は regex クレートのメッセージ。
    InvalidRegex(String),
}

impl MarkPatternSpec {
    /// 生の入力から解析する。
    pub fn parse(input: &str) -> Result<Self, MarkPatternError> {
        if input.trim().is_empty() {
            return Err(MarkPatternError::Blank);
        }
        let (scope, action, pattern) = split_switches(input);
        if pattern.is_empty() {
            return Err(MarkPatternError::MissingPattern);
        }
        Ok(Self {
            scope,
            action,
            matcher: parse_matcher(pattern)?,
        })
    }

    /// 該当行のマークをどう動かすか。
    pub fn action(&self) -> MarkAction {
        self.action
    }

    /// 表示名 `name`（元の綴りのまま）と種別が該当するか。
    ///
    /// 小文字化は必要な照合器だけが内側で行う。呼び出し側が先に小文字化すると正規表現が
    /// 大文字を見られなくなるため、**元の名前を渡すこと**。
    pub fn matches(&self, name: &str, is_dir: bool) -> bool {
        if !self.scope.accepts(is_dir) {
            return false;
        }
        match &self.matcher {
            MarkMatcher::Name(m) => m.matches(&name.to_lowercase()),
            MarkMatcher::Regex(r) => r.is_match(name),
        }
    }
}

/// 先頭のスイッチ群を食い、`(種別, 動作, 残りのパターン)` を返す。
///
/// 同じ軸のスイッチを 2 つ書いたときは**後勝ち**（`-D -F` はファイルのみ）。打ち直しの途中で
/// 前のスイッチが残った入力を「矛盾」として弾くより、最後に書いたものを効かせる方が直しやすい。
fn split_switches(input: &str) -> (KindScope, MarkAction, &str) {
    let mut scope = KindScope::default();
    let mut action = MarkAction::default();
    let mut rest = input.trim_start();

    loop {
        let token = rest.split_whitespace().next().unwrap_or("");
        if token.is_empty() {
            break;
        }
        let consumed = if token == SWITCH_TERMINATOR {
            true
        } else if let Some(next) = switch_scope(token) {
            scope = next;
            false
        } else if let Some(next) = switch_action(token) {
            action = next;
            false
        } else {
            break;
        };
        rest = rest[token.len()..].trim_start();
        if consumed {
            break;
        }
    }

    (scope, action, rest.trim_end())
}

/// 種別スイッチの綴り（大文字小文字は無視）。
fn switch_scope(token: &str) -> Option<KindScope> {
    match token.to_ascii_lowercase().as_str() {
        "-d" => Some(KindScope::DirsOnly),
        "-f" => Some(KindScope::FilesOnly),
        _ => None,
    }
}

/// 動作スイッチの綴り（大文字小文字は無視）。
fn switch_action(token: &str) -> Option<MarkAction> {
    match token.to_ascii_lowercase().as_str() {
        "-u" => Some(MarkAction::Unmark),
        "-!" => Some(MarkAction::Invert),
        _ => None,
    }
}

/// パターン部（スイッチを除いた残り、空でないことは呼び出し側が保証）から照合器を組む。
fn parse_matcher(pattern: &str) -> Result<MarkMatcher, MarkPatternError> {
    let Some(body) = pattern.strip_prefix(REGEX_PREFIX) else {
        // `NameMatcher::parse` が `None` を返すのは空白のみのときだけで、ここには来ない。
        return NameMatcher::parse(pattern)
            .map(MarkMatcher::Name)
            .ok_or(MarkPatternError::MissingPattern);
    };
    let Some(body) = body.strip_suffix(REGEX_SUFFIX) else {
        return Err(MarkPatternError::UnterminatedRegex);
    };
    if body.is_empty() {
        return Err(MarkPatternError::MissingPattern);
    }
    // 既定は大文字小文字を無視する（アプリ全体の名前照合と揃える）。区別させたいときは
    // 利用者が `(?-i)` を書く。
    RegexBuilder::new(body)
        .case_insensitive(true)
        .build()
        .map(MarkMatcher::Regex)
        .map_err(|e| MarkPatternError::InvalidRegex(reason_of(&e.to_string())))
}

/// regex クレートのエラーから、**利用者に見せる 1 行**を取り出す。
///
/// あちらのメッセージは複数行で、肝心の理由は最終行にある:
///
/// ```text
/// regex parse error:
///     [a-
///     ^^
/// error: unclosed character class
/// ```
///
/// これをそのままトーストへ渡すと、固定幅 1 行・末尾省略で描かれるので
/// `regex parse error:…` で切れ、**理由だけが確実に消える**。行そのものを選び直す。
fn reason_of(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or(message)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(input: &str) -> MarkPatternSpec {
        MarkPatternSpec::parse(input).expect("解析できる入力")
    }

    fn err(input: &str) -> MarkPatternError {
        MarkPatternSpec::parse(input)
            .err()
            .expect("解析できない入力")
    }

    #[test]
    fn a_bare_pattern_keeps_the_previous_behaviour() {
        // スイッチ無しは #860 からの挙動そのまま——全種別・付与・NameMatcher の規則。
        let s = spec("*.txt");
        assert_eq!(s.action(), MarkAction::Mark);
        assert!(s.matches("notes.txt", false));
        assert!(s.matches("notes.txt", true), "種別を限定していない");
        assert!(!s.matches("notes.txt.bak", false), "マスクは全体一致");
    }

    #[test]
    fn kind_switches_limit_the_target() {
        assert!(spec("-D *").matches("src", true));
        assert!(!spec("-D *").matches("a.txt", false));
        assert!(spec("-F *").matches("a.txt", false));
        assert!(!spec("-F *").matches("src", true));
    }

    #[test]
    fn action_switches_choose_how_marks_move() {
        assert_eq!(spec("*.txt").action(), MarkAction::Mark);
        assert_eq!(spec("-U *.txt").action(), MarkAction::Unmark);
        assert_eq!(spec("-! *.txt").action(), MarkAction::Invert);
    }

    #[test]
    fn switches_are_case_insensitive_and_combine() {
        let s = spec("-d -u *");
        assert_eq!(s.action(), MarkAction::Unmark);
        assert!(s.matches("src", true));
        assert!(!s.matches("a.txt", false));
    }

    #[test]
    fn the_last_switch_on_an_axis_wins() {
        // 打ち直しの途中を弾かず、最後に書いたものを効かせる。
        assert!(spec("-D -F *").matches("a.txt", false));
        assert!(!spec("-D -F *").matches("src", true));
        assert_eq!(spec("-U -! *").action(), MarkAction::Invert);
        assert_eq!(spec("-! -U *").action(), MarkAction::Unmark);
    }

    #[test]
    fn an_unknown_switch_starts_the_pattern() {
        // 綴りを打ち間違えたスイッチを黙って捨てると、限定したつもりで全件へ走る。
        let s = spec("-Z *.txt");
        assert_eq!(s.action(), MarkAction::Mark);
        assert!(!s.matches("notes.txt", false), "`-Z *.txt` 全体がパターン");
        // 先頭がハイフンのマスクもそのまま書ける。
        assert!(spec("-old*.txt").matches("-old1.txt", false));
    }

    #[test]
    fn a_switch_after_the_pattern_is_part_of_the_pattern() {
        // スイッチ区間は先頭だけ。途中の `-D` はパターンの一部になる。
        let s = spec("*.txt -D");
        assert!(!s.matches("notes.txt", false));
        assert!(s.matches("notes.txt -d", false));
    }

    #[test]
    fn the_terminator_lets_a_switch_spelling_be_the_pattern() {
        let s = spec("-- -D");
        assert_eq!(s.action(), MarkAction::Mark);
        // `-D` は `*` / `?` を含まないので部分一致（NameMatcher の規則）。
        assert!(s.matches("-d", false));
        assert!(s.matches("x-D.txt", false));
        // 終端の前に書いたスイッチはちゃんと効く。
        assert!(spec("-F -- -D").matches("-d", false));
        assert!(!spec("-F -- -D").matches("-d", true));
    }

    #[test]
    fn a_regex_pattern_uses_the_whole_name_untouched() {
        let s = spec(r"m/^img\d+\.jpg$/");
        assert!(s.matches("img012.jpg", false));
        assert!(!s.matches("ximg012.jpg", false));
        // 既定は大文字小文字を無視する。
        assert!(s.matches("IMG012.JPG", false));
    }

    #[test]
    fn a_regex_can_opt_out_of_case_insensitivity() {
        // 小文字化済みの名前を渡していたらこの区別は作れない（`MarkMatcher::Regex` の注記）。
        let s = spec(r"m/(?-i)^IMG/");
        assert!(s.matches("IMG_0001.jpg", false));
        assert!(!s.matches("img_0001.jpg", false));
    }

    #[test]
    fn a_regex_matches_anywhere_unless_anchored() {
        // マスク（全体一致）と違い、正規表現は部分一致が既定。
        assert!(spec("m/report/").matches("monthly_report.txt", false));
        assert!(!spec("m/^report/").matches("monthly_report.txt", false));
    }

    #[test]
    fn regex_combines_with_the_switches() {
        let s = spec(r"-D -U m/^\d{4}$/");
        assert_eq!(s.action(), MarkAction::Unmark);
        assert!(s.matches("2026", true));
        assert!(!s.matches("2026", false));
    }

    #[test]
    fn a_slash_inside_the_regex_body_needs_no_escaping() {
        // 閉じは末尾の `/` 1 つだけを見る（Windows のファイル名に `/` は入らないので、
        // 中身の `/` は文字集合などの中にしか現れない）。
        let s = spec("m/^[a-z/]+$/");
        assert!(s.matches("ab/cd", false));
    }

    #[test]
    fn blank_input_is_not_an_error_the_user_can_see() {
        // 空入力は「何も適用せず畳む」経路（#860）へ回す。
        assert_eq!(err(""), MarkPatternError::Blank);
        assert_eq!(err("   "), MarkPatternError::Blank);
    }

    #[test]
    fn switches_without_a_pattern_are_reported() {
        // 何か打ったのに一件も動かない入力は、黙って畳むと打ち間違いに気付けない。
        assert_eq!(err("-D"), MarkPatternError::MissingPattern);
        assert_eq!(err("-d -u"), MarkPatternError::MissingPattern);
        assert_eq!(err("--"), MarkPatternError::MissingPattern);
        assert_eq!(err("m//"), MarkPatternError::MissingPattern);
    }

    #[test]
    fn an_unterminated_regex_is_reported() {
        assert_eq!(err("m/^img"), MarkPatternError::UnterminatedRegex);
        // `m/` だけも閉じが無い扱い（`strip_suffix` は前置きを取った後の空文字を見る）。
        assert_eq!(err("m/"), MarkPatternError::UnterminatedRegex);
    }

    #[test]
    fn an_invalid_regex_is_reported_with_the_reason() {
        let MarkPatternError::InvalidRegex(message) = err("m/[a-/") else {
            panic!("正規表現の誤りとして報告されるべき");
        };
        // 空でないことだけを見ると、`regex parse error:` の 1 行目でも通ってしまう
        // ——トーストは 1 行・末尾省略で描くので、それでは理由が届かない。
        assert_eq!(message, "error: unclosed character class");
        assert!(!message.contains('\n'), "トーストは 1 行しか描かない");
    }

    #[test]
    fn the_reason_is_the_last_line_of_a_multi_line_error() {
        // regex クレートの書式そのもの（理由は最終行にある）。
        let raw = "regex parse error:\n    [a-\n    ^^\nerror: unclosed character class\n";
        assert_eq!(reason_of(raw), "error: unclosed character class");
        // 1 行しか無いメッセージはそのまま。
        assert_eq!(reason_of("boom"), "boom");
        // 空なら元の文字列へ落ちる（理由を失って空文字を出さない）。
        assert_eq!(reason_of("   "), "   ");
    }

    #[test]
    fn a_name_pattern_never_reaches_the_regex_reader() {
        // `m` で始まるだけの普通のパターンを正規表現と読み違えない。
        let s = spec("main*");
        assert!(s.matches("main.rs", false));
        assert!(!s.matches("submain.rs", false));
    }
}
