//! インクリメンタルサーチの照合規則（#864 / #1469）。
//!
//! `Shift+[A-Z]` で始まるリスト内検索（`docs/dev/specs/operations/incremental_search.md`）が
//! 「この表示名は今のクエリに該当するか」を判断する**唯一の場所**。
//!
//! 判定は元々 `SearchController` の順方向・逆方向の走査と、検索開始時の「現在の項目が既に
//! 該当するか」の 3 か所へ `starts_with` が直接書かれていた。migemo の分岐をそのまま足すと、
//! 入口を 1 つ増やすたびに同じ取りこぼしが再発する（#1274 で同型の失敗をした）ので、規則を
//! この型に閉じて 3 か所はここを呼ぶだけにしてある。
//!
//! （呼び出し元の名前は本文で示すだけに留める。application から presentation へは
//! doc リンクであっても向けない。）
//!
//! migemo 辞書が無い・無効・候補が多すぎるときは、**従来と同一の ASCII 前方一致**に落ちる。
//!
//! [`IncrementalMatchMode`] で該当の取り方を切り替える。既定の [`Prefix`](IncrementalMatchMode::Prefix)
//! は表示名の先頭からの一致（前方一致であって部分一致ではない）、
//! [`Substring`](IncrementalMatchMode::Substring) は名前中のどこかへの一致を該当とする。

use crate::application::migemo::{
    CandidateSet, MigemoDictionary, candidates, normalize_for_match, source_span,
};
use crate::domain::config::IncrementalSearchConfig;
use std::ops::Range;

/// インクリメンタルサーチの該当判定の方式（#1469）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IncrementalMatchMode {
    /// 表示名の先頭からの一致（既定）。
    #[default]
    Prefix,
    /// 表示名中のどこかへの一致。
    Substring,
}

impl IncrementalMatchMode {
    /// 設定から方式を決める。`None`・未設定・空値は [`Prefix`](Self::Prefix)。
    /// 綴りが不明な値は警告を出したうえで [`Prefix`](Self::Prefix) へ落ちる
    /// （#1446 と同じ理由——不正値がこの 1 項目だけを既定へ落とし、`AppConfig` 全体の
    /// デシリアライズを道連れにしない）。
    pub fn from_config(cfg: Option<&IncrementalSearchConfig>) -> Self {
        let Some(mode) = cfg.and_then(|cfg| cfg.match_mode.as_deref()) else {
            return Self::Prefix;
        };
        match mode.to_ascii_lowercase().as_str() {
            "prefix" => Self::Prefix,
            "substring" => Self::Substring,
            other => {
                log::warn!("incremental_search.match_mode の値が不明: {other}（prefix へ既定）");
                Self::Prefix
            }
        }
    }
}

/// クエリ 1 つ分の照合器。
///
/// クエリが変わったときだけ組み直す。表示名 1 件ごとに辞書を引くと、1,000 件のフォルダーで
/// 1 キー入力あたり 1,000 回の辞書引きになる。
#[derive(Debug)]
pub struct IncrementalMatcher {
    /// 小文字化済みのクエリ。ASCII 一致（従来の挙動）に使う。
    query_lower: String,
    /// migemo の候補集合。辞書が無い・候補が多すぎる場合は `None`。
    candidates: Option<CandidateSet>,
    /// 該当判定の方式。
    mode: IncrementalMatchMode,
}

impl IncrementalMatcher {
    /// クエリと（あれば）辞書、該当判定の方式から照合器を組む。
    pub fn new(query: &str, dict: Option<&MigemoDictionary>, mode: IncrementalMatchMode) -> Self {
        // 表示名側と同じ正規形にしておく（クエリは `A-Z` 由来なので実質は小文字化だけだが、
        // 比べる 2 つを別の関数で作らないほうが後で食い違わない）。
        let query_lower = normalize_for_match(query);
        let candidates = dict.and_then(|dict| candidates::build(&query_lower, dict));
        Self {
            query_lower,
            candidates,
            mode,
        }
    }

    /// クエリの無い照合器。検索していない間の置き場所。
    pub fn empty() -> Self {
        Self {
            query_lower: String::new(),
            candidates: None,
            mode: IncrementalMatchMode::Prefix,
        }
    }

    /// 正規化済みキー `name_key` 上での一致範囲を探す。
    ///
    /// - [`Prefix`](IncrementalMatchMode::Prefix): ASCII 前方一致（`0..query.len()`）と
    ///   migemo の `longest_at(key, 0)` のうち長い方。
    /// - [`Substring`](IncrementalMatchMode::Substring): 各 char 境界 `s` について ASCII
    ///   （`key[s..].starts_with(query)`）と migemo の `longest_at(key, s)` を見て、
    ///   **最も左**の開始位置を採る。同じ開始位置なら長い方。
    ///
    /// 空クエリは常に `0..0`（従来どおり全一致）。
    fn find_key(&self, name_key: &str) -> Option<Range<usize>> {
        if self.query_lower.is_empty() {
            return Some(0..0);
        }

        match self.mode {
            IncrementalMatchMode::Prefix => {
                let ascii_end = if name_key.starts_with(&self.query_lower) {
                    Some(self.query_lower.len())
                } else {
                    None
                };
                let migemo_end = self
                    .candidates
                    .as_ref()
                    .and_then(|set| set.longest_at(name_key, 0));
                let end = match (ascii_end, migemo_end) {
                    (Some(a), Some(m)) => Some(a.max(m)),
                    (Some(a), None) => Some(a),
                    (None, Some(m)) => Some(m),
                    (None, None) => None,
                };
                end.map(|end| 0..end)
            }
            IncrementalMatchMode::Substring => {
                let mut best: Option<Range<usize>> = None;
                for (start, _) in name_key.char_indices() {
                    let ascii_end = if name_key[start..].starts_with(&self.query_lower) {
                        Some(start + self.query_lower.len())
                    } else {
                        None
                    };
                    let migemo_end = self
                        .candidates
                        .as_ref()
                        .and_then(|set| set.longest_at(name_key, start));
                    let end = match (ascii_end, migemo_end) {
                        (Some(a), Some(m)) => Some(a.max(m)),
                        (Some(a), None) => Some(a),
                        (None, Some(m)) => Some(m),
                        (None, None) => None,
                    };
                    if let Some(end) = end {
                        // 最も左の開始位置を優先。既に見つけていれば、それより右の開始位置は
                        // 見る必要が無い（左優先が確定した時点で打ち切ってよい）。
                        if let Some(current) = &best {
                            if current.start < start {
                                break;
                            }
                            if current.start == start && current.end >= end {
                                continue;
                            }
                        }
                        best = Some(start..end);
                    }
                }
                best
            }
        }
    }

    /// 表示名 `name` が現在のクエリに該当するか。
    ///
    /// 大文字小文字は区別せず、Unicode の合成形も揃えてから比べる
    /// （[`normalize_for_match`]）。migemo の候補があれば、ASCII 一致に
    /// **加えて**候補一致でも該当とする（従来当たっていた名前が当たらなくなることはない）。
    pub fn matches(&self, name: &str) -> bool {
        self.find_key(&normalize_for_match(name)).is_some()
    }

    /// 表示名 `name` の中で現在のクエリに該当する範囲（元の `name` 上のバイト範囲）。
    /// 該当しなければ `None`。
    pub fn match_span(&self, name: &str) -> Option<Range<usize>> {
        let name_key = normalize_for_match(name);
        let key_range = self.find_key(&name_key)?;
        Some(source_span(name, key_range))
    }

    /// migemo の候補集合を持っているか（テストと診断用）。
    pub fn has_migemo_candidates(&self) -> bool {
        self.candidates.is_some()
    }

    /// クエリを持っているか（空でないか）。
    pub fn has_query(&self) -> bool {
        !self.query_lower.is_empty()
    }

    /// インクリメンタルサーチの該当規則（名前一致＋マークサーチ中はチェック済みのみ）の
    /// **唯一の定義**。`SearchController::is_hit` と一覧ビューのスクロールマーカー（#2294）が
    /// ここを通る。
    pub fn is_hit(&self, name: &str, marked_only: bool, is_checked: bool) -> bool {
        self.matches(name) && (!marked_only || is_checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict() -> MigemoDictionary {
        MigemoDictionary::parse("けっさん\t決算\nほうこく\t報告\n")
    }

    #[test]
    fn falls_back_to_ascii_prefix_without_dictionary() {
        // 辞書が無いときは従来どおりの ASCII 前方一致。受け入れ基準の
        // 「辞書未配置でも従来の検索が劣化しない」がこれ。
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        assert!(matcher.matches("README.md"));
        assert!(matcher.matches("report.txt"));
        assert!(!matcher.matches("決算資料.xlsx"));
        assert!(!matcher.has_migemo_candidates());
    }

    #[test]
    fn ascii_prefix_is_case_insensitive() {
        let matcher = IncrementalMatcher::new("RE", None, IncrementalMatchMode::Prefix);
        assert!(matcher.matches("readme.md"));
        assert!(matcher.matches("README.md"));
    }

    #[test]
    fn matches_japanese_name_with_dictionary() {
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(matcher.matches("決算資料.xlsx"));
        assert!(!matcher.matches("報告書.docx"));
    }

    #[test]
    fn ascii_prefix_still_wins_with_dictionary() {
        // 辞書があっても ASCII 前方一致は生きている。`kessan` で始まる英字名も当たる。
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(matcher.matches("kessan_report.txt"));
    }

    #[test]
    fn empty_matcher_matches_everything() {
        // 空クエリの `starts_with("")` は常に真。検索していない間の置き場所なので、
        // 走査に使われることはないが、挙動を明示しておく。
        let matcher = IncrementalMatcher::empty();
        assert!(matcher.matches("anything"));
    }

    #[test]
    fn matches_only_at_the_head() {
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(
            !matcher.matches("2026年決算.xlsx"),
            "前方一致であって部分一致ではない"
        );
    }

    #[test]
    fn matches_decomposed_names() {
        // 走査は生の表示名を渡してくるので、正規化はこの型の責任。
        // 分解済みの濁点（macOS 由来のファイル名）でも当たること。
        let dict = MigemoDictionary::parse("がっこう\t学校\n");
        let matcher = IncrementalMatcher::new("gakkou", Some(&dict), IncrementalMatchMode::Prefix);

        assert!(matcher.matches("学校案内.pdf"), "合成済みの漢字名");
        assert!(
            matcher.matches("か\u{3099}っこう.txt"),
            "分解済みのひらがな名（素の to_lowercase() だけでは当たらない）"
        );
    }

    #[test]
    fn prefix_span_covers_query() {
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        assert_eq!(matcher.match_span("README.md"), Some(0..2));
    }

    #[test]
    fn substring_mode_matches_middle() {
        let matcher = IncrementalMatcher::new("port", None, IncrementalMatchMode::Substring);
        assert!(matcher.matches("report.txt"));
        assert_eq!(matcher.match_span("report.txt"), Some(2..6));
    }

    #[test]
    fn prefix_mode_rejects_middle() {
        let matcher = IncrementalMatcher::new("port", None, IncrementalMatchMode::Prefix);
        assert!(!matcher.matches("report.txt"));
    }

    #[test]
    fn migemo_span_picks_longest_candidate() {
        // "kes" は「け」+ 未確定 `s`（促音含む）なので、"けっ"（→「決」）と "けっさん"
        // （→「決算」、"けっさん".starts_with("けっ") で同じ候補集合に入る）の両方が候補になる。
        let dict = MigemoDictionary::parse("けっ\t決\nけっさん\t決算\n");
        let matcher = IncrementalMatcher::new("kes", Some(&dict), IncrementalMatchMode::Prefix);
        assert_eq!(
            matcher.match_span("決算資料.xlsx"),
            Some(0.."決算".len()),
            "「決」でなく「決算」まで拾う"
        );
    }

    #[test]
    fn substring_mode_applies_to_migemo() {
        let dict = MigemoDictionary::parse("けっさん\t決算\n");
        let matcher =
            IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Substring);
        let name = "2026年決算.xlsx";
        assert!(matcher.matches(name));
        let start = "2026年".len();
        let end = start + "決算".len();
        assert_eq!(matcher.match_span(name), Some(start..end));
    }

    #[test]
    fn leftmost_match_wins() {
        // ASCII は先頭の "port" に、migemo は末尾の「決算」に当たる。左を採る。
        let dict = MigemoDictionary::parse("けっさん\t決算\n");
        let matcher =
            IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Substring);
        // クエリを ASCII 側にも当てるため、"kessan" をそのまま名前へ混ぜる。
        let name = "kessan決算.txt";
        assert_eq!(matcher.match_span(name), Some(0.."kessan".len()));
    }

    #[test]
    fn match_span_maps_decomposed_name() {
        let dict = MigemoDictionary::parse("がっこう\t学校\n");
        let matcher = IncrementalMatcher::new("gakkou", Some(&dict), IncrementalMatchMode::Prefix);
        let decomposed = "か\u{3099}っこう.txt";
        assert_eq!(
            matcher.match_span(decomposed),
            Some(0..decomposed.len() - ".txt".len())
        );
    }

    #[test]
    fn from_config_falls_back_on_unknown() {
        let cfg = IncrementalSearchConfig {
            match_mode: Some("fuzzy".to_string()),
            ..Default::default()
        };
        assert_eq!(
            IncrementalMatchMode::from_config(Some(&cfg)),
            IncrementalMatchMode::Prefix
        );

        let cfg = IncrementalSearchConfig {
            match_mode: Some("SUBSTRING".to_string()),
            ..Default::default()
        };
        assert_eq!(
            IncrementalMatchMode::from_config(Some(&cfg)),
            IncrementalMatchMode::Substring
        );

        assert_eq!(
            IncrementalMatchMode::from_config(None),
            IncrementalMatchMode::Prefix
        );
    }

    #[test]
    fn has_query_false_for_empty() {
        assert!(!IncrementalMatcher::empty().has_query());
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        assert!(matcher.has_query());
    }

    #[test]
    fn is_hit_requires_check_only_in_marked_mode() {
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        // marked_only が偽ならチェック状態は無関係。
        assert!(matcher.is_hit("report.txt", false, false));
        assert!(matcher.is_hit("report.txt", false, true));
        // marked_only が真ならチェック済みだけが該当。
        assert!(!matcher.is_hit("report.txt", true, false));
        assert!(matcher.is_hit("report.txt", true, true));
        // 名前が該当しなければ marked_only・チェック状態に関わらず非該当。
        assert!(!matcher.is_hit("notes.txt", true, true));
        assert!(!matcher.is_hit("notes.txt", false, true));
    }
}
