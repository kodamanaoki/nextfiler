//! The dictionary and query expansion of migemo (searching Japanese file names by romaji) (#864).
//!
//! No dictionary file is bundled. Because of licensing (the C/Migemo standard dictionary derives
//! from the SKK dictionary under the GPL), it cannot be included in the distribution, so migemo
//! becomes effective when the user points the settings at a dictionary they placed. Without a
//! dictionary, incremental search works with the conventional ASCII prefix match.
//!
//! Loading (file I/O and encoding) belongs to `infrastructure::migemo_dict_loader`; this module
//! handles only the pure processing after the text has been received (the application layer must
//! not point at infrastructure even through a doc link, so only the name is mentioned).

pub mod candidates;
pub mod dictionary;

pub use candidates::{CandidateSet, MAX_CANDIDATES, NoCandidates};
pub use dictionary::MigemoDictionary;

/// Aligns to the normal form used for matching (lowercasing + NFC composition).
///
/// **All four of the dictionary reading, the dictionary word, the candidate built from romaji, and
/// the display name go through here.** Dictionaries are normally distributed composed (`が` =
/// U+304C), but file names sometimes arrive decomposed (`か` + U+3099) -- names from macOS files,
/// and names of such files kept in the cloud or over the network. With a bare `to_lowercase()`
/// alone these two are different things, and `gakkou` would not match `か\u{3099}っこう.txt`.
///
/// If the normalization were limited to "display names and candidates", **a dictionary built
/// decomposed could not be queried by its readings** (readings built from romaji are always
/// composed, so they never match by prefix). To keep a single entrance, loading the dictionary goes
/// through here as well.
///
/// It stops at NFC rather than NFKC because NFKC also folds full-width alphanumerics (`Ｒｅｐｏｒｔ` ->
/// `Report`) and circled digits, which would **change how the ASCII prefix match behaves even
/// though it has nothing to do with migemo**. Support for half-width katakana and full-width
/// alphanumerics will be decided separately when it becomes necessary.
///
/// If the text is already in the normal form, composition is skipped (the scan runs once per
/// display name, so this avoids a needless allocation).
pub fn normalize_for_match(s: &str) -> String {
    let normalizer = icu_normalizer::ComposingNormalizer::new_nfc();
    if normalizer.is_normalized(s) {
        s.to_lowercase()
    } else {
        normalizer.normalize(s).to_lowercase()
    }
}

/// Maps the byte range `key_range` on a [`normalize_for_match`]-ed key to the byte range (on char
/// boundaries) of the original `name` (#1469).
///
/// The highlight is drawn over the original display name, so a match range found on the normalized
/// key cannot be used as it is -- a decomposed combining character (`か` + U+3099 -> `が`) shrinks in
/// byte length when composed, and some characters such as `İ` change length under `to_lowercase()`,
/// so positions on the key and in the original are not simply one to one.
///
/// If `name` is only ASCII, `to_lowercase()` does not change the length, so the identity mapping is
/// enough. Otherwise, [`match_clusters`] splits the name into "clusters that do not mix with their
/// neighbors even when normalized", and positions are matched only at cluster boundaries. `start`
/// is the largest cluster boundary whose key length is at most `key_range.start`, and `end` is the
/// smallest whose key length is at least `key_range.end`. It never cuts in the middle of a cluster,
/// so the combining character following the end of the match (the U+3099 of `か` + U+3099) is
/// included in the range.
///
/// It is called per visible row while drawing, so the scan is a single pass (PR#2291 review).
/// Normalizing the prefix again at every boundary would cost O(n^2) normalization and allocation
/// per row.
pub fn source_span(name: &str, key_range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    if name.is_ascii() {
        return key_range;
    }
    let bounds = match_clusters(name);
    let start = bounds
        .iter()
        .take_while(|&&(_, key)| key <= key_range.start)
        .last()
        .map_or(0, |&(src, _)| src);
    let end = bounds
        .iter()
        .find(|&&(_, key)| key >= key_range.end)
        .map_or(name.len(), |&(src, _)| src);
    start..end.max(start)
}

/// Splits `name` into clusters such that applying [`normalize_for_match`] per cluster and
/// concatenating gives the same result as applying it to the whole, and returns the boundaries of
/// each cluster as `(byte position in the original, byte position on the key)` (including the
/// leading `(0, 0)` and the trailing `(name.len(), key length)`).
///
/// A cut is made only when the next character has combining class 0 (it is not reordered with the
/// preceding one) and also does not compose with the previous cluster (normalizing the cluster plus
/// that character equals the concatenation of the two normalizations). Combining characters
/// (combining class other than 0, such as U+3099) and Hangul jamo (combining class 0 but composed
/// with the preceding one) attach to the previous cluster. A cluster is usually one to a few
/// characters, so the number of normalizations is proportional to the length of the name.
fn match_clusters(name: &str) -> Vec<(usize, usize)> {
    let ccc = icu_normalizer::properties::CanonicalCombiningClassMapBorrowed::new();
    let mut bounds = vec![(0, 0)];
    let mut cluster_start = 0;
    let mut key_len = 0;
    let mut buf = [0u8; 4];
    for (i, c) in name.char_indices().skip(1) {
        if ccc.get_u8(c) != 0 {
            continue;
        }
        let cluster = normalize_for_match(&name[cluster_start..i]);
        let joined = normalize_for_match(&name[cluster_start..i + c.len_utf8()]);
        let alone = normalize_for_match(c.encode_utf8(&mut buf));
        if joined.len() == cluster.len() + alone.len()
            && joined.starts_with(&cluster)
            && joined.ends_with(&alone)
        {
            key_len += cluster.len();
            bounds.push((i, key_len));
            cluster_start = i;
        }
    }
    key_len += normalize_for_match(&name[cluster_start..]).len();
    bounds.push((name.len(), key_len));
    bounds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_composes_and_lowercases_without_folding_width() {
        assert_eq!(
            normalize_for_match("か\u{3099}"),
            "が",
            "composes the combining dakuten"
        );
        assert_eq!(normalize_for_match("README"), "readme", "lowercases");
        // Folding as far as NFKC would change how the ASCII prefix match behaves, so widths are not
        // folded.
        assert_eq!(
            normalize_for_match("Ｒｅｐｏｒｔ"),
            "ｒｅｐｏｒｔ",
            "full-width alphanumerics are not folded to half-width (this is NFC, not NFKC)"
        );
    }

    #[test]
    fn source_span_is_identity_for_ascii() {
        assert_eq!(source_span("README.md", 0..2), 0..2);
        assert_eq!(source_span("report.txt", 2..6), 2..6);
    }

    #[test]
    fn source_span_maps_through_decomposed_marks() {
        // The key of `"か\u{3099}っこう.txt"` is the composed `"がっこう.txt"`. The range 0..12 on the key
        // (the whole of `がっこう`, 4 characters x 3 bytes) must map back to the whole of the original
        // `"か\u{3099}っこう"` (decomposed, so 5 characters, 14 bytes); otherwise only the latter half
        // of `が` would be missing from the highlight.
        let name = "か\u{3099}っこう.txt";
        let key = normalize_for_match(name);
        assert_eq!(key, "がっこう.txt");
        let gakkou_len = "がっこう".len();
        assert_eq!(
            source_span(name, 0..gakkou_len),
            0..(name.len() - ".txt".len())
        );
    }

    #[test]
    fn source_span_maps_multi_char_lowercase() {
        // `"İ"` (U+0130, LATIN CAPITAL LETTER I WITH DOT ABOVE) expands under to_lowercase() to
        // `"i\u{307}"` (2 characters), and the normalized key becomes longer in bytes than the
        // original name.
        let name = "İstanbul.txt";
        let key = normalize_for_match(name);
        assert!(
            key.len() > name.len(),
            "precondition: lowercasing lengthens the byte length: {key:?}"
        );

        // The range on the key matching the whole of `"istanbul"` must map back to the whole of the
        // original `"İstanbul"` (the byte length of the first char is the 2 bytes of `"İ"`).
        let istanbul_key_len = normalize_for_match("İstanbul").len();
        let istanbul_name_len = "İstanbul".len();
        assert_eq!(source_span(name, 0..istanbul_key_len), 0..istanbul_name_len);
    }

    #[test]
    fn source_span_keeps_decomposed_hangul_together() {
        // `한` written with Hangul jamo (combining class 0 but composed with the preceding one) is a
        // single composed character on the key. It maps back to the 3 jamo without cutting in the
        // middle of a jamo.
        let name = "\u{1112}\u{1161}\u{11AB}a.txt";
        assert_eq!(normalize_for_match(name), "한a.txt");
        assert_eq!(
            source_span(name, 0.."한".len()),
            0.."\u{1112}\u{1161}\u{11AB}".len()
        );
        // The trailing ASCII has its positions aligned at cluster boundaries.
        let a_key = "한".len();
        let a_src = "\u{1112}\u{1161}\u{11AB}".len();
        assert_eq!(source_span(name, a_key..a_key + 1), a_src..a_src + 1);
    }

    #[test]
    fn match_clusters_cuts_between_plain_characters() {
        // A sequence of characters that neither compose nor reorder becomes one cluster per
        // character (positions map per character).
        let bounds = match_clusters("決算資料");
        assert_eq!(bounds.len(), 5, "{bounds:?}");
        assert_eq!(bounds.last(), Some(&("決算資料".len(), "決算資料".len())));
    }

    #[test]
    fn source_span_keeps_a_trailing_combining_mark() {
        // When the match ends at `が` on the key and, in the original name, that `が` is decomposed
        // into `か` + U+3099, the combining dakuten is included in the range (cutting right after
        // `か` would miss the latter half of `が`).
        let name = "か\u{3099}いど.txt";
        assert_eq!(normalize_for_match(name), "がいど.txt");
        assert_eq!(source_span(name, 0.."が".len()), 0.."か\u{3099}".len());
    }
}
