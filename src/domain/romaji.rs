//! ローマ字 → ひらがな読みの変換（#864 migemo 対応インクリメンタルサーチ）。
//!
//! migemo 辞書は「読み(ひらがな) → 単語」の対応表なので、`kessan` のようなローマ字入力を
//! 辞書に問い合わせるには、まず読み `けっさん` へ直す必要がある。ここはその変換だけを持つ。
//! 辞書も検索も参照しない純粋な文字列処理なので domain に置く。
//!
//! 綴りは 1 つのかなに対して複数ありうる（`shi` / `si`、`ja` / `zya` / `jya`）。表を
//! [`romaji_table!`] の 1 呼び出しに閉じ、綴りから引く変換と「この子音で始まりうるかな」を
//! **同じ表から**導く。子音 → かなの対応を別表に持つと、綴りを 1 行足したときに片方だけ
//! 更新して素通りする（#866 / #712 と同型の事故）。

/// ローマ字を読みへ変換した結果。
///
/// インクリメンタルサーチは 1 文字ごとに走るため、入力の末尾は母音が来る前の
/// 子音だけ（`kes` の `s`）で終わることが常態になる。確定した読みと未確定の子音を
/// 分けて返し、辞書引き側が「`け` で始まり、次が `さ行` の読み」という絞り込みに使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// 確定したひらがな。
    pub kana: String,
    /// 末尾に残った未確定のローマ字（子音列）。確定していれば空。
    pub pending: String,
}

impl Reading {
    fn new(kana: String, pending: String) -> Self {
        Self { kana, pending }
    }
}

/// ローマ字の綴りとひらがなの対応表を生成する。
///
/// 各行は `"綴り" => "かな"`。同じかなへ複数の綴りを割り当ててよい（逆引きは使わない）。
macro_rules! romaji_table {
    ($($romaji:literal => $kana:literal),* $(,)?) => {
        /// 綴り → かな。最長一致で引くため、綴りの長さは揃っていなくてよい。
        const ROMAJI_TABLE: &[(&str, &str)] = &[$(($romaji, $kana)),*];

        /// 表中で最も長い綴りの文字数。最長一致の走査幅に使う。
        const MAX_ROMAJI_LEN: usize = {
            let mut max = 0;
            let table = [$($romaji.len()),*];
            let mut i = 0;
            while i < table.len() {
                if table[i] > max {
                    max = table[i];
                }
                i += 1;
            }
            max
        };
    };
}

romaji_table! {
    // あ行
    "a" => "あ", "i" => "い", "u" => "う", "e" => "え", "o" => "お",
    // か行
    "ka" => "か", "ki" => "き", "ku" => "く", "ke" => "け", "ko" => "こ",
    "kya" => "きゃ", "kyi" => "きぃ", "kyu" => "きゅ", "kye" => "きぇ", "kyo" => "きょ",
    "ca" => "か", "cu" => "く", "co" => "こ",
    "qa" => "くぁ", "qi" => "くぃ", "qu" => "く", "qe" => "くぇ", "qo" => "くぉ",
    // が行
    "ga" => "が", "gi" => "ぎ", "gu" => "ぐ", "ge" => "げ", "go" => "ご",
    "gya" => "ぎゃ", "gyi" => "ぎぃ", "gyu" => "ぎゅ", "gye" => "ぎぇ", "gyo" => "ぎょ",
    // さ行
    "sa" => "さ", "si" => "し", "shi" => "し", "su" => "す", "se" => "せ", "so" => "そ",
    "sha" => "しゃ", "shu" => "しゅ", "she" => "しぇ", "sho" => "しょ",
    "sya" => "しゃ", "syi" => "しぃ", "syu" => "しゅ", "sye" => "しぇ", "syo" => "しょ",
    "ci" => "し", "ce" => "せ",
    // ざ行
    "za" => "ざ", "zi" => "じ", "ji" => "じ", "zu" => "ず", "ze" => "ぜ", "zo" => "ぞ",
    "ja" => "じゃ", "ju" => "じゅ", "je" => "じぇ", "jo" => "じょ",
    "jya" => "じゃ", "jyi" => "じぃ", "jyu" => "じゅ", "jye" => "じぇ", "jyo" => "じょ",
    "zya" => "じゃ", "zyi" => "じぃ", "zyu" => "じゅ", "zye" => "じぇ", "zyo" => "じょ",
    // た行
    "ta" => "た", "ti" => "ち", "chi" => "ち", "tu" => "つ", "tsu" => "つ",
    "te" => "て", "to" => "と",
    "cha" => "ちゃ", "chu" => "ちゅ", "che" => "ちぇ", "cho" => "ちょ",
    "tya" => "ちゃ", "tyi" => "ちぃ", "tyu" => "ちゅ", "tye" => "ちぇ", "tyo" => "ちょ",
    "cya" => "ちゃ", "cyi" => "ちぃ", "cyu" => "ちゅ", "cye" => "ちぇ", "cyo" => "ちょ",
    "tha" => "てゃ", "thi" => "てぃ", "thu" => "てゅ", "the" => "てぇ", "tho" => "てょ",
    "tsa" => "つぁ", "tsi" => "つぃ", "tse" => "つぇ", "tso" => "つぉ",
    "twu" => "とぅ",
    // だ行
    "da" => "だ", "di" => "ぢ", "du" => "づ", "de" => "で", "do" => "ど",
    "dya" => "ぢゃ", "dyi" => "ぢぃ", "dyu" => "ぢゅ", "dye" => "ぢぇ", "dyo" => "ぢょ",
    "dha" => "でゃ", "dhi" => "でぃ", "dhu" => "でゅ", "dhe" => "でぇ", "dho" => "でょ",
    "dwu" => "どぅ",
    // な行
    "na" => "な", "ni" => "に", "nu" => "ぬ", "ne" => "ね", "no" => "の",
    "nya" => "にゃ", "nyi" => "にぃ", "nyu" => "にゅ", "nye" => "にぇ", "nyo" => "にょ",
    // は行
    "ha" => "は", "hi" => "ひ", "hu" => "ふ", "fu" => "ふ", "he" => "へ", "ho" => "ほ",
    "hya" => "ひゃ", "hyi" => "ひぃ", "hyu" => "ひゅ", "hye" => "ひぇ", "hyo" => "ひょ",
    "fa" => "ふぁ", "fi" => "ふぃ", "fe" => "ふぇ", "fo" => "ふぉ",
    "fya" => "ふゃ", "fyu" => "ふゅ", "fyo" => "ふょ",
    // ば行
    "ba" => "ば", "bi" => "び", "bu" => "ぶ", "be" => "べ", "bo" => "ぼ",
    "bya" => "びゃ", "byi" => "びぃ", "byu" => "びゅ", "bye" => "びぇ", "byo" => "びょ",
    // ぱ行
    "pa" => "ぱ", "pi" => "ぴ", "pu" => "ぷ", "pe" => "ぺ", "po" => "ぽ",
    "pya" => "ぴゃ", "pyi" => "ぴぃ", "pyu" => "ぴゅ", "pye" => "ぴぇ", "pyo" => "ぴょ",
    // ま行
    "ma" => "ま", "mi" => "み", "mu" => "む", "me" => "め", "mo" => "も",
    "mya" => "みゃ", "myi" => "みぃ", "myu" => "みゅ", "mye" => "みぇ", "myo" => "みょ",
    // や行
    "ya" => "や", "yi" => "い", "yu" => "ゆ", "ye" => "いぇ", "yo" => "よ",
    // ら行
    "ra" => "ら", "ri" => "り", "ru" => "る", "re" => "れ", "ro" => "ろ",
    "rya" => "りゃ", "ryi" => "りぃ", "ryu" => "りゅ", "rye" => "りぇ", "ryo" => "りょ",
    // わ行
    "wa" => "わ", "wi" => "うぃ", "wu" => "う", "we" => "うぇ", "wo" => "を",
    "wha" => "うぁ", "who" => "うぉ",
    // ヴ
    "va" => "ゔぁ", "vi" => "ゔぃ", "vu" => "ゔ", "ve" => "ゔぇ", "vo" => "ゔぉ",
    "vya" => "ゔゃ", "vyu" => "ゔゅ", "vyo" => "ゔょ",
    // 小書き（`l` / `x` 前置）
    "la" => "ぁ", "li" => "ぃ", "lu" => "ぅ", "le" => "ぇ", "lo" => "ぉ",
    "xa" => "ぁ", "xi" => "ぃ", "xu" => "ぅ", "xe" => "ぇ", "xo" => "ぉ",
    "lya" => "ゃ", "lyu" => "ゅ", "lyo" => "ょ", "ltu" => "っ", "ltsu" => "っ",
    "xya" => "ゃ", "xyu" => "ゅ", "xyo" => "ょ", "xtu" => "っ", "xtsu" => "っ",
    "lwa" => "ゎ", "xwa" => "ゎ",
    // 撥音。`nn` は次が母音でも「ん」で確定させる綴り。
    "nn" => "ん",
}

/// 母音。撥音・促音の判定に使う。
const VOWELS: &[u8] = b"aiueo";

/// ローマ字を読みの候補へ変換する。
///
/// 返す候補は 1 つとは限らない。末尾の `n` は「ん」で終わった読み（`kansan` → `かんさん`）
/// にも、`na` 等へ続く途中（`kansan` → `かんさ` + `n`）にもなりうるため、両方返して
/// 呼び出し側に「どちらでも当たる」検索をさせる。どちらか一方に決めてしまうと、
/// `sin` と打った時点で「新聞(しんぶん)」が落ちるか「品質(しんしつ)」が落ちるかの
/// どちらかが必ず起きる。
///
/// 入力は ASCII 英小文字を想定する（インクリメンタルサーチの入力経路が `A-Z` のみ）。
/// 表に無い文字が現れた時点で変換を打ち切り、そこから先を [`Reading::pending`] へ回す。
pub fn to_readings(romaji: &str) -> Vec<Reading> {
    let primary = convert(romaji);

    // 末尾が「ん」で終わり、かつ入力の末尾が `n` 1 文字（`nn` や `n'` で明示的に確定させた
    // わけではない）なら、まだ `na` 等へ続く途中でもある。`ん` を落とした読みを別候補に足す。
    let ends_with_bare_n = romaji.ends_with('n')
        && !romaji.ends_with("nn")
        && primary.pending.is_empty()
        && primary.kana.ends_with('ん');
    if ends_with_bare_n {
        let mut without_n = primary.kana.clone();
        without_n.pop();
        return vec![primary, Reading::new(without_n, "n".to_string())];
    }

    vec![primary]
}

/// 貪欲な最長一致で 1 本の読みへ変換する。
fn convert(romaji: &str) -> Reading {
    let bytes = romaji.as_bytes();
    let mut kana = String::with_capacity(romaji.len() * 3);
    let mut i = 0;

    while i < bytes.len() {
        // 促音: 同じ子音が 2 つ続く（`kk` / `ss` / `tt`）。`nn` は撥音なので除く。
        if is_consonant(bytes[i])
            && bytes[i] != b'n'
            && i + 1 < bytes.len()
            && bytes[i + 1] == bytes[i]
        {
            kana.push('っ');
            i += 1;
            continue;
        }

        // 撥音: `n` の次が母音でも `y` でもない（`kanji` の `n`、末尾の `n`）。
        // `nn` / `n'` は表側に持たせてあるので、ここへは来ない。
        if bytes[i] == b'n'
            && !(i + 1 < bytes.len() && (is_vowel(bytes[i + 1]) || bytes[i + 1] == b'y'))
            && !starts_with_at(bytes, i, b"nn")
        {
            kana.push('ん');
            i += 1;
            continue;
        }

        // 表の最長一致。
        //
        // 切り出しは `str::get` で行う。`&romaji[i..i + len]` と直接スライスすると、
        // 非 ASCII を含む入力（`kあ` など）で文字境界を割って **panic** する。今の呼び出し元は
        // インクリメンタルサーチの `A-Z` だけだが、この関数は `pub` なので入力を選ばない。
        let mut matched = false;
        let max = MAX_ROMAJI_LEN.min(bytes.len() - i);
        for len in (1..=max).rev() {
            let Some(spell) = romaji.get(i..i + len) else {
                continue;
            };
            if let Some(k) = lookup(spell) {
                kana.push_str(k);
                i += len;
                matched = true;
                break;
            }
        }
        if !matched {
            // 表に無い綴り。ここから先は未確定として持ち帰る（`kes` の `s` はこれ）。
            return Reading::new(kana, romaji[i..].to_string());
        }
    }

    Reading::new(kana, String::new())
}

/// 綴りからかなを引く。
fn lookup(spell: &str) -> Option<&'static str> {
    ROMAJI_TABLE
        .iter()
        .find(|(romaji, _)| *romaji == spell)
        .map(|(_, kana)| *kana)
}

fn is_vowel(b: u8) -> bool {
    VOWELS.contains(&b)
}

fn is_consonant(b: u8) -> bool {
    b.is_ascii_lowercase() && !is_vowel(b)
}

fn starts_with_at(bytes: &[u8], at: usize, needle: &[u8]) -> bool {
    bytes.len() >= at + needle.len() && &bytes[at..at + needle.len()] == needle
}

/// 未確定の子音列に続きうるかなの先頭文字を返す。
///
/// `けっさ` + 未確定 `n` から「次は `な行`（`な` `に` `ぬ` `ね` `の` `にゃ`…）」を導き、
/// 辞書引きの絞り込みに使う。対応は [`ROMAJI_TABLE`] から導出するので、綴りを足したときに
/// この関数だけ古いままになることがない。
///
/// 促音（`kess` の 2 つ目以降の `s`）は呼び出し前に取り除かれている前提。
pub fn kana_heads_for(pending: &str) -> Vec<char> {
    let mut heads: Vec<char> = ROMAJI_TABLE
        .iter()
        .filter(|(romaji, _)| romaji.starts_with(pending))
        .filter_map(|(_, kana)| kana.chars().next())
        .collect();
    heads.sort_unstable();
    heads.dedup();
    heads
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 変換の期待値表。`to_readings` の先頭候補（主変換）と突き合わせる。
    ///
    /// 表を関数の外に出しておくと、綴りを足したときにここへ 1 行足すだけで検査が増える。
    const CASES: &[(&str, &str, &str)] = &[
        // (入力, 期待するかな, 期待する未確定)
        ("kessan", "けっさん", ""),
        ("kes", "け", "s"),
        ("kess", "けっ", "s"),
        ("kessa", "けっさ", ""),
        ("k", "", "k"),
        ("shinbun", "しんぶん", ""),
        ("sinbun", "しんぶん", ""),
        ("nihongo", "にほんご", ""),
        ("kyou", "きょう", ""),
        ("gakkou", "がっこう", ""),
        ("hyouka", "ひょうか", ""),
        ("jisho", "じしょ", ""),
        ("zisyo", "じしょ", ""),
        ("chuui", "ちゅうい", ""),
        ("tyuui", "ちゅうい", ""),
        ("matte", "まって", ""),
        ("konnnichiha", "こんにちは", ""),
        ("fairu", "ふぁいる", ""),
        // 表に無い綴りへ入った時点で打ち切る（`th` は `tha`…の途中なので確定できない）。
        ("shashinth", "しゃしん", "th"),
        ("ryokou", "りょこう", ""),
        ("happyou", "はっぴょう", ""),
    ];

    #[test]
    fn converts_romaji_to_kana() {
        for (input, kana, pending) in CASES {
            let readings = to_readings(input);
            let primary = &readings[0];
            assert_eq!(
                (primary.kana.as_str(), primary.pending.as_str()),
                (*kana, *pending),
                "入力 {input:?} の変換"
            );
        }
    }

    #[test]
    fn trailing_bare_n_yields_both_readings() {
        // 末尾の `n` は「ん」で終わった読みにも、`な行`へ続く途中にもなる。
        let readings = to_readings("kansan");
        assert_eq!(
            readings,
            vec![
                Reading::new("かんさん".to_string(), String::new()),
                Reading::new("かんさ".to_string(), "n".to_string()),
            ],
            "末尾 n は確定・未確定の両方を返す"
        );
    }

    #[test]
    fn explicit_nn_is_not_ambiguous() {
        // `nn` と明示的に打ったなら「ん」で確定。`な行`へ続く候補は返さない。
        let readings = to_readings("kansann");
        assert_eq!(readings.len(), 1, "nn で確定させた入力は候補 1 本");
        assert_eq!(readings[0].kana, "かんさん");
        assert!(readings[0].pending.is_empty());
    }

    #[test]
    fn n_before_vowel_is_na_row() {
        // `な` は撥音ではない。`n` の直後が母音なら な行として読む。
        assert_eq!(to_readings("kana")[0].kana, "かな");
        assert_eq!(to_readings("kanya")[0].kana, "かにゃ");
    }

    #[test]
    fn kana_heads_are_derived_from_the_table() {
        let heads = kana_heads_for("s");
        for expected in ['さ', 'し', 'す', 'せ', 'そ'] {
            assert!(
                heads.contains(&expected),
                "未確定 s には {expected} が続きうる: {heads:?}"
            );
        }
        assert!(!heads.contains(&'か'), "s から か行は続かない: {heads:?}");

        // 拗音の綴り（`sha` / `sya`）も同じ表から拾えている。
        assert!(heads.contains(&'し'), "sha / sya の `し` も含む: {heads:?}");
    }

    #[test]
    fn unknown_spelling_becomes_pending() {
        // 表に無い綴りで打ち切る。変換できたところまでは残す。
        let reading = &to_readings("kaq")[0];
        assert_eq!(reading.kana, "か");
        assert_eq!(reading.pending, "q");
    }

    #[test]
    fn non_ascii_input_does_not_panic() {
        // 直接スライスしていた頃は、非 ASCII の途中でバイト境界を割って panic した。
        // 変換できるところまで進み、残りを未確定として返す。
        let reading = &to_readings("kあ")[0];
        assert_eq!(reading.kana, "");
        assert_eq!(reading.pending, "kあ", "k 単独は表に無いのでそこから未確定");

        let reading = &to_readings("kaあい")[0];
        assert_eq!(reading.kana, "か");
        assert_eq!(reading.pending, "あい");

        // 先頭から非 ASCII でも落ちない。
        assert_eq!(to_readings("あ")[0].pending, "あ");
    }

    #[test]
    fn empty_input_is_empty_reading() {
        let readings = to_readings("");
        assert_eq!(readings.len(), 1);
        assert!(readings[0].kana.is_empty());
        assert!(readings[0].pending.is_empty());
    }

    #[test]
    fn max_romaji_len_matches_the_table() {
        let actual = ROMAJI_TABLE
            .iter()
            .map(|(romaji, _)| romaji.len())
            .max()
            .unwrap();
        assert_eq!(
            MAX_ROMAJI_LEN, actual,
            "最長一致の走査幅が表の最長綴りと一致している"
        );
    }
}
