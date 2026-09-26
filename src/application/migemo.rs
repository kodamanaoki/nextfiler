//! migemo（ローマ字による日本語ファイル名の検索）の辞書とクエリ展開（#864）。
//!
//! 辞書ファイルは同梱しない。ライセンスの都合（C/Migemo 標準辞書は SKK 辞書由来の GPL）で
//! 配布物に含められないため、利用者が置いた辞書を設定で指すと有効になる。辞書が無ければ
//! インクリメンタルサーチは従来どおりの ASCII 前方一致で動く。
//!
//! 読み込み（ファイル I/O とエンコーディング）は `infrastructure::migemo_dict_loader` が持ち、
//! ここはテキストを受け取ってからの純粋な処理だけを扱う（application から infrastructure へは
//! doc リンクであっても向けないので、名前だけ挙げる）。

pub mod candidates;
pub mod dictionary;

pub use candidates::{CandidateSet, MAX_CANDIDATES};
pub use dictionary::MigemoDictionary;

/// 照合に使う正規形へ揃える（小文字化 + NFC 合成）。
///
/// **辞書の読み・辞書の単語・ローマ字から作った候補・表示名の 4 つすべてがここを通る。**
/// 辞書は合成済み（`が` = U+304C）で配られるのが普通だが、ファイル名は分解済み
/// （`か` + U+3099）で来ることがある——macOS 由来のファイルや、それを保持するクラウド／
/// ネットワーク越しの名前がそう。素の `to_lowercase()` だけではこの 2 つが別物になり、
/// `gakkou` が `か\u{3099}っこう.txt` に当たらない。
///
/// 揃える対象を「表示名と候補」だけに絞ると、**分解済みで作られた辞書を読んだときに
/// 読みが引けなくなる**（ローマ字から作る読みは必ず合成済みなので前方一致しない）。
/// 入口を 1 つに保つため、辞書の取り込みもここを通す。
///
/// NFKC ではなく NFC に留めるのは、NFKC が全角英数（`Ｒｅｐｏｒｔ` → `Report`）や
/// 丸囲み数字まで畳んでしまい、**migemo と無関係な ASCII 前方一致の当たり方まで変える**ため。
/// 半角カタカナ・全角英数への対応は必要になった時点で別途決める。
///
/// 既に正規形なら合成を挟まない（走査は表示名 1 件ごとに走るので、余計な割り当てを避ける）。
pub fn normalize_for_match(s: &str) -> String {
    let normalizer = icu_normalizer::ComposingNormalizer::new_nfc();
    if normalizer.is_normalized(s) {
        s.to_lowercase()
    } else {
        normalizer.normalize(s).to_lowercase()
    }
}

/// [`normalize_for_match`] 済みのキー上のバイト範囲 `key_range` を、元の `name` の
/// バイト範囲（char 境界）へ写す（#1469）。
///
/// ハイライト表示は元の表示名の上に描くので、正規化キー上で見つけた一致範囲を
/// そのままでは使えない——分解済みの結合文字（`か` + U+3099 → `が`）は合成でバイト長が
/// 縮み、`İ` のような `to_lowercase()` で長さが変わる文字もあるため、キー上の位置と
/// 元の位置は単純な 1 対 1 ではない。
///
/// `name` が ASCII だけなら `to_lowercase()` は長さを変えないため恒等写像でよい。
/// それ以外は、元の各 char 境界 `i` について `normalize_for_match(&name[..i])` の
/// バイト長（`keylen(i)`）を求め、`start` は `keylen(i) <= key_range.start` となる
/// 最大の境界、`end` は `keylen(j) >= key_range.end` となる最小の境界（無ければ
/// `name.len()`）とする。
pub fn source_span(name: &str, key_range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    if name.is_ascii() {
        return key_range;
    }

    let mut boundaries: Vec<usize> = name.char_indices().map(|(i, _)| i).collect();
    boundaries.push(name.len());

    let mut start = name.len();
    for &i in &boundaries {
        if normalize_for_match(&name[..i]).len() <= key_range.start {
            start = i;
        } else {
            break;
        }
    }

    let keylens: Vec<usize> = boundaries
        .iter()
        .map(|&j| normalize_for_match(&name[..j]).len())
        .collect();
    let mut end_idx = keylens
        .iter()
        .position(|&len| len >= key_range.end)
        .unwrap_or(boundaries.len() - 1);
    // 一致の終端の直後に続く結合文字（加えてもキー長が伸びない＝前の文字へ合成される文字）は
    // 範囲に含める。`か` + U+3099 の「が」で一致が終わるとき、`か` の直後で切ると結合濁点が
    // 範囲から漏れる（`normalize_for_match("か")` も「が」も 3 バイトなので長さでは区別できない）。
    while end_idx + 1 < keylens.len() && keylens[end_idx + 1] == keylens[end_idx] {
        end_idx += 1;
    }
    let end = boundaries[end_idx];

    if end < start {
        start..start
    } else {
        start..end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_composes_and_lowercases_without_folding_width() {
        assert_eq!(
            normalize_for_match("か\u{3099}"),
            "が",
            "結合濁点を合成する"
        );
        assert_eq!(normalize_for_match("README"), "readme", "小文字化する");
        // NFKC まで畳むと ASCII 前方一致の当たり方まで変わるので、幅は畳まない。
        assert_eq!(
            normalize_for_match("Ｒｅｐｏｒｔ"),
            "ｒｅｐｏｒｔ",
            "全角英数は半角へ畳まない（NFC であって NFKC ではない）"
        );
    }

    #[test]
    fn source_span_is_identity_for_ascii() {
        assert_eq!(source_span("README.md", 0..2), 0..2);
        assert_eq!(source_span("report.txt", 2..6), 2..6);
    }

    #[test]
    fn source_span_maps_through_decomposed_marks() {
        // "か\u{3099}っこう.txt" のキーは合成済み "がっこう.txt"。
        // キー上の 0..12（「がっこう」全体、4 文字 × 3 バイト）は、元の
        // "か\u{3099}っこう"（分解済みなので 5 文字ぶん、14 バイト）全体に戻らないと
        // 「が」の後半だけがハイライトから漏れる。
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
        // "İ"（U+0130, LATIN CAPITAL LETTER I WITH DOT ABOVE）は to_lowercase() で
        // "i\u{307}"（2 文字）へ展開され、正規化後のキーは元の名前よりバイト長が伸びる。
        let name = "İstanbul.txt";
        let key = normalize_for_match(name);
        assert!(
            key.len() > name.len(),
            "前提: 小文字化でバイト長が伸びる: {key:?}"
        );

        // キー上で "istanbul" 全体に当たる範囲は、元の名前の "İstanbul" 全体（先頭 char の
        // バイト長は "İ" の 2 バイト）に戻らないといけない。
        let istanbul_key_len = normalize_for_match("İstanbul").len();
        let istanbul_name_len = "İstanbul".len();
        assert_eq!(source_span(name, 0..istanbul_key_len), 0..istanbul_name_len);
    }

    #[test]
    fn source_span_keeps_a_trailing_combining_mark() {
        // 一致がキー上の「が」で終わり、元の名前ではその「が」が `か` + U+3099 に分解されている
        // とき、結合濁点まで範囲に含める（`か` の直後で切ると「が」の後半が漏れる）。
        let name = "か\u{3099}いど.txt";
        assert_eq!(normalize_for_match(name), "がいど.txt");
        assert_eq!(source_span(name, 0.."が".len()), 0.."か\u{3099}".len());
    }
}
