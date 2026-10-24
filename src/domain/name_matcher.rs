//! 表示名の照合規則（#642 / #859 / #860 / #1444）。
//!
//! 即時フィルター（#642 / #859）とパターン一括マーク（#860 / #1444）、検索の `term`（#2217、
//! `SearchMatcher` が委ねる）が共用する。判別の順序は 1 つ:
//!
//! 1. `m/…/` の形なら**正規表現**（#1444, あふw 由来）。部分一致が既定・大小文字は無視・
//!    `(?-i)` で区別させられる。
//! 2. それ以外で `*` / `?` を含めば**ワイルドカードマスクの全体一致**（#859）。
//! 3. どちらでもなければ**部分一致**（#642, 従来）。
//!
//! `;` 区切りの複数マスクは OR で判定する。
//!
//! フィルターとマークで別々に持つと、同じ `img[0-9]?.txt` が「絞り込みでは残るのにマークは
//! 付かない」といった食い違いを生む。読み方をこの 1 か所に固定して、利用者から見た
//! パターンの意味をアプリ全体で 1 つに保つ（個々のワイルドカードの解釈自体は、一括リネーム
//! （#936）とも共通の [`wildcard_to_regex`] が持つ）。
//!
//! [`parse_masks`](NameMatcher::parse_masks) / [`from_masks`](NameMatcher::from_masks)
//! （常時非表示パターン・要素ごとの全体一致）は**正規表現を読まない**——設定の各行は
//! 名前そのものとして書かれる器なので、`m/` で始まる名前をこれらで隠せなくなる方が困る。

use crate::domain::wildcard::wildcard_to_regex;
use regex::{Regex, RegexBuilder};

/// 正規表現指定の前置き（あふw の `m/…/`、#1444）。
const REGEX_PREFIX: &str = "m/";
/// 正規表現指定の閉じ。
const REGEX_SUFFIX: char = '/';

/// 照合方法（#642 / #859 / #1444）。入力の形で自動的に切り替わる
/// （[判別の順序はモジュール冒頭](self)）。
enum Matcher {
    /// 部分一致（#642, 従来）。照合語は [`NameMatcher::query`] をそのまま使う。
    /// `report` と打てば `monthly_report.txt` も該当する。
    Substring,
    /// ワイルドカードマスクの**全体一致**（#859）。`*.txt` は拡張子 txt のみに絞る。
    /// `*.jpg;*.png` のようにセミコロンで区切った複数マスクは OR で、いずれかに
    /// 一致すれば該当する。
    Mask(Vec<Regex>),
    /// 正規表現（`m/…/`, #1444）。**元の綴りの名前**（小文字化する前）に対して照合する
    /// ——[`NameMatcher::matches`] を見よ。
    Regex(Regex),
}

/// 入力を [`NameMatcher::parse`] / [`try_parse`](NameMatcher::try_parse) で解釈できなかった理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamePatternError {
    /// `m/` で始まるのに閉じの `/` が無い。
    UnterminatedRegex,
    /// `m//` のように本文が空。
    EmptyRegex,
    /// 正規表現としてコンパイルできない。中身は regex クレートのメッセージから取り出した 1 行
    /// （[`reason_of`]）。
    InvalidRegex(String),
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
/// これをそのままトーストへ渡すと、見出し（`regex parse error:`）・パターン・キャレット行が
/// 理由の前に並び、肝心の理由が埋もれる（#2772 より前のトーストは固定幅 1 行・末尾省略で、
/// `regex parse error:…` で切れて**理由だけが消えた**）。理由の行そのものを選び直す。
fn reason_of(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or(message)
        .to_string()
}

/// マスクとして解釈する目印。`*` / `?` のどちらかを含めばマスク（全体一致）、含まなければ
/// 部分一致。角括弧だけでは切り替えない（理由は [`NameMatcher::new`]）。
const MASK_TRIGGERS: [char; 2] = ['*', '?'];

/// 入力がマスクとして読まれるか（[`MASK_TRIGGERS`] を含むか）。検索側
/// （`SearchQuery::server_search_needle` / Everything の `supports_query`）も
/// 「マスクかどうか」をこの 1 か所で判断する（#2217）。
pub fn is_mask(input: &str) -> bool {
    input.contains(MASK_TRIGGERS)
}

/// 入力が `m/…/` の正規表現として読まれるか（#1444）。[`is_mask`] と並ぶ、**照合以外で
/// term を読む入口**（`SearchQuery::server_search_needle` と Everything の `supports_query`）
/// が「索引・サーバーへ送れない語」を判断するための 1 か所。
pub fn is_regex(input: &str) -> bool {
    input.trim().starts_with(REGEX_PREFIX)
}

/// 表示名に対する照合器（#642 / #859 / #860）。
pub struct NameMatcher {
    /// trim 済みの入力そのもの。部分一致とマスクでは小文字化してあり、照合相手の表示名も
    /// 小文字化済みを前提としてこの形のまま突き合わせる。正規表現（`m/…/`, #1444）だけは
    /// **小文字化しない**——照合が元の綴りに対して行われるので、ここも書かれたとおりに持つ。
    query: String,
    matcher: Matcher,
}

impl NameMatcher {
    /// 生の入力から照合器を作る。trim して空（空白のみを含む）なら `None`。
    ///
    /// [`try_parse`](Self::try_parse) が `Err` を返す入力（`m/` の閉じ忘れ・空の本文・
    /// コンパイルできない正規表現）は、**条件なし（`None`）へは倒さず**、小文字化した
    /// trimmed 入力そのものの部分一致へフォールバックする。`None` へ倒すと、検索の
    /// `SearchQuery::is_empty` が「条件あり」のまま抜けて全件走査になる——打ち間違いの
    /// 正規表現が全件一致に化けるより、書いたとおりの文字列の部分一致（ローカルの名前には
    /// まず現れないので事実上 0 件）へ倒すほうが安全。
    pub fn parse(input: &str) -> Option<Self> {
        match Self::try_parse(input) {
            Ok(matcher) => matcher,
            // ここで [`Self::new`] を通さないのは、壊れた正規表現が `*` / `?` を含むとき
            // （`m/*.txt` など）にあちらがマスク＝**全体一致**へ倒してしまうため。上で
            // 約束している「書いたとおりの文字列の部分一致」と読み方が変わるので、
            // フォールバックは常に部分一致で組む。
            Err(_) => {
                let trimmed = input.trim();
                (!trimmed.is_empty()).then(|| Self {
                    query: trimmed.to_lowercase(),
                    matcher: Matcher::Substring,
                })
            }
        }
    }

    /// 生の入力から照合器を作る。**`m/…/` と `*` / `?` を判別する唯一の解析点**
    /// （[判別の順序はモジュール冒頭](self)）。
    ///
    /// trim して空なら `Ok(None)`。`m/` で始まる入力は正規表現として読み、失敗の理由を
    /// [`NamePatternError`] で返す（呼び出し側は理由を利用者へ見せられる）。それ以外は
    /// 従来どおりマスク／部分一致へ回る。
    pub fn try_parse(input: &str) -> Result<Option<Self>, NamePatternError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let Some(body) = trimmed.strip_prefix(REGEX_PREFIX) else {
            return Ok(Some(Self::new(trimmed.to_lowercase())));
        };
        // 本文は小文字化する前の trimmed から取る——小文字化すると `\D` `\S` `\W` や
        // `(?-i)` の意味が壊れる。閉じは末尾 1 文字だけを見る（文字集合の中の `/` を
        // エスケープさせないため）。
        let Some(body) = body.strip_suffix(REGEX_SUFFIX) else {
            return Err(NamePatternError::UnterminatedRegex);
        };
        if body.is_empty() {
            return Err(NamePatternError::EmptyRegex);
        }
        let regex = RegexBuilder::new(body)
            .case_insensitive(true)
            .build()
            .map_err(|e| NamePatternError::InvalidRegex(reason_of(&e.to_string())))?;
        Ok(Some(Self {
            // `m/…/` の形のまま、小文字化していない trimmed 入力そのもの。
            query: trimmed.to_string(),
            matcher: Matcher::Regex(regex),
        }))
    }

    /// trim + 小文字化済みの空でない `query` から照合器を組む。
    ///
    /// マスクとして解釈するのは `*` / `?` を含むときだけ。角括弧しか含まない入力
    /// （`[2024]report` 等）を勝手に文字集合と読むと、そういう名前のファイルを部分一致で
    /// 探せなくなるため、モード切替の目印は伝統的ファイラーのマスクと同じ `*` / `?` に限る。
    fn new(query: String) -> Self {
        let masks = is_mask(&query)
            .then(|| compile_masks(&query))
            .filter(|masks: &Vec<Regex>| !masks.is_empty());
        let matcher = match masks {
            Some(masks) => Matcher::Mask(masks),
            None => Matcher::Substring,
        };
        Self { query, matcher }
    }

    /// `;` 区切りのマスクを常に**全体一致**として解釈する（`*` / `?` を含まなくてもマスクの
    /// まま扱い、[`parse`](Self::parse) のように部分一致へは倒さない）。1 本の入力欄から
    /// 読む形。要素の境界が既に決まっているなら [`from_masks`](Self::from_masks) を使う。
    pub fn parse_masks(input: &str) -> Option<Self> {
        Self::from_masks(&input.split(';').collect::<Vec<_>>())
    }

    /// 常時非表示パターン（#1457）用。**要素ごとに 1 つの全体一致マスク**として解釈する
    /// （`*` / `?` を含まなくてもマスクのまま扱い、[`parse`](Self::parse) のように部分一致へは
    /// 倒さない）。要素の中の `;` は区切りではなく文字そのもの——Windows では `a;b` が有効な
    /// ファイル名なので、`['a;b']` を `;` で再分割すると `a;b` を隠せずに無関係な `a` と `b` を
    /// 隠す（PR#2158 レビュー P2）。
    ///
    /// 非表示は「消えたことに気付けない」操作なので、`desktop.ini` という入力が
    /// `xdesktop.ini.bak` のような無関係な名前まで部分一致で拾ってしまうのは避ける。
    /// 各要素を trim + 小文字化し、空要素を捨てて 1 つも残らなければ `None`。
    pub fn from_masks<S: AsRef<str>>(masks: &[S]) -> Option<Self> {
        let masks: Vec<String> = masks
            .iter()
            .map(|m| m.as_ref().trim().to_lowercase())
            .filter(|m| !m.is_empty())
            .collect();
        let compiled: Vec<Regex> = masks
            .iter()
            .filter_map(|mask| Regex::new(&wildcard_to_regex(mask).0).ok())
            .collect();
        (!compiled.is_empty()).then(|| Self {
            // 表示用。要素の境界は `compiled` 側が持つ（ここを `;` で再分割することは無い）。
            query: masks.join(";"),
            matcher: Matcher::Mask(compiled),
        })
    }

    /// trim 済みの入力そのもの（正規表現以外は小文字化済み。[`query`](Self::query) の
    /// フィールド注記を見よ）。
    pub fn query(&self) -> &str {
        &self.query
    }

    /// 表示名が該当するか。`name` は元の綴り、`name_lower` は小文字化済み——
    /// Substring / Mask は `name_lower` を見るが、Regex だけは元の綴りの `name` を見る
    /// （小文字化すると `(?-i)` と `[A-Z]` が死ぬ）。呼び出し側は**両方**渡すこと。
    pub fn matches(&self, name: &str, name_lower: &str) -> bool {
        match &self.matcher {
            Matcher::Substring => name_lower.contains(&self.query),
            Matcher::Mask(masks) => masks.iter().any(|mask| mask.is_match(name_lower)),
            Matcher::Regex(regex) => regex.is_match(name),
        }
    }
}

/// セミコロン区切りのマスク群を全体一致の正規表現へコンパイルする（#859）。
///
/// 空要素（`*.jpg;` の末尾や区切りの重複）は読み飛ばす。個々のマスクの解釈は一括リネームの
/// ワイルドカードモード（#936）と共通（[`wildcard_to_regex`]）。同変換は不正な文字集合を
/// リテラルへ倒すので `Regex::new` は事実上失敗しないが、万一失敗したマスクは無視する
/// （全滅した場合は [`NameMatcher::new`] が部分一致へフォールバックする）。
fn compile_masks(query: &str) -> Vec<Regex> {
    query
        .split(';')
        .map(str::trim)
        .filter(|mask| !mask.is_empty())
        .filter_map(|mask| Regex::new(&wildcard_to_regex(mask).0).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生入力から照合器を作り、元の綴りの名前に対して判定する（小文字化は内部で行う）。
    fn matches(input: &str, name: &str) -> bool {
        let lower = name.to_lowercase();
        NameMatcher::parse(input)
            .expect("空でない入力")
            .matches(name, &lower)
    }

    #[test]
    fn is_mask_is_the_single_trigger() {
        assert!(is_mask("*.txt"));
        assert!(is_mask("a?b"));
        assert!(!is_mask("[2024]report"));
        assert!(!is_mask("plain"));
        assert!(!is_mask(""));
    }

    #[test]
    fn blank_input_yields_no_matcher() {
        assert!(NameMatcher::parse("").is_none());
        assert!(NameMatcher::parse("   ").is_none());
    }

    #[test]
    fn query_is_trimmed_and_lowercased() {
        let m = NameMatcher::parse("  *.TXT  ").expect("空でない入力");
        assert_eq!(m.query(), "*.txt");
    }

    #[test]
    fn plain_input_matches_as_substring() {
        // `*` / `?` を含まない入力は部分一致（#642 の従来挙動）。
        assert!(matches("report", "monthly_report.txt"));
        assert!(!matches("report", "notes.txt"));
    }

    #[test]
    fn wildcard_input_matches_whole_name() {
        // `*` / `?` を含めばマスクの全体一致（#859）。
        assert!(matches("*.txt", "notes.txt"));
        assert!(!matches("*.txt", "notes.txt.bak"));
        assert!(matches("?.txt", "a.txt"));
        assert!(!matches("?.txt", "ab.txt"));
    }

    #[test]
    fn semicolon_separated_masks_are_ored() {
        assert!(matches("*.jpg;*.png", "photo.jpg"));
        assert!(matches("*.jpg;*.png", "photo.png"));
        assert!(!matches("*.jpg;*.png", "photo.gif"));
        // 空要素・前後の空白は読み飛ばす。
        assert!(matches(" *.jpg ; ; *.png ;", "photo.png"));
    }

    #[test]
    fn matching_is_case_insensitive() {
        // 照合語は小文字化され、照合相手も小文字化済みの名前を受け取る前提。
        assert!(matches("*.TXT", "notes.txt"));
        assert!(matches("REPORT", "monthly_report.txt"));
    }

    #[test]
    fn brackets_alone_stay_substring() {
        // 角括弧だけの入力を文字集合と読むと、そういう名前のファイルを探せなくなる。
        assert!(matches("[2024]report", "x[2024]report.txt"));
    }

    #[test]
    fn parse_masks_forces_whole_name_match() {
        let m = NameMatcher::parse_masks("desktop.ini").expect("空でない入力");
        assert!(m.matches("desktop.ini", "desktop.ini"));
        assert!(!m.matches("xdesktop.ini.bak", "xdesktop.ini.bak"));

        let m = NameMatcher::parse_masks("Thumbs.db;*.tmp").expect("空でない入力");
        assert!(m.matches("thumbs.db", "thumbs.db"));
        assert!(m.matches("a.tmp", "a.tmp"));
        assert!(!m.matches("thumbs.db.bak", "thumbs.db.bak"));

        assert!(NameMatcher::parse_masks("  ").is_none());
        assert!(NameMatcher::parse_masks(";;").is_none());
    }

    #[test]
    fn from_masks_keeps_element_boundaries() {
        // `a;b` は Windows で有効なファイル名。要素の中の `;` を区切りに読むと、その名前を
        // 隠せずに無関係な `a` と `b` を隠す（PR#2158 レビュー P2）。
        let m = NameMatcher::from_masks(&["a;b", " *.TMP "]).expect("空でない入力");
        assert!(m.matches("a;b", "a;b"));
        assert!(!m.matches("a", "a"));
        assert!(!m.matches("b", "b"));
        assert!(m.matches("x.tmp", "x.tmp"));
        assert!(NameMatcher::from_masks::<&str>(&[]).is_none());
        assert!(NameMatcher::from_masks(&["  ", ""]).is_none());
    }

    #[test]
    fn regex_form_matches_the_original_name_anywhere() {
        // 固定していない限り部分一致だが、`^` は効く（大小混在の名前にも既定で当たる）。
        assert!(matches(r"m/^img\d+/", "IMG12.jpg"));
        assert!(!matches(r"m/^img\d+/", "x_img1.jpg"));
    }

    #[test]
    fn a_regex_can_opt_out_of_case_insensitivity() {
        // 小文字化済みの名前しか渡していなければ落ちるテスト（2 引数化を守る）。
        assert!(matches("m/(?-i)^IMG/", "IMG12.jpg"));
        assert!(!matches("m/(?-i)^IMG/", "img02.png"));
    }

    #[test]
    fn the_regex_form_wins_over_the_mask_triggers() {
        // `m/.*\.txt/` は `*` を含むが、マスクとして読まれない
        // （マスクなら全体一致で `a_report.txt.bak` には当たらないはず）。
        assert!(matches(r"m/.*\.txt/", "report.txt"));
        assert!(matches(r"m/.*\.txt/", "a_report.txt.bak"));
    }

    #[test]
    fn an_invalid_regex_falls_back_to_a_literal_substring() {
        assert!(matches!(
            NameMatcher::try_parse("m/[a-/"),
            Err(NamePatternError::InvalidRegex(_))
        ));
        // 全件一致にも条件なしにもならず、書いたとおりの文字列の部分一致へ倒れる
        // （`matches` ヘルパーは `NameMatcher::parse` が `Some` を返すことを前提にしている）。
        assert!(matches("m/[a-/", "x m/[a-/ y"));
        assert!(!matches("m/[a-/", "report.txt"));
    }

    #[test]
    fn an_unterminated_regex_falls_back_too() {
        // `NameMatcher` は `Debug` を持たないので `unwrap_err` は使えない
        // （`Ok` 側の値を表示できず要求を満たせない）。`.err()` で `Option<NamePatternError>`
        // へ落としてから比べる。
        assert_eq!(
            NameMatcher::try_parse("m/^img").err(),
            Some(NamePatternError::UnterminatedRegex)
        );
        assert_eq!(
            NameMatcher::try_parse("m/").err(),
            Some(NamePatternError::UnterminatedRegex)
        );
        assert_eq!(
            NameMatcher::try_parse("m//").err(),
            Some(NamePatternError::EmptyRegex)
        );
        // 部分一致へ倒れる（`m/^img` という文字列そのものを探す）。
        assert!(matches("m/^img", "x m/^img y"));
        assert!(!matches("m/^img", "image.jpg"));
    }

    #[test]
    fn a_broken_regex_with_a_mask_trigger_still_falls_back_to_a_substring() {
        // `m/*.txt` は閉じが無く、しかも `*` を含む。フォールバックを `NameMatcher::new`
        // 経由で組むとマスク（全体一致）に読まれ、`m/a.txt` のような無関係な名前に当たる。
        assert!(matches("m/*.txt", "x m/*.txt y"));
        assert!(!matches("m/*.txt", "m/a.txt"));
        assert!(!matches("m/*.txt", "a.txt"));
    }

    #[test]
    fn is_regex_is_the_routing_trigger() {
        assert!(is_regex("m/^r/"));
        assert!(is_regex("  m/^r/  "), "trim してから判定する");
        assert!(!is_regex("m"));
        assert!(!is_regex("*.txt"));
        assert!(!is_regex(""));
    }

    #[test]
    fn mask_only_parsers_do_not_read_the_regex_form() {
        // 設定の器（常時非表示パターン）は `m/` で始まる名前そのものを隠せる必要がある。
        let m = NameMatcher::parse_masks("m/^img/").expect("空でない入力");
        assert!(m.matches("m/^img/", "m/^img/"));
        assert!(!m.matches("img1.jpg", "img1.jpg"));

        let m = NameMatcher::from_masks(&["m/^img/"]).expect("空でない入力");
        assert!(m.matches("m/^img/", "m/^img/"));
        assert!(!m.matches("img1.jpg", "img1.jpg"));
    }

    #[test]
    fn the_reason_line_is_taken_from_the_regex_error() {
        // regex クレートの書式そのもの（理由は最終行にある）。
        let raw = "regex parse error:\n    [a-\n    ^^\nerror: unclosed character class\n";
        assert_eq!(reason_of(raw), "error: unclosed character class");
        // 1 行しか無いメッセージはそのまま。
        assert_eq!(reason_of("boom"), "boom");
        // 空なら元の文字列へ落ちる（理由を失って空文字を出さない）。
        assert_eq!(reason_of("   "), "   ");
    }
}
