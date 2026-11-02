//! Conversion from romaji to a hiragana reading (incremental search with migemo support, #864).
//!
//! A migemo dictionary is a table of "reading (hiragana) → word", so to query the dictionary with
//! romaji input such as `kessan`, it must first be converted to the reading `けっさん`. This module
//! holds only that conversion. It is pure string processing that references neither the
//! dictionary nor search, so it lives in domain.
//!
//! One kana can have several spellings (`shi` / `si`, `ja` / `zya` / `jya`). The table is closed
//! into a single invocation of [`romaji_table!`], and both the conversion that looks up by spelling
//! and "the kana that can start with this consonant" are derived **from the same table**. If the
//! consonant → kana mapping were kept in a separate table, adding one spelling would update only
//! one of them and slip through (the same kind of accident as #866 / #712).

/// The result of converting romaji to a reading.
///
/// Incremental search runs on every character, so it is the normal state for the end of the input
/// to be only a consonant before the vowel comes (the `s` of `kes`). The confirmed reading and the
/// unconfirmed consonant are returned separately, and the dictionary lookup side uses them to
/// narrow down to "a reading that starts with `け` and whose next kana is in the `さ` row".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// The confirmed hiragana.
    pub kana: String,
    /// The unconfirmed romaji (consonants) left at the end. Empty if everything is confirmed.
    pub pending: String,
}

impl Reading {
    fn new(kana: String, pending: String) -> Self {
        Self { kana, pending }
    }
}

/// Generates the table of romaji spellings and hiragana.
///
/// Each row is `"spelling" => "kana"`. Several spellings may be assigned to the same kana (the
/// reverse lookup is not used).
macro_rules! romaji_table {
    ($($romaji:literal => $kana:literal),* $(,)?) => {
        /// Spelling → kana. It is looked up by longest match, so the spellings need not have the
        /// same length.
        const ROMAJI_TABLE: &[(&str, &str)] = &[$(($romaji, $kana)),*];

        /// The number of characters of the longest spelling in the table. Used as the scan width
        /// of the longest match.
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
    // The `あ` row
    "a" => "あ", "i" => "い", "u" => "う", "e" => "え", "o" => "お",
    // The `か` row
    "ka" => "か", "ki" => "き", "ku" => "く", "ke" => "け", "ko" => "こ",
    "kya" => "きゃ", "kyi" => "きぃ", "kyu" => "きゅ", "kye" => "きぇ", "kyo" => "きょ",
    "ca" => "か", "cu" => "く", "co" => "こ",
    "qa" => "くぁ", "qi" => "くぃ", "qu" => "く", "qe" => "くぇ", "qo" => "くぉ",
    // The `が` row
    "ga" => "が", "gi" => "ぎ", "gu" => "ぐ", "ge" => "げ", "go" => "ご",
    "gya" => "ぎゃ", "gyi" => "ぎぃ", "gyu" => "ぎゅ", "gye" => "ぎぇ", "gyo" => "ぎょ",
    // The `さ` row
    "sa" => "さ", "si" => "し", "shi" => "し", "su" => "す", "se" => "せ", "so" => "そ",
    "sha" => "しゃ", "shu" => "しゅ", "she" => "しぇ", "sho" => "しょ",
    "sya" => "しゃ", "syi" => "しぃ", "syu" => "しゅ", "sye" => "しぇ", "syo" => "しょ",
    "ci" => "し", "ce" => "せ",
    // The `ざ` row
    "za" => "ざ", "zi" => "じ", "ji" => "じ", "zu" => "ず", "ze" => "ぜ", "zo" => "ぞ",
    "ja" => "じゃ", "ju" => "じゅ", "je" => "じぇ", "jo" => "じょ",
    "jya" => "じゃ", "jyi" => "じぃ", "jyu" => "じゅ", "jye" => "じぇ", "jyo" => "じょ",
    "zya" => "じゃ", "zyi" => "じぃ", "zyu" => "じゅ", "zye" => "じぇ", "zyo" => "じょ",
    // The `た` row
    "ta" => "た", "ti" => "ち", "chi" => "ち", "tu" => "つ", "tsu" => "つ",
    "te" => "て", "to" => "と",
    "cha" => "ちゃ", "chu" => "ちゅ", "che" => "ちぇ", "cho" => "ちょ",
    "tya" => "ちゃ", "tyi" => "ちぃ", "tyu" => "ちゅ", "tye" => "ちぇ", "tyo" => "ちょ",
    "cya" => "ちゃ", "cyi" => "ちぃ", "cyu" => "ちゅ", "cye" => "ちぇ", "cyo" => "ちょ",
    "tha" => "てゃ", "thi" => "てぃ", "thu" => "てゅ", "the" => "てぇ", "tho" => "てょ",
    "tsa" => "つぁ", "tsi" => "つぃ", "tse" => "つぇ", "tso" => "つぉ",
    "twu" => "とぅ",
    // The `だ` row
    "da" => "だ", "di" => "ぢ", "du" => "づ", "de" => "で", "do" => "ど",
    "dya" => "ぢゃ", "dyi" => "ぢぃ", "dyu" => "ぢゅ", "dye" => "ぢぇ", "dyo" => "ぢょ",
    "dha" => "でゃ", "dhi" => "でぃ", "dhu" => "でゅ", "dhe" => "でぇ", "dho" => "でょ",
    "dwu" => "どぅ",
    // The `な` row
    "na" => "な", "ni" => "に", "nu" => "ぬ", "ne" => "ね", "no" => "の",
    "nya" => "にゃ", "nyi" => "にぃ", "nyu" => "にゅ", "nye" => "にぇ", "nyo" => "にょ",
    // The `は` row
    "ha" => "は", "hi" => "ひ", "hu" => "ふ", "fu" => "ふ", "he" => "へ", "ho" => "ほ",
    "hya" => "ひゃ", "hyi" => "ひぃ", "hyu" => "ひゅ", "hye" => "ひぇ", "hyo" => "ひょ",
    "fa" => "ふぁ", "fi" => "ふぃ", "fe" => "ふぇ", "fo" => "ふぉ",
    "fya" => "ふゃ", "fyu" => "ふゅ", "fyo" => "ふょ",
    // The `ば` row
    "ba" => "ば", "bi" => "び", "bu" => "ぶ", "be" => "べ", "bo" => "ぼ",
    "bya" => "びゃ", "byi" => "びぃ", "byu" => "びゅ", "bye" => "びぇ", "byo" => "びょ",
    // The `ぱ` row
    "pa" => "ぱ", "pi" => "ぴ", "pu" => "ぷ", "pe" => "ぺ", "po" => "ぽ",
    "pya" => "ぴゃ", "pyi" => "ぴぃ", "pyu" => "ぴゅ", "pye" => "ぴぇ", "pyo" => "ぴょ",
    // The `ま` row
    "ma" => "ま", "mi" => "み", "mu" => "む", "me" => "め", "mo" => "も",
    "mya" => "みゃ", "myi" => "みぃ", "myu" => "みゅ", "mye" => "みぇ", "myo" => "みょ",
    // The `や` row
    "ya" => "や", "yi" => "い", "yu" => "ゆ", "ye" => "いぇ", "yo" => "よ",
    // The `ら` row
    "ra" => "ら", "ri" => "り", "ru" => "る", "re" => "れ", "ro" => "ろ",
    "rya" => "りゃ", "ryi" => "りぃ", "ryu" => "りゅ", "rye" => "りぇ", "ryo" => "りょ",
    // The `わ` row
    "wa" => "わ", "wi" => "うぃ", "wu" => "う", "we" => "うぇ", "wo" => "を",
    "wha" => "うぁ", "who" => "うぉ",
    // `ヴ`
    "va" => "ゔぁ", "vi" => "ゔぃ", "vu" => "ゔ", "ve" => "ゔぇ", "vo" => "ゔぉ",
    "vya" => "ゔゃ", "vyu" => "ゔゅ", "vyo" => "ゔょ",
    // Small kana (prefixed with `l` / `x`)
    "la" => "ぁ", "li" => "ぃ", "lu" => "ぅ", "le" => "ぇ", "lo" => "ぉ",
    "xa" => "ぁ", "xi" => "ぃ", "xu" => "ぅ", "xe" => "ぇ", "xo" => "ぉ",
    "lya" => "ゃ", "lyu" => "ゅ", "lyo" => "ょ", "ltu" => "っ", "ltsu" => "っ",
    "xya" => "ゃ", "xyu" => "ゅ", "xyo" => "ょ", "xtu" => "っ", "xtsu" => "っ",
    "lwa" => "ゎ", "xwa" => "ゎ",
    // The syllabic nasal. `nn` is a spelling that confirms `ん` even when a vowel follows.
    "nn" => "ん",
}

/// Vowels. Used to judge the syllabic nasal and the geminate consonant.
const VOWELS: &[u8] = b"aiueo";

/// Converts romaji into candidate readings.
///
/// There is not necessarily only one candidate returned. A trailing `n` can be a reading that ends
/// in `ん` (`kansan` → `かんさん`) and also a point partway to `na` and the like (`kansan` →
/// `かんさ` + `n`), so both are returned and the caller does a search that "hits either way". If
/// one of them were chosen, then at the moment `sin` is typed, either `新聞 (しんぶん)` or
/// `品質 (しんしつ)` would inevitably be dropped.
///
/// The input is expected to be lowercase ASCII letters (the input route of incremental search is
/// only `A-Z`). At the point where a character not in the table appears, the conversion stops and
/// the rest goes to [`Reading::pending`].
pub fn to_readings(romaji: &str) -> Vec<Reading> {
    let primary = convert(romaji);

    // If it ends in `ん` and the end of the input is a single `n` (not confirmed explicitly with
    // `nn` or `n'`), it is also partway to `na` and the like. Add the reading with the `ん`
    // dropped as another candidate.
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

/// Converts into a single reading by greedy longest match.
fn convert(romaji: &str) -> Reading {
    let bytes = romaji.as_bytes();
    let mut kana = String::with_capacity(romaji.len() * 3);
    let mut i = 0;

    while i < bytes.len() {
        // Geminate consonant: the same consonant twice in a row (`kk` / `ss` / `tt`). `nn` is the
        // syllabic nasal, so it is excluded.
        if is_consonant(bytes[i])
            && bytes[i] != b'n'
            && i + 1 < bytes.len()
            && bytes[i + 1] == bytes[i]
        {
            kana.push('っ');
            i += 1;
            continue;
        }

        // Syllabic nasal: the `n` is followed by neither a vowel nor `y` (the `n` of `kanji`, a
        // trailing `n`). `nn` / `n'` are held on the table side, so they never come here.
        if bytes[i] == b'n'
            && !(i + 1 < bytes.len() && (is_vowel(bytes[i + 1]) || bytes[i + 1] == b'y'))
            && !starts_with_at(bytes, i, b"nn")
        {
            kana.push('ん');
            i += 1;
            continue;
        }

        // Longest match against the table.
        //
        // The cut is done with `str::get`. Slicing directly with `&romaji[i..i + len]` would split a
        // character boundary and **panic** on input containing non-ASCII (such as `kあ`). The
        // current callers pass only the `A-Z` of incremental search, but this function is `pub`, so
        // it cannot choose its input.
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
            // A spelling not in the table. Take the rest back as unconfirmed (the `s` of `kes` is this).
            return Reading::new(kana, romaji[i..].to_string());
        }
    }

    Reading::new(kana, String::new())
}

/// Looks up the kana from a spelling.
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

/// Returns the first characters of the kana that can follow an unconfirmed consonant sequence.
///
/// From `けっさ` + unconfirmed `n` it derives "the next is in the `な` row (`な` `に` `ぬ` `ね` `の`
/// `にゃ`…)", which is used to narrow down the dictionary lookup. The mapping is derived from
/// [`ROMAJI_TABLE`], so this function alone cannot be left stale when a spelling is added.
///
/// It is assumed that the geminate consonant (the second and later `s` of `kess`) has been removed
/// before the call.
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

    /// The table of expected conversion values. Compared with the first candidate of `to_readings`
    /// (the primary conversion).
    ///
    /// With the table kept outside the function, adding a spelling only needs one more line here to
    /// increase the checks.
    const CASES: &[(&str, &str, &str)] = &[
        // (input, expected kana, expected pending)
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
        // Stop at the point of entering a spelling not in the table (`th` is partway to `tha`…, so
        // it cannot be confirmed).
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
                "conversion of input {input:?}"
            );
        }
    }

    #[test]
    fn trailing_bare_n_yields_both_readings() {
        // A trailing `n` can be a reading that ends in `ん` and also a point partway to the `な` row.
        let readings = to_readings("kansan");
        assert_eq!(
            readings,
            vec![
                Reading::new("かんさん".to_string(), String::new()),
                Reading::new("かんさ".to_string(), "n".to_string()),
            ],
            "a trailing n returns both the confirmed and the unconfirmed reading"
        );
    }

    #[test]
    fn explicit_nn_is_not_ambiguous() {
        // If `nn` was typed explicitly, `ん` is confirmed. A candidate continuing to the `な` row is
        // not returned.
        let readings = to_readings("kansann");
        assert_eq!(
            readings.len(),
            1,
            "input confirmed with nn has one candidate"
        );
        assert_eq!(readings[0].kana, "かんさん");
        assert!(readings[0].pending.is_empty());
    }

    #[test]
    fn n_before_vowel_is_na_row() {
        // `な` is not the syllabic nasal. If a vowel directly follows the `n`, it is read as the `な` row.
        assert_eq!(to_readings("kana")[0].kana, "かな");
        assert_eq!(to_readings("kanya")[0].kana, "かにゃ");
    }

    #[test]
    fn kana_heads_are_derived_from_the_table() {
        let heads = kana_heads_for("s");
        for expected in ['さ', 'し', 'す', 'せ', 'そ'] {
            assert!(
                heads.contains(&expected),
                "{expected} can follow an unconfirmed s: {heads:?}"
            );
        }
        assert!(
            !heads.contains(&'か'),
            "the `か` row cannot follow s: {heads:?}"
        );

        // The spellings of contracted sounds (`sha` / `sya`) are also picked up from the same table.
        assert!(
            heads.contains(&'し'),
            "`し` of sha / sya is included too: {heads:?}"
        );
    }

    #[test]
    fn unknown_spelling_becomes_pending() {
        // Stops at a spelling not in the table. What could be converted is kept.
        let reading = &to_readings("kaq")[0];
        assert_eq!(reading.kana, "か");
        assert_eq!(reading.pending, "q");
    }

    #[test]
    fn non_ascii_input_does_not_panic() {
        // When it sliced directly, it split a byte boundary in the middle of non-ASCII and
        // panicked. It now advances as far as it can convert and returns the rest as unconfirmed.
        let reading = &to_readings("kあ")[0];
        assert_eq!(reading.kana, "");
        assert_eq!(
            reading.pending, "kあ",
            "k alone is not in the table, so it is unconfirmed from there"
        );

        let reading = &to_readings("kaあい")[0];
        assert_eq!(reading.kana, "か");
        assert_eq!(reading.pending, "あい");

        // It does not fall over even with non-ASCII from the start.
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
            "the scan width of the longest match equals the longest spelling in the table"
        );
    }
}
