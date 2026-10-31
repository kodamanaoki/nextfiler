//! Resolution of the per-extension dispatch of `V` (view) (#1384).
//!
//! The table itself (how patterns are read, the evaluation order, the treatment of incomplete rows)
//! is held by [`LaunchRules`] and shared with the `[[open_rules]]` of `X` / Enter (#1358). All this
//! type adds is **the two-step structure specific to `V`** -- falling back to
//! [`AppConfig::viewer_command`] when nothing matches, which is the structure of
//! [`ViewerConfig`](crate::domain::config::ViewerConfig).
//!
//! "No row matched and the fallback is not registered" makes [`resolve`](ViewerDispatch::resolve)
//! return `None`, and the caller refuses for a **reason different from "not registered"** (if
//! folded into the same reason, a user who has registered rules would be given the guidance "no
//! viewer is registered", which is not the fact).

use crate::application::launch_rules::LaunchRules;
use crate::domain::config::AppConfig;

/// The dispatch table of `V` and the fallback (#1384).
pub struct ViewerDispatch {
    /// The table read from `[[viewer.rules]]` in registration order.
    rules: LaunchRules,
    /// The prefix used when nothing matched (`[viewer] command`).
    ///
    /// **Held in the same "sequence" form as the table side** (#1919). Only one `[viewer] command`
    /// can be written, so its content is always one entry, but if the return type is aligned the
    /// caller does not need to branch on "was it decided by dispatch or is it the fallback" -- if a
    /// branch were needed, the decision to show the selection menu would be in two places.
    fallback: Option<Vec<String>>,
}

impl ViewerDispatch {
    /// Builds the dispatch table from the settings.
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            rules: LaunchRules::from_rules(config.viewer_rules()),
            fallback: config.viewer_command().map(|c| vec![c.to_string()]),
        }
    }

    /// Whether there is neither a dispatch entry nor a fallback (= no viewer is registered).
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.fallback.is_none()
    }

    /// The **sequence** of prefixes to open `file_name` with. `None` if there is neither a matching
    /// row nor a fallback.
    ///
    /// If there are two or more, `V` also shows a selection menu at run time (#1919). The key point
    /// is that **it is given the same meaning as the `X` / Enter side**: if a row of the same
    /// `LaunchRuleConfig` were read differently depending on the container, then having added a
    /// second entry in the shared edit dialog, only the first would silently be used by `V` -- an
    /// inexplicable difference would arise.
    ///
    /// The argument is the **display name** (`FileItem::name`), and case is ignored. A full path
    /// must not be passed -- a mask like `*.txt` is a whole match, so passing `C:\dir\a.txt` would
    /// not match.
    pub fn resolve(&self, file_name: &str) -> Option<&[String]> {
        self.rules.resolve(file_name).or(self.fallback.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{LaunchRuleConfig, ViewerConfig};

    /// Builds a `[viewer]` section. `rules` is a sequence of (pattern, prefix).
    fn config(command: Option<&str>, rules: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            viewer: Some(ViewerConfig {
                command: command.map(str::to_string),
                rules: (!rules.is_empty()).then(|| {
                    rules
                        .iter()
                        .map(|(patterns, command)| LaunchRuleConfig {
                            patterns: Some((*patterns).to_string()),
                            command: Some((*command).to_string()),
                            commands: None,
                        })
                        .collect()
                }),
            }),
            ..Default::default()
        }
    }

    /// Looks at the resolution result as a sequence of `&str` (the same reading as the table-side
    /// tests).
    fn resolved<'a>(dispatch: &'a ViewerDispatch, file_name: &str) -> Option<Vec<&'a str>> {
        dispatch
            .resolve(file_name)
            .map(|commands| commands.iter().map(String::as_str).collect())
    }

    /// An old config without even the `[viewer]` section is "no dispatch, not registered" (the same
    /// as before #1384).
    #[test]
    fn a_config_without_the_viewer_section_dispatches_nothing() {
        let dispatch = ViewerDispatch::from_config(&AppConfig::default());

        assert!(dispatch.is_empty());
        assert_eq!(resolved(&dispatch, "a.txt"), None);
    }

    /// If there is no rule at all, the fallback comes out for any file (the behavior of #855 as it
    /// is).
    #[test]
    fn without_rules_every_file_falls_back_to_the_single_command() {
        let dispatch = ViewerDispatch::from_config(&config(Some("v.exe"), &[]));

        assert!(!dispatch.is_empty());
        assert_eq!(resolved(&dispatch, "a.txt"), Some(vec!["v.exe"]));
        assert_eq!(resolved(&dispatch, "b.bin"), Some(vec!["v.exe"]));
    }

    /// `[[viewer.rules]]` is handed to the table **in registration order** (the first match wins).
    ///
    /// How patterns are read is itself bound by the tests of [`LaunchRules`]. What is looked at
    /// here is "whether the rows of `[viewer]` are placed on that table correctly"; even if the
    /// wiring were reversed or duplicated, the table-side tests would stay green.
    #[test]
    fn viewer_rules_reach_the_table_in_order() {
        let dispatch = ViewerDispatch::from_config(&config(
            Some("fallback.exe"),
            &[("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")],
        ));

        assert_eq!(resolved(&dispatch, "app.log"), Some(vec!["tail.exe"]));
        assert_eq!(resolved(&dispatch, "readme.txt"), Some(vec!["editor.exe"]));
    }

    /// A non-match falls to the fallback. `None` if there is no fallback.
    #[test]
    fn an_unmatched_name_falls_back_and_then_gives_up() {
        let with_fallback =
            ViewerDispatch::from_config(&config(Some("v.exe"), &[("*.log", "tail.exe")]));
        assert_eq!(resolved(&with_fallback, "a.png"), Some(vec!["v.exe"]));

        let without_fallback = ViewerDispatch::from_config(&config(None, &[("*.log", "tail.exe")]));
        assert!(
            !without_fallback.is_empty(),
            "there are rules, so it is not \"not registered\""
        );
        assert_eq!(
            resolved(&without_fallback, "a.png"),
            None,
            "when there is neither a match nor a fallback, refuse for a reason different from not registered"
        );
    }

    /// **A way of writing in which `;` does not work as a separator silently falls to the
    /// fallback** (the cost of #1384).
    ///
    /// The table side can only say "does not match", so what happens when seen from `V`
    /// -- the fallback is launched rather than a 0-item display -- is pinned here.
    #[test]
    fn a_pattern_that_cannot_match_falls_back_silently() {
        let dispatch =
            ViewerDispatch::from_config(&config(Some("fallback.exe"), &[("log;txt", "tail.exe")]));

        assert_eq!(resolved(&dispatch, "app.log"), Some(vec!["fallback.exe"]));
        assert_eq!(
            resolved(&dispatch, "readme.txt"),
            Some(vec!["fallback.exe"])
        );
    }

    /// A row lacking the pattern or the prefix has no effect on dispatch (`AppConfig::viewer_rules`
    /// drops it).
    #[test]
    fn incomplete_rules_are_dropped() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: None,
                rules: Some(vec![
                    LaunchRuleConfig {
                        patterns: Some("  ".to_string()),
                        command: Some("blank-pattern.exe".to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("*.log".to_string()),
                        command: Some("   ".to_string()),
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: None,
                        command: None,
                        commands: None,
                    },
                    LaunchRuleConfig {
                        patterns: Some("*.log".to_string()),
                        command: Some("tail.exe".to_string()),
                        commands: None,
                    },
                ]),
            }),
            ..Default::default()
        };
        let dispatch = ViewerDispatch::from_config(&config);

        assert_eq!(
            resolved(&dispatch, "app.log"),
            Some(vec!["tail.exe"]),
            "a row whose prefix is whitespace only is skipped, and the complete row after it matches"
        );
        assert_eq!(resolved(&dispatch, "other.txt"), None);
    }

    /// When a second or later entry is written in a row of `[[viewer.rules]]`, it also reaches `V`
    /// as it is, in a sequence (#1919).
    ///
    /// Pins here that it has **the same meaning as the `X` / Enter side**. If the premise of the
    /// shared type, that the way of reading a row is one even if the container differs, broke, the
    /// second entry added in the same edit dialog would work for only one of them.
    #[test]
    fn a_viewer_rule_can_carry_several_commands() {
        let config = AppConfig {
            viewer: Some(ViewerConfig {
                command: Some("fallback.exe".to_string()),
                rules: Some(vec![LaunchRuleConfig {
                    patterns: Some("*.log".to_string()),
                    command: Some("tail.exe".to_string()),
                    commands: Some(vec!["hex.exe".to_string()]),
                }]),
            }),
            ..Default::default()
        };
        let dispatch = ViewerDispatch::from_config(&config);

        assert_eq!(
            resolved(&dispatch, "app.log"),
            Some(vec!["tail.exe", "hex.exe"])
        );
        assert_eq!(
            resolved(&dispatch, "a.png"),
            Some(vec!["fallback.exe"]),
            "the fallback stays one entry (only one `[viewer] command` can be written)"
        );
    }
}
