//! 似た名前のフォルダーへの自動仕分け（#1368, あふw の SimilarCopy 由来）の照合規則。
//!
//! 項目名とフォルダー名を同じ規則で**キー**へ正規化し、フォルダーのキーが項目のキーにどれだけ
//! 含まれるかで最良の仕分け先を選ぶ。FS には触れない純関数だけを置く——候補になるフォルダーの
//! 列挙（一覧の表示行）と、選んだ結果の転送はプレゼンテーション層の仕事。
//!
//! # 正規化（[`normalize_key`]）
//!
//! 1. ファイルは**語幹だけ**を見る（[`split_stem_ext`]）。拡張子は分類の手掛かりにしない——
//!    `ABC商事.pdf` と `ABC商事.xlsx` は同じ取引先のフォルダーへ行くべきもの。フォルダーは
//!    名前全体（`v1.2` の `.2` を拡張子と読まない）。
//! 2. NFKC で全角英数・半角カナ・合成済み記号（`㈱` → `(株)`）を畳む。
//! 3. 小文字へ畳む。
//! 4. ひらがなをカタカナへ寄せる（`がいど` と `ガイド` を同じにする）。
//! 5. 文字（[`char::is_alphabetic`]）だけを残す——数字・記号・空白・区切りを落とす。日付や
//!    連番（`2024-05_請求書 (1)`）は仕分け先の名前を表さないので、比べると逆に邪魔になる。
//!    漢字・かな・長音符（`ー`、Lm）は文字として残る。
//!
//! # 採点（[`best_folder`]）
//!
//! キーを**文字 bigram の多重集合**に割り、フォルダーの bigram のうち項目の側にも出てくる数
//! （多重度は小さいほう）を数える。点数 ＝ 一致数 ÷ フォルダーの bigram 数——「フォルダー名が
//! 項目名の中にどれだけ現れるか」で、項目名が長くても下がらない（`請求書_ABC商事_見積.pdf` の
//! `ABC商事` は 1.0）。対称な類似度（Dice など）にすると、長い項目名ほど短いフォルダー名に
//! 届かなくなり、仕分けたい典型（日付や種別を足した名前）を取りこぼす。
//!
//! [`MATCH_THRESHOLD`] 以上を候補とし、順位は次の順で決める:
//!
//! 1. 点数の高いほう
//! 2. 一致した bigram の多いほう——`請求書_ABC商事` は `請求書`（2 個一致）と `ABC商事`（4 個
//!    一致）のどちらも 1.0 になるが、長く一致したほうがより具体的な分類先と読む
//! 3. フォルダー名の昇順（結果を決定的にする）
//!
//! キーが 1 文字のフォルダーは bigram を持たないので、**キーが完全に一致したときだけ**候補に
//! する。1 文字が含まれるだけで 1.0 にすると、`A` というフォルダーが英字を含むあらゆる名前を
//! 吸い込む。

use crate::domain::file_name::split_stem_ext;
use crate::domain::fs_boundary_path::is_plain_child_name;
use std::collections::HashMap;

/// 候補にする最低点（0.0〜1.0）。`photo` と `phone` の 0.5 を落とし、`reports` と
/// `report_final` の 0.83 を拾う辺り。
pub const MATCH_THRESHOLD: f32 = 0.6;

/// 仕分け先の候補。`folder_index` は [`plan_sort`] / [`best_folder`] へ渡したフォルダー列の添字。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SortMatch {
    pub folder_index: usize,
    /// 0.0〜1.0。
    pub score: f32,
}

/// 仕分けの対象になる項目（一覧の 1 行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortItem {
    pub name: String,
    pub is_dir: bool,
}

/// 名前を照合用のキーへ正規化する（規則はモジュール doc）。
///
/// 文字が 1 つも残らなければ空文字列——空のキーは何とも一致させない。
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

/// ひらがな（ぁ〜ゖ）をカタカナへ寄せる。それ以外はそのまま。
fn hiragana_to_katakana(c: char) -> char {
    match c {
        '\u{3041}'..='\u{3096}' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
        _ => c,
    }
}

/// キーの文字 bigram の多重集合。
fn bigrams(key: &str) -> HashMap<(char, char), usize> {
    let chars: Vec<char> = key.chars().collect();
    let mut grams = HashMap::new();
    for pair in chars.windows(2) {
        *grams.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    grams
}

/// 正規化済みのフォルダー（候補になれないものは持たない）。
struct FolderKey {
    index: usize,
    key: String,
    grams: HashMap<(char, char), usize>,
    gram_count: usize,
}

/// 候補になれるフォルダーだけをキーへ畳む。
///
/// 落とすのは: 実名として 1 段のフォルダー名にできない綴り（[`is_plain_child_name`]。宛先の
/// 下に切るセグメントとして使うため。Google Drive は `/` を名前に置ける）、`excluded` の添字
/// （選択したフォルダー自身など）、キーが空のもの（`2024` のような数字だけの名前）。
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

/// 1 項目の最良の仕分け先（無ければ `None`）。
fn best_among(item_key: &str, folders: &[String], keys: &[FolderKey]) -> Option<SortMatch> {
    if item_key.is_empty() {
        return None;
    }
    let item_grams = bigrams(item_key);
    // (点数, 一致数, フォルダー添字)
    let mut best: Option<(f32, usize, usize)> = None;
    for folder in keys {
        let (score, matched) = if folder.gram_count == 0 {
            // 1 文字のキー: 完全一致だけ。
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

/// `name` の最良の仕分け先を `folders` から選ぶ。`excluded` は候補にしない添字。
pub fn best_folder(
    name: &str,
    is_dir: bool,
    folders: &[String],
    excluded: &[usize],
) -> Option<SortMatch> {
    let keys = folder_keys(folders, excluded);
    best_among(&normalize_key(name, is_dir), folders, &keys)
}

/// 全項目の仕分け先を一度に決める。結果は `items` と同順・同数。
///
/// フォルダーのキーは 1 回だけ作る（項目ごとに [`best_folder`] を呼ぶと、フォルダー数 × 項目数
/// の正規化になる）。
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
