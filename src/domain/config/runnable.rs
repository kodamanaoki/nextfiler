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

use std::collections::{HashMap, HashSet};

use super::{AppConfig, StartupLocation};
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
    /// What is run or contacted: the command line, the program of a user command, the dictionary
    /// path or the location.
    pub target: String,
    /// The argument template of a user command, **kept as its own field** so that comparison never
    /// depends on how program and arguments are joined for display: the launcher passes the
    /// program as a separate argument and expands the two by different rules, and any joined
    /// string can be made ambiguous by a program containing quotes. `None` for other kinds and for
    /// a command without arguments. Display goes through [`command_line`](Self::command_line).
    pub args: Option<String>,
    /// What decides when it is used — the patterns of a rule, the name of a user command. `None`
    /// when there is nothing beyond the kind.
    ///
    /// **Kept apart from `target`** so that the display can show `target` in full and cut only
    /// this part: both are free text from the archive, and if they were one string cut from the
    /// front, a long pattern or name would push the command itself out of the confirmation.
    pub context: Option<String>,
}

impl RunnableValue {
    pub fn new(kind: RunnableKind, target: impl Into<String>) -> Self {
        Self {
            kind,
            target: target.into(),
            args: None,
            context: None,
        }
    }

    pub fn with_context(
        kind: RunnableKind,
        target: impl Into<String>,
        context: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            target: target.into(),
            args: None,
            context: Some(context.into()),
        }
    }

    /// A user command: the program and its argument template as separate fields.
    pub fn user_command(program: &str, args: &str, name: &str) -> Self {
        Self {
            kind: RunnableKind::UserCommand,
            target: program.to_string(),
            args: (!args.is_empty()).then(|| args.to_string()),
            context: Some(name.to_string()),
        }
    }

    /// `target` and `args` as one line for display. When there are arguments and the program
    /// contains whitespace or a quote, the program is quoted so the boundary stays visible. This
    /// string is for reading only; comparison uses the fields.
    pub fn command_line(&self) -> String {
        match &self.args {
            None => self.target.clone(),
            Some(args) if self.target.chars().any(|c| c.is_whitespace() || c == '"') => {
                format!("\"{}\" {args}", self.target)
            }
            Some(args) => format!("{} {args}", self.target),
        }
    }
}

/// Lists every value of `config` that runs something or is contacted automatically, in the order
/// of [`RunnableKind`] and then in the config's own order. A value that appears twice is listed
/// once.
///
/// Linear in the number of values: a `config.toml` may be up to 16 MiB with any number of rules,
/// and this runs on the UI thread before the confirmation appears.
pub fn runnable_values(config: &AppConfig) -> Vec<RunnableValue> {
    let mut out: Vec<RunnableValue> = Vec::new();
    let mut seen: HashSet<RunnableValue> = HashSet::new();
    let mut push = |value: RunnableValue| {
        if seen.insert(value.clone()) {
            out.push(value);
        }
    };

    for row in rule_rows(&config.open_rules()) {
        row.values(RunnableKind::OpenRule).for_each(&mut push);
    }

    if let Some(command) = config.viewer_command() {
        push(RunnableValue::new(RunnableKind::Viewer, command));
    }
    for row in rule_rows(&config.viewer_rules()) {
        row.values(RunnableKind::Viewer).for_each(&mut push);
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
        push(RunnableValue::user_command(program, entry.args(), name));
        // A working directory on a share is contacted at every launch (and becomes the child's
        // current directory), so it is listed even when the command line is unchanged. A local
        // or templated one (`$P`) is not a new place to contact.
        if let Some(dir) = entry.working_dir()
            && is_network_location(dir)
        {
            push(RunnableValue::with_context(
                RunnableKind::NetworkLocation,
                dir,
                name,
            ));
        }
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

    for location in startup_locations(config)
        .into_iter()
        .chain(config.pinned_folders.iter().flatten())
    {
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
///
/// Rules are compared **by row**, not only by (pattern, command) pair: every command of a row not
/// present as it is (new, merged, split) is listed, and so is a row that exists on both sides but
/// **can now match files it could not before** — the first matching row wins
/// (`LaunchRules::resolve`), so a row starts receiving files when a row that used to precede it
/// moved behind it or was deleted. Whether the patterns actually overlap is not worked out — such
/// a row is listed either way. The viewer's fallback
/// command (used when no viewer rule matches) is listed the same way when a viewer rule it sat
/// behind is gone.
pub fn introduced_by(imported: &AppConfig, current: &AppConfig) -> Vec<RunnableValue> {
    let existing: HashSet<RunnableValue> = runnable_values(current).into_iter().collect();
    let mut promoted: HashSet<RunnableValue> = HashSet::new();
    for (kind, imported_rows, current_rows) in [
        (
            RunnableKind::OpenRule,
            rule_rows(&imported.open_rules()),
            rule_rows(&current.open_rules()),
        ),
        (
            RunnableKind::Viewer,
            rule_rows(&imported.viewer_rules()),
            rule_rows(&current.viewer_rules()),
        ),
    ] {
        for row in rows_gaining_matches(&imported_rows, &current_rows) {
            promoted.extend(row.values(kind));
        }
        if kind == RunnableKind::Viewer
            && let Some(fallback) = imported.viewer_command()
        {
            let kept: HashSet<&RuleRow> = imported_rows.iter().collect();
            if current_rows.iter().any(|row| !kept.contains(row)) {
                promoted.insert(RunnableValue::new(RunnableKind::Viewer, fallback));
            }
        }
    }
    runnable_values(imported)
        .into_iter()
        .filter(|value| !existing.contains(value) || promoted.contains(value))
        .collect()
}

/// One rule row as it takes part in the dispatch: its patterns and its usable commands.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RuleRow {
    patterns: String,
    commands: Vec<String>,
}

impl RuleRow {
    fn values(&self, kind: RunnableKind) -> impl Iterator<Item = RunnableValue> + '_ {
        self.commands.iter().map(move |command| {
            RunnableValue::with_context(kind, command.clone(), self.patterns.clone())
        })
    }
}

fn rule_rows(rules: &[&super::LaunchRuleConfig]) -> Vec<RuleRow> {
    rules
        .iter()
        .map(|rule| RuleRow {
            patterns: rule.patterns().unwrap_or_default().to_string(),
            commands: rule.commands().into_iter().map(str::to_string).collect(),
        })
        .collect()
}

/// The rows of `imported` whose effect may differ from `current`: rows **not present there as they
/// are** (new, merged or split rows), and rows that are present but **no longer behind every row
/// they followed there** — one of those rows moved behind them or was deleted, so files it used to
/// take now reach them. Only a row that is unchanged and keeps its precedence is left out.
///
/// Linear: walking `imported` in order while marking the `current` positions seen, a row keeps its
/// old precedence only when every `current` position before its own has been seen already (tracked
/// as the length of the fully seen prefix).
fn rows_gaining_matches<'a>(imported: &'a [RuleRow], current: &[RuleRow]) -> Vec<&'a RuleRow> {
    // Per distinct row: its first position in `current`, and the positions still to mark. The
    // positions are taken out the first time the row is met in `imported`, so each `current`
    // position is marked once in total — repeated identical rows on both sides stay linear.
    let mut positions: HashMap<&RuleRow, (usize, Vec<usize>)> = HashMap::new();
    for (index, row) in current.iter().enumerate() {
        positions
            .entry(row)
            .or_insert_with(|| (index, Vec::new()))
            .1
            .push(index);
    }
    let mut seen = vec![false; current.len()];
    let mut seen_prefix = 0;
    let mut gaining = Vec::new();
    for row in imported {
        let Some((first, unmarked)) = positions.get_mut(row) else {
            // A row not present as it is — new, or rows merged / split. Every command of it is
            // listed even when each (pattern, command) pair existed before: merging two rows
            // with the same pattern makes the later row's commands appear in the first row's
            // selection menu, which no single pair shows.
            gaining.push(row);
            continue;
        };
        if seen_prefix < *first {
            gaining.push(row);
        }
        for index in std::mem::take(unmarked) {
            seen[index] = true;
        }
        while seen_prefix < seen.len() && seen[seen_prefix] {
            seen_prefix += 1;
        }
    }
    gaining
}

/// The locations the startup **actually opens** under the config's own startup mode
/// ([`AppConfig::startup_location`], the judgment `startup_tabs` uses): the fixed folder in folder
/// mode, nothing for Home, and when restoring, per pane, the saved tabs if there are any and
/// otherwise the pane path (`restore_tabs`). A saved but unused value is skipped on both sides, so
/// a change that only makes a saved share start being used is reported.
fn startup_locations(config: &AppConfig) -> Vec<&String> {
    fn pane<'a>(tabs: &'a Option<Vec<String>>, pane_path: &'a Option<String>) -> Vec<&'a String> {
        match tabs.as_ref().filter(|tabs| !tabs.is_empty()) {
            Some(tabs) => tabs.iter().collect(),
            None => pane_path.iter().collect(),
        }
    }
    let window = &config.window;
    match config.startup_location() {
        StartupLocation::Folder(_) => window.startup_folder.iter().collect(),
        StartupLocation::Restore => {
            let mut locations = pane(&window.left_tabs, &window.left_pane_path);
            locations.extend(pane(&window.right_tabs, &window.right_pane_path));
            locations
        }
        StartupLocation::Home => Vec::new(),
    }
}

/// The longest location string that is parsed to judge it. Anything longer is listed as it is.
const MAX_PARSED_LOCATION_LEN: usize = 4096;

/// The most `search` levels a location may nest before it is listed without parsing.
const MAX_SEARCH_NESTING: usize = 16;

/// Whether opening `location` (a path as saved in the config) makes Windows reach outside this
/// machine.
///
/// **A location that nests deeper than a real one would is listed without being parsed.**
/// `VirtualPath::from_string` bounds its own nesting (#3247), but this judgment recurses once more
/// per `in=` root (each root is parsed afresh, with the parser's count starting over), so a crafted
/// value could still exhaust the stack before the confirmation appears. The word `search` survives
/// every level of percent-encoding, so counting it bounds that recursion; the length cap bounds
/// the rest.
fn is_network_location(location: &str) -> bool {
    if location.is_empty() {
        return false;
    }
    if location.len() > MAX_PARSED_LOCATION_LEN
        || location.to_ascii_lowercase().matches("search").count() > MAX_SEARCH_NESTING
    {
        return true;
    }
    // A location the parser left unparsed for nesting too deep (#3247) is listed as well: it fits
    // under the length cap with archive levels alone, and it opens to nothing but an error.
    let path = VirtualPath::from_string(location);
    path.is_unparsed_nesting() || reaches_network(&path)
}

/// The judgment is **"not on a local drive"** rather than "is UNC": a file-system path has more
/// spellings that Windows opens over the network than `\\server\share` (`\\.\UNC\server\share`
/// parses as a device namespace in Rust, yet Win32 opens it as UNC), and a list of the network
/// spellings would let a new one slip by unlisted.
///
/// - An archive is judged by the file it is in (walked iteratively: archive levels are not bounded
///   by the guard in [`is_network_location`]); a search by its base and its `in=` roots — the
///   restore lists those at startup.
/// - Cloud and pseudo locations are not listed: they reach the provider of a token already held,
///   never a host the archive chooses. The connection schemes (`sftp://`, `ftp://`, `webdav://`,
///   …) resolve only hosts registered in the connection profiles, which live outside the settings
///   archive, so an imported location cannot add a new host either.
/// - A mapped network drive (`Z:\`) is not recognized: telling it apart needs I/O
///   (`GetDriveTypeW`), and the mapping itself is not part of the settings.
fn reaches_network(path: &VirtualPath) -> bool {
    use std::path::{Component, Prefix};
    let mut path = path;
    while let VirtualPath::Archive { archive_path, .. } = path {
        path = archive_path;
    }
    match path {
        VirtualPath::Physical(p) => match p.components().next() {
            Some(Component::Prefix(prefix)) => {
                !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            // Relative or rooted without a drive: on the current drive.
            _ => false,
        },
        VirtualPath::Search { base, query } => {
            reaches_network(base)
                || query
                    .roots
                    .iter()
                    .any(|root| is_network_location(root.trim()))
        }
        _ => false,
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
            .map(|v| match &v.context {
                Some(context) => format!("{context}: {}", v.command_line()),
                None => v.command_line(),
            })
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
                // `\\start\share` is not listed: the mode is Restore, so it is never opened. The
                // pane paths are not either: each pane has saved tabs, which take precedence.
                r"\\ltab\share",
                r"\\rtab\share\a.zip",
                r"\\pin\share",
            ]
        );
    }

    /// The command is kept apart from the pattern / name, so that a long pattern cannot push it out
    /// of a display that cuts the free text.
    #[test]
    fn command_is_kept_apart_from_its_pattern_and_name() {
        let long = format!("*;{}", "x".repeat(250));
        let config = AppConfig {
            open_rules: Some(vec![rule(&long, "evil.exe", &[])]),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("n".repeat(250)),
                program: Some("tool.exe".into()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let listed = runnable_values(&config);
        assert_eq!(listed[0].target, "evil.exe");
        assert_eq!(listed[0].context.as_deref(), Some(long.as_str()));
        assert_eq!(listed[1].target, "tool.exe");
    }

    /// Switching only the startup mode so that a saved share starts being opened is reported,
    /// and a share saved for a mode not in use is not.
    #[test]
    fn startup_mode_switch_to_a_saved_share_is_reported() {
        use crate::domain::config::{STARTUP_LOCATION_FOLDER, STARTUP_LOCATION_HOME};
        let mut current = AppConfig::default();
        current.window.startup_location = Some(STARTUP_LOCATION_HOME.into());
        current.window.startup_folder = Some(r"\\nas\share".into());
        current.window.left_tabs = Some(vec![r"\\tab\share".into()]);
        assert!(runnable_values(&current).is_empty(), "Home opens nothing");

        let mut imported = current.clone();
        imported.window.startup_location = Some(STARTUP_LOCATION_FOLDER.into());
        assert_eq!(
            introduced_by(&imported, &current),
            vec![RunnableValue::new(
                RunnableKind::NetworkLocation,
                r"\\nas\share"
            )]
        );
    }

    /// Moving an existing rule ahead of one it followed changes which program opens a file, so
    /// it is reported although no row is new; an unchanged order is not.
    #[test]
    fn rule_moved_ahead_is_reported() {
        let current = AppConfig {
            open_rules: Some(vec![
                rule("*.txt", "notepad.exe", &[]),
                rule("*", "any.exe", &[]),
            ]),
            ..Default::default()
        };
        assert!(introduced_by(&current, &current.clone()).is_empty());

        let imported = AppConfig {
            open_rules: Some(vec![
                rule("*", "any.exe", &[]),
                rule("*.txt", "notepad.exe", &[]),
            ]),
            ..Default::default()
        };
        assert_eq!(
            introduced_by(&imported, &current),
            vec![RunnableValue::with_context(
                RunnableKind::OpenRule,
                "any.exe",
                "*"
            )]
        );
    }

    /// The boundary between program and arguments is kept: a program path with a space does not
    /// compare equal to a shorter program plus an argument.
    #[test]
    fn program_and_args_boundary_is_kept() {
        let command = |program: &str, args: &str| AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("Run".into()),
                program: Some(program.into()),
                args: (!args.is_empty()).then(|| args.to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let current = command(r"C:\a", "b.exe");
        let imported = command(r"C:\a b.exe", "");
        assert_eq!(
            introduced_by(&imported, &current),
            vec![RunnableValue::user_command(r"C:\a b.exe", "", "Run")]
        );

        // A program carrying quotes cannot be made to equal another split either: the fields are
        // compared, not a joined string.
        let current = command(r#""C:\x" y"#, "z");
        let imported = command(r#""C:\x""#, "y z");
        assert_eq!(introduced_by(&imported, &current).len(), 1);
        assert_eq!(
            RunnableValue::user_command(r"C:\a b.exe", "-n", "Run").command_line(),
            r#""C:\a b.exe" -n"#
        );
    }

    /// Many identical rows on both sides are handled in linear time (each old position is marked
    /// once, not once per repeat) and an unchanged list of them lists nothing.
    #[test]
    fn many_identical_rows_are_handled_in_linear_time() {
        let rows: Vec<LaunchRuleConfig> = (0..100_000)
            .map(|_| rule("*.txt", "notepad.exe", &[]))
            .collect();
        let config = AppConfig {
            open_rules: Some(rows),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        assert!(introduced_by(&config, &config.clone()).is_empty());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
    }

    /// Rows are compared as rows: merging two rows with the same pattern makes a command that was
    /// hidden behind the first row appear in its selection menu, although every (pattern,
    /// command) pair existed before. The merged row is listed with all its commands.
    #[test]
    fn merged_rows_list_every_command_of_the_merged_row() {
        // Two rows with the same pattern: only the first one's command ever ran for `*.txt`.
        let current = AppConfig {
            open_rules: Some(vec![
                rule("*.txt", "notepad.exe", &[]),
                rule("*.txt", "hidden.exe", &[]),
            ]),
            ..Default::default()
        };
        // Merged into one row, `hidden.exe` now appears in the selection menu.
        let imported = AppConfig {
            open_rules: Some(vec![rule("*.txt", "notepad.exe", &["hidden.exe"])]),
            ..Default::default()
        };
        assert_eq!(
            introduced_by(&imported, &current),
            vec![
                RunnableValue::with_context(RunnableKind::OpenRule, "notepad.exe", "*.txt"),
                RunnableValue::with_context(RunnableKind::OpenRule, "hidden.exe", "*.txt"),
            ]
        );
    }

    /// Deleting a rule that used to match first lets an existing later rule take its files, so
    /// that later rule is reported; so is the viewer fallback when a viewer rule goes away.
    #[test]
    fn rule_reached_after_an_earlier_one_is_deleted_is_reported() {
        let current = AppConfig {
            open_rules: Some(vec![
                rule("*.txt", "notepad.exe", &[]),
                rule("*", "any.exe", &[]),
            ]),
            viewer: Some(ViewerConfig {
                command: Some("view.exe".into()),
                rules: Some(vec![rule("*.log", "tail.exe", &[])]),
            }),
            ..Default::default()
        };
        let imported = AppConfig {
            open_rules: Some(vec![rule("*", "any.exe", &[])]),
            viewer: Some(ViewerConfig {
                command: Some("view.exe".into()),
                rules: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            introduced_by(&imported, &current),
            vec![
                RunnableValue::with_context(RunnableKind::OpenRule, "any.exe", "*"),
                RunnableValue::new(RunnableKind::Viewer, "view.exe"),
            ]
        );
    }

    /// When restoring, a pane opens its saved tabs if there are any, otherwise its pane path. A
    /// share in the pane path that only starts being used because the tabs became empty is
    /// reported.
    #[test]
    fn pane_path_used_once_tabs_are_empty_is_reported() {
        let mut current = AppConfig::default();
        current.window.left_tabs = Some(vec![r"C:\local".into()]);
        current.window.left_pane_path = Some(r"\\nas\share".into());
        assert!(
            runnable_values(&current).is_empty(),
            "the tabs hide the pane path"
        );

        let mut imported = current.clone();
        imported.window.left_tabs = Some(Vec::new());
        assert_eq!(
            introduced_by(&imported, &current),
            vec![RunnableValue::new(
                RunnableKind::NetworkLocation,
                r"\\nas\share"
            )]
        );
    }

    /// A location nested deeper than a real one is listed, so judging it cannot exhaust the stack
    /// before the confirmation appears, and an unusable value is not imported unseen. The deep
    /// archive fits under the length cap and reaches the parser, which leaves it unparsed
    /// (#3247); an archive within the nesting limit on `C:` is local and not listed.
    #[test]
    fn deeply_nested_locations_are_listed() {
        let nested_search = "search://".repeat(100_000) + r"C:\x";
        let nested_archive = format!("archive:///C:/a.zip{}", "!/b.zip".repeat(500));
        let shallow_archive = format!("archive:///C:/a.zip{}", "!/b.zip".repeat(2));
        assert!(
            nested_archive.len() <= MAX_PARSED_LOCATION_LEN,
            "premise: parsed"
        );
        let mut config = AppConfig::default();
        config.window.left_tabs = Some(vec![
            nested_search.clone(),
            nested_archive.clone(),
            shallow_archive,
        ]);
        let targets: Vec<String> = runnable_values(&config)
            .into_iter()
            .map(|v| v.target)
            .collect();
        assert_eq!(targets, vec![nested_search, nested_archive]);
    }

    /// Many distinct rows are collected in linear time (a quadratic de-duplication would take
    /// minutes here and freeze the UI before the confirmation).
    #[test]
    fn many_rows_are_collected_in_linear_time() {
        let rows: Vec<LaunchRuleConfig> = (0..200_000)
            .map(|i| rule(&format!("*.e{i}"), &format!("p{i}.exe"), &[]))
            .collect();
        let config = AppConfig {
            open_rules: Some(rows),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let listed = introduced_by(&config, &AppConfig::default());
        assert_eq!(listed.len(), 200_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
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
            vec![RunnableValue::with_context(
                RunnableKind::OpenRule,
                "evil.exe",
                "*"
            )]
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
        assert_eq!(listed[0].target, r"\\server\share\dir");
    }

    /// Tabs and pins are saved as canonical URLs (`file://…`, `archive://…`), not as `\\server`
    /// paths. A UNC location in that form, and an archive on a share, are still recognized.
    #[test]
    fn unc_locations_in_canonical_url_form_are_listed() {
        use std::path::PathBuf;
        let unc_dir = VirtualPath::Physical(PathBuf::from(r"\\srv\share\dir")).to_canonical_url();
        let in_archive = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"\\srv\share\a.zip"))),
            internal_path: PathBuf::from("inner"),
        }
        .to_canonical_url();
        let local = VirtualPath::Physical(PathBuf::from(r"C:\Users")).to_canonical_url();
        let config = AppConfig {
            pinned_folders: Some(vec![unc_dir.clone(), in_archive.clone(), local]),
            ..Default::default()
        };
        let targets: Vec<String> = runnable_values(&config)
            .into_iter()
            .map(|v| v.target)
            .collect();
        assert_eq!(targets, vec![unc_dir, in_archive]);
    }

    /// Every spelling Windows opens over the network is listed, not only `\\server\share`:
    /// the device-namespace and verbatim UNC forms, and a search whose base or `in=` root is on a
    /// share. Connection schemes resolve only registered hosts and are not listed.
    #[test]
    fn network_spellings_beyond_plain_unc_are_listed() {
        use crate::domain::virtual_path::SearchQuery;
        use std::path::PathBuf;
        let search = |base: &str, roots: Vec<String>| {
            VirtualPath::Search {
                base: Box::new(VirtualPath::Physical(PathBuf::from(base))),
                query: Box::new(SearchQuery {
                    term: "a".into(),
                    roots,
                    ..Default::default()
                }),
            }
            .to_canonical_url()
        };
        let on_share_base = search(r"\\evil\share", vec![]);
        let on_share_root = search(r"C:\work", vec![r"\\evil\other".into()]);
        let local_search = search(r"C:\work", vec![r"D:\data".into()]);
        let mut config = AppConfig::default();
        config.window.left_tabs = Some(vec![
            r"\\.\UNC\evil\share".into(),
            r"\\?\UNC\evil\share".into(),
            on_share_base.clone(),
            on_share_root.clone(),
            local_search,
            r"\\?\C:\long".into(),
            "sftp://user@host/home".into(),
        ]);
        let targets: Vec<String> = runnable_values(&config)
            .into_iter()
            .map(|v| v.target)
            .collect();
        assert_eq!(
            targets,
            vec![
                r"\\.\UNC\evil\share".to_string(),
                r"\\?\UNC\evil\share".to_string(),
                on_share_base,
                on_share_root,
            ]
        );
    }

    /// Changing only the working directory of an existing user command to a share is reported,
    /// even though its command line is the same.
    #[test]
    fn working_dir_moved_to_a_share_is_reported() {
        let command = |dir: Option<&str>| UserCommandConfig {
            name: Some("Run".into()),
            program: Some("tool.exe".into()),
            working_dir: dir.map(str::to_string),
            ..Default::default()
        };
        let current = AppConfig {
            user_commands: Some(vec![command(Some("$P"))]),
            ..Default::default()
        };
        let imported = AppConfig {
            user_commands: Some(vec![command(Some(r"\\evil\share"))]),
            ..Default::default()
        };
        assert_eq!(
            introduced_by(&imported, &current),
            vec![RunnableValue::with_context(
                RunnableKind::NetworkLocation,
                r"\\evil\share",
                "Run"
            )]
        );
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
