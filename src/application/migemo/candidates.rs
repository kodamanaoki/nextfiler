//! ローマ字クエリ → 前方一致の候補集合（#864）。
//!
//! `kessan` から「決算」「けっさん」「ケッサン」を作り、表示名がそのいずれかで始まるかを
//! 判定できる形にまとめる。C/Migemo は候補を正規表現へ畳んで渡すが、ここが必要とするのは
//! **前方一致だけ**なので、候補を集合に入れて表示名の接頭辞を引く。数千件の選択肢を持つ
//! 正規表現を毎キー組み直すより素直で、`regex` の構築コストも要らない。
//!
//! 候補が膨らみすぎる入力（`s` の 1 文字は読みが「さ行」全部に広がる）では集合を作らない。
//! 絞り込めていない候補で飛ぶと、利用者から見て無関係な項目へカーソルが動くため、
//! 従来どおりの ASCII 前方一致だけに任せる。

use super::{MigemoDictionary, normalize_for_match};
use crate::domain::romaji;
use std::collections::{BTreeSet, HashSet};

/// 候補集合に許す最大件数。
///
/// 実測（yet-another-migemo-dict 89,177 エントリ / migemo-dict-latest 160,718 エントリ）では
/// 読み 1 文字の `し` で 14,000 件を超える一方、`けっ` は 168 件、`しゃ` は 739 件に収まる。
/// この境目に置くことで、2 文字目以降を打った時点で migemo が効き始める。
pub const MAX_CANDIDATES: usize = 5000;

/// 表示名の接頭辞と突き合わせる候補の集合。
#[derive(Debug)]
pub struct CandidateSet {
    /// 小文字化済みの候補。
    words: HashSet<String>,
    /// 候補の最大文字数。表示名から切り出す接頭辞の長さの上限に使う。
    max_chars: usize,
}

impl CandidateSet {
    /// 表示名が、いずれかの候補で始まるか。
    ///
    /// `name_key` は [`normalize_for_match`] を通した形であること（候補側も同じ形で
    /// 持っているため、片方だけ生のまま渡すと分解済みの濁点が当たらない）。
    pub fn matches_prefix(&self, name_key: &str) -> bool {
        self.longest_at(name_key, 0).is_some()
    }

    /// `name_key[start..]` の先頭から、候補に含まれる最長の接頭辞の終端バイト位置を返す
    /// （#1469）。部分一致モードで途中位置からの一致長を測るのに使う。
    ///
    /// `start` は `name_key` の char 境界であること。[`max_chars`](Self::max_chars) 文字を
    /// 超えては切り出さない（[`matches_prefix`](Self::matches_prefix) と同じ制約）。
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

    /// 候補の件数（テストと診断用）。
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// 候補が空か。
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

/// ローマ字クエリから候補集合を組む。
///
/// 候補が [`MAX_CANDIDATES`] を超える、あるいは 1 つも作れない場合は `None`。
pub fn build(query: &str, dict: &MigemoDictionary) -> Option<CandidateSet> {
    let mut words: BTreeSet<String> = BTreeSet::new();

    for reading in romaji::to_readings(query) {
        // 未確定の子音が残っているなら、そこに続きうるかなを 1 音ずつ補って引く。
        // `kes` を `け` のまま引くと「今日(けふ)」まで候補に入り、`s` を打った意味が消える。
        //
        // 補うかなには **促音も含める**。`kes` の `s` は `sa`（けさ）へ進む途中であると同時に
        // `ssa`（けっさ）の 1 つ目でもあり、除くと「決算(けっさん)」が `kessa` まで打つまで
        // 出てこない——利用者から見れば「途中まで打つと消える」挙動になる。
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
            // 読みそのもの（ひらがな）とカタカナも候補にする。辞書に載っていない
            // 「けっさん.txt」のような名前へも当てるため。
            words.insert(prefix.clone());
            words.insert(to_katakana(&prefix));
            if words.len() > MAX_CANDIDATES {
                return None;
            }

            if !dict.collect_words(&prefix, MAX_CANDIDATES, &mut words) {
                return None;
            }
        }
    }

    if words.is_empty() {
        return None;
    }

    // 候補も表示名と同じ正規形へ揃える（[`normalize_for_match`]）。文字数の上限は
    // **揃えた後**で数える——分解済みのまま数えると、合成後より長い値になって
    // 走査が無駄に伸びる（短くなることは無いので取りこぼしはしない）。
    let words: HashSet<String> = words.iter().map(|w| normalize_for_match(w)).collect();
    let max_chars = words.iter().map(|w| w.chars().count()).max().unwrap_or(0);
    Some(CandidateSet { words, max_chars })
}

/// ひらがなをカタカナへ写す。ひらがな以外はそのまま通す。
fn to_katakana(hiragana: &str) -> String {
    hiragana
        .chars()
        .map(|c| match c {
            // U+3041..=U+3096 のひらがなは、同じ並びのカタカナが 0x60 上にある。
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
        // 受け入れ基準そのもの: kessan で「決算資料.xlsx」に当たる。
        let set = build("kessan", &sample_dict()).expect("候補が組める");
        assert!(set.matches_prefix("決算資料.xlsx"));
        assert!(!set.matches_prefix("報告書.docx"));
    }

    #[test]
    fn romaji_matches_hiragana_and_katakana_names() {
        let set = build("kessan", &sample_dict()).unwrap();
        assert!(
            set.matches_prefix("けっさんしょ.txt"),
            "ひらがな名にも当たる"
        );
        assert!(set.matches_prefix("ケッサン.txt"), "カタカナ名にも当たる");
    }

    #[test]
    fn pending_consonant_narrows_the_reading() {
        // `kes` は「け」+ 未確定 `s`。さ行（と促音）が続く読みだけを引き、
        // 「今日(けふ)」は外す。
        let set = build("kes", &sample_dict()).unwrap();
        assert!(
            set.matches_prefix("決算資料.xlsx"),
            "けっさん は `け` + 促音 で届く"
        );
        assert!(
            !set.matches_prefix("今日の予定.txt"),
            "けふ は は行なので未確定 s では引かない"
        );
    }

    #[test]
    fn pending_consonant_covers_the_geminate() {
        // 促音を補わないと、`kessa` まで打つまで「決算」が出てこない。
        // 途中の `kes` / `kess` でも当たり続けること。
        let dict = sample_dict();
        for query in ["kes", "kess", "kessa", "kessan"] {
            let set = build(query, &dict).unwrap_or_else(|| panic!("{query} で候補が組める"));
            assert!(
                set.matches_prefix("決算資料.xlsx"),
                "{query} の時点で「決算資料.xlsx」に当たる"
            );
        }
    }

    #[test]
    fn matches_only_at_the_head() {
        // インクリメンタルサーチは前方一致。名前の途中に現れても当てない。
        let set = build("kessan", &sample_dict()).unwrap();
        assert!(!set.matches_prefix("2026年決算.xlsx"));
    }

    #[test]
    fn trailing_n_matches_both_readings() {
        // 末尾 `n` は「ん」で終わる読みにも、な行へ続く途中にもなる（romaji 側の 2 候補）。
        let dict = MigemoDictionary::parse("しん\t新\nしな\t品\n");
        let set = build("sin", &dict).unwrap();
        assert!(set.matches_prefix("新製品.txt"), "しん → 新");
        assert!(set.matches_prefix("品質管理.txt"), "しな → 品");
    }

    #[test]
    fn returns_none_when_candidates_overflow() {
        // 候補が上限を超えたら集合を作らない（呼び出し側は ASCII 前方一致だけに落ちる）。
        let mut text = String::new();
        for i in 0..(MAX_CANDIDATES + 10) {
            text.push_str(&format!("あい\tダミー{i}\n"));
        }
        let dict = MigemoDictionary::parse(&text);
        assert!(build("ai", &dict).is_none());
    }

    #[test]
    fn returns_none_for_empty_query() {
        // 読みが 1 つも作れないなら候補集合を持たない（呼び出し側は ASCII 前方一致だけ）。
        assert!(build("", &sample_dict()).is_none());
    }

    #[test]
    fn single_consonant_still_yields_candidates() {
        // 子音 1 文字でも「続きうるかな」は決まる。`s` なら さ行＋促音。
        // ここで候補を作らないと、1 文字目から日本語名へ当てられなくなる。
        let set = build("s", &sample_dict()).expect("子音 1 文字でも候補は組める");
        assert!(set.matches_prefix("しゃしん.jpg"));
        assert!(!set.matches_prefix("報告書.docx"));
    }

    #[test]
    fn matches_decomposed_names() {
        // macOS 由来のファイル名は濁点が分解済み（`か` + U+3099）で来る。辞書側は合成済み
        // （`が` = U+304C）なので、揃えないと日本語名検索が生成元によって欠落する。
        let dict = MigemoDictionary::parse("がっこう\t学校\n");
        let set = build("gakkou", &dict).expect("候補が組める");

        let decomposed = "か\u{3099}っこう.txt";
        assert_ne!(
            decomposed, "がっこう.txt",
            "前提: 分解済みと合成済みはバイト列として別物"
        );
        assert!(
            set.matches_prefix(&normalize_for_match(decomposed)),
            "分解済みのひらがな名にも当たる"
        );
        assert!(
            set.matches_prefix(&normalize_for_match("学校案内.pdf")),
            "合成済みの漢字名にも当たる"
        );
    }

    #[test]
    fn candidates_are_stored_in_the_normalized_form() {
        // 辞書側の**単語**が分解済みでも、候補は正規形で持つ（表示名が合成済みでも当たる）。
        //
        // 単語を読みと別の綴りにしてあるのが肝。同じにすると、読みそのものから作る候補
        // （ローマ字由来なので必ず合成済み）が先に当たってしまい、辞書単語の正規化が
        // 抜けていても素通りする。
        let dict = MigemoDictionary::parse("か\u{3099}っこう\tか\u{3099}くえん\n");
        let set = build("gakkou", &dict).expect("候補が組める");
        assert!(
            set.matches_prefix(&normalize_for_match("がくえん.txt")),
            "辞書の単語が分解済みでも合成済みの名前に当たる"
        );
    }

    #[test]
    fn katakana_conversion_covers_the_small_kana() {
        assert_eq!(to_katakana("けっさん"), "ケッサン");
        assert_eq!(to_katakana("ぁゖ"), "ァヶ");
        assert_eq!(
            to_katakana("けっさん.txt"),
            "ケッサン.txt",
            "かな以外は通す"
        );
    }

    #[test]
    fn max_chars_bounds_the_prefix_scan() {
        // 候補より長い名前でも、候補の最大長までしか切り出さない。
        let dict = MigemoDictionary::parse("あ\t亜\n");
        let set = build("a", &dict).unwrap();
        assert!(set.matches_prefix("亜熱帯.txt"));
        assert!(!set.is_empty());
        assert!(set.len() >= 3, "亜 / あ / ア が入る: {}", set.len());
    }
}
