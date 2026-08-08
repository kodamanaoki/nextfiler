use crate::application::incremental_matcher::IncrementalMatcher;
use crate::application::migemo::MigemoDictionary;
use std::time::Instant;

/// インクリメンタルサーチの状態。
///
/// `query` と照合器は必ず揃っていなければならないため、クエリは公開フィールドではなく
/// [`set_query`](SearchState::set_query) 等を通して変える。直接書き換えられると
/// 「クエリは伸びたのに照合は前のまま」という食い違いが生まれる（migemo の候補集合は
/// クエリから組み直す必要がある）。
pub struct SearchState {
    pub is_searching: bool,
    /// 小文字化済みの検索クエリ。読み出しは [`query`](SearchState::query)。
    query: String,
    /// `query` から組んだ照合器。判定はすべてこれを通す。
    matcher: IncrementalMatcher,
    pub last_input: Instant,
    pub last_match_index: Option<i32>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            is_searching: false,
            query: String::new(),
            matcher: IncrementalMatcher::empty(),
            last_input: Instant::now(),
            last_match_index: None,
        }
    }
}

impl SearchState {
    /// 現在のクエリ（小文字化済み）。
    pub fn query(&self) -> &str {
        &self.query
    }

    /// クエリを差し替え、照合器を組み直す。
    ///
    /// `dict` を渡すと migemo が効く。`None` なら従来どおりの ASCII 前方一致。
    pub fn set_query(&mut self, query: impl Into<String>, dict: Option<&MigemoDictionary>) {
        self.query = query.into().to_lowercase();
        self.matcher = IncrementalMatcher::new(&self.query, dict);
    }

    /// クエリの末尾 1 文字を削る。削って空になる場合は削らず `false` を返す
    /// （クエリ 1 文字での `Backspace` は検索モードの終了であって短縮ではない）。
    pub fn pop_char(&mut self, dict: Option<&MigemoDictionary>) -> bool {
        if self.query.chars().count() <= 1 {
            return false;
        }
        let mut shortened = self.query.clone();
        shortened.pop();
        self.set_query(shortened, dict);
        true
    }

    /// クエリを空にする。検索モードの終了時に使う。
    pub fn clear_query(&mut self) {
        self.query.clear();
        self.matcher = IncrementalMatcher::empty();
    }

    /// 表示名が現在のクエリに該当するか。
    ///
    /// **インクリメンタルサーチの該当判定はここだけを通す。** 走査（順方向・逆方向）と
    /// 検索開始時の現在項目チェックが同じ規則で動くことを、この 1 か所で保証する。
    pub fn matches(&self, name: &str) -> bool {
        self.matcher.matches(name)
    }

    /// migemo の候補集合を持っているか（テストと診断用）。
    pub fn has_migemo_candidates(&self) -> bool {
        self.matcher.has_migemo_candidates()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict() -> MigemoDictionary {
        MigemoDictionary::parse("けっさん\t決算\n")
    }

    #[test]
    fn query_and_matcher_stay_in_sync() {
        let dict = dict();
        let mut state = SearchState::default();

        state.set_query("kessan", Some(&dict));
        assert_eq!(state.query(), "kessan");
        assert!(state.matches("決算資料.xlsx"));

        // クエリを差し替えたら照合も追随する。
        state.set_query("re", Some(&dict));
        assert_eq!(state.query(), "re");
        assert!(state.matches("README.md"));
        assert!(!state.matches("決算資料.xlsx"));
    }

    #[test]
    fn set_query_lowercases() {
        let mut state = SearchState::default();
        state.set_query("README", None);
        assert_eq!(state.query(), "readme");
        assert!(state.matches("readme.md"));
    }

    #[test]
    fn pop_char_shortens_and_rebuilds() {
        let dict = dict();
        let mut state = SearchState::default();
        state.set_query("kessan", Some(&dict));

        assert!(state.pop_char(Some(&dict)));
        assert_eq!(state.query(), "kessa");
        assert!(
            state.matches("決算資料.xlsx"),
            "短縮後のクエリで候補が組み直されている"
        );
    }

    #[test]
    fn pop_char_refuses_to_empty_the_query() {
        let mut state = SearchState::default();
        state.set_query("k", None);
        assert!(!state.pop_char(None), "1 文字からは削らない");
        assert_eq!(state.query(), "k");
    }

    #[test]
    fn clear_query_drops_the_matcher() {
        let dict = dict();
        let mut state = SearchState::default();
        state.set_query("kessan", Some(&dict));
        assert!(state.has_migemo_candidates(), "前提: 候補を持っている");

        state.clear_query();
        assert!(state.query().is_empty());
        assert!(!state.has_migemo_candidates());
    }

    #[test]
    fn without_dictionary_behaves_as_before() {
        let mut state = SearchState::default();
        state.set_query("kessan", None);
        assert!(!state.has_migemo_candidates());
        assert!(!state.matches("決算資料.xlsx"));
        assert!(state.matches("kessan.txt"), "ASCII 前方一致は従来どおり");
    }
}
