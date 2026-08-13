//! インクリメンタルサーチの照合規則（#864）。
//!
//! `Ctrl+[A-Z]` で始まるリスト内検索（`docs/dev/specs/operations/incremental_search.md`）が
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

use crate::application::migemo::{CandidateSet, MigemoDictionary, candidates, normalize_for_match};

/// クエリ 1 つ分の照合器。
///
/// クエリが変わったときだけ組み直す。表示名 1 件ごとに辞書を引くと、1,000 件のフォルダーで
/// 1 キー入力あたり 1,000 回の辞書引きになる。
#[derive(Debug)]
pub struct IncrementalMatcher {
    /// 小文字化済みのクエリ。ASCII 前方一致（従来の挙動）に使う。
    query_lower: String,
    /// migemo の候補集合。辞書が無い・候補が多すぎる場合は `None`。
    candidates: Option<CandidateSet>,
}

impl IncrementalMatcher {
    /// クエリと（あれば）辞書から照合器を組む。
    pub fn new(query: &str, dict: Option<&MigemoDictionary>) -> Self {
        // 表示名側と同じ正規形にしておく（クエリは `A-Z` 由来なので実質は小文字化だけだが、
        // 比べる 2 つを別の関数で作らないほうが後で食い違わない）。
        let query_lower = normalize_for_match(query);
        let candidates = dict.and_then(|dict| candidates::build(&query_lower, dict));
        Self {
            query_lower,
            candidates,
        }
    }

    /// クエリの無い照合器。検索していない間の置き場所。
    pub fn empty() -> Self {
        Self {
            query_lower: String::new(),
            candidates: None,
        }
    }

    /// 表示名 `name` が現在のクエリに該当するか。
    ///
    /// 大文字小文字は区別せず、Unicode の合成形も揃えてから比べる
    /// （[`candidates::normalize_for_match`]）。migemo の候補があれば、ASCII 前方一致に
    /// **加えて**候補一致でも該当とする（従来当たっていた名前が当たらなくなることはない）。
    pub fn matches(&self, name: &str) -> bool {
        let name_key = normalize_for_match(name);
        if name_key.starts_with(&self.query_lower) {
            return true;
        }
        self.candidates
            .as_ref()
            .is_some_and(|set| set.matches_prefix(&name_key))
    }

    /// migemo の候補集合を持っているか（テストと診断用）。
    pub fn has_migemo_candidates(&self) -> bool {
        self.candidates.is_some()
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
        let matcher = IncrementalMatcher::new("re", None);
        assert!(matcher.matches("README.md"));
        assert!(matcher.matches("report.txt"));
        assert!(!matcher.matches("決算資料.xlsx"));
        assert!(!matcher.has_migemo_candidates());
    }

    #[test]
    fn ascii_prefix_is_case_insensitive() {
        let matcher = IncrementalMatcher::new("RE", None);
        assert!(matcher.matches("readme.md"));
        assert!(matcher.matches("README.md"));
    }

    #[test]
    fn matches_japanese_name_with_dictionary() {
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict));
        assert!(matcher.matches("決算資料.xlsx"));
        assert!(!matcher.matches("報告書.docx"));
    }

    #[test]
    fn ascii_prefix_still_wins_with_dictionary() {
        // 辞書があっても ASCII 前方一致は生きている。`kessan` で始まる英字名も当たる。
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict));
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
        let matcher = IncrementalMatcher::new("kessan", Some(&dict));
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
        let matcher = IncrementalMatcher::new("gakkou", Some(&dict));

        assert!(matcher.matches("学校案内.pdf"), "合成済みの漢字名");
        assert!(
            matcher.matches("か\u{3099}っこう.txt"),
            "分解済みのひらがな名（素の to_lowercase() だけでは当たらない）"
        );
    }
}
