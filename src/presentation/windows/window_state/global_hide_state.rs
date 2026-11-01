//! The one place that decides how the always-hidden patterns common to all folders (#1457) take
//! effect.
//!
//! The junction where the patterns take effect is the single
//! [`DirectoryListingController::resolve_visibility`], which looks only at [`Self::effective`]. The
//! entry points through which a change of the patterns takes effect are two — the settings OK
//! (`app_messages.rs`) and the temporary-release toggle (M4) — and in both the judgment of "did it
//! change" is gathered here (the same form as `WatchState`).
//!
//! # A temporary release is not saved
//!
//! [`suspended`](GlobalHideState::is_suspended) is session-only state and is not written to the
//! config. It is intended for "wanting to see the files that are normally hidden only temporarily",
//! and saving it would create a breakage that cannot be noticed from outside: "restart while
//! released → they are visible forever" (the same judgment as `WatchState::is_paused`).
//!
//! [`DirectoryListingController::resolve_visibility`]: super::DirectoryListingController::resolve_visibility

use crate::domain::config::AppConfig;
use crate::domain::name_matcher::NameMatcher;
use std::sync::Arc;

/// The matcher for the always-hidden patterns, and the state of the temporary release.
#[derive(Default)]
pub struct GlobalHideState {
    /// The matcher made by passing the settings' `hide_patterns` to [`NameMatcher::from_masks`] as
    /// per-element whole-name masks. `None` when there are no patterns.
    matcher: Option<Arc<NameMatcher>>,
    /// The pattern list the matcher was built from (for the difference check of
    /// [`Self::apply_config`]).
    patterns: Vec<String>,
    /// Whether it is temporarily released. While true, [`Self::effective`] returns `None`.
    suspended: bool,
}

impl GlobalHideState {
    /// Builds from the settings at startup. The temporary release always starts in the not-released
    /// state (because it is not saved).
    pub fn new(config: &AppConfig) -> Self {
        let patterns = config.global_hide_patterns().to_vec();
        let matcher = compile(&patterns);
        Self {
            matcher,
            patterns,
            suspended: false,
        }
    }

    /// Whether it is temporarily released.
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Toggles the temporary release and returns the state **after** toggling.
    pub fn toggle_suspended(&mut self) -> bool {
        self.suspended = !self.suspended;
        self.suspended
    }

    /// The matcher to apply to a listing. `None` while temporarily released or when there are no
    /// patterns.
    pub fn effective(&self) -> Option<Arc<NameMatcher>> {
        if self.suspended {
            return None;
        }
        self.matcher.clone()
    }

    /// Takes in the settings. **Only when the pattern list changed**, rebuilds the matcher and
    /// returns `true`. `suspended` is not touched (the settings dialog's OK does not release the
    /// temporary release on its own).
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

/// Combines the pattern list into one matcher. **The element boundaries are kept** — the contract
/// between the settings and the UI is "one element (one line) is one pattern", and the only special
/// characters announced are `*` / `?`. If they were joined with `;` and reread as a single input,
/// `['a;b']` (a name valid on Windows) would turn into `a` and `b` (PR#2158 review P2).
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

    /// Patterns are compiled as the whole-name match of `NameMatcher::from_masks`.
    #[test]
    fn patterns_compile_to_a_whole_name_matcher() {
        let state = GlobalHideState::new(&config_with(vec!["desktop.ini"]));
        let matcher = state.effective().expect("Some if there are patterns");
        assert!(matcher.matches("desktop.ini", "desktop.ini"));
        assert!(!matcher.matches("xdesktop.ini.bak", "xdesktop.ini.bak"));
    }

    /// While temporarily released, it is treated the same as having no matcher, and toggling once
    /// more brings it back.
    #[test]
    fn suspending_hides_nothing() {
        let mut state = GlobalHideState::new(&config_with(vec!["desktop.ini"]));
        assert!(state.effective().is_some());
        assert!(state.toggle_suspended());
        assert!(state.effective().is_none());
        assert!(!state.toggle_suspended());
        assert!(state.effective().is_some());
    }

    /// A settings change requests a rebuild "only when the pattern list changed".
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

    /// A `;` inside an element is the character itself (PR#2158 review P2).
    #[test]
    fn a_semicolon_inside_an_element_is_not_a_separator() {
        let state = GlobalHideState::new(&config_with(vec!["a;b"]));
        let matcher = state.effective().expect("Some if there are patterns");
        assert!(matcher.matches("a;b", "a;b"));
        assert!(
            !matcher.matches("a", "a"),
            "`a;b` must not be split into `a` and `b`"
        );
        assert!(!matcher.matches("b", "b"));
    }

    /// With no patterns there is no matcher from the start.
    #[test]
    fn empty_patterns_mean_no_matcher() {
        let state = GlobalHideState::new(&AppConfig::default());
        assert!(state.effective().is_none());
    }
}
