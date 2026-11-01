//! The one place that decides how auto-update (directory watching) takes effect (#1375).
//!
//! The sides that set up watching are two — the file list
//! ([`DirWatcherController::reattach_watcher`]) and the tree
//! (`TreeController::desired_tree_watch_paths`) — and both look only at [`WatchState::allows`]
//! here. The **entry points** of attachment are many — navigation, tab switching, pane additions
//! and removals, expanding/collapsing — but if the judgment is gathered in this one place, nothing
//! is missed even as entry points increase (writing a guard per entry point recurs every time an
//! entry point is added, #1274).
//!
//! What is under a drive being ejected (#1495) is also excluded here. The watch handles NextFiler
//! itself holds would make the eject be refused as "in use", so the watching policy is
//! re-established in all windows before the eject request.
//!
//! # A pause is not saved
//!
//! [`paused`](WatchState::is_paused) is session-only state and is not written to the config. It is
//! intended for stopping only during a large batch process, and saving it would create a breakage
//! that cannot be noticed from outside: "restart while stopped → the file list silently stays
//! stale". That it is stopped is made visible by the status bar segment and the check in the View
//! menu.
//!
//! [`DirWatcherController::reattach_watcher`]: super::DirWatcherController::reattach_watcher

use crate::application::watch_tuning::WatchTuning;
use crate::domain::config::AppConfig;
use std::path::Path;
use std::time::Duration;

/// The pause state of auto-update, and the tuning resolved from the settings.
#[derive(Debug, Default, Clone)]
pub struct WatchState {
    tuning: WatchTuning,
    /// Whether auto-update is paused. While true, neither the watching nor the existence-check
    /// timer is run.
    paused: bool,
}

impl WatchState {
    /// Builds from the settings at startup. The pause always starts in the released state (because
    /// it is not saved).
    pub fn new(config: &AppConfig) -> Self {
        Self {
            tuning: WatchTuning::from_config(config),
            paused: false,
        }
    }

    /// Whether auto-update is paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Toggles the pause and returns the state **after** toggling.
    pub fn toggle_paused(&mut self) -> bool {
        self.paused = !self.paused;
        self.paused
    }

    /// The debounce window handed to the watcher thread.
    pub fn debounce(&self) -> Duration {
        self.tuning.debounce()
    }

    /// Whether watching may be set up on `path`.
    ///
    /// The pause has top priority, next what is under a drive being ejected is excluded (#1495; so
    /// that NextFiler's own watch handles do not make the eject be refused), and the rest is left
    /// to the settings (exclusion patterns → item-count threshold). `item_count` is passed as
    /// `Some` **only when it is known** (the file list knows the displayed model's count, but a
    /// tree node does not).
    pub fn allows(&self, path: &Path, item_count: Option<usize>) -> bool {
        !self.paused
            && !crate::application::removable_drives::is_ejecting_path(path)
            && self.tuning.allows(path, item_count)
    }

    /// Takes in the settings. **Returns `true` if the watching needs to be re-established.**
    ///
    /// The debounce window is handed over completely when the watcher thread is created, so if it
    /// changed and is not re-established, it stays the old window until the next navigation. The
    /// same goes for the exclusions and the threshold — watching that is already set up does not
    /// follow the new policy unless re-established.
    pub fn apply_config(&mut self, config: &AppConfig) -> bool {
        let next = WatchTuning::from_config(config);
        if next == self.tuning {
            return false;
        }
        self.tuning = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::WatchConfig;

    fn config_with(watch: WatchConfig) -> AppConfig {
        AppConfig {
            watch: Some(watch),
            ..Default::default()
        }
    }

    /// While paused, no watching is set up on any path — even a path that hits neither an exclusion
    /// nor the threshold.
    #[test]
    fn pausing_blocks_every_path() {
        let mut state = WatchState::new(&AppConfig::default());
        assert!(state.allows(Path::new(r"C:\work"), Some(0)));
        assert!(state.toggle_paused());
        assert!(!state.allows(Path::new(r"C:\work"), Some(0)));
        assert!(!state.toggle_paused());
        assert!(state.allows(Path::new(r"C:\work"), Some(0)));
    }

    /// No watching is set up under a drive being ejected, and once released it can be. It uses
    /// global state, so it uses a drive letter (Q) that does not collide with other tests.
    #[test]
    fn ejecting_drive_blocks_watch_until_released() {
        use crate::application::removable_drives::{begin_ejecting, end_ejecting};
        let state = WatchState::new(&AppConfig::default());
        assert!(begin_ejecting('Q').is_some());
        let blocked = !state.allows(Path::new(r"Q:\a"), Some(0));
        let others_ok = state.allows(Path::new(r"C:\a"), Some(0));
        end_ejecting(&['Q']);
        assert!(
            blocked,
            "what is under a drive being ejected is not watched"
        );
        assert!(others_ok, "other drives are not dragged in");
        assert!(state.allows(Path::new(r"Q:\a"), Some(0)));
    }

    /// The settings take effect from startup (`new` holds the resolved tuning).
    #[test]
    fn config_applies_from_startup() {
        let state = WatchState::new(&config_with(WatchConfig {
            excludes: Some(vec![r"Z:\*".to_string()]),
            ..Default::default()
        }));
        assert!(!state.allows(Path::new(r"Z:\work"), None));
        assert!(state.allows(Path::new(r"C:\work"), None));
    }

    /// A settings change requests re-establishing "only when it changed". If it returned true every
    /// time, even an unrelated OK such as a theme change would drop and re-establish the watching
    /// of all panes.
    #[test]
    fn reattach_is_requested_only_when_the_tuning_changed() {
        let mut state = WatchState::new(&AppConfig::default());
        assert!(!state.apply_config(&AppConfig::default()));
        assert!(state.apply_config(&config_with(WatchConfig {
            debounce_ms: Some(400),
            ..Default::default()
        })));
        assert_eq!(state.debounce(), Duration::from_millis(400));
        assert!(!state.apply_config(&config_with(WatchConfig {
            debounce_ms: Some(400),
            ..Default::default()
        })));
    }

    /// A settings change does not drag in the pause. If auto-update silently resumed on the
    /// settings dialog's OK, the event storm would return while the reason for stopping (a large
    /// batch process) is still going on.
    #[test]
    fn applying_config_keeps_the_pause() {
        let mut state = WatchState::new(&AppConfig::default());
        state.toggle_paused();
        state.apply_config(&config_with(WatchConfig {
            debounce_ms: Some(400),
            ..Default::default()
        }));
        assert!(state.is_paused());
    }
}
