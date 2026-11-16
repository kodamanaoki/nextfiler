use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
use crate::application::migemo::MigemoDictionary;
use crate::application::roles_updater::ViewId;
use std::sync::Arc;
use std::time::Instant;

/// The state of incremental search.
///
/// `query` and the matcher must always be in step, so the query is changed through
/// [`set_query`](SearchState::set_query) and the like rather than a public field. If it could be
/// rewritten directly, a mismatch would arise where "the query grew but the matching stayed as
/// before" (the candidate set of migemo has to be rebuilt from the query).
pub struct SearchState {
    pub is_searching: bool,
    /// The lowercased search query. Read it with [`query`](SearchState::query).
    query: String,
    /// The string **actually typed** since the search started (#864).
    ///
    /// `query` is reset to the last 1 character when there is no hit (existing behavior). In a
    /// folder that has only Japanese names, typing `kessan` while the dictionary is loading
    /// misses on every character, so by the time the load finishes `query` has collapsed down to
    /// `n` and what was typed does not remain.
    ///
    /// The reset itself is **not changed** — changing it would make the ASCII prefix-match
    /// behavior differ from before only while loading (it could no longer jump to `nice.txt`).
    /// Instead the keystroke sequence is accumulated separately here, and it is used to evaluate
    /// again at the moment the dictionary arrives.
    typed: String,
    /// A query that migemo left **undecided** when it was reset away (#3063).
    ///
    /// `ka` → `か` is over the candidate limit, so only ASCII was looked at; the reset to `a`
    /// happens as before (it keeps `Shift+S` → `help` jumping at `h`), but `ka` is kept here and
    /// the next character is tried on it first, so `kai` reaches `会議`. Set and consumed by
    /// `keyboard/search.rs`; cleared whenever the query is replaced by
    /// [`set_query`](Self::set_query) (a new search, `Backspace`) or the search ends.
    undecided: Option<String>,
    /// The matcher built from `query`. Every decision goes through this.
    matcher: Arc<IncrementalMatcher>,
    /// The dictionary at the time [`matcher`](Self::matcher) was built. Held so that
    /// [`sync_matcher`](Self::sync_matcher) can tell that the dictionary was replaced by a load
    /// finishing or a setting change.
    built_with: Option<Arc<MigemoDictionary>>,
    /// The method of the hit decision (#1469). Rebuilds such as `set_query` must always pass
    /// this.
    ///
    /// The **effective value**. It can be changed temporarily during a search with
    /// [`toggle_match_mode`](Self::toggle_match_mode), and the value to keep as the setting is
    /// held separately in [`configured_mode`](Self::configured_mode) (#2293).
    match_mode: IncrementalMatchMode,
    /// The match method set from the config (#2293). Updated by
    /// [`set_match_mode`](Self::set_match_mode) (applying the settings), and not changed by
    /// [`toggle_match_mode`](Self::toggle_match_mode) (the temporary switch during a search only).
    /// [`reset_session_overrides`](Self::reset_session_overrides) returns the effective value to
    /// this.
    configured_mode: IncrementalMatchMode,
    /// Whether a mark search is in progress (#2293). While true,
    /// [`is_hit`](super::SearchController::is_hit) counts only checked rows as hits. A temporary
    /// state for the duration of the search only, returned by `reset_session_overrides`.
    marked_only: bool,
    pub last_input: Instant,
    pub last_match_index: Option<i32>,
    /// The view the search was started in (#2296). If the active view differs from this, the
    /// search ends ([`SearchController::end_search_if_active_view_changed`]). `None` while not
    /// searching.
    ///
    /// [`SearchController::end_search_if_active_view_changed`]: super::SearchController::end_search_if_active_view_changed
    pub origin_view: Option<ViewId>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            is_searching: false,
            query: String::new(),
            typed: String::new(),
            undecided: None,
            matcher: Arc::new(IncrementalMatcher::empty()),
            built_with: None,
            match_mode: IncrementalMatchMode::default(),
            configured_mode: IncrementalMatchMode::default(),
            marked_only: false,
            last_input: Instant::now(),
            last_match_index: None,
            origin_view: None,
        }
    }
}

impl SearchState {
    /// The current query (lowercased).
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The string actually typed (not affected by the reset).
    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// Replaces the query and rebuilds the matcher. The keystroke sequence is also brought to the
    /// same content.
    ///
    /// Passing `dict` enables migemo. With `None` it is the conventional ASCII prefix match.
    pub fn set_query(&mut self, query: impl Into<String>, dict: Option<Arc<MigemoDictionary>>) {
        let query = query.into().to_lowercase();
        self.typed = query.clone();
        self.undecided = None;
        self.assign(query, dict);
    }

    /// Adds one typed character and extends the query. The keystroke sequence is extended too.
    pub fn extend_query(&mut self, c: char, dict: Option<Arc<MigemoDictionary>>) {
        let c = c.to_ascii_lowercase();
        self.typed.push(c);
        let mut extended = self.query.clone();
        extended.push(c);
        self.assign(extended, dict);
    }

    /// Replaces only the query (the keystroke sequence is kept).
    ///
    /// For the reset when the extended query has no hit. If the keystroke sequence were thrown
    /// away here too, "what the user typed" would be lost when the dictionary arrives late.
    pub fn reset_query_keeping_typed(
        &mut self,
        query: impl Into<String>,
        dict: Option<Arc<MigemoDictionary>>,
    ) {
        self.assign(query.into().to_lowercase(), dict);
    }

    /// Returns the keystroke sequence to the query and rebuilds. Used when the dictionary arrives
    /// late.
    pub fn restore_typed(&mut self, dict: Option<Arc<MigemoDictionary>>) {
        let typed = self.typed.clone();
        self.assign(typed, dict);
    }

    fn assign(&mut self, query: String, dict: Option<Arc<MigemoDictionary>>) {
        self.query = query;
        self.matcher = Arc::new(IncrementalMatcher::new(
            &self.query,
            dict.as_deref(),
            self.match_mode,
        ));
        self.built_with = dict;
    }

    /// Changes the hit decision method **as a setting** (applying the config; #2293). It sets both
    /// the effective value ([`match_mode`](Self::match_mode)) and the destination to return to
    /// when the search ends ([`configured_mode`](Self::configured_mode)). For the temporary switch
    /// during a search, use [`toggle_match_mode`](Self::toggle_match_mode) (this one is not
    /// called). If the query is not empty, it is rebuilt with the current query.
    pub fn set_match_mode(&mut self, mode: IncrementalMatchMode) {
        self.configured_mode = mode;
        if self.match_mode == mode {
            return;
        }
        self.match_mode = mode;
        if !self.query.is_empty() {
            let query = self.query.clone();
            let dict = self.built_with.clone();
            self.assign(query, dict);
        }
    }

    /// The current (effective) hit decision method.
    pub fn match_mode(&self) -> IncrementalMatchMode {
        self.match_mode
    }

    /// Flips the match method **for the duration of that search only** (`Tab`, #2293).
    /// `configured_mode` is not changed, so when the search ends
    /// [`reset_session_overrides`](Self::reset_session_overrides) returns the effective value to
    /// the original.
    pub fn toggle_match_mode(&mut self) {
        self.match_mode = match self.match_mode {
            IncrementalMatchMode::Prefix => IncrementalMatchMode::Substring,
            IncrementalMatchMode::Substring => IncrementalMatchMode::Prefix,
        };
        if !self.query.is_empty() {
            let query = self.query.clone();
            let dict = self.built_with.clone();
            self.assign(query, dict);
        }
    }

    /// Whether a mark search is in progress (`Shift+Space`, #2293).
    pub fn marked_only(&self) -> bool {
        self.marked_only
    }

    /// Switches the mark search on/off. The decision of whether it may be turned on (refused if
    /// there is not a single mark) is the responsibility of the caller (`keyboard/search.rs`) —
    /// this only places the value.
    pub fn set_marked_only(&mut self, marked_only: bool) {
        self.marked_only = marked_only;
    }

    /// Returns the temporary switches during a search (the match method, the mark search) to the
    /// settings at the time that search started (`end_search`, #2293).
    pub fn reset_session_overrides(&mut self) {
        self.marked_only = false;
        if self.match_mode != self.configured_mode {
            self.match_mode = self.configured_mode;
            if !self.query.is_empty() {
                let query = self.query.clone();
                let dict = self.built_with.clone();
                self.assign(query, dict);
            }
        }
    }

    /// Rebuilds the matcher if the dictionary was replaced.
    ///
    /// **Always call this right before a scan.** The matcher is a snapshot of the dictionary at the
    /// time the query was typed, so without the call the following hole remains: right after
    /// startup the dictionary load runs in the background, and typing from `Shift+K` up to
    /// `kessan` during that time fixes the matcher as the ASCII one. Even after the load finishes,
    /// **next-item search (the forward modifier of the same last character + `[A-Z]`; the default
    /// is `Shift+[A-Z]`) does not go through `set_query`**, so it does not hit Japanese names until
    /// a few characters are typed again.
    ///
    /// A search right after the dictionary is replaced in the settings dialog follows by the same
    /// route.
    pub fn sync_matcher(&mut self, dict: Option<Arc<MigemoDictionary>>) {
        if self.query.is_empty() {
            return;
        }
        let unchanged = match (&self.built_with, &dict) {
            (None, None) => true,
            (Some(built), Some(current)) => Arc::ptr_eq(built, current),
            _ => false,
        };
        if unchanged {
            return;
        }
        let query = self.query.clone();
        self.assign(query, dict);
    }

    /// Removes the last 1 character of the query. If removing would leave it empty, it does not
    /// remove and returns `false` (`Backspace` on a 1-character query ends the search mode and is
    /// not a shortening).
    pub fn pop_char(&mut self, dict: Option<Arc<MigemoDictionary>>) -> bool {
        if self.query.chars().count() <= 1 {
            return false;
        }
        let mut shortened = self.query.clone();
        shortened.pop();
        self.set_query(shortened, dict);
        true
    }

    /// Empties the query. Used when the search mode ends.
    pub fn clear_query(&mut self) {
        self.query.clear();
        self.typed.clear();
        self.undecided = None;
        self.matcher = Arc::new(IncrementalMatcher::empty());
        self.built_with = None;
    }

    /// The current matcher (passed to the view in M2 and used for highlighting the matched range).
    pub fn matcher(&self) -> &Arc<IncrementalMatcher> {
        &self.matcher
    }

    /// Whether the display name matches the current query (a match on the name alone, not
    /// including the mark search condition).
    ///
    /// The rule of the hit decision (name match + only checked rows during a mark search) is
    /// defined solely by [`IncrementalMatcher::is_hit`], and the scan, mark-all and the scroll
    /// markers of the file list view (#2294) go through that. Do not use this for the hit
    /// decision.
    pub fn matches(&self, name: &str) -> bool {
        self.matcher.matches(name)
    }

    /// Whether it holds the candidate set of migemo (for tests and diagnostics).
    pub fn has_migemo_candidates(&self) -> bool {
        self.matcher.has_migemo_candidates()
    }

    /// Whether migemo left the current query undecided (#3063,
    /// [`IncrementalMatcher::migemo_too_broad`]; e.g. `ka` → `か` with 12,268 candidates). A miss
    /// on such a query is "only ASCII was looked at", so the query is remembered with
    /// [`set_undecided`](Self::set_undecided) when it is reset away. Always `false` without a
    /// dictionary.
    pub fn migemo_undecided(&self) -> bool {
        self.matcher.migemo_too_broad()
    }

    /// Remembers an undecided query (the `undecided` field).
    pub fn set_undecided(&mut self, query: String) {
        self.undecided = Some(query);
    }

    /// Takes the remembered undecided query out, leaving none.
    pub fn take_undecided(&mut self) -> Option<String> {
        self.undecided.take()
    }

    /// Whether an undecided query is remembered.
    pub fn has_undecided(&self) -> bool {
        self.undecided.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict() -> Arc<MigemoDictionary> {
        Arc::new(MigemoDictionary::parse("けっさん\t決算\n"))
    }

    #[test]
    fn query_and_matcher_stay_in_sync() {
        let dict = dict();
        let mut state = SearchState::default();

        state.set_query("kessan", Some(dict.clone()));
        assert_eq!(state.query(), "kessan");
        assert!(state.matches("決算資料.xlsx"));

        // When the query is replaced, the matching follows.
        state.set_query("re", Some(dict));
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
        state.set_query("kessan", Some(dict.clone()));

        assert!(state.pop_char(Some(dict)));
        assert_eq!(state.query(), "kessa");
        assert!(
            state.matches("決算資料.xlsx"),
            "the candidates were rebuilt with the shortened query"
        );
    }

    #[test]
    fn pop_char_refuses_to_empty_the_query() {
        let mut state = SearchState::default();
        state.set_query("k", None);
        assert!(!state.pop_char(None), "it does not remove from 1 character");
        assert_eq!(state.query(), "k");
    }

    #[test]
    fn clear_query_drops_the_matcher() {
        let dict = dict();
        let mut state = SearchState::default();
        state.set_query("kessan", Some(dict));
        assert!(
            state.has_migemo_candidates(),
            "premise: it holds candidates"
        );

        state.clear_query();
        assert!(state.query().is_empty());
        assert!(!state.has_migemo_candidates());
    }

    #[test]
    fn sync_matcher_picks_up_a_dictionary_that_finished_loading() {
        // Right after startup the dictionary load runs in the background. A query typed during
        // that time is fixed as the ASCII matcher, so does it get rebuilt before the scan after
        // the load completes?
        let mut state = SearchState::default();
        state.set_query("kessan", None);
        assert!(
            !state.matches("決算資料.xlsx"),
            "premise: it does not hit yet"
        );

        state.sync_matcher(Some(dict()));

        assert!(
            state.matches("決算資料.xlsx"),
            "after the load completes, the same query hits the Japanese name"
        );
        assert_eq!(state.query(), "kessan", "the query is not changed");
    }

    #[test]
    fn sync_matcher_follows_a_replaced_dictionary() {
        // It follows also when the dictionary is replaced with another in the settings dialog.
        let first = Arc::new(MigemoDictionary::parse("けっさん\t決算\n"));
        let second = Arc::new(MigemoDictionary::parse("けっさん\t結審\n"));

        let mut state = SearchState::default();
        state.set_query("kessan", Some(first));
        assert!(state.matches("決算資料.xlsx"));

        state.sync_matcher(Some(second));

        assert!(
            state.matches("結審記録.txt"),
            "it hits the word of the new dictionary"
        );
        assert!(
            !state.matches("決算資料.xlsx"),
            "the word of the old dictionary drops"
        );
    }

    #[test]
    fn sync_matcher_is_a_no_op_for_the_same_dictionary() {
        // It is called on every scan, so with the same dictionary it does not rebuild (building
        // the candidates takes several ms each time).
        let dict = dict();
        let mut state = SearchState::default();
        state.set_query("kessan", Some(dict.clone()));

        state.sync_matcher(Some(dict.clone()));
        state.sync_matcher(Some(dict));

        assert!(state.matches("決算資料.xlsx"));
        assert_eq!(state.query(), "kessan");
    }

    #[test]
    fn sync_matcher_ignores_an_empty_query() {
        // Nothing happens even if the dictionary arrives while not searching.
        let mut state = SearchState::default();
        state.sync_matcher(Some(dict()));
        assert!(state.query().is_empty());
        assert!(!state.has_migemo_candidates());
    }

    #[test]
    fn match_mode_survives_rebuild() {
        // After setting Substring, a mid-string match must keep hitting after each of
        // set_query → sync_matcher (another dictionary) → pop_char (that match_mode is not lost
        // every time it goes through assign).
        let first = dict();
        let second = Arc::new(MigemoDictionary::parse("けっさん\t結審\n"));

        let mut state = SearchState::default();
        state.set_match_mode(IncrementalMatchMode::Substring);

        state.set_query("port", None);
        assert!(
            state.matches("report.txt"),
            "substring match after set_query too"
        );

        state.sync_matcher(Some(first));
        assert!(
            state.matches("report.txt"),
            "substring match after sync_matcher too (dictionary replaced)"
        );

        state.set_query("kessan", Some(second));
        assert!(
            state.matches("2026年結審.txt"),
            "the substring match works for a migemo match too"
        );

        assert!(state.pop_char(None), "pop_char is possible");
        assert!(
            state.matches("2026年kessa.txt"),
            "still a substring match after pop_char"
        );
    }

    #[test]
    fn set_match_mode_rebuilds_current_query() {
        let mut state = SearchState::default();
        state.set_query("port", None);
        assert!(
            !state.matches("report.txt"),
            "premise: it does not hit with Prefix"
        );

        state.set_match_mode(IncrementalMatchMode::Substring);
        assert!(
            state.matches("report.txt"),
            "it is rebuilt immediately on a mode change"
        );
    }

    #[test]
    fn toggle_match_mode_is_session_only_and_reset_restores_configured() {
        let mut state = SearchState::default();
        state.set_match_mode(IncrementalMatchMode::Prefix);
        state.set_query("port", None);
        assert!(
            !state.matches("report.txt"),
            "premise: it does not hit with Prefix"
        );

        state.toggle_match_mode();
        assert!(
            state.matches("report.txt"),
            "the toggle makes it a substring match"
        );
        assert_eq!(state.match_mode(), IncrementalMatchMode::Substring);

        state.reset_session_overrides();
        assert_eq!(
            state.match_mode(),
            IncrementalMatchMode::Prefix,
            "at the end of the search it returns to configured_mode (Prefix)"
        );
        assert!(
            !state.matches("report.txt"),
            "the matcher is also rebuilt with the restored effective value"
        );
    }

    #[test]
    fn settings_reapply_during_search_sets_configured_mode() {
        // The case where the config changes to Substring via the settings dialog while toggled
        // (`set_match_mode`). The temporary state of the toggle is discarded and the config side
        // is adopted, and it returns to that after the reset too.
        let mut state = SearchState::default();
        state.set_query("port", None);
        state.toggle_match_mode();
        assert_eq!(state.match_mode(), IncrementalMatchMode::Substring);

        state.set_match_mode(IncrementalMatchMode::Substring);

        state.reset_session_overrides();
        assert_eq!(
            state.match_mode(),
            IncrementalMatchMode::Substring,
            "after the reset it matches the new configured_mode (Substring)"
        );
    }

    #[test]
    fn marked_only_defaults_to_false_and_reset_clears_it() {
        let mut state = SearchState::default();
        assert!(!state.marked_only());

        state.set_marked_only(true);
        assert!(state.marked_only());

        state.reset_session_overrides();
        assert!(
            !state.marked_only(),
            "at the end of the search it always returns to false"
        );
    }

    #[test]
    fn without_dictionary_behaves_as_before() {
        let mut state = SearchState::default();
        state.set_query("kessan", None);
        assert!(!state.has_migemo_candidates());
        assert!(!state.matches("決算資料.xlsx"));
        assert!(
            state.matches("kessan.txt"),
            "ASCII prefix match is as before"
        );
    }
}
