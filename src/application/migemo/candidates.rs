//! Romaji query -> candidate set for prefix matching (#864).
//!
//! From `kessan`, builds `決算`, `けっさん` and `ケッサン` (the kanji word, the hiragana reading and the
//! katakana reading) and packs them into a form that can tell whether a display name starts with
//! any of them. C/Migemo folds the candidates into a regular expression, but what is needed here is
//! **only prefix matching**, so the candidates go into a set and the prefixes of the display name
//! are looked up in it. This is more direct than rebuilding a regular expression with thousands of
//! alternatives on every key press, and it avoids the construction cost of `regex`.
//!
//! For input whose candidates would swell too much (the single character `s` has a reading spread
//! over the whole `さ` row), no set is built. Jumping on candidates that are not narrowed down would
//! move the cursor to an item that looks unrelated to the user, so the matching is left to the
//! conventional ASCII prefix match alone.

use super::{MigemoDictionary, normalize_for_match};
use crate::domain::romaji;
use std::collections::{BTreeSet, HashSet};

/// The maximum number of candidates a candidate set may have.
///
/// Measured (yet-another-migemo-dict with 89,177 entries / migemo-dict-latest with 160,718
/// entries): the single-character reading `し` exceeds 14,000, while `けっ` stays at 168 and `しゃ` at 739.
///
/// The limit does **not** guarantee that migemo takes effect from the second character: a whole
/// syllable can be over it too (`か` has 12,268 candidates in yet-another-migemo-dict, #3063). Such
/// a query is reported as [`NoCandidates::TooBroad`] -- "undecided", not "no match" -- so that the
/// incremental search keeps it and lets the next character narrow it down.
pub const MAX_CANDIDATES: usize = 5000;

/// Why [`build`] produced no candidate set (#3063).
///
/// The two cases mean opposite things to the caller: [`Empty`](Self::Empty) is a real absence
/// (migemo has nothing to say about the query), while [`TooBroad`](Self::TooBroad) is a query that
/// migemo **could** match but has not narrowed down yet. Treating the latter as "no match" makes
/// the incremental search throw the query away right before the character that would narrow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCandidates {
    /// The candidates exceeded [`MAX_CANDIDATES`].
    TooBroad,
    /// Not a single candidate could be built (an empty query, or no reading for it).
    Empty,
}

/// A set of candidates to be matched against the prefix of a display name.
#[derive(Debug)]
pub struct CandidateSet {
    /// The lowercased candidates.
    words: HashSet<String>,
    /// The maximum number of characters of a candidate. Used as the upper bound of the length of
    /// the prefix cut out of a display name.
    max_chars: usize,
}

impl CandidateSet {
    /// Whether the display name starts with any of the candidates.
    ///
    /// `name_key` must be in the form that went through [`normalize_for_match`] (the candidates are
    /// held in the same form, so passing only one side raw would fail to match a decomposed
    /// dakuten).
    pub fn matches_prefix(&self, name_key: &str) -> bool {
        self.longest_at(name_key, 0).is_some()
    }

    /// From the start of `name_key[start..]`, returns the end byte position of the longest prefix
    /// contained in the candidates (#1469). Used in substring mode to measure the match length from
    /// a position in the middle.
    ///
    /// `start` must be a char boundary of `name_key`. Does not cut out more than
    /// [`max_chars`](Self::max_chars) characters (the same constraint as
    /// [`matches_prefix`](Self::matches_prefix)).
    pub fn longest_at(&self, name_key: &str, start: usize) -> Option<usize> {
        let mut longest = None;
        for (count, (idx, ch)) in name_key[start..].char_indices().enumerate() {
            if count >= self.max_chars {
                break;
            }
            let end = start + idx + ch.len_utf8();
            if self.words.contains(&name_key[start..end]) {
                longest = Some(end);
            }
        }
        longest
    }

    /// The number of candidates (for tests and diagnostics).
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Whether there are no candidates.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

/// Builds a candidate set from a romaji query.
///
/// Returns [`NoCandidates::TooBroad`] when the candidates exceed [`MAX_CANDIDATES`] and
/// [`NoCandidates::Empty`] when not a single one can be built.
pub fn build(query: &str, dict: &MigemoDictionary) -> Result<CandidateSet, NoCandidates> {
    let mut words: BTreeSet<String> = BTreeSet::new();

    for reading in romaji::to_readings(query) {
        // If an unsettled consonant remains, supplement it one kana at a time with the kana that
        // may follow it, and look those up. Looking up `kes` as just `け` would pull in `今日(けふ)`
        // too, which defeats the point of typing the `s`.
        //
        // The supplemented kana **include the sokuon (the small tsu)**. The `s` of `kes` is on the
        // way to `sa` (`けさ`) and at the same time the first `s` of `ssa` (`けっさ`); without it,
        // `決算(けっさん)` does not appear until `kessa` is typed -- from the user's point of view, the
        // behavior "it disappears when typed partway".
        let prefixes: Vec<String> = if reading.pending.is_empty() {
            vec![reading.kana.clone()]
        } else {
            romaji::kana_heads_for(&reading.pending)
                .into_iter()
                .chain(std::iter::once('っ'))
                .map(|head| format!("{}{head}", reading.kana))
                .collect()
        };

        for prefix in prefixes {
            if prefix.is_empty() {
                continue;
            }
            // Also make the reading itself (hiragana) and the katakana into candidates,
            // so that names not in the dictionary, such as `けっさん.txt`, are matched too.
            words.insert(prefix.clone());
            words.insert(to_katakana(&prefix));
            if words.len() > MAX_CANDIDATES {
                return Err(NoCandidates::TooBroad);
            }

            if !dict.collect_words(&prefix, MAX_CANDIDATES, &mut words) {
                return Err(NoCandidates::TooBroad);
            }
        }
    }

    if words.is_empty() {
        return Err(NoCandidates::Empty);
    }

    // Align the candidates to the same normal form as the display name ([`normalize_for_match`]).
    // The character-count limit is counted **after aligning** -- counting the decomposed form would
    // give a value longer than after composition and needlessly lengthen the scan (it never gets
    // shorter, so nothing is missed).
    let words: HashSet<String> = words.iter().map(|w| normalize_for_match(w)).collect();
    let max_chars = words.iter().map(|w| w.chars().count()).max().unwrap_or(0);
    Ok(CandidateSet { words, max_chars })
}

/// Maps hiragana to katakana. Anything other than hiragana passes through as is.
fn to_katakana(hiragana: &str) -> String {
    hiragana
        .chars()
        .map(|c| match c {
            // For hiragana U+3041..=U+3096, the katakana in the same order is 0x60 above.
            'ぁ'..='ゖ' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dict() -> MigemoDictionary {
        MigemoDictionary::parse(
            "けっさん\t決算\n\
             けっさく\t傑作\n\
             けふ\t今日\n\
             しゃしん\t写真\n\
             ほうこく\t報告\n",
        )
    }

    #[test]
    fn romaji_matches_kanji_name() {
        // The acceptance criterion itself: kessan matches `決算資料.xlsx`.
        let set = build("kessan", &sample_dict()).expect("the candidate set can be built");
        assert!(set.matches_prefix("決算資料.xlsx"));
        assert!(!set.matches_prefix("報告書.docx"));
    }

    #[test]
    fn romaji_matches_hiragana_and_katakana_names() {
        let set = build("kessan", &sample_dict()).unwrap();
        assert!(
            set.matches_prefix("けっさんしょ.txt"),
            "also matches hiragana names"
        );
        assert!(
            set.matches_prefix("ケッサン.txt"),
            "also matches katakana names"
        );
    }

    #[test]
    fn pending_consonant_narrows_the_reading() {
        // `kes` is `け` + the unsettled `s`. Look up only readings that continue with the `さ` row
        // (and the sokuon), and exclude `今日(けふ)`.
        let set = build("kes", &sample_dict()).unwrap();
        assert!(
            set.matches_prefix("決算資料.xlsx"),
            "`けっさん` is reached through `け` + the sokuon"
        );
        assert!(
            !set.matches_prefix("今日の予定.txt"),
            "`けふ` is in the `は` row, so it is not looked up with an unsettled s"
        );
    }

    #[test]
    fn pending_consonant_covers_the_geminate() {
        // Without supplementing the sokuon, `決算` does not appear until `kessa` is typed.
        // It must keep matching at the intermediate `kes` / `kess` as well.
        let dict = sample_dict();
        for query in ["kes", "kess", "kessa", "kessan"] {
            let set =
                build(query, &dict).unwrap_or_else(|_| panic!("{query} builds the candidate set"));
            assert!(
                set.matches_prefix("決算資料.xlsx"),
                "{query} already matches `決算資料.xlsx`"
            );
        }
    }

    #[test]
    fn matches_only_at_the_head() {
        // Incremental search is a prefix match. It must not match even when the text appears in the
        // middle of a name.
        let set = build("kessan", &sample_dict()).unwrap();
        assert!(!set.matches_prefix("2026年決算.xlsx"));
    }

    #[test]
    fn trailing_n_matches_both_readings() {
        // A trailing `n` can be a reading ending in `ん` or on the way to the `な` row (the 2
        // candidates on the romaji side).
        let dict = MigemoDictionary::parse("しん\t新\nしな\t品\n");
        let set = build("sin", &dict).unwrap();
        assert!(set.matches_prefix("新製品.txt"), "`しん` → `新`");
        assert!(set.matches_prefix("品質管理.txt"), "`しな` → `品`");
    }

    #[test]
    fn returns_too_broad_when_candidates_overflow() {
        // When the candidates exceed the limit, no set is built (the caller falls back to the ASCII
        // prefix match alone) -- and the reason is `TooBroad`, not `Empty`: the incremental search
        // keeps such a query instead of resetting it (#3063).
        let mut text = String::new();
        for i in 0..(MAX_CANDIDATES + 10) {
            text.push_str(&format!("あい\tダミー{i}\n"));
        }
        let dict = MigemoDictionary::parse(&text);
        assert_eq!(build("ai", &dict).err(), Some(NoCandidates::TooBroad));
    }

    #[test]
    fn returns_empty_for_empty_query() {
        // When not a single reading can be built, there is no candidate set (the caller uses only
        // the ASCII prefix match). A real absence, distinct from `TooBroad`.
        assert_eq!(build("", &sample_dict()).err(), Some(NoCandidates::Empty));
    }

    #[test]
    fn single_consonant_still_yields_candidates() {
        // Even a single consonant decides the "kana that may follow". For `s`, that is the `さ` row
        // plus the sokuon. If no candidates were built here, Japanese names could not be matched
        // from the first character.
        let set = build("s", &sample_dict())
            .expect("candidates can be built even from a single consonant");
        assert!(set.matches_prefix("しゃしん.jpg"));
        assert!(!set.matches_prefix("報告書.docx"));
    }

    #[test]
    fn matches_decomposed_names() {
        // File names from macOS have decomposed dakuten (`か` + U+3099). The dictionary side is
        // composed (`が` = U+304C), so without aligning them, Japanese-name search would drop
        // entries depending on where the name came from.
        let dict = MigemoDictionary::parse("がっこう\t学校\n");
        let set = build("gakkou", &dict).expect("the candidate set can be built");

        let decomposed = "か\u{3099}っこう.txt";
        assert_ne!(
            decomposed, "がっこう.txt",
            "precondition: decomposed and composed are different as byte sequences"
        );
        assert!(
            set.matches_prefix(&normalize_for_match(decomposed)),
            "also matches decomposed hiragana names"
        );
        assert!(
            set.matches_prefix(&normalize_for_match("学校案内.pdf")),
            "also matches composed kanji names"
        );
    }

    #[test]
    fn candidates_are_stored_in_the_normalized_form() {
        // Even when a **word** on the dictionary side is decomposed, the candidates are held in the
        // normal form (so a composed display name still matches).
        //
        // The key point is that the word is spelled differently from the reading. If they were the
        // same, the candidate built from the reading itself (always composed because it comes from
        // romaji) would match first, and the test would pass even if the normalization of
        // dictionary words were missing.
        let dict = MigemoDictionary::parse("か\u{3099}っこう\tか\u{3099}くえん\n");
        let set = build("gakkou", &dict).expect("the candidate set can be built");
        assert!(
            set.matches_prefix(&normalize_for_match("がくえん.txt")),
            "a composed name matches even when the dictionary word is decomposed"
        );
    }

    #[test]
    fn katakana_conversion_covers_the_small_kana() {
        assert_eq!(to_katakana("けっさん"), "ケッサン");
        assert_eq!(to_katakana("ぁゖ"), "ァヶ");
        assert_eq!(
            to_katakana("けっさん.txt"),
            "ケッサン.txt",
            "anything other than kana passes through"
        );
    }

    #[test]
    fn max_chars_bounds_the_prefix_scan() {
        // Even for a name longer than a candidate, cut out only up to the maximum candidate length.
        let dict = MigemoDictionary::parse("あ\t亜\n");
        let set = build("a", &dict).unwrap();
        assert!(set.matches_prefix("亜熱帯.txt"));
        assert!(!set.is_empty());
        assert!(
            set.len() >= 3,
            "`亜` / `あ` / `ア` are included: {}",
            set.len()
        );
    }
}
