//! 表示名の照合規則（#642 / #859 / #860）。
//!
//! 即時フィルター（#642 / #859）とパターン一括マーク（#860）、検索の `term`（#2217、
//! `SearchMatcher` が委ねる）が共用する。入力に `*` / `?` が含まれるかで「ワイルドカードマスクの
//! 全体一致」と「部分一致」を自動で切り替え、`;` 区切りの複数マスクを OR で判定する。
//!
//! フィルターとマークで別々に持つと、同じ `img[0-9]?.txt` が「絞り込みでは残るのにマークは
//! 付かない」といった食い違いを生む。読み方をこの 1 か所に固定して、利用者から見た
//! パターンの意味をアプリ全体で 1 つに保つ（個々のワイルドカードの解釈自体は、一括リネーム
//! （#936）とも共通の [`wildcard_to_regex`] が持つ）。

use crate::domain::wildcard::wildcard_to_regex;
use regex::Regex;

/// 照合方法（#642 / #859）。入力に `*` か `?` が含まれるかで自動的に切り替わる。
enum Matcher {
    /// 部分一致（#642, 従来）。照合語は [`NameMatcher::query`] をそのまま使う。
    /// `report` と打てば `monthly_report.txt` も該当する。
    Substring,
    /// ワイルドカードマスクの**全体一致**（#859）。`*.txt` は拡張子 txt のみに絞る。
    /// `*.jpg;*.png` のようにセミコロンで区切った複数マスクは OR で、いずれかに
    /// 一致すれば該当する。
    Mask(Vec<Regex>),
}

/// マスクとして解釈する目印。`*` / `?` のどちらかを含めばマスク（全体一致）、含まなければ
/// 部分一致。角括弧だけでは切り替えない（理由は [`NameMatcher::new`]）。
/// 検索側（`SearchQuery::server_search_needle` / Everything の `supports_query`）も
/// 「マスクかどうか」をこの 1 か所で判断する（#2217）。
pub const MASK_TRIGGERS: [char; 2] = ['*', '?'];

/// 入力がマスクとして読まれるか（[`MASK_TRIGGERS`] を含むか）。
pub fn is_mask(input: &str) -> bool {
    input.contains(MASK_TRIGGERS)
}

/// 表示名に対する照合器（#642 / #859 / #860）。
pub struct NameMatcher {
    /// trim + 小文字化した入力そのもの。照合相手の表示名も小文字化済みを前提とし、
    /// この形のまま突き合わせる。
    query: String,
    matcher: Matcher,
}

impl NameMatcher {
    /// 生の入力から照合器を作る。trim して空（空白のみを含む）なら `None`。
    ///
    /// 大文字小文字は無視するため、ここで小文字化して保持する。
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        (!trimmed.is_empty()).then(|| Self::new(trimmed.to_lowercase()))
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

    /// trim + 小文字化済みの入力そのもの。
    pub fn query(&self) -> &str {
        &self.query
    }

    /// 小文字化済みの表示名 `name_lower` が該当するか。
    pub fn matches(&self, name_lower: &str) -> bool {
        match &self.matcher {
            Matcher::Substring => name_lower.contains(&self.query),
            Matcher::Mask(masks) => masks.iter().any(|mask| mask.is_match(name_lower)),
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

    /// 生入力から照合器を作り、小文字化済みの名前に対して判定する。
    fn matches(input: &str, name_lower: &str) -> bool {
        NameMatcher::parse(input)
            .expect("空でない入力")
            .matches(name_lower)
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
        assert!(m.matches("desktop.ini"));
        assert!(!m.matches("xdesktop.ini.bak"));

        let m = NameMatcher::parse_masks("Thumbs.db;*.tmp").expect("空でない入力");
        assert!(m.matches("thumbs.db"));
        assert!(m.matches("a.tmp"));
        assert!(!m.matches("thumbs.db.bak"));

        assert!(NameMatcher::parse_masks("  ").is_none());
        assert!(NameMatcher::parse_masks(";;").is_none());
    }

    #[test]
    fn from_masks_keeps_element_boundaries() {
        // `a;b` は Windows で有効なファイル名。要素の中の `;` を区切りに読むと、その名前を
        // 隠せずに無関係な `a` と `b` を隠す（PR#2158 レビュー P2）。
        let m = NameMatcher::from_masks(&["a;b", " *.TMP "]).expect("空でない入力");
        assert!(m.matches("a;b"));
        assert!(!m.matches("a"));
        assert!(!m.matches("b"));
        assert!(m.matches("x.tmp"));
        assert!(NameMatcher::from_masks::<&str>(&[]).is_none());
        assert!(NameMatcher::from_masks(&["  ", ""]).is_none());
    }
}
