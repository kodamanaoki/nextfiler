use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
use crate::application::migemo::MigemoDictionary;
use crate::application::roles_updater::ViewId;
use std::sync::Arc;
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
    /// 検索開始から**実際に打たれた**文字列（#864）。
    ///
    /// `query` は該当が無いと末尾 1 文字へリセットされる（既存仕様）。日本語名しか無い
    /// フォルダーで辞書の読み込み中に `kessan` と打つと 1 文字ごとに空振りするため、
    /// 読み込みが終わる頃には `query` が `n` まで潰れていて、打った内容が残らない。
    ///
    /// リセットそのものは**変えない**——変えると読み込み中だけ ASCII 前方一致の挙動が
    /// 従来と違ってしまう（`nice.txt` へ飛べなくなる）。代わりに打鍵列をここへ別に貯め、
    /// 辞書が届いた時点でこちらを使って評価し直す。
    typed: String,
    /// `query` から組んだ照合器。判定はすべてこれを通す。
    matcher: Arc<IncrementalMatcher>,
    /// [`matcher`](Self::matcher) を組んだときの辞書。読み込み完了・設定変更で辞書が
    /// 差し替わったことを [`sync_matcher`](Self::sync_matcher) が見分けるために持つ。
    built_with: Option<Arc<MigemoDictionary>>,
    /// 該当判定の方式（#1469）。`set_query` 等の組み直しは必ずこれを渡す。
    ///
    /// **実効値**。検索中に [`toggle_match_mode`](Self::toggle_match_mode) で一時的に変えられ、
    /// 設定として保持したい値は [`configured_mode`](Self::configured_mode) に別で持つ（#2293）。
    match_mode: IncrementalMatchMode,
    /// config から設定された一致方式（#2293）。[`set_match_mode`](Self::set_match_mode)（設定の
    /// 反映）で更新し、[`toggle_match_mode`](Self::toggle_match_mode)（検索中だけの一時切り替え）
    /// では変えない。[`reset_session_overrides`](Self::reset_session_overrides) が実効値をここへ
    /// 戻す。
    configured_mode: IncrementalMatchMode,
    /// マークサーチ中か（#2293）。真の間は [`is_hit`](super::SearchController::is_hit) がチェック
    /// 済みの行だけを該当とする。検索の間だけの一時状態で、`reset_session_overrides` で戻す。
    marked_only: bool,
    pub last_input: Instant,
    pub last_match_index: Option<i32>,
    /// 検索を始めたビュー（#2296）。アクティブビューがこれと違えば検索を終える
    /// （[`SearchController::end_search_if_active_view_changed`]）。検索していない間は `None`。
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
    /// 現在のクエリ（小文字化済み）。
    pub fn query(&self) -> &str {
        &self.query
    }

    /// 実際に打たれた文字列（リセットの影響を受けない）。
    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// クエリを差し替え、照合器を組み直す。打鍵列も同じ内容へそろえる。
    ///
    /// `dict` を渡すと migemo が効く。`None` なら従来どおりの ASCII 前方一致。
    pub fn set_query(&mut self, query: impl Into<String>, dict: Option<Arc<MigemoDictionary>>) {
        let query = query.into().to_lowercase();
        self.typed = query.clone();
        self.assign(query, dict);
    }

    /// 打鍵を 1 文字足してクエリを伸ばす。打鍵列も伸びる。
    pub fn extend_query(&mut self, c: char, dict: Option<Arc<MigemoDictionary>>) {
        let c = c.to_ascii_lowercase();
        self.typed.push(c);
        let mut extended = self.query.clone();
        extended.push(c);
        self.assign(extended, dict);
    }

    /// クエリだけを差し替える（打鍵列は保つ）。
    ///
    /// 伸ばしたクエリに該当が無かったときのリセット用。ここで打鍵列まで捨てると、
    /// 辞書が遅れて届いたときに「利用者が何を打ったか」が分からなくなる。
    pub fn reset_query_keeping_typed(
        &mut self,
        query: impl Into<String>,
        dict: Option<Arc<MigemoDictionary>>,
    ) {
        self.assign(query.into().to_lowercase(), dict);
    }

    /// 打鍵列をクエリに戻して組み直す。辞書が遅れて届いたときに使う。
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

    /// 該当判定の方式を**設定として**変える（config の反映。#2293）。実効値
    /// ([`match_mode`](Self::match_mode)) と、検索終了時に戻る先
    /// ([`configured_mode`](Self::configured_mode)) の両方を設定する。検索中の一時切り替えは
    /// [`toggle_match_mode`](Self::toggle_match_mode) を使う（こちらは呼ばない）。クエリが
    /// 空でなければ現在のクエリで組み直す。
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

    /// 現在の（実効）該当判定の方式。
    pub fn match_mode(&self) -> IncrementalMatchMode {
        self.match_mode
    }

    /// 一致方式を**その検索の間だけ**反転する（`Tab`、#2293）。`configured_mode` は変えない
    /// ので、検索を終えれば [`reset_session_overrides`](Self::reset_session_overrides) が
    /// 実効値を元へ戻す。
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

    /// マークサーチ中か（`Shift+Space`、#2293）。
    pub fn marked_only(&self) -> bool {
        self.marked_only
    }

    /// マークサーチのオン/オフを切り替える。オンにする側の可否判定（マークが 1 つも無ければ
    /// 断る）は呼び出し側（`keyboard/search.rs`）の責務——ここは値を置くだけ。
    pub fn set_marked_only(&mut self, marked_only: bool) {
        self.marked_only = marked_only;
    }

    /// 検索中だけの一時切り替え（一致方式・マークサーチ）を、その検索を始めたときの設定へ戻す
    /// （`end_search`、#2293）。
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

    /// 辞書が差し替わっていたら照合器を組み直す。
    ///
    /// **走査の直前に必ず呼ぶ。** 照合器はクエリを打った時点の辞書のスナップショットなので、
    /// 呼ばないと次の穴が残る: 起動直後は辞書の読み込みが背景で走っており、その間に
    /// `Shift+K` から `kessan` まで打つと ASCII の照合器のまま固定される。読み込みが終わっても
    /// **次項目サーチ（同じ末尾文字の正方向の修飾 + `[A-Z]`。既定は `Shift+[A-Z]`）は `set_query` を通らない**ので、
    /// 何文字か打ち直すまで日本語名に当たらない。
    ///
    /// 設定ダイアログで辞書を差し替えた直後の検索も同じ経路で追随する。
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

    /// クエリの末尾 1 文字を削る。削って空になる場合は削らず `false` を返す
    /// （クエリ 1 文字での `Backspace` は検索モードの終了であって短縮ではない）。
    pub fn pop_char(&mut self, dict: Option<Arc<MigemoDictionary>>) -> bool {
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
        self.typed.clear();
        self.matcher = Arc::new(IncrementalMatcher::empty());
        self.built_with = None;
    }

    /// 現在の照合器（M2 でビューへ渡し、一致範囲のハイライトに使う）。
    pub fn matcher(&self) -> &Arc<IncrementalMatcher> {
        &self.matcher
    }

    /// 表示名が現在のクエリに該当するか（マークサーチの条件を含まない、名前だけの一致）。
    ///
    /// 該当判定の規則（名前一致＋マークサーチ中はチェック済みのみ）は
    /// [`IncrementalMatcher::is_hit`] が唯一の定義で、走査・全マーク・一覧ビューのスクロール
    /// マーカー（#2294）はそちらを通る。ここを該当判定に使わないこと。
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

        // クエリを差し替えたら照合も追随する。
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
        state.set_query("kessan", Some(dict));
        assert!(state.has_migemo_candidates(), "前提: 候補を持っている");

        state.clear_query();
        assert!(state.query().is_empty());
        assert!(!state.has_migemo_candidates());
    }

    #[test]
    fn sync_matcher_picks_up_a_dictionary_that_finished_loading() {
        // 起動直後は辞書の読み込みが背景で走っている。その間に打ったクエリは ASCII の
        // 照合器で固定されるので、読み込み完了後に走査の前で組み直せているか。
        let mut state = SearchState::default();
        state.set_query("kessan", None);
        assert!(!state.matches("決算資料.xlsx"), "前提: まだ当たらない");

        state.sync_matcher(Some(dict()));

        assert!(
            state.matches("決算資料.xlsx"),
            "読み込み完了後は同じクエリのまま日本語名に当たる"
        );
        assert_eq!(state.query(), "kessan", "クエリは変えない");
    }

    #[test]
    fn sync_matcher_follows_a_replaced_dictionary() {
        // 設定ダイアログで別の辞書へ差し替えたときも追随する。
        let first = Arc::new(MigemoDictionary::parse("けっさん\t決算\n"));
        let second = Arc::new(MigemoDictionary::parse("けっさん\t結審\n"));

        let mut state = SearchState::default();
        state.set_query("kessan", Some(first));
        assert!(state.matches("決算資料.xlsx"));

        state.sync_matcher(Some(second));

        assert!(state.matches("結審記録.txt"), "新しい辞書の語に当たる");
        assert!(!state.matches("決算資料.xlsx"), "古い辞書の語は落ちる");
    }

    #[test]
    fn sync_matcher_is_a_no_op_for_the_same_dictionary() {
        // 走査のたびに呼ばれるので、同じ辞書なら組み直さない（候補構築は毎回数 ms かかる）。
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
        // 検索していない間に辞書が届いても何も起きない。
        let mut state = SearchState::default();
        state.sync_matcher(Some(dict()));
        assert!(state.query().is_empty());
        assert!(!state.has_migemo_candidates());
    }

    #[test]
    fn match_mode_survives_rebuild() {
        // Substring をセットした後、set_query→sync_matcher(別辞書)→pop_char のどの後でも
        // 途中一致が当たり続けること（assign を経由するたびに match_mode が失われないか）。
        let first = dict();
        let second = Arc::new(MigemoDictionary::parse("けっさん\t結審\n"));

        let mut state = SearchState::default();
        state.set_match_mode(IncrementalMatchMode::Substring);

        state.set_query("port", None);
        assert!(state.matches("report.txt"), "set_query 後も部分一致");

        state.sync_matcher(Some(first));
        assert!(
            state.matches("report.txt"),
            "sync_matcher 後も部分一致（辞書差し替え）"
        );

        state.set_query("kessan", Some(second));
        assert!(
            state.matches("2026年結審.txt"),
            "migemo 一致でも部分一致が効く"
        );

        assert!(state.pop_char(None), "pop_char できる");
        assert!(
            state.matches("2026年kessa.txt"),
            "pop_char 後も部分一致のまま"
        );
    }

    #[test]
    fn set_match_mode_rebuilds_current_query() {
        let mut state = SearchState::default();
        state.set_query("port", None);
        assert!(!state.matches("report.txt"), "前提: Prefix では当たらない");

        state.set_match_mode(IncrementalMatchMode::Substring);
        assert!(state.matches("report.txt"), "モード変更で即座に組み直る");
    }

    #[test]
    fn toggle_match_mode_is_session_only_and_reset_restores_configured() {
        let mut state = SearchState::default();
        state.set_match_mode(IncrementalMatchMode::Prefix);
        state.set_query("port", None);
        assert!(!state.matches("report.txt"), "前提: Prefix では当たらない");

        state.toggle_match_mode();
        assert!(state.matches("report.txt"), "トグルで部分一致になる");
        assert_eq!(state.match_mode(), IncrementalMatchMode::Substring);

        state.reset_session_overrides();
        assert_eq!(
            state.match_mode(),
            IncrementalMatchMode::Prefix,
            "検索終了時は configured_mode（Prefix）へ戻る"
        );
        assert!(
            !state.matches("report.txt"),
            "戻した実効値で照合器も組み直っている"
        );
    }

    #[test]
    fn settings_reapply_during_search_sets_configured_mode() {
        // トグル中に設定ダイアログ経由で config が Substring へ変わる（`set_match_mode`）
        // ケース。トグルの一時状態を破棄して config 側を採用し、reset 後もそちらへ戻ること。
        let mut state = SearchState::default();
        state.set_query("port", None);
        state.toggle_match_mode();
        assert_eq!(state.match_mode(), IncrementalMatchMode::Substring);

        state.set_match_mode(IncrementalMatchMode::Substring);

        state.reset_session_overrides();
        assert_eq!(
            state.match_mode(),
            IncrementalMatchMode::Substring,
            "reset 後は新しい configured_mode（Substring）へ揃う"
        );
    }

    #[test]
    fn marked_only_defaults_to_false_and_reset_clears_it() {
        let mut state = SearchState::default();
        assert!(!state.marked_only());

        state.set_marked_only(true);
        assert!(state.marked_only());

        state.reset_session_overrides();
        assert!(!state.marked_only(), "検索終了時は常に false へ戻る");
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
