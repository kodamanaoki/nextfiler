//! Search in the preview body (#1362).
//!
//! The body sits in a read-only EDIT child window ([`super::text_body`]), and specifying the
//! selection range (`EM_SETSEL`) and getting the caret position (`EM_GETSEL`) are done in
//! **UTF-16 code unit offsets**. Meanwhile what holds the body is a Rust `String` (UTF-8), so a
//! conversion between the two — not "which byte" but "which UTF-16 unit" — is always required.
//!
//! So this module does not touch Win32 at all and holds only pure functions that **take a `&str`
//! and return UTF-16 offsets**. By confining how offsets are counted to one place, the selection
//! range does not shift by even one character in a body that contains surrogate pairs (emoji and
//! the like).
//!
//! ## The table is built only once per body (#2002)
//!
//! Matching needs two things: "the sequence of case-folded characters" and "the UTF-16 offset up
//! to each character" ([`BodyIndex`]). At the time of #1362 these were rebuilt on every keystroke,
//! but once the body could grow up to [`TEXT_PREVIEW_FULL_LIMIT_BYTES`], that became a
//! per-keystroke cost — measured at **59 ms to rebuild for an 8MiB body versus 8.4 ms for the scan
//! alone** (release). So the table is built only when the body changes, and a change of the word
//! runs only the scan ([`BodyIndex::find`]).
//!
//! The table holds 8 bytes per character of the body (`char` 4B + `u32` 4B). For a body made of
//! single-byte characters that is 8 times the plain text, and even for Japanese text in UTF-8
//! (3 bytes per character) it is 2.7 times, so **it is not kept resident; it is held only while
//! the find bar is open** (the caller's responsibility).
//!
//! [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]: crate::application::preview::TEXT_PREVIEW_FULL_LIMIT_BYTES
//!
//! ## Case folding
//!
//! Matching ignores letter case. The folding of [`fold`] is **1 character → 1 character**, and
//! multi-character expansions such as `ß` → `ss` are not done. Expanding to several characters
//! would make the offset correspondence no longer one to one, and the "position in the original
//! body" could not be looked up again from the "position after folding" (to go that far, a
//! separate table of how many original characters each folded character corresponds to would be
//! needed).

/// One match in the body. The position is counted in **UTF-16 code units** from the start of the
/// body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextMatch {
    /// The start position of the match (UTF-16 units).
    pub start: u32,
    /// The end position of the match (UTF-16 units; this position is not included).
    pub end: u32,
}

/// Case-folds one character for matching. When `char::to_lowercase` returns several characters,
/// only the first is taken (see "Case folding" at the top of the module).
fn fold(c: char) -> char {
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        // Adopted only when it folds to a single character. A character that expands to several
        // characters is compared as the original character (`ß` matches only `ß`).
        (Some(first), None) => first,
        _ => c,
    }
}

/// A table that opens one body into a form that can be matched (#2002). It is not rebuilt when the
/// word changes.
///
/// **The body it was built from and the body shown in the EDIT must be identical** (#1362). If
/// they drift apart, the selection lands in a different place in the body, so the caller builds
/// it only from the single normalized body (the return value of
/// [`super::text_body::to_edit_text`]).
pub struct BodyIndex {
    /// The sequence of case-folded characters (matching is done on this).
    folded: Vec<char>,
    /// The UTF-16 offset up to each character. It **also holds the length of the whole body at the
    /// end**, so the end of a match can be looked up with `offsets[i + pat.len()]`.
    offsets: Vec<u32>,
}

impl BodyIndex {
    /// Builds the table from the body. The cost is proportional to the length of the body
    /// (measured 7.4 ms/MiB, release).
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

    /// Returns the places that match `needle` in order from the start (letter case is ignored).
    ///
    /// Overlaps are not taken. Searching for `"aa"` in `"aaa"` returns only the first one (the same
    /// way of counting as an editor's "find all"). If `needle` is empty it returns an empty
    /// sequence.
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
                // Overlaps are not taken, so advance by the matched length.
                i += pat.len();
            } else {
                i += 1;
            }
        }
        out
    }
}

/// Returns the places in `haystack` that match `needle` in order from the start (letter case is
/// ignored).
///
/// A form that searches only once without keeping a table. **The product side does not use it**
/// (`#[cfg(test)]`) — every call pays the cost of [`BodyIndex::build`], so the search at runtime
/// carries a [`BodyIndex`] around (in the measurement of #2002, 59 ms versus 8.4 ms for 8MiB). It
/// remains here as the **control** for measuring that "reusing the table does not change the
/// result".
#[cfg(test)]
fn find_matches(haystack: &str, needle: &str) -> Vec<TextMatch> {
    if needle.is_empty() {
        return Vec::new();
    }
    BodyIndex::build(haystack).find(needle)
}

/// The index of the first match at or after `caret` (a UTF-16 offset). Wraps to the start if there
/// is none.
///
/// `None` if the candidates are empty. It is not shaped so that `caret` may be given **the start
/// position itself** rather than "the start of the currently selected range + 1" — because that
/// would keep it on the same position. To "search for the next one", the caller passes the **end**
/// of the current match.
pub fn next_index(matches: &[TextMatch], caret: u32) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(
        matches
            .iter()
            .position(|m| m.start >= caret)
            // Wrap to the start if it is past the end.
            .unwrap_or(0),
    )
}

/// The index of the last match before `caret` (a UTF-16 offset). Wraps to the end if there is
/// none.
///
/// To "search for the previous one", the caller passes the **start position** of the current match
/// (the match itself is not a candidate).
pub fn prev_index(matches: &[TextMatch], caret: u32) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(
        matches
            .iter()
            .rposition(|m| m.start < caret)
            // Wrap to the end if it is before the start.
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

    /// Offsets drift when a surrogate pair (4 bytes in UTF-8, 2 units in UTF-16) is crossed.
    /// **Passing a byte position as is to `EM_SETSEL` puts the selection in a different place in
    /// the body**, so this pins down that counting here is done in UTF-16.
    #[test]
    fn offsets_count_utf16_units_not_bytes() {
        // "ab" after two emoji (2 units each in UTF-16).
        let hay = "\u{1F600}\u{1F600}ab";
        assert_eq!(hay.len(), 4 + 4 + 2, "10 bytes in UTF-8");
        assert_eq!(spans(&find_matches(hay, "ab")), vec![(4, 6)]);
    }

    /// Even when searching for the emoji itself, the width of the match comes back in UTF-16 units
    /// (2).
    #[test]
    fn a_surrogate_pair_needle_spans_two_units() {
        assert_eq!(
            spans(&find_matches("x\u{1F600}y", "\u{1F600}")),
            vec![(1, 3)]
        );
    }

    /// Overlaps are not taken. `"aa"` in `"aaa"` is only one match.
    #[test]
    fn matches_do_not_overlap() {
        assert_eq!(spans(&find_matches("aaa", "aa")), vec![(0, 2)]);
        assert_eq!(spans(&find_matches("aaaa", "aa")), vec![(0, 2), (2, 4)]);
    }

    #[test]
    fn a_match_at_the_very_end_is_found() {
        assert_eq!(spans(&find_matches("xxfoo", "foo")), vec![(2, 5)]);
    }

    /// A character that expands to several characters is not folded and is compared as the
    /// original character (`ß` does not match `ss`).
    #[test]
    fn multi_char_lowercase_expansions_are_not_folded() {
        assert!(find_matches("stra\u{00DF}e", "ss").is_empty());
        assert_eq!(
            spans(&find_matches("stra\u{00DF}e", "\u{00DF}")),
            vec![(4, 5)]
        );
    }

    /// **Reusing the table does not change the result** (#2002). The runtime shape is querying the
    /// same table many times with different words, so this pins down that it agrees with the
    /// one-shot [`find_matches`].
    ///
    /// That the table is not rebuilt when the word changes is not guaranteed by the type (`find`
    /// takes `&self`), so what is checked here is the other half: "it does not break when reused".
    #[test]
    fn a_reused_index_answers_the_same_as_a_one_shot_search() {
        let hay = "Foo bar \u{1F600}foo BAR foo";
        let index = BodyIndex::build(hay);
        for needle in ["foo", "BAR", "\u{1F600}", "zzz", ""] {
            assert_eq!(
                spans(&index.find(needle)),
                spans(&find_matches(hay, needle)),
                "reusing the table and the one-shot search disagree for the word {needle:?}"
            );
        }
    }

    /// Building a table over an empty body does not crash (the offset table has just the one
    /// trailing entry).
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

    /// Past the end it wraps to the start, and before the start it wraps to the end (cycling in
    /// both directions).
    #[test]
    fn next_and_prev_wrap_around_the_ends() {
        let m = find_matches("foo bar foo", "foo");
        assert_eq!(
            next_index(&m, 9),
            Some(0),
            "past the end wraps to the start"
        );
        assert_eq!(
            prev_index(&m, 0),
            Some(1),
            "before the start wraps to the end"
        );
    }

    #[test]
    fn prev_takes_the_last_match_before_the_caret() {
        let m = find_matches("foo bar foo", "foo");
        assert_eq!(prev_index(&m, 8), Some(0));
        assert_eq!(prev_index(&m, 11), Some(1));
    }
}
