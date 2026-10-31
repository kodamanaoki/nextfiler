//! Resolves the tuning settings of directory watching (auto-refresh) (#1375).
//!
//! Resolves the raw values of the `[watch]` section (debounce time, item-count threshold, exclusion
//! patterns) once into a form that the side that sets up watching can use as is, and distributes
//! it. **What is distributed is not the settings but the resolver** (the same shape as #1502): the
//! regex compilation of the exclusion patterns and the clamping run only at startup and when
//! settings change, and no path arises that rereads the settings every time a watch is set up.
//!
//! The only places that use the decision are presentation's
//! `DirWatcherController::reattach_watcher` and `TreeController::desired_tree_watch_paths`; however
//! many entrances there are (navigation, tab switch, pane count change, expand/collapse), the guard
//! is confined to these two places. Writing it per entrance would recur each time an entrance is
//! added (#1274).

use crate::domain::config::AppConfig;
use crate::domain::path_patterns::PathPatterns;
use std::path::Path;
use std::time::Duration;

/// The default (in milliseconds) of the debounce window that gathers additional changes after a
/// change is detected.
///
/// **The current behavior itself** (the `DEBOUNCE_MS` since #536). A reference point so as not to
/// change the feel of users who do not write the setting, and moving it here affects every user who
/// has not set it.
pub const DEFAULT_DEBOUNCE_MS: u32 = 150;

/// The lower bound of the debounce window (in milliseconds).
///
/// Allowing `0` would send a notification for every single change, and during a bulk copy the
/// per-item stat and differential application would run as many times as there are events -- by
/// making the debounce configurable, the very event storm we wanted to avoid could be created from
/// the settings. It is stopped from below at the minimum at which the meaning of merging remains.
pub const MIN_DEBOUNCE_MS: u32 = 10;

/// The upper bound of the debounce window (in milliseconds). Beyond this it cannot be told apart
/// from "auto-refresh is broken", so users who want to stop it are asked to use the pause toggle or
/// the exclusion list.
pub const MAX_DEBOUNCE_MS: u32 = 10_000;

/// The resolver that decides whether to set up watching and the debounce window (#1375).
///
/// Made from [`AppConfig`] with [`Self::from_config`] and rebuilt each time the settings change.
#[derive(Debug, Clone)]
pub struct WatchTuning {
    debounce: Duration,
    /// The item-count threshold at which auto-refresh is stopped. `None` is unlimited (the
    /// default).
    max_items: Option<usize>,
    /// The exclusion patterns. The matching rules (normalization, going back up to ancestors) are
    /// held by [`PathPatterns`] (shared with the preview exclusion #1471).
    excludes: PathPatterns,
}

impl Default for WatchTuning {
    /// The default for users who do not write the setting = the current behavior (150ms, no
    /// threshold, no exclusion).
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(DEFAULT_DEBOUNCE_MS as u64),
            max_items: None,
            excludes: PathPatterns::default(),
        }
    }
}

/// Equality is judged by **the values derived from the settings only** (the compiled regexes are
/// determined by the input).
///
/// Used to decide whether to set up the watch again on a settings change (`on_settings_changed`).
/// The debounce window is handed over in full when the watch thread is created, so if it changed
/// and the watch is not set up again, the old window remains until the next navigation.
impl PartialEq for WatchTuning {
    fn eq(&self, other: &Self) -> bool {
        self.debounce == other.debounce
            && self.max_items == other.max_items
            && self.excludes == other.excludes
    }
}

impl Eq for WatchTuning {}

impl WatchTuning {
    /// Resolves from the settings. [`Default`] (the current behavior) if there is no `[watch]`
    /// section.
    pub fn from_config(config: &AppConfig) -> Self {
        let Some(watch) = config.watch.as_ref() else {
            return Self::default();
        };
        let debounce = Duration::from_millis(u64::from(
            watch.debounce_ms.map_or(DEFAULT_DEBOUNCE_MS, |ms| {
                ms.clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS)
            }),
        ));
        // `0` is a declaration of "no threshold". The same meaning can be written in two ways,
        // `Option` and `0`, because a user who wants to disable it without deleting it from the
        // TOML naturally writes `max_items = 0`.
        let max_items = watch.max_items.filter(|n| *n > 0);
        let excludes = PathPatterns::new(watch.excludes.as_deref().unwrap_or_default());
        Self {
            debounce,
            max_items,
            excludes,
        }
    }

    /// The debounce window to hand to the watch thread.
    pub fn debounce(&self) -> Duration {
        self.debounce
    }

    /// Whether `path` is caught by the exclusion patterns.
    ///
    /// **A pattern points at a folder, and excludes that folder itself and everything under it.**
    /// Matching goes back up from `path` itself to the root, so writing `\\server\share` on one
    /// line means watching is not set up anywhere under it. It is not possible to write "exclude
    /// only what is under it (watch the folder itself)", but that distinction is not needed for the
    /// purpose of "do not touch an unstable place at all".
    ///
    /// For the matching rules (how to write a UNC at server level, case, the root separator) see
    /// [`PathPatterns::matches_at_or_under`].
    pub fn is_excluded(&self, path: &Path) -> bool {
        self.excludes.matches_at_or_under(path)
    }

    /// Whether watching may be set up on `path`.
    ///
    /// `item_count` is the number of items of that folder, and `Some` is passed **only when it is
    /// known**. The list knows the count of the displayed model, but a tree node does not (the
    /// number of subfolders loaded as children is not the item count of the whole folder). Counting
    /// again would need a directory scan, and that is the very cost the threshold tries to avoid,
    /// so **when it is not known we lean toward setting it up**. This asymmetry is stated
    /// explicitly in `docs/dev/architecture/directory_watcher.md`.
    pub fn allows(&self, path: &Path, item_count: Option<usize>) -> bool {
        if self.is_excluded(path) {
            return false;
        }
        match (self.max_items, item_count) {
            (Some(max), Some(count)) => count < max,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::WatchConfig;

    fn tuning(watch: WatchConfig) -> WatchTuning {
        WatchTuning::from_config(&AppConfig {
            watch: Some(watch),
            ..Default::default()
        })
    }

    fn excluding(patterns: &[&str]) -> WatchTuning {
        tuning(WatchConfig {
            excludes: Some(patterns.iter().map(|p| (*p).to_string()).collect()),
            ..Default::default()
        })
    }

    /// A setting without a `[watch]` section is the current behavior (150ms, no threshold, no
    /// exclusion).
    #[test]
    fn missing_section_keeps_current_behavior() {
        let t = WatchTuning::from_config(&AppConfig::default());
        assert_eq!(
            t.debounce(),
            Duration::from_millis(DEFAULT_DEBOUNCE_MS as u64)
        );
        assert!(t.allows(Path::new(r"C:\any"), Some(usize::MAX)));
        assert_eq!(t, WatchTuning::default());
    }

    /// The debounce window is clamped above and below. Passing `0` through would send a
    /// notification for every single change.
    #[test]
    fn debounce_is_clamped_at_both_ends() {
        let low = tuning(WatchConfig {
            debounce_ms: Some(0),
            ..Default::default()
        });
        assert_eq!(
            low.debounce(),
            Duration::from_millis(MIN_DEBOUNCE_MS as u64)
        );
        let high = tuning(WatchConfig {
            debounce_ms: Some(MAX_DEBOUNCE_MS + 1),
            ..Default::default()
        });
        assert_eq!(
            high.debounce(),
            Duration::from_millis(MAX_DEBOUNCE_MS as u64)
        );
        let mid = tuning(WatchConfig {
            debounce_ms: Some(500),
            ..Default::default()
        });
        assert_eq!(mid.debounce(), Duration::from_millis(500));
    }

    /// The threshold is "stop at this or more". Pin from both sides that behavior changes at the
    /// single item on the boundary.
    #[test]
    fn item_count_threshold_stops_at_the_boundary() {
        let t = tuning(WatchConfig {
            max_items: Some(100),
            ..Default::default()
        });
        let p = Path::new(r"C:\big");
        assert!(t.allows(p, Some(99)));
        assert!(!t.allows(p, Some(100)));
        assert!(!t.allows(p, Some(101)));
    }

    /// In a call where the item count is not known (a tree node), the threshold is not applied.
    #[test]
    fn unknown_item_count_is_allowed_even_with_a_threshold() {
        let t = tuning(WatchConfig {
            max_items: Some(1),
            ..Default::default()
        });
        assert!(t.allows(Path::new(r"C:\big"), None));
    }

    /// `max_items = 0` is "no threshold". It can be disabled without deleting the line from the
    /// TOML.
    #[test]
    fn zero_threshold_means_unlimited() {
        let t = tuning(WatchConfig {
            max_items: Some(0),
            ..Default::default()
        });
        assert!(t.allows(Path::new(r"C:\big"), Some(usize::MAX)));
    }

    /// The exclusion applies to the folder the pattern points at itself and everything under it.
    #[test]
    fn exclusion_covers_the_folder_itself_and_its_descendants() {
        let t = excluding(&[r"\\server\share"]);
        assert!(t.is_excluded(Path::new(r"\\server\share")));
        assert!(t.is_excluded(Path::new(r"\\server\share\deep\deeper")));
        assert!(!t.is_excluded(Path::new(r"\\server\other")));
    }

    /// A wildcard for excluding at server level. Going back up the ancestors never reaches
    /// `\\server`, so this way of writing (a direct match against the path itself) is the only
    /// means.
    #[test]
    fn a_whole_server_is_excluded_with_a_wildcard() {
        let t = excluding(&[r"\\server\*"]);
        assert!(t.is_excluded(Path::new(r"\\server\share\sub")));
        assert!(!t.is_excluded(Path::new(r"\\other\share\sub")));
        // Pin it as a pair with the fact that going back up the ancestors alone does not reach it
        // (= the form this test protects).
        let bare = excluding(&[r"\\server"]);
        assert!(!bare.is_excluded(Path::new(r"\\server\share\sub")));
    }

    /// The way of writing that excludes a whole drive works regardless of the presence of a
    /// trailing `\` or a wildcard.
    ///
    /// Pins it, including that **the drive root itself is also excluded** (`Z:\*` is not read as
    /// "only what is under it"). The string that represents the root is `Z:\` or `Z:` depending on
    /// the path, so if matching were done with only one of them, only some of the ways of writing
    /// that mean the same thing to the user would silently not work.
    #[test]
    fn a_drive_root_pattern_excludes_the_whole_drive() {
        for pattern in [r"Z:\", "Z:", r"Z:\*"] {
            let t = excluding(&[pattern]);
            assert!(t.is_excluded(Path::new(r"Z:\work\a")), "pattern {pattern}");
            assert!(t.is_excluded(Path::new(r"Z:\")), "pattern {pattern}");
            assert!(!t.is_excluded(Path::new(r"C:\work\a")), "pattern {pattern}");
        }
    }

    /// The trailing separator is dropped before matching.
    ///
    /// `Path::parent()` returns only the root with a separator (the parent of `\\server\share\deep`
    /// is `\\server\share\`). If it were not dropped, the `\\server\share` the user naturally
    /// writes would not match what is under that share, and **the state would be that the server is
    /// not excluded although the user thinks it is**.
    #[test]
    fn a_trailing_separator_does_not_change_the_match() {
        let with = excluding(&[r"C:\work\"]);
        let without = excluding(&[r"C:\work"]);
        for t in [&with, &without] {
            assert!(t.is_excluded(Path::new(r"C:\work")));
            assert!(t.is_excluded(Path::new(r"C:\work\sub")));
            assert!(!t.is_excluded(Path::new(r"C:\workspace")));
        }
    }

    /// Case is not distinguished (Windows paths).
    #[test]
    fn exclusion_ignores_case() {
        let t = excluding(&[r"C:\Work\Temp"]);
        assert!(t.is_excluded(Path::new(r"c:\work\temp\x")));
    }

    /// Empty elements and lines of only whitespace are skipped. If they were not dropped, `^$`
    /// could match every path.
    #[test]
    fn blank_patterns_are_dropped() {
        let t = excluding(&["", "   "]);
        assert!(!t.is_excluded(Path::new(r"C:\work")));
        assert_eq!(t, WatchTuning::default());
    }

    /// The exclusion takes effect before the threshold (it is excluded even if the item count is
    /// unknown).
    #[test]
    fn exclusion_applies_regardless_of_item_count() {
        let t = tuning(WatchConfig {
            max_items: Some(1_000_000),
            excludes: Some(vec![r"Z:\*".to_string()]),
            ..Default::default()
        });
        assert!(!t.allows(Path::new(r"Z:\work"), None));
        assert!(!t.allows(Path::new(r"Z:\work"), Some(0)));
    }

    /// Equality looks only at the values derived from the settings. Notation variants (case,
    /// leading/trailing whitespace) are regarded as the same, and only differences that change the
    /// meaning are made unequal -- the decision whether to set up the watch again on a settings
    /// change is made by this.
    #[test]
    fn equality_follows_the_configured_values() {
        assert_eq!(excluding(&[r"Z:\*"]), excluding(&[r"  z:\*  "]));
        assert_ne!(excluding(&[r"Z:\*"]), excluding(&[r"Y:\*"]));
        assert_ne!(
            tuning(WatchConfig {
                debounce_ms: Some(300),
                ..Default::default()
            }),
            WatchTuning::default()
        );
        assert_ne!(
            tuning(WatchConfig {
                max_items: Some(10),
                ..Default::default()
            }),
            WatchTuning::default()
        );
    }
}
