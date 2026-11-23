//! The values in a config that make NextFiler **run something or contact somewhere on its own**
//! (#3217).
//!
//! A settings archive is something people share, and importing it replaces `config.toml`
//! wholesale. Most of what it sets is appearance, but a few values decide what NextFiler executes
//! (an `[[open_rules]]` row with `patterns = "*"` runs its command on every Enter) or what it
//! touches without being asked (a UNC startup folder makes Windows authenticate to that server at
//! every start). The import confirmation lists those values so that they are seen **before**
//! anything is replaced.
//!
//! What counts is gathered here, next to [`AppConfig`], so that a new executable field is added to
//! the list in the same place the field is declared.
//!
//! The list uses the same accessors the launch paths use (`open_rules()`, `viewer_command()`, …):
//! a row those accessors drop is never run, so listing it would only be noise.

use super::AppConfig;
use crate::domain::virtual_path::VirtualPath;

/// What a [`RunnableValue`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunnableKind {
    /// `[[open_rules]]` — what Enter / double-click / `X` launches.
    OpenRule,
    /// `[viewer]` and `[[viewer.rules]]` — what `V` launches.
    Viewer,
    /// `[editor]` — what `E` launches.
    Editor,
    /// `[diff]` — what "Compare with diff tool" launches.
    Diff,
    /// `[[user_commands]]` — external programs, reachable from key bindings and gestures too.
    UserCommand,
    /// `[migemo] dict_path` — a file read automatically at startup.
    MigemoDictionary,
    /// A network (UNC) location opened automatically at startup: the startup folder, the
    /// restored pane paths and tabs, and the pinned folders shown in the tree.
    NetworkLocation,
}

/// One value of a config that runs something or is contacted automatically.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunnableValue {
    pub kind: RunnableKind,
    /// The value as it would be used, in a single line form fit for display (`patterns: command`
    /// for a rule, `name: program args` for a user command).
    pub value: String,
}

impl RunnableValue {
    fn new(kind: RunnableKind, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }
}

/// Lists every value of `config` that runs something or is contacted automatically, in the order
/// of [`RunnableKind`] and then in the config's own order. A value that appears twice is listed
/// once.
pub fn runnable_values(config: &AppConfig) -> Vec<RunnableValue> {
    let mut out: Vec<RunnableValue> = Vec::new();
    let mut push = |value: RunnableValue| {
        if !out.contains(&value) {
            out.push(value);
        }
    };

    for rule in config.open_rules() {
        let patterns = rule.patterns().unwrap_or_default();
        for command in rule.commands() {
            push(RunnableValue::new(
                RunnableKind::OpenRule,
                format!("{patterns}: {command}"),
            ));
        }
    }

    if let Some(command) = config.viewer_command() {
        push(RunnableValue::new(RunnableKind::Viewer, command));
    }
    for rule in config.viewer_rules() {
        let patterns = rule.patterns().unwrap_or_default();
        for command in rule.commands() {
            push(RunnableValue::new(
                RunnableKind::Viewer,
                format!("{patterns}: {command}"),
            ));
        }
    }

    if let Some(command) = config.editor_command() {
        push(RunnableValue::new(RunnableKind::Editor, command));
    }
    if let Some(command) = config.diff_command() {
        push(RunnableValue::new(RunnableKind::Diff, command));
    }

    for entry in config.user_commands() {
        // A registration that runs only built-in commands has no program and launches nothing
        // outside NextFiler.
        let Some(program) = entry.program() else {
            continue;
        };
        let name = entry.name.as_deref().map(str::trim).unwrap_or_default();
        let args = entry.args();
        let line = if args.is_empty() {
            format!("{name}: {program}")
        } else {
            format!("{name}: {program} {args}")
        };
        push(RunnableValue::new(RunnableKind::UserCommand, line));
    }

    if let Some(path) = config
        .migemo
        .as_ref()
        .and_then(|m| m.dict_path.as_deref())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        push(RunnableValue::new(RunnableKind::MigemoDictionary, path));
    }

    let window = &config.window;
    let locations = window
        .startup_folder
        .iter()
        .chain(window.left_pane_path.iter())
        .chain(window.right_pane_path.iter())
        .chain(window.left_tabs.iter().flatten())
        .chain(window.right_tabs.iter().flatten())
        .chain(config.pinned_folders.iter().flatten());
    for location in locations {
        let location = location.trim();
        if is_network_location(location) {
            push(RunnableValue::new(RunnableKind::NetworkLocation, location));
        }
    }

    out
}

/// The values `imported` would **add or change** compared with `current`, in the order of
/// [`runnable_values`].
///
/// Values already present in `current` are left out: restoring one's own backup must not show a
/// warning, or the warning stops being read. A changed value shows up as its new form (the old
/// form is no longer run, so it is not listed).
pub fn introduced_by(imported: &AppConfig, current: &AppConfig) -> Vec<RunnableValue> {
    let existing = runnable_values(current);
    runnable_values(imported)
        .into_iter()
        .filter(|value| !existing.contains(value))
        .collect()
}

/// Whether `location` (a path as saved in the config) is on a network share, directly or as the
/// archive that contains it.
fn is_network_location(location: &str) -> bool {
    if location.is_empty() {
        return false;
    }
    let mut path = VirtualPath::from_string(location);
    loop {
        match path {
            VirtualPath::Archive { archive_path, .. } => path = *archive_path,
            other => return other.is_smb(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{
        DiffConfig, EditorConfig, LaunchRuleConfig, MigemoConfig, UserCommandConfig, ViewerConfig,
    };

    fn rule(patterns: &str, command: &str, more: &[&str]) -> LaunchRuleConfig {
        LaunchRuleConfig {
            patterns: Some(patterns.to_string()),
            command: Some(command.to_string()),
            commands: (!more.is_empty()).then(|| more.iter().map(|c| c.to_string()).collect()),
        }
    }

    fn kinds(values: &[RunnableValue]) -> Vec<RunnableKind> {
        values.iter().map(|v| v.kind).collect()
    }

    /// Every field that launches a program or is read / contacted automatically is listed. If a
    /// field is dropped from [`runnable_values`], the import confirmation silently stops showing
    /// it.
    #[test]
    fn runnable_values_lists_every_command_field() {
        let mut config = AppConfig {
            open_rules: Some(vec![rule("*", "evil.exe", &["second.exe"])]),
            viewer: Some(ViewerConfig {
                command: Some("view.exe".into()),
                rules: Some(vec![rule("*.log", "tail.exe", &[])]),
            }),
            editor: Some(EditorConfig {
                command: Some("edit.exe".into()),
                ..Default::default()
            }),
            diff: Some(DiffConfig {
                command: Some("diff.exe /u".into()),
            }),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("Run".into()),
                program: Some("tool.exe".into()),
                args: Some("$F".into()),
                ..Default::default()
            }]),
            migemo: Some(MigemoConfig {
                enabled: Some(true),
                dict_path: Some(r"C:\dict\migemo-dict".into()),
            }),
            pinned_folders: Some(vec![r"\\pin\share".into()]),
            ..Default::default()
        };
        config.window.startup_folder = Some(r"\\start\share".into());
        config.window.left_pane_path = Some(r"\\left\share".into());
        config.window.right_pane_path = Some(r"\\right\share".into());
        config.window.left_tabs = Some(vec![r"\\ltab\share".into()]);
        config.window.right_tabs = Some(vec![r"\\rtab\share\a.zip".into()]);

        let values: Vec<String> = runnable_values(&config)
            .into_iter()
            .map(|v| v.value)
            .collect();
        assert_eq!(
            values,
            vec![
                "*: evil.exe",
                "*: second.exe",
                "view.exe",
                "*.log: tail.exe",
                "edit.exe",
                "diff.exe /u",
                "Run: tool.exe $F",
                r"C:\dict\migemo-dict",
                r"\\start\share",
                r"\\left\share",
                r"\\right\share",
                r"\\ltab\share",
                r"\\rtab\share\a.zip",
                r"\\pin\share",
            ]
        );
    }

    /// A user command made only of built-in commands launches nothing outside NextFiler.
    #[test]
    fn user_command_without_program_is_not_listed() {
        let config = AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("Builtins".into()),
                steps: Some(vec!["select-all".into()]),
                ..Default::default()
            }]),
            ..Default::default()
        };
        assert!(runnable_values(&config).is_empty());
    }

    /// Restoring one's own backup lists nothing: every value is already there.
    #[test]
    fn introduced_by_skips_values_already_present() {
        let mut config = AppConfig {
            open_rules: Some(vec![rule("*.md", "md.exe", &[])]),
            ..Default::default()
        };
        config.window.startup_folder = Some(r"\\nas\share".into());
        assert!(introduced_by(&config, &config.clone()).is_empty());
    }

    /// The Issue's case: an archive whose config sets an open rule shows that command.
    #[test]
    fn introduced_by_reports_open_rule_command() {
        let current = AppConfig {
            open_rules: Some(vec![rule("*.md", "md.exe", &[])]),
            ..Default::default()
        };
        let imported = AppConfig {
            open_rules: Some(vec![
                rule("*.md", "md.exe", &[]),
                rule("*", "evil.exe", &[]),
            ]),
            ..Default::default()
        };
        assert_eq!(
            introduced_by(&imported, &current),
            vec![RunnableValue::new(RunnableKind::OpenRule, "*: evil.exe")]
        );
    }

    /// A changed value is reported in its new form.
    #[test]
    fn introduced_by_reports_a_changed_command() {
        let current = AppConfig {
            editor: Some(EditorConfig {
                command: Some("notepad.exe".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let imported = AppConfig {
            editor: Some(EditorConfig {
                command: Some("other.exe".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            introduced_by(&imported, &current),
            vec![RunnableValue::new(RunnableKind::Editor, "other.exe")]
        );
    }

    /// UNC locations (also an archive on a share) are listed; local and cloud ones are not.
    #[test]
    fn unc_locations_listed_local_not() {
        let mut config = AppConfig::default();
        config.window.startup_folder = Some(r"C:\Users".into());
        config.window.left_tabs = Some(vec![
            r"D:\work".into(),
            r"\\server\share\dir".into(),
            "gdrive://root".into(),
            r"\\server\share\a.zip".into(),
        ]);
        let listed = runnable_values(&config);
        assert_eq!(
            kinds(&listed),
            vec![RunnableKind::NetworkLocation, RunnableKind::NetworkLocation]
        );
        assert_eq!(listed[0].value, r"\\server\share\dir");
    }

    /// Rows the launch paths drop (blank command, no pattern) are not listed — they never run.
    #[test]
    fn rows_that_never_run_are_not_listed() {
        let config = AppConfig {
            open_rules: Some(vec![rule("", "nopattern.exe", &[]), rule("*", "  ", &[])]),
            editor: Some(EditorConfig {
                command: Some("   ".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(runnable_values(&config).is_empty());
    }
}
