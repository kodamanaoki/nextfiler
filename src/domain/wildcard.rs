//! ワイルドカードパターン（`*` / `?` / `[...]`）を正規表現へ変換する共通処理。
//!
//! 一括リネームの検索モード（#936）と即時フィルターのファイルマスク（#859）、検索語（#2217）が
//! 共用し、ワイルドカードの読み方をアプリ全体で 1 つに保つ（同じ `img[0-9]?.txt` がリネームと
//! フィルターで違う意味になると利用者が混乱するため）。

/// ワイルドカードパターンを正規表現へ変換し、`(正規表現, ワイルドカードの個数)` を返す。
///
/// - `*` → `(.*)`、`?` → `(.)`：置換側から位置参照できるようキャプチャにする。
///   一致判定だけの用途（フィルター）はキャプチャを使わず個数も無視してよい。
/// - `[...]` → 文字集合（非キャプチャ）。先頭の `!` / `^` は否定。閉じ `]` が無い場合と、
///   中身が正規表現の文字集合として成立しない場合（`[9-0]` のような逆順レンジ）は
///   `[` をリテラルとして扱う（利用者がエラーで詰まるより、素直に literal 検索にする）。
/// - それ以外の文字は [`regex::escape`] でリテラル化する。
/// - 全体を `^...$` でアンカーし、**対象文字列の全体一致**とする。部分一致にすると `*` が
///   空文字にも一致して末尾に余分な置換が入る等、直感に反する結果になるため。
pub fn wildcard_to_regex(pattern: &str) -> (String, usize) {
    let mut out = String::from("^");
    let mut groups = 0usize;
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                out.push_str("(.*)");
                groups += 1;
                i += 1;
            }
            '?' => {
                out.push_str("(.)");
                groups += 1;
                i += 1;
            }
            '[' => match parse_char_class(&chars, i) {
                Some((class, next)) => {
                    out.push_str(&class);
                    i = next;
                }
                None => {
                    out.push_str(&regex::escape("["));
                    i += 1;
                }
            },
            c => {
                out.push_str(&regex::escape(&c.to_string()));
                i += 1;
            }
        }
    }
    out.push('$');
    (out, groups)
}

/// `chars[start]` が `[` のとき、対応する `]` までを正規表現の文字集合へ変換し、
/// `(変換結果, 次に読む位置)` を返す。閉じられていない場合と、変換結果が正規表現として
/// 成立しない場合は `None`（呼び出し側は `[` をリテラルへフォールバックする）。
///
/// 集合内では `*` / `?` はワイルドカードではなくその文字自身を意味する（glob 慣習）。
/// `\` と `^` と `]` は正規表現側で意味を持つためエスケープする。
///
/// 中身は素通しなので `[9-0]` のような**逆順レンジ**は正規表現としてコンパイルに失敗する。
/// ワイルドカードしか知らない利用者に `invalid character class range` のような正規表現の
/// 内部用語を見せないため、ここで試験コンパイルして弾き、未閉じ `[` と同じリテラル扱いに
/// 揃える。パターンは常に短くコンパイル自体は軽いので、入力ごとに実行して問題ない。
fn parse_char_class(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = start + 1;
    let mut negated = false;
    if matches!(chars.get(i), Some('!') | Some('^')) {
        negated = true;
        i += 1;
    }
    let body_start = i;
    // 先頭の `]` は文字として扱う（glob 慣習）。
    if chars.get(i) == Some(&']') {
        i += 1;
    }
    while i < chars.len() && chars[i] != ']' {
        i += 1;
    }
    if i >= chars.len() {
        return None; // 閉じていない
    }
    let mut class = String::from("[");
    if negated {
        class.push('^');
    }
    for &c in &chars[body_start..i] {
        match c {
            '\\' | '^' | ']' | '[' => {
                class.push('\\');
                class.push(c);
            }
            other => class.push(other),
        }
    }
    class.push(']');
    // 文字集合単体でコンパイルできなければ、この `[` は集合として使えない。
    if regex::Regex::new(&class).is_err() {
        return None;
    }
    Some((class, i + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// パターンを組み立てて `input` に一致するかを見る（キャプチャ個数は無視）。
    fn matches(pattern: &str, input: &str) -> bool {
        let (re, _) = wildcard_to_regex(pattern);
        regex::Regex::new(&re).unwrap().is_match(input)
    }

    #[test]
    fn star_matches_any_run_including_empty() {
        assert!(matches("*.txt", "a.txt"));
        assert!(matches("*.txt", ".txt"));
        assert!(!matches("*.txt", "a.txt.bak"));
    }

    #[test]
    fn question_matches_exactly_one_char() {
        assert!(matches("?.txt", "a.txt"));
        assert!(!matches("?.txt", "ab.txt"));
        assert!(!matches("?.txt", ".txt"));
    }

    #[test]
    fn pattern_is_anchored_to_whole_input() {
        assert!(matches("img", "img"));
        assert!(!matches("img", "img2"));
        assert!(!matches("img", "myimg"));
    }

    #[test]
    fn char_class_and_negation_are_honored() {
        assert!(matches("img[0-9].txt", "img3.txt"));
        assert!(!matches("img[0-9].txt", "imgx.txt"));
        assert!(matches("img[!0-9].txt", "imgx.txt"));
        assert!(!matches("img[!0-9].txt", "img3.txt"));
    }

    #[test]
    fn unclosed_class_is_literal() {
        assert!(matches("a[b", "a[b"));
        assert!(!matches("a[b", "ab"));
    }

    #[test]
    fn invalid_class_range_falls_back_to_literal() {
        assert!(matches("img[9-0].txt", "img[9-0].txt"));
        assert!(!matches("img[9-0].txt", "img5.txt"));
    }

    #[test]
    fn regex_metacharacters_are_escaped() {
        assert!(matches("a.b", "a.b"));
        assert!(!matches("a.b", "axb"));
        assert!(matches("(x)+", "(x)+"));
    }

    #[test]
    fn group_count_follows_wildcard_occurrences() {
        assert_eq!(wildcard_to_regex("plain").1, 0);
        assert_eq!(wildcard_to_regex("*_*").1, 2);
        assert_eq!(wildcard_to_regex("?*?").1, 3);
        // 文字集合はキャプチャにしない。
        assert_eq!(wildcard_to_regex("[0-9]*").1, 1);
    }
}
