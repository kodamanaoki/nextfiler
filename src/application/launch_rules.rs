//! The table of "which file name is opened with which prefix" (#1384 / #1358 / #1919).
//!
//! Shared by the dispatch of `V` (view)
//! ([`ViewerDispatch`](crate::application::viewer_rules::ViewerDispatch)) and the dispatch of `X` /
//! Enter (`[[open_rules]]`). **The containers (config sections) are separate, but there is one way
//! of reading a row** -- the consistency from the user's point of view that the same pattern means
//! the same thing whichever one it is written in is owned by this alone.
//!
//! The config side ([`LaunchRuleConfig`]) only carries raw values; "how to read which pattern", "in
//! what order to evaluate" and "how to treat an incomplete row" are owned by this type (the same
//! policy as [`IconTuning`](crate::application::icon_tuning::IconTuning)). If interpretation were
//! scattered across the config side and the execution side, a discrepancy between the value the
//! settings panel wrote and the value execution reads would creep in quietly.
//!
//! # Patterns are read the same as the immediate filter
//!
//! Matching uses [`NameMatcher`] as it is -- multiple `;`-separated masks are seen with OR, and if
//! `*` / `?` is included it is a mask against the **whole** file name, and if not it is a substring
//! match. If only this place made its own way of reading, the same `img[0-9]?.txt` would mean
//! different things in narrowing (`/`), bulk marking and dispatch.
//!
//! **The cost is stated explicitly:** an entry that has no wildcard, like `log`, is a substring
//! match, so it also matches `catalog.txt`. To make it apply only to the extension, write `*.log`
//! (the docs also carry it in this form). For the same reason **`;` works as a separator only for
//! masks** -- `"log;txt"` becomes a substring match of the sequence `log;txt`, and effectively
//! matches no file. With the immediate filter you would notice from the 0-item display, but
//! dispatch silently falls to no match, so it is supplemented by the wording and the docs.
//!
//! # The opening targets of one row are not necessarily one (#1919)
//!
//! What [`resolve`](LaunchRules::resolve) returns is a **sequence**, and if there are two or more,
//! the caller shows a selection menu at run time. The evaluation order "the first matching row
//! wins" is unchanged from #1358 -- the reason is written in the doc of
//! [`resolve`](LaunchRules::resolve).

use crate::domain::config::LaunchRuleConfig;
use crate::domain::name_matcher::NameMatcher;

/// The resolved dispatch table (#1384 / #1358).
///
/// Patterns are compiled only once at construction. Dispatch is looked up only once per keystroke,
/// so it is not for speed but to **confine the handling of unreadable patterns to one place** --
/// rows for which [`NameMatcher::parse`] returns `None` (whitespace only) are dropped completely
/// here, and only "usable rows" remain on the matching side.
pub struct LaunchRules {
    /// (matcher, sequence of prefixes). Kept in the registration order of config = the evaluation
    /// order.
    ///
    /// The prefixes one row holds are **not necessarily one** (#1919). The sequence is never empty
    /// ([`from_rules`](LaunchRules::from_rules) drops rows with 0 entries), so
    /// if "there is a matching row", there is always at least one opening target.
    rules: Vec<(NameMatcher, Vec<String>)>,
}

impl LaunchRules {
    /// Builds the table from the rows returned by `AppConfig::viewer_rules()` /
    /// `AppConfig::open_rules()`.
    ///
    /// The argument is a "sequence of already narrowed references" because **dropping incomplete
    /// rows is the job of the config side** (the settings dialog saves even half-typed rows as they
    /// are). Of the rows received, this keeps only those for which a matcher could be made.
    pub fn from_rules<'a>(rules: impl IntoIterator<Item = &'a LaunchRuleConfig>) -> Self {
        let rules = rules
            .into_iter()
            .filter_map(|rule| {
                let matcher = NameMatcher::parse(rule.patterns()?)?;
                // A row with no prefix at all is not put in the table. If it were, a state of
                // "matched but has no opening target", which the caller cannot decide how to treat,
                // would remain in the table.
                let commands: Vec<String> =
                    rule.commands().into_iter().map(str::to_string).collect();
                (!commands.is_empty()).then_some((matcher, commands))
            })
            .collect();
        Self { rules }
    }

    /// Whether there is not a single usable row.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The sequence of prefixes of the **first row that matches** `file_name`. `None` if none
    /// match.
    ///
    /// The returned sequence is **never empty**. If there are two or more, the caller shows a
    /// selection menu at run time (#1919).
    ///
    /// # Why it stays "the first matching row" (#1919)
    ///
    /// "Multiple apps to open the same name" is expressed in the form where **one row holds
    /// multiple prefixes**, and **not in the form of collecting all the matching rows**. A pattern
    /// without a wildcard is a **substring match** (see the module doc), so it commonly happens
    /// that **two unrelated rows hit the same name**, like a `log` row and a `*.txt` row -- with
    /// the collecting form, a choice of two the user has no memory of writing would appear every
    /// time `catalog.txt` is opened. With the form of listing inside a row, the menu appears only
    /// when the user wrote a combination they want to be offered a choice of.
    ///
    /// The argument is the **display name** (`FileItem::name`), and case is ignored. A full path
    /// must not be passed -- a mask like `*.txt` is a whole match, so passing `C:\dir\a.txt` would
    /// not match.
    pub fn resolve(&self, file_name: &str) -> Option<&[String]> {
        let name_lower = file_name.to_lowercase();
        self.rules
            .iter()
            .find(|(matcher, _)| matcher.matches(file_name, &name_lower))
            .map(|(_, commands)| commands.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a table from a sequence of (pattern, prefix). One prefix.
    fn rules(entries: &[(&str, &str)]) -> LaunchRules {
        let configs: Vec<LaunchRuleConfig> = entries
            .iter()
            .map(|(patterns, command)| LaunchRuleConfig {
                patterns: Some((*patterns).to_string()),
                command: Some((*command).to_string()),
                commands: None,
            })
            .collect();
        LaunchRules::from_rules(configs.iter())
    }

    /// Looks at the resolution result as a sequence of `&str`. Comparing as `Option<&[String]>`
    /// would let converting the expected values to `String` hide the main point of the test.
    fn resolved<'a>(table: &'a LaunchRules, file_name: &str) -> Option<Vec<&'a str>> {
        table
            .resolve(file_name)
            .map(|commands| commands.iter().map(String::as_str).collect())
    }

    /// An empty table matches no name.
    #[test]
    fn an_empty_table_matches_nothing() {
        let table = rules(&[]);

        assert!(table.is_empty());
        assert_eq!(resolved(&table, "a.txt"), None);
    }

    /// It is decided by the first matching row from the top. Even if a later row matches the same
    /// name, it does not win.
    #[test]
    fn the_first_matching_rule_wins() {
        let table = rules(&[("*.log", "tail.exe"), ("*.log;*.txt", "editor.exe")]);

        assert_eq!(resolved(&table, "app.log"), Some(vec!["tail.exe"]));
        // A name that does not match row 1 is picked up by row 2.
        assert_eq!(resolved(&table, "readme.txt"), Some(vec!["editor.exe"]));
    }

    /// `;` separation is OR. Case is ignored (both on the pattern side and the name side).
    #[test]
    fn semicolon_separated_masks_match_case_insensitively() {
        let table = rules(&[("*.BIN;*.dat", "hex.exe")]);

        assert_eq!(resolved(&table, "dump.bin"), Some(vec!["hex.exe"]));
        assert_eq!(resolved(&table, "DUMP.DAT"), Some(vec!["hex.exe"]));
        assert_eq!(resolved(&table, "dump.txt"), None);
    }

    /// A mask is applied to the **whole name**. Compound extensions can be written as they are.
    #[test]
    fn masks_are_anchored_to_the_whole_name() {
        let table = rules(&[("*.tar.gz", "arc.exe")]);

        assert_eq!(resolved(&table, "backup.tar.gz"), Some(vec!["arc.exe"]));
        assert_eq!(resolved(&table, "backup.gz"), None);
    }

    /// An entry without a wildcard is a **substring match** (the same rule as the immediate
    /// filter).
    ///
    /// Pins here the convention that to make it apply only to the extension you must write `*.log`.
    #[test]
    fn a_pattern_without_wildcards_matches_as_a_substring() {
        let table = rules(&[("log", "tail.exe")]);

        assert_eq!(resolved(&table, "app.log"), Some(vec!["tail.exe"]));
        assert_eq!(
            resolved(&table, "catalog.txt"),
            Some(vec!["tail.exe"]),
            "it matches even if contained in the middle of a name because it is a substring match (the known cost of #1384)"
        );
    }

    /// **`;` works as a separator only for masks** (the convention of `NameMatcher`).
    ///
    /// This is a convention, not a side effect of the implementation, so it is pinned here and
    /// paired with the docs. `"log;txt"` is not "`log` or `txt`" but a substring match of the
    /// sequence `log;txt`, and effectively matches no file. With the immediate filter you would
    /// notice immediately from the 0-item display, but dispatch **silently falls to no match**, so
    /// from the screen you cannot notice that the way of writing was wrong.
    #[test]
    fn a_semicolon_is_a_separator_only_inside_a_mask() {
        let table = rules(&[("log;txt", "tail.exe")]);

        assert_eq!(resolved(&table, "app.log"), None);
        assert_eq!(resolved(&table, "readme.txt"), None);
        // It matches a name that contains the sequence as written.
        assert_eq!(resolved(&table, "a log;txt b"), Some(vec!["tail.exe"]));

        // The same intent works if written as a mask.
        let masked = rules(&[("*.log;*.txt", "tail.exe")]);
        assert_eq!(resolved(&masked, "app.log"), Some(vec!["tail.exe"]));
        assert_eq!(resolved(&masked, "readme.txt"), Some(vec!["tail.exe"]));
    }

    /// `m/…/` is matched as a regular expression (the same reading as the immediate filter; every
    /// entrance via `NameMatcher::parse` inherits this).
    #[test]
    fn a_regex_pattern_resolves_like_the_quick_filter() {
        let table = rules(&[(r"m/\.log$/", "tail.exe")]);

        assert_eq!(resolved(&table, "a.log"), Some(vec!["tail.exe"]));
        assert_eq!(resolved(&table, "a.logx"), None);
    }

    /// A row for which a matcher cannot be made (a whitespace-only pattern) is dropped from the
    /// table.
    ///
    /// It is the config side (`viewer_rules()` / `open_rules()`) that drops rows lacking only the
    /// prefix, but here too a row with no opening target is not kept -- every row in the table
    /// always has a launch target.
    #[test]
    fn rules_without_a_usable_pattern_or_command_are_dropped() {
        let configs = [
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
        ];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "app.log"),
            Some(vec!["tail.exe"]),
            "a row whose prefix is whitespace only is skipped, and the complete row after it matches"
        );
        assert_eq!(resolved(&table, "other.txt"), None);
    }

    /// Whitespace around the pattern and the prefix is dropped (whitespace in between is an
    /// argument separator, so it is kept).
    #[test]
    fn surrounding_blanks_are_trimmed_but_inner_ones_are_kept() {
        let table = rules(&[("  *.log  ", "  v.exe -a -b  ")]);

        assert_eq!(resolved(&table, "app.log"), Some(vec!["v.exe -a -b"]));
    }

    /// When multiple prefixes are written in one row, they are returned in the sequence **in the
    /// order written** (#1919).
    ///
    /// `command` is always first, and `commands` follows it. The sequence becomes the order of the
    /// menu as it is, so if this is swapped, what the user wrote thinking it was "the first one"
    /// would appear second.
    #[test]
    fn a_rule_can_carry_several_commands_in_written_order() {
        let configs = [LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("marktext.exe".to_string()),
            commands: Some(vec!["code.exe".to_string(), "notepad.exe".to_string()]),
        }];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "readme.md"),
            Some(vec!["marktext.exe", "code.exe", "notepad.exe"])
        );
    }

    /// **Even for a row with multiple prefixes, "the first matching row wins" does not change**
    /// (#1919).
    ///
    /// It is not the form that collects all the matching rows, so the prefixes of later rows do not
    /// mix into the sequence -- if they mixed in, an unrelated row that happened to match by a
    /// substring match without a wildcard (`log`) would appear in the menu.
    #[test]
    fn commands_of_later_matching_rules_are_not_collected() {
        let configs = [
            LaunchRuleConfig {
                patterns: Some("log".to_string()),
                command: Some("tail.exe".to_string()),
                commands: Some(vec!["hex.exe".to_string()]),
            },
            LaunchRuleConfig {
                patterns: Some("*.txt".to_string()),
                command: Some("editor.exe".to_string()),
                commands: None,
            },
        ];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "catalog.txt"),
            Some(vec!["tail.exe", "hex.exe"]),
            "even for a name that matches both rows, only the first row wins"
        );
    }

    /// A row where `command` is emptied and written only in `commands` is also put in the table
    /// (#1919).
    ///
    /// Dropping it would become "it could be saved but has no effect". Whitespace-only elements are
    /// dropped.
    #[test]
    fn a_rule_with_only_extra_commands_is_still_usable() {
        let configs = [LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: Some("  ".to_string()),
            commands: Some(vec![
                "  code.exe  ".to_string(),
                "   ".to_string(),
                "notepad.exe".to_string(),
            ]),
        }];
        let table = LaunchRules::from_rules(configs.iter());

        assert_eq!(
            resolved(&table, "readme.md"),
            Some(vec!["code.exe", "notepad.exe"])
        );
    }

    /// A row with not even one usable prefix is dropped from the table even if the pattern is
    /// readable (#1919).
    #[test]
    fn a_rule_whose_commands_are_all_blank_is_dropped() {
        let configs = [LaunchRuleConfig {
            patterns: Some("*.md".to_string()),
            command: None,
            commands: Some(vec!["   ".to_string(), String::new()]),
        }];
        let table = LaunchRules::from_rules(configs.iter());

        assert!(table.is_empty());
        assert_eq!(resolved(&table, "readme.md"), None);
    }
}
