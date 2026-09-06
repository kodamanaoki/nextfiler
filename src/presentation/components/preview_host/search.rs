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
//! ## 表は本文ごとに 1 度だけ組む（#2002）
//!
//! 照合には「畳み込んだ文字の並び」と「各文字までの UTF-16 オフセット」の 2 本が要る
//! （[`BodyIndex`]）。#1362 の時点ではこれを打鍵のたびに組み直していたが、本文が
//! [`TEXT_PREVIEW_FULL_LIMIT_BYTES`] まで伸びうるようになると、そこが打鍵ごとの費用として
//! 効いてくる——実測で **8MiB の本文なら組み直しに 59 ms、走査だけなら 8.4 ms**（release）。
//! そこで表は本文が変わったときだけ組み、語の変更では走査（[`BodyIndex::find`]）だけを回す。
//!
//! 表は本文 1 文字あたり 8 バイト（`char` 4B + `u32` 4B）を持つ。1 バイト文字ばかりの本文なら
//! 素の 8 倍、日本語の UTF-8（1 文字 3 バイト）でも 2.7 倍になるので、**常駐させず、検索バーを
//! 開いている間だけ持つ**（呼び出し側の責任）。
//!
//! [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]: crate::application::preview::TEXT_PREVIEW_FULL_LIMIT_BYTES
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

/// 本文 1 本を照合できる形に開いた表（#2002）。語が変わっても組み直さない。
///
/// **組んだときの本文と、EDIT に載っている本文は同一でなければならない**（#1362）。ここが
/// ずれると選択が本文の別の場所に付くので、呼び出し側は正規化済みの 1 本
/// （[`super::text_body::to_edit_text`] の戻り値）からだけ組む。
pub struct BodyIndex {
    /// 畳み込んだ文字の並び（照合はこの上で行う）。
    folded: Vec<char>,
    /// 各文字までの UTF-16 オフセット。**末尾に本文全体の長さも持つ**ので、一致の終端を
    /// `offsets[i + pat.len()]` で引ける。
    offsets: Vec<u32>,
}

impl BodyIndex {
    /// 本文から表を組む。費用は本文の長さに比例する（実測 7.4 ms/MiB, release）。
    pub fn build(haystack: &str) -> Self {
        let folded: Vec<char> = haystack.chars().map(fold).collect();
        let mut offsets: Vec<u32> = Vec::with_capacity(folded.len() + 1);
        let mut off: u32 = 0;
        for c in haystack.chars() {
            offsets.push(off);
            off += c.len_utf16() as u32;
        }
        offsets.push(off);
        Self { folded, offsets }
    }

    /// `needle` に一致する箇所を先頭から順に返す（大文字小文字は無視）。
    ///
    /// 重なりは取らない。`"aa"` を `"aaa"` から探すと、返るのは先頭の 1 件だけである
    /// （エディタの「すべて検索」と同じ数え方）。`needle` が空なら空の並びを返す。
    pub fn find(&self, needle: &str) -> Vec<TextMatch> {
        let pat: Vec<char> = needle.chars().map(fold).collect();
        if pat.is_empty() || pat.len() > self.folded.len() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0usize;
        let last = self.folded.len() - pat.len();
        while i <= last {
            if self.folded[i..i + pat.len()] == pat[..] {
                out.push(TextMatch {
                    start: self.offsets[i],
                    end: self.offsets[i + pat.len()],
                });
                // 重なりを取らないので、一致した長さぶん進める。
                i += pat.len();
            } else {
                i += 1;
            }
        }
        out
    }
}

/// `haystack` の中から `needle` に一致する箇所を先頭から順に返す（大文字小文字は無視）。
///
/// 表を持たずに 1 回だけ探す形。**製品側からは使わない**（`#[cfg(test)]`）——呼ぶたびに
/// [`BodyIndex::build`] ぶんの費用を払うので、実行時の検索は [`BodyIndex`] を持ち回る
/// （#2002 の実測で 8MiB なら 59 ms 対 8.4 ms）。ここに残しているのは
/// 「表を使い回しても結果が変わらない」を測るときの**対照**としてである。
#[cfg(test)]
fn find_matches(haystack: &str, needle: &str) -> Vec<TextMatch> {
    if needle.is_empty() {
        return Vec::new();
    }
    BodyIndex::build(haystack).find(needle)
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

    /// **表を使い回しても結果が変わらない**（#2002）。同じ表へ語を変えて何度も問い合わせる
    /// のが実行時の形なので、1 回だけ探す [`find_matches`] と一致することを固定する。
    ///
    /// 語を変えても表は組み直さない、を型で担保しているわけではない（`find` は `&self`）ので、
    /// ここで見るのは「使い回して壊れない」ことのほう。
    #[test]
    fn a_reused_index_answers_the_same_as_a_one_shot_search() {
        let hay = "Foo bar \u{1F600}foo BAR foo";
        let index = BodyIndex::build(hay);
        for needle in ["foo", "BAR", "\u{1F600}", "zzz", ""] {
            assert_eq!(
                spans(&index.find(needle)),
                spans(&find_matches(hay, needle)),
                "語 {needle:?} で表の使い回しと 1 回きりの探索が食い違う"
            );
        }
    }

    /// 空の本文へ表を組んでも落ちない（オフセット表は末尾の 1 個だけになる）。
    #[test]
    fn an_index_over_empty_text_finds_nothing() {
        let index = BodyIndex::build("");
        assert!(index.find("a").is_empty());
        assert!(index.find("").is_empty());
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
