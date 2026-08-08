//! migemo 辞書（読み → 単語）の保持と前方一致引き（#864）。
//!
//! 辞書ファイルは 1 行 1 読みの `読み(ひらがな)\t単語1\t単語2…` というテキスト。
//! 実在する 2 つの配布物で**行の並びが違う**（BSD 版の yet-another-migemo-dict は読み順、
//! GPL 版の migemo-dict-latest は読みの長い順）ため、ファイルの順序に依存せず
//! [`BTreeMap`] へ入れ直してから引く。ソート済みを前提にストリームで舐める実装にすると、
//! 片方の辞書でだけ何も引けなくなる。

use std::collections::{BTreeMap, BTreeSet};

/// 読み → 単語群。
#[derive(Debug, Default)]
pub struct MigemoDictionary {
    entries: BTreeMap<String, Vec<String>>,
}

impl MigemoDictionary {
    /// 辞書テキストを読み込む。
    ///
    /// 行区切りは CRLF / LF のどちらでもよい（配布物によって異なる）。タブを含まない行と
    /// 単語が 1 つも無い行は読み飛ばす。同じ読みが複数行に現れた場合は単語を足し合わせる。
    pub fn parse(text: &str) -> Self {
        let mut entries: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut fields = line.split('\t');
            let Some(reading) = fields.next().filter(|r| !r.is_empty()) else {
                continue;
            };
            for word in fields.filter(|w| !w.is_empty()) {
                entries
                    .entry(reading.to_string())
                    .or_default()
                    .push(word.to_string());
            }
        }

        Self { entries }
    }

    /// 登録された読みの数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 読みが 1 つも無いか。読み込みに失敗した辞書を「使わない」と判断するのに使う。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 読みが `prefix` で始まるエントリの単語を `out` へ集める。
    ///
    /// `out` の要素数が `limit` を超えた時点で打ち切り `false` を返す。呼び出し側は
    /// 打ち切られた候補集合を**使わない**（絞り込めていない候補で飛ぶと、利用者から見て
    /// 無関係な項目へカーソルが動く）。
    ///
    /// `prefix` が空のときは何も集めない。空の読みで引くと辞書全体が候補になり、
    /// 必ず `limit` を超えるだけで意味がないため。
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

    /// 実配布物と同じ形（`読み\t単語…`）の小さな辞書。実辞書ファイルには依存させない。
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
            "読みの前方一致で「けっ」から始まる全エントリの単語が集まる"
        );
    }

    #[test]
    fn stops_at_the_prefix_range_end() {
        // `BTreeMap::range` は上限を持たないので、接頭辞から外れた時点で抜けているか。
        // 抜け損なうと「こうこく」まで候補に入る。
        let dict = MigemoDictionary::parse(SAMPLE);
        let mut out = BTreeSet::new();
        assert!(dict.collect_words("けっさ", 100, &mut out));
        assert!(
            !out.contains("広告"),
            "接頭辞の範囲を越えて集めていない: {out:?}"
        );
    }

    #[test]
    fn reports_overflow_when_limit_exceeded() {
        let dict = MigemoDictionary::parse(SAMPLE);
        let mut out = BTreeSet::new();
        assert!(
            !dict.collect_words("けっ", 2, &mut out),
            "上限を超えたら false を返す"
        );
    }

    #[test]
    fn empty_prefix_collects_nothing() {
        let dict = MigemoDictionary::parse(SAMPLE);
        let mut out = BTreeSet::new();
        assert!(dict.collect_words("", 100, &mut out));
        assert!(out.is_empty(), "空の読みでは辞書全体を候補にしない");
    }

    #[test]
    fn tolerates_lf_only_and_malformed_lines() {
        // 配布物によって改行が違う。単語の無い行・空行は読み飛ばす。
        let dict = MigemoDictionary::parse("あい\t愛\nよみだけ\n\n\tたんごだけ\n");
        assert_eq!(dict.len(), 1, "単語の無い行は登録しない");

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
            "同じ読みが複数行に現れたら足し合わせる"
        );
    }

    #[test]
    fn is_independent_of_line_order() {
        // GPL 版の辞書は読みの長い順に並んでいる。並びを変えても同じ結果になること。
        let sorted = MigemoDictionary::parse("けっか\t結果\nけっさん\t決算\n");
        let reversed = MigemoDictionary::parse("けっさん\t決算\nけっか\t結果\n");

        let mut a = BTreeSet::new();
        let mut b = BTreeSet::new();
        assert!(sorted.collect_words("けっ", 100, &mut a));
        assert!(reversed.collect_words("けっ", 100, &mut b));
        assert_eq!(a, b, "行の並びに依存しない");
    }
}
