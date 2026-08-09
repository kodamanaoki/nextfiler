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
}
