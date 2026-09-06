//! プレビュー本文の検索（#1362）。
//!
//! 本文は読み取り専用の EDIT 子ウィンドウ（[`super::text_body`]）に載っており、選択範囲の指定
//! （`EM_SETSEL`）とキャレット位置の取得（`EM_GETSEL`）は **UTF-16 コード単位のオフセット**で
//! 行う。いっぽう本文を保持しているのは Rust の `String`（UTF-8）なので、両者の間には
//! 「何バイト目」ではなく「何 UTF-16 単位目」という変換が必ず要る。
//!
//! そこでこのモジュールは Win32 に一切触れず、**`&str` を受けて UTF-16 オフセットを返す**
//! 純関数だけを置く。オフセットの数え方を 1 か所に閉じ込めることで、サロゲートペア（絵文字等）を
//! 含む本文でも選択範囲が 1 文字ぶんずれない。
//!
//! ## 大文字小文字の畳み込み
//!
//! 照合は大文字小文字を無視する。畳み込みは [`fold`] の **1 文字 → 1 文字**で、`ß` → `ss` の
//! ような多文字展開は行わない。多文字へ展開するとオフセットの対応が 1 対 1 でなくなり、
//! 「畳み込んだ後の位置」から「元の本文での位置」を引き直せなくなるためである（そこまで要る
//! なら畳み込み後の各文字が元の何文字に対応するかの表を別に持つことになる）。

/// 本文中の一致 1 件。位置は本文先頭からの **UTF-16 コード単位**で数える。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextMatch {
    /// 一致の開始位置（UTF-16 単位）。
    pub start: u32,
    /// 一致の終端位置（UTF-16 単位・この位置は含まない）。
    pub end: u32,
}

/// 照合用に 1 文字を畳み込む。`char::to_lowercase` が複数文字を返す場合は先頭だけを採る
/// （モジュール冒頭「大文字小文字の畳み込み」参照）。
fn fold(c: char) -> char {
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        // 1 文字に畳み込めたときだけ採用する。多文字へ展開する文字は元の文字のまま比較する
        // （`ß` は `ß` としか一致しない）。
        (Some(first), None) => first,
        _ => c,
    }
}

/// `haystack` の中から `needle` に一致する箇所を先頭から順に返す（大文字小文字は無視）。
///
/// 重なりは取らない。`"aa"` を `"aaa"` から探すと、返るのは先頭の 1 件だけである
/// （エディタの「すべて検索」と同じ数え方）。`needle` が空なら空の並びを返す。
pub fn find_matches(haystack: &str, needle: &str) -> Vec<TextMatch> {
    if needle.is_empty() {
        return Vec::new();
    }
    // 本文を「畳み込んだ文字」と「その文字までの UTF-16 オフセット」の 2 本に開く。
    // オフセット表は末尾（本文全体の長さ）まで持つので、一致の終端を `offsets[i + pat.len()]`
    // で引ける。
    let folded: Vec<char> = haystack.chars().map(fold).collect();
    let mut offsets: Vec<u32> = Vec::with_capacity(folded.len() + 1);
    let mut off: u32 = 0;
    for c in haystack.chars() {
        offsets.push(off);
        off += c.len_utf16() as u32;
    }
    offsets.push(off);

    let pat: Vec<char> = needle.chars().map(fold).collect();
    if pat.len() > folded.len() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut i = 0usize;
    let last = folded.len() - pat.len();
    while i <= last {
        if folded[i..i + pat.len()] == pat[..] {
            out.push(TextMatch {
                start: offsets[i],
                end: offsets[i + pat.len()],
            });
            // 重なりを取らないので、一致した長さぶん進める。
            i += pat.len();
        } else {
            i += 1;
        }
    }
    out
}

/// `caret`（UTF-16 オフセット）以降で最初の一致の添字。無ければ先頭へ折り返す。
///
/// 候補が空なら `None`。`caret` には「いま選択されている範囲の開始位置 + 1」ではなく
/// **開始位置そのもの**を渡してよい形にはしていない——同じ位置に留まり続けるためである。
/// 呼び出し側は「次を探す」なら現在の一致の**終端**を渡す。
pub fn next_index(matches: &[TextMatch], caret: u32) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(
        matches
            .iter()
            .position(|m| m.start >= caret)
            // 末尾より後ろなら先頭へ折り返す。
            .unwrap_or(0),
    )
}

/// `caret`（UTF-16 オフセット）より前で最後の一致の添字。無ければ末尾へ折り返す。
///
/// 呼び出し側は「前を探す」なら現在の一致の**開始位置**を渡す（自分自身は候補に入らない）。
pub fn prev_index(matches: &[TextMatch], caret: u32) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(
        matches
            .iter()
            .rposition(|m| m.start < caret)
            // 先頭より前なら末尾へ折り返す。
            .unwrap_or(matches.len() - 1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(matches: &[TextMatch]) -> Vec<(u32, u32)> {
        matches.iter().map(|m| (m.start, m.end)).collect()
    }

    #[test]
    fn empty_needle_matches_nothing() {
        assert!(find_matches("abc", "").is_empty());
    }

    #[test]
    fn needle_longer_than_haystack_matches_nothing() {
        assert!(find_matches("ab", "abc").is_empty());
    }

    #[test]
    fn matches_are_reported_in_order_with_utf16_offsets() {
        assert_eq!(
            spans(&find_matches("foo bar foo", "foo")),
            vec![(0, 3), (8, 11)]
        );
    }

    #[test]
    fn matching_ignores_letter_case_on_both_sides() {
        assert_eq!(spans(&find_matches("Foo FOO foo", "fOo")).len(), 3);
    }

    /// サロゲートペア（UTF-8 で 4 バイト・UTF-16 で 2 単位）を跨ぐとオフセットがずれる。
    /// **バイト位置をそのまま `EM_SETSEL` へ渡すと選択が本文の別の場所に付く**ので、
    /// ここが UTF-16 で数えられていることを固定する。
    #[test]
    fn offsets_count_utf16_units_not_bytes() {
        // 絵文字 2 つ（各 UTF-16 で 2 単位）の後ろに "ab"。
        let hay = "\u{1F600}\u{1F600}ab";
        assert_eq!(hay.len(), 4 + 4 + 2, "UTF-8 では 10 バイト");
        assert_eq!(spans(&find_matches(hay, "ab")), vec![(4, 6)]);
    }

    /// 絵文字そのものを探す場合も、一致の幅が UTF-16 単位（2）で返る。
    #[test]
    fn a_surrogate_pair_needle_spans_two_units() {
        assert_eq!(
            spans(&find_matches("x\u{1F600}y", "\u{1F600}")),
            vec![(1, 3)]
        );
    }

    /// 重なりは取らない。`"aaa"` から `"aa"` は 1 件だけ。
    #[test]
    fn matches_do_not_overlap() {
        assert_eq!(spans(&find_matches("aaa", "aa")), vec![(0, 2)]);
        assert_eq!(spans(&find_matches("aaaa", "aa")), vec![(0, 2), (2, 4)]);
    }

    #[test]
    fn a_match_at_the_very_end_is_found() {
        assert_eq!(spans(&find_matches("xxfoo", "foo")), vec![(2, 5)]);
    }

    /// 多文字へ展開する文字は畳み込まず、元の文字のまま比較する（`ß` は `ss` に一致しない）。
    #[test]
    fn multi_char_lowercase_expansions_are_not_folded() {
        assert!(find_matches("stra\u{00DF}e", "ss").is_empty());
        assert_eq!(
            spans(&find_matches("stra\u{00DF}e", "\u{00DF}")),
            vec![(4, 5)]
        );
    }

    #[test]
    fn next_and_prev_are_none_without_matches() {
        assert_eq!(next_index(&[], 0), None);
        assert_eq!(prev_index(&[], 0), None);
    }

    #[test]
    fn next_takes_the_first_match_at_or_after_the_caret() {
        let m = find_matches("foo bar foo", "foo");
        assert_eq!(next_index(&m, 0), Some(0));
        assert_eq!(next_index(&m, 1), Some(1));
        assert_eq!(next_index(&m, 8), Some(1));
    }

    /// 末尾を越えたら先頭へ、先頭より前なら末尾へ折り返す（両方向の巡回）。
    #[test]
    fn next_and_prev_wrap_around_the_ends() {
        let m = find_matches("foo bar foo", "foo");
        assert_eq!(next_index(&m, 9), Some(0), "末尾を越えたら先頭へ");
        assert_eq!(prev_index(&m, 0), Some(1), "先頭より前なら末尾へ");
    }

    #[test]
    fn prev_takes_the_last_match_before_the_caret() {
        let m = find_matches("foo bar foo", "foo");
        assert_eq!(prev_index(&m, 8), Some(0));
        assert_eq!(prev_index(&m, 11), Some(1));
    }
}
