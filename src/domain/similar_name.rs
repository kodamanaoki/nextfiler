//! Matching rules for automatic sorting into folders with similar names (#1368, from AFxW's
//! SimilarCopy).
//!
//! Item names and folder names are normalized into a **key** by the same rules, and the best
//! destination is chosen by how much of the folder's key is contained in the item's key. Only pure
//! functions that do not touch the file system are placed here — enumerating the candidate folders
//! (the display rows of the list) and transferring the chosen result is the presentation layer's
//! job.
//!
//! # Normalization ([`normalize_key`])
//!
//! 1. A file looks at **the stem only** ([`split_stem_ext`]). The extension is not used as a clue
//!    for classification — `ABC商事.pdf` and `ABC商事.xlsx` should go to the same client's folder.
//!    A folder uses the whole name (the `.2` of `v1.2` is not read as an extension).
//! 2. NFKC folds full-width alphanumerics, half-width katakana and precomposed symbols
//!    (`㈱` → `(株)`).
//! 3. Fold to lowercase.
//! 4. Bring hiragana to katakana (making `がいど` and `ガイド` the same).
//! 5. Keep only letters ([`char::is_alphabetic`]) — drop digits, symbols, whitespace and
//!    separators. A date or serial number (`2024-05_請求書 (1)`) does not represent the name of the
//!    destination, so comparing it would only get in the way. Kanji, kana and the long-vowel mark
//!    (`ー`, Lm) remain as letters.
//!
//! # Scoring ([`best_folder`])
//!
//! The key is split into a **multiset of character bigrams**, and the number of the folder's
//! bigrams that also appear on the item's side is counted (the multiplicity is the smaller one).
//! Score = number of matches ÷ number of the folder's bigrams — "how much of the folder name
//! appears in the item name", which does not drop even when the item name is long (`ABC商事` in
//! `請求書_ABC商事_見積.pdf` is 1.0). With a symmetric similarity (such as Dice), the longer the
//! item name, the less it reaches a short folder name, and the typical case we want to sort (names
//! with a date or a kind added) would be missed.
//!
//! Those at or above [`MATCH_THRESHOLD`] become candidates, and the ranking is decided in this
//! order:
//!
//! 1. The higher score
//! 2. The one with more matched bigrams — for `請求書_ABC商事`, both `請求書` (2 matches) and
//!    `ABC商事` (4 matches) get 1.0, but the one that matched longer is read as the more specific
//!    destination
//! 3. Ascending folder name (to make the result deterministic)
//!
//! A folder whose key is one character has no bigram, so it becomes a candidate **only when the key
//! matches exactly**. If merely containing one character gave 1.0, a folder named `A` would suck
//! in every name containing a Latin letter.

use crate::domain::file_name::split_stem_ext;
use crate::domain::fs_boundary_path::is_plain_child_name;
use std::collections::HashMap;

/// The minimum score to become a candidate (0.0 to 1.0). Roughly where it drops the 0.5 of `photo`
/// and `phone` and picks up the 0.83 of `reports` and `report_final`.
pub const MATCH_THRESHOLD: f32 = 0.6;

/// A candidate destination. `folder_index` is an index into the folder list passed to
/// [`plan_sort`] / [`best_folder`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SortMatch {
    pub folder_index: usize,
    /// 0.0 to 1.0.
    pub score: f32,
}

/// An item subject to sorting (one row of the list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortItem {
    pub name: String,
    pub is_dir: bool,
}

/// Normalizes a name into a key for matching (the rules are in the module doc).
///
/// If no character is left, the empty string — an empty key matches nothing.
pub fn normalize_key(name: &str, is_dir: bool) -> String {
    let base = if is_dir { name } else { split_stem_ext(name).0 };
    icu_normalizer::ComposingNormalizer::new_nfkc()
        .normalize(base)
        .chars()
        .flat_map(char::to_lowercase)
        .map(hiragana_to_katakana)
        .filter(|c| c.is_alphabetic())
        .collect()
}

/// Brings hiragana (`ぁ` to `ゖ`) to katakana. Anything else stays as is.
fn hiragana_to_katakana(c: char) -> char {
    match c {
        '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
        _ => c,
    }
}

/// The multiset of character bigrams of a key.
fn bigrams(key: &str) -> HashMap<(char, char), usize> {
    let chars: Vec<char> = key.chars().collect();
    let mut grams = HashMap::new();
    for pair in chars.windows(2) {
        *grams.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    grams
}

/// A normalized folder (those that cannot become candidates are not held).
struct FolderKey {
    index: usize,
    key: String,
    grams: HashMap<(char, char), usize>,
    gram_count: usize,
}

/// Folds only the folders that can become candidates into keys.
///
/// What is dropped: spellings that cannot be a single-level folder name as a real name
/// ([`is_plain_child_name`]; because it is used as a segment cut under the destination — Google
/// Drive allows `/` in a name), the indices in `excluded` (such as the selected folder itself), and
/// those whose key is empty (a name of digits only, like `2024`).
fn folder_keys(folders: &[String], excluded: &[usize]) -> Vec<FolderKey> {
    folders
        .iter()
        .enumerate()
        .filter(|(index, name)| is_plain_child_name(name) && !excluded.contains(index))
        .filter_map(|(index, name)| {
            let key = normalize_key(name, true);
            if key.is_empty() {
                return None;
            }
            let grams = bigrams(&key);
            let gram_count = grams.values().sum();
            Some(FolderKey {
                index,
                key,
                grams,
                gram_count,
            })
        })
        .collect()
}

/// The best destination for one item (`None` if there is none).
fn best_among(item_key: &str, folders: &[String], keys: &[FolderKey]) -> Option<SortMatch> {
    if item_key.is_empty() {
        return None;
    }
    let item_grams = bigrams(item_key);
    // (score, number of matches, folder index)
    let mut best: Option<(f32, usize, usize)> = None;
    for folder in keys {
        let (score, matched) = if folder.gram_count == 0 {
            // A one-character key: exact match only.
            if folder.key == item_key {
                (1.0, 1)
            } else {
                continue;
            }
        } else {
            let matched: usize = folder
                .grams
                .iter()
                .map(|(gram, count)| (*count).min(item_grams.get(gram).copied().unwrap_or(0)))
                .sum();
            (matched as f32 / folder.gram_count as f32, matched)
        };
        if score < MATCH_THRESHOLD {
            continue;
        }
        let better = match best {
            None => true,
            Some((best_score, best_matched, best_index)) => {
                score > best_score
                    || (score == best_score && matched > best_matched)
                    || (score == best_score
                        && matched == best_matched
                        && folders[folder.index] < folders[best_index])
            }
        };
        if better {
            best = Some((score, matched, folder.index));
        }
    }
    best.map(|(score, _, folder_index)| SortMatch {
        folder_index,
        score,
    })
}

/// Chooses the best destination for `name` from `folders`. `excluded` are indices that are not made
/// candidates.
pub fn best_folder(
    name: &str,
    is_dir: bool,
    folders: &[String],
    excluded: &[usize],
) -> Option<SortMatch> {
    let keys = folder_keys(folders, excluded);
    best_among(&normalize_key(name, is_dir), folders, &keys)
}

/// Decides the destinations of all items at once. The result has the same order and count as
/// `items`.
///
/// The folders' keys are built only once (calling [`best_folder`] per item would make the
/// normalization count the number of folders × the number of items).
pub fn plan_sort(
    items: &[SortItem],
    folders: &[String],
    excluded: &[usize],
) -> Vec<Option<SortMatch>> {
    let keys = folder_keys(folders, excluded);
    items
        .iter()
        .map(|item| best_among(&normalize_key(&item.name, item.is_dir), folders, &keys))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn best_name(name: &str, list: &[String]) -> Option<String> {
        best_folder(name, false, list, &[]).map(|m| list[m.folder_index].clone())
    }

    #[test]
    fn normalize_folds_width_kana_and_case() {
        assert_eq!(
            normalize_key("ＡＢＣｶﾞｲﾄﾞ", true),
            normalize_key("abcがいど", true)
        );
        assert_eq!(normalize_key("abcがいど", true), "abcガイド");
    }

    #[test]
    fn normalize_drops_digits_and_symbols() {
        assert_eq!(normalize_key("2024-05_請求書 (1).pdf", false), "請求書");
        assert_eq!(normalize_key("㈱ABC", true), "株abc");
        assert_eq!(normalize_key("2024", true), "");
    }

    #[test]
    fn normalize_keeps_long_vowel_mark() {
        assert_eq!(normalize_key("データ", true), "データ");
    }

    #[test]
    fn file_uses_stem_folder_uses_full_name() {
        assert_eq!(normalize_key("report.pdf", false), "report");
        assert_eq!(normalize_key("report.pdf", true), "reportpdf");
    }

    #[test]
    fn prefers_more_matched_grams() {
        let list = folders(&["請求書", "ABC商事"]);
        assert_eq!(
            best_name("２０２４_請求書_ＡＢＣ商事.pdf", &list).as_deref(),
            Some("ABC商事")
        );
    }

    #[test]
    fn contained_folder_name_scores_full() {
        let list = folders(&["ABC商事"]);
        let m = best_folder("見積_ABC商事_2024.pdf", false, &list, &[]).unwrap();
        assert_eq!(m.score, 1.0);
    }

    #[test]
    fn below_threshold_has_no_candidate() {
        let list = folders(&["photo"]);
        assert_eq!(best_name("phone.txt", &list), None);
        let list = folders(&["reports"]);
        assert_eq!(
            best_name("report_final.docx", &list).as_deref(),
            Some("reports")
        );
    }

    #[test]
    fn digit_only_folder_is_never_a_candidate() {
        let list = folders(&["2024"]);
        assert_eq!(best_name("2024.txt", &list), None);
        assert_eq!(best_name("2024年度.txt", &list), None);
    }

    #[test]
    fn single_char_folder_needs_exact_key() {
        let list = folders(&["A"]);
        assert_eq!(best_name("apple.txt", &list), None);
        assert_eq!(best_name("a_01.txt", &list).as_deref(), Some("A"));
    }

    #[test]
    fn excluded_folder_is_skipped() {
        let list = folders(&["ABC商事", "ABC商事㈱"]);
        let m = best_folder("ABC商事_2023", true, &list, &[0]).unwrap();
        assert_eq!(m.folder_index, 1);
    }

    #[test]
    fn non_plain_folder_name_is_skipped() {
        let list = folders(&["2024/ABC商事"]);
        assert_eq!(best_name("ABC商事.pdf", &list), None);
    }

    #[test]
    fn tie_breaks_by_folder_name() {
        let list = folders(&["ガイド_b", "ガイド_a"]);
        assert_eq!(best_name("ガイド.txt", &list).as_deref(), Some("ガイド_a"));
    }

    #[test]
    fn empty_item_key_has_no_candidate() {
        let list = folders(&["ABC"]);
        assert_eq!(best_name("2024-05.txt", &list), None);
    }

    #[test]
    fn plan_sort_keeps_order_and_length() {
        let list = folders(&["ABC商事", "ガイド"]);
        let items = vec![
            SortItem {
                name: "ｶﾞｲﾄﾞ.txt".into(),
                is_dir: false,
            },
            SortItem {
                name: "unrelated.txt".into(),
                is_dir: false,
            },
            SortItem {
                name: "ABC商事見積.pdf".into(),
                is_dir: false,
            },
        ];
        let plan = plan_sort(&items, &list, &[]);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].map(|m| m.folder_index), Some(1));
        assert_eq!(plan[1], None);
        assert_eq!(plan[2].map(|m| m.folder_index), Some(0));
    }
}
