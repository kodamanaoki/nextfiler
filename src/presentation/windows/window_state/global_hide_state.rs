//! 全フォルダー共通の常時非表示パターン（#1457）の効き方を決める 1 か所。
//!
//! パターンが効く合流点は [`DirectoryListingController::resolve_visibility`] 1 本で、そこが
//! [`Self::effective`] だけを見る。パターンの変更が効く入口は設定 OK（`app_messages.rs`）と
//! 一時解除トグル（M4）の 2 つで、どちらも「変わったか」の判定はここへ集約してある
//! （`WatchState` と同じ形）。
//!
//! # 一時解除は保存しない
//!
//! [`suspended`](GlobalHideState::is_suspended) はセッション限りの状態で、config へ書かない。
//! 「普段は隠しているファイルを一時的にだけ見たい」という使い方を想定しており、保存すると
//! 「解除したまま再起動 → ずっと見えている」という、外から気付けない壊れ方を作ってしまう
//! （`WatchState::is_paused` と同じ判断）。
//!
//! [`DirectoryListingController::resolve_visibility`]: super::DirectoryListingController::resolve_visibility

use crate::domain::config::AppConfig;
use crate::domain::name_matcher::NameMatcher;
use std::sync::Arc;

/// 常時非表示パターンの照合器と、一時解除の状態。
#[derive(Default)]
pub struct GlobalHideState {
    /// 設定の `hide_patterns` を要素ごとの全体一致マスクとして [`NameMatcher::from_masks`] した
    /// 照合器。パターン無しは `None`。
    matcher: Option<Arc<NameMatcher>>,
    /// 照合器の元になったパターン列（[`Self::apply_config`] の差分判定用）。
    patterns: Vec<String>,
    /// 一時解除中か。真の間は [`Self::effective`] が `None` を返す。
    suspended: bool,
}

impl GlobalHideState {
    /// 起動時の設定から作る。一時解除は常に解除されていない状態から始まる（保存しないため）。
    pub fn new(config: &AppConfig) -> Self {
        let patterns = config.global_hide_patterns().to_vec();
        let matcher = compile(&patterns);
        Self {
            matcher,
            patterns,
            suspended: false,
        }
    }

    /// 一時解除中か。
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// 一時解除を切り替え、切り替え**後**の状態を返す。
    pub fn toggle_suspended(&mut self) -> bool {
        self.suspended = !self.suspended;
        self.suspended
    }

    /// 列挙に載せる照合器。一時解除中またはパターン無しなら `None`。
    pub fn effective(&self) -> Option<Arc<NameMatcher>> {
        if self.suspended {
            return None;
        }
        self.matcher.clone()
    }

    /// 設定を取り込む。**パターン列が変わったときだけ**照合器を作り直して `true` を返す。
    /// `suspended` は触らない（設定ダイアログの OK で一時解除を勝手に解除しない）。
    pub fn apply_config(&mut self, config: &AppConfig) -> bool {
        let next = config.global_hide_patterns();
        if next == self.patterns.as_slice() {
            return false;
        }
        self.patterns = next.to_vec();
        self.matcher = compile(&self.patterns);
        true
    }
}

/// パターン列を 1 つの照合器へまとめる。**要素の境界を保つ**——設定と UI の契約は「1 要素
/// （1 行）1 パターン」で、特殊文字として案内しているのは `*` / `?` だけ。`;` で連結して
/// 1 本の入力として読み直すと、`['a;b']`（Windows で有効な名前）が `a` と `b` に化ける
/// （PR#2158 レビュー P2）。
fn compile(patterns: &[String]) -> Option<Arc<NameMatcher>> {
    NameMatcher::from_masks(patterns).map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::FilterConfig;

    fn config_with(patterns: Vec<&str>) -> AppConfig {
        AppConfig {
            filter: Some(FilterConfig {
                clear_on_go_up: None,
                hide_patterns: Some(patterns.into_iter().map(String::from).collect()),
                held_scopes_operations: None,
            }),
            ..Default::default()
        }
    }

    /// パターンは `NameMatcher::from_masks` の全体一致でコンパイルされる。
    #[test]
    fn patterns_compile_to_a_whole_name_matcher() {
        let state = GlobalHideState::new(&config_with(vec!["desktop.ini"]));
        let matcher = state.effective().expect("パターンありなら Some");
        assert!(matcher.matches("desktop.ini", "desktop.ini"));
        assert!(!matcher.matches("xdesktop.ini.bak", "xdesktop.ini.bak"));
    }

    /// 一時解除中は照合器が無いのと同じ扱いになり、もう一度トグルすれば戻る。
    #[test]
    fn suspending_hides_nothing() {
        let mut state = GlobalHideState::new(&config_with(vec!["desktop.ini"]));
        assert!(state.effective().is_some());
        assert!(state.toggle_suspended());
        assert!(state.effective().is_none());
        assert!(!state.toggle_suspended());
        assert!(state.effective().is_some());
    }

    /// 設定変更は「パターン列が変わったときだけ」作り直しを要求する。
    #[test]
    fn apply_config_reports_only_changes() {
        let mut state = GlobalHideState::new(&config_with(vec!["desktop.ini"]));
        assert!(!state.apply_config(&config_with(vec!["desktop.ini"])));
        assert!(state.apply_config(&config_with(vec!["Thumbs.db"])));
        assert!(
            state
                .effective()
                .expect("Some")
                .matches("thumbs.db", "thumbs.db")
        );
        assert!(state.apply_config(&config_with(vec![])));
        assert!(state.effective().is_none());
    }

    /// 要素の中の `;` は文字そのもの（PR#2158 レビュー P2）。
    #[test]
    fn a_semicolon_inside_an_element_is_not_a_separator() {
        let state = GlobalHideState::new(&config_with(vec!["a;b"]));
        let matcher = state.effective().expect("パターンありなら Some");
        assert!(matcher.matches("a;b", "a;b"));
        assert!(
            !matcher.matches("a", "a"),
            "`a;b` を `a` と `b` に分けてはいけない"
        );
        assert!(!matcher.matches("b", "b"));
    }

    /// パターン無しは最初から照合器が無い。
    #[test]
    fn empty_patterns_mean_no_matcher() {
        let state = GlobalHideState::new(&AppConfig::default());
        assert!(state.effective().is_none());
    }
}
