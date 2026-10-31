//! The migemo dictionary (reading -> words): storage and prefix lookup (#864).
//!
//! The dictionary file is text with one reading per line: `読み(ひらがな)\t単語1\t単語2…` (a hiragana
//! reading, then tab-separated words). The two real distributions **order their lines differently**
//! (the BSD one, yet-another-migemo-dict, is in reading order; the GPL one, migemo-dict-latest, is
//! in descending reading length), so lookups do not depend on the file's order: the entries are
//! re-inserted into a [`BTreeMap`] before being queried. An implementation that assumed sorted
//! input and scanned the stream would find nothing in one of the two dictionaries.

use super::normalize_for_match;
use std::collections::{BTreeMap, BTreeSet};

/// Reading -> words.
#[derive(Debug, Default)]
pub struct MigemoDictionary {
    entries: BTreeMap<String, Vec<String>>,
}

impl MigemoDictionary {
    /// Loads the dictionary text.
    ///
    /// The line separator may be either CRLF or LF (it differs between distributions). Lines
    /// without a tab and lines with no word at all are skipped. When the same reading appears on
    /// several lines, the words are merged.
    ///
    /// Both readings and words go through [`normalize_for_match`] when they are loaded. **Storing
    /// readings as they are would make a dictionary built with decomposed text (`か` + U+3099)
    /// impossible to query**: the reading on the querying side is built from romaji, so it is
    /// always composed and never matches by prefix. Normalizing only on the matching side would
    /// leave this asymmetry.
    ///
    /// [`normalize_for_match`]: super::normalize_for_match
    pub fn parse(text: &str) -> Self {
        let mut entries: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut fields = line.split('\t');
            let Some(reading) = fields.next().filter(|r| !r.is_empty()) else {
                continue;
            };
            let reading = normalize_for_match(reading);
            for word in fields.filter(|w| !w.is_empty()) {
                entries
                    .entry(reading.clone())
                    .or_default()
                    .push(normalize_for_match(word));
            }
        }

        Self { entries }
    }

    /// The number of registered readings.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no readings at all. Used to decide not to use a dictionary that failed to
    /// load.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Collects into `out` the words of the entries whose reading starts with `prefix`.
    ///
    /// Stops and returns `false` as soon as the number of elements in `out` exceeds `limit`. The
    /// caller **must not use** the truncated candidate set (jumping on candidates that are not
    /// narrowed down would move the cursor to an item that looks unrelated to the user).
    ///
    /// Collects nothing when `prefix` is empty. Querying with an empty reading makes the whole
    /// dictionary a candidate set, which always exceeds `limit` and is meaningless.
    pub fn collect_words(&self, prefix: &str, limit: usize, out: &mut BTreeSet<String>) -> bool {
        if prefix.is_empty() {
            return true;
        }

        for (reading, words) in self.entries.range(prefix.to_string()..) {
            if !reading.starts_with(prefix) {
                break;
            }
            for word in words {
                out.insert(word.clone());
                if out.len() > limit {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small dictionary in the same shape as the real distributions (`読み\t単語…`, i.e. reading,
    /// tab, words). It does not depend on the real dictionary file.
    const SAMPLE: &str = "けっさん\t決算\r\n\
                          けっさく\t傑作\t欠作\r\n\
                          けっか\t結果\r\n\
                          こうこく\t広告\r\n";

    #[test]
    fn parses_reading_to_words() {
        let dict = MigemoDictionary::parse(SAMPLE);
        assert_eq!(dict.len(), 4);
        assert!(!dict.is_empty());

        let mut out = BTreeSet::new();
        assert!(dict.collect_words("けっさん", 100, &mut out));
        assert_eq!(out, BTreeSet::from(["決算".to_string()]));
    }

    #[test]
    fn collects_by_reading_prefix() {
        let dict = MigemoDictionary::parse(SAMPLE);
        let mut out = BTreeSet::new();
        assert!(dict.collect_words("けっ", 100, &mut out));
        assert_eq!(
            out,
            BTreeSet::from([
                "傑作".to_string(),
                "欠作".to_string(),
                "決算".to_string(),
                "結果".to_string(),
            ]),
            "prefix matching on the reading collects the words of every entry starting with `けっ`"
        );
    }

    #[test]
    fn stops_at_the_prefix_range_end() {
        // `BTreeMap::range` has no upper bound, so check that the lookup stops once it leaves the
        // prefix. If it failed to stop, it would pull in `こうこく` as a candidate.
        let dict = MigemoDictionary::parse(SAMPLE);
        let mut out = BTreeSet::new();
        assert!(dict.collect_words("けっさ", 100, &mut out));
        assert!(
            !out.contains("広告"),
            "does not collect beyond the prefix range: {out:?}"
        );
    }

    #[test]
    fn reports_overflow_when_limit_exceeded() {
        let dict = MigemoDictionary::parse(SAMPLE);
        let mut out = BTreeSet::new();
        assert!(
            !dict.collect_words("けっ", 2, &mut out),
            "returns false when the limit is exceeded"
        );
    }

    #[test]
    fn empty_prefix_collects_nothing() {
        let dict = MigemoDictionary::parse(SAMPLE);
        let mut out = BTreeSet::new();
        assert!(dict.collect_words("", 100, &mut out));
        assert!(
            out.is_empty(),
            "an empty reading does not make the whole dictionary a candidate"
        );
    }

    #[test]
    fn tolerates_lf_only_and_malformed_lines() {
        // Line breaks differ between distributions. Lines without a word and empty lines are
        // skipped.
        let dict = MigemoDictionary::parse("あい\t愛\nよみだけ\n\n\tたんごだけ\n");
        assert_eq!(dict.len(), 1, "a line without a word is not registered");

        let mut out = BTreeSet::new();
        assert!(dict.collect_words("あい", 100, &mut out));
        assert_eq!(out, BTreeSet::from(["愛".to_string()]));
    }

    #[test]
    fn merges_duplicate_readings() {
        let dict = MigemoDictionary::parse("あい\t愛\nあい\t藍\n");
        assert_eq!(dict.len(), 1);

        let mut out = BTreeSet::new();
        assert!(dict.collect_words("あい", 100, &mut out));
        assert_eq!(
            out,
            BTreeSet::from(["愛".to_string(), "藍".to_string()]),
            "the same reading on several lines is merged"
        );
    }

    #[test]
    fn normalizes_readings_and_words_on_ingest() {
        // A dictionary built with decomposed text (`か` + U+3099) can still be queried with a
        // composed reading. If only the matching side were normalized, it would be asymmetric with
        // the querying reading (always composed because it comes from romaji), and not a single
        // entry could be found in this dictionary.
        let dict = MigemoDictionary::parse("か\u{3099}っこう\tか\u{3099}くえん\n");

        let mut out = BTreeSet::new();
        assert!(dict.collect_words("がっこう", 100, &mut out));
        assert_eq!(
            out,
            BTreeSet::from(["がくえん".to_string()]),
            "both readings and words are held composed"
        );
    }

    #[test]
    fn is_independent_of_line_order() {
        // The GPL distribution's dictionary is ordered by descending reading length. The result
        // must be the same when the order changes.
        let sorted = MigemoDictionary::parse("けっか\t結果\nけっさん\t決算\n");
        let reversed = MigemoDictionary::parse("けっさん\t決算\nけっか\t結果\n");

        let mut a = BTreeSet::new();
        let mut b = BTreeSet::new();
        assert!(sorted.collect_words("けっ", 100, &mut a));
        assert!(reversed.collect_words("けっ", 100, &mut b));
        assert_eq!(a, b, "does not depend on the order of lines");
    }
}
