//! The **layout** of the commands lined up on the command bar (#677): the primary buttons placed
//! directly on the bar, and the order of the low-frequency commands tucked into the "…" overflow.
//!
//! The metadata of a command (display name, glyph, shortcut notation) and its enabling condition
//! are held as the single source by [`command_registry`](crate::presentation::command_registry)
//! (#876). This module declares only the order of ids, and looks the substance up in the registry.
//!
//! The order is decided by overlaying the `[command_bar]` of `config.toml` (#2604) on the default
//! ([`default_layout`], the current configuration of #677/#1038). Name resolution (built-in
//! command names, aliases, the alias of user-defined commands) is done by [`resolve_layout`] when
//! the effective table ([`binding`](crate::presentation::keyboard::binding)) is built, and the bar
//! obtains a [`CommandBarLayout`] from `binding::command_bar()`.
//!
//! Each command holds its [`menu`](crate::presentation::components::menu) `IDM_*` as it is, and a
//! click only sends `WM_COMMAND(IDM_*)` to the parent, joining the existing
//! [`CommandHandler`](crate::presentation::command_handler::CommandHandler). It is the same route
//! as the menu and the command palette (#42), so there is no dispatch dedicated to the command
//! bar.

use crate::domain::config::CommandBarConfig;
use crate::presentation::command_registry;
use crate::presentation::components::menu;
use crate::presentation::glyph_icon::glyph;

pub use crate::presentation::command_registry::CommandContext;

pub mod draft;

/// The buttons placed directly on the bar in the default configuration. Following Explorer's
/// command bar, the navigation group (Back / Forward / Up, #1038) comes first, followed by the
/// frequent operations on the selection.
///
/// **This is only material for the default configuration ([`default_layout`]).** What the bar
/// actually lays out is the effective configuration with `[command_bar]` (#2604) overlaid, so
/// this is not exposed outside the module.
const PRIMARY: &[usize] = &[
    menu::IDM_NAV_BACK,
    menu::IDM_NAV_FORWARD,
    menu::IDM_NAV_UP,
    menu::IDM_EDIT_COPY,
    menu::IDM_EDIT_MOVE,
    menu::IDM_EDIT_RENAME,
    menu::IDM_EDIT_DELETE,
];

/// The positions (indices) in [`PRIMARY`] that **get a separator right before them**. They
/// visually divide groups of different nature (#1038). The start (0) has no group on its left, so
/// specifying it is ignored.
///
/// Only separators "inside the primary button group" can be written here; the single one between
/// the primary button group and the "…" is always drawn by the layout
/// ([`Toolbar::recompute_layout`](super::Toolbar::recompute_layout)).
const PRIMARY_GROUP_BREAKS: &[usize] = &[3];

/// The low-frequency commands tucked into the "…" overflow menu in the default configuration.
const OVERFLOW: &[usize] = &[
    menu::IDM_DIR_NEW,
    menu::IDM_VIEW_GRID,
    menu::IDM_VIEW_SHOW_HIDDEN,
    menu::IDM_EDIT_SELECT_ALL,
    menu::IDM_FILE_PROPERTIES,
];

/// Whether the command `id` can run in the context `ctx`. The judgment is delegated to
/// [`command_registry::enabled`](crate::presentation::command_registry::enabled).
pub fn is_enabled(id: usize, ctx: &CommandContext) -> bool {
    command_registry::enabled(id, ctx)
}

/// The plain display name of the command `id` (for tooltips and speech; no shortcut is appended).
///
/// For a built-in command it is the registry's `name_key`. The named-command band of user-defined
/// commands (#1344) is not in the registry, so, like the mouse gesture display
/// (`gesture::command_label`), the alias is shown as it is — looking up the display name needs
/// re-reading the settings (file I/O), and we do not want to run that on every re-attachment of
/// a tooltip.
pub fn label(id: usize) -> String {
    if let Some(c) = command_registry::by_id(id) {
        return crate::infrastructure::i18n::tr(c.name_key);
    }
    crate::presentation::keyboard::binding::user_command_alias(id).unwrap_or_default()
}

/// The display name of the command `id` (with the shortcut appended, tab-separated, for menus).
///
/// A built-in command is delegated to [`command_registry::display_name`]. For the named-command
/// band, [`label`] gets the shortcut notation derived from the same effective table appended (if
/// the same alias is assigned in `[keybindings]`, the bar's id and the binding's id point at the
/// same slot).
pub fn display_name(id: usize) -> String {
    if command_registry::by_id(id).is_some() {
        return command_registry::display_name(id);
    }
    let name = label(id);
    match command_registry::shortcut_label(id) {
        Some(keys) => format!("{name}\t{keys}"),
        None => name,
    }
}

/// One row of the "…" overflow menu (#2604).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowItem {
    /// A command. `enabled` is whether it can run in the current context.
    Command { id: usize, enabled: bool },
    /// A separator.
    Separator,
}

/// Splits the primary button list into "the list of button ids" and "the positions of buttons that
/// get a separator right before them".
///
/// The bar's layout (`recompute_layout`) packs the width button by button, so a separator is held
/// not as an element but as "before the i-th button". A leading separator (no group on its left)
/// and consecutive separators only overlap in position and yield just one line.
pub fn split_primary(entries: &[CommandBarEntry]) -> (Vec<usize>, Vec<usize>) {
    let mut ids = Vec::new();
    let mut breaks = Vec::new();
    let mut pending = false;
    for e in entries {
        match *e {
            CommandBarEntry::Separator => pending = true,
            CommandBarEntry::Command(id) => {
                if pending && !ids.is_empty() && breaks.last() != Some(&ids.len()) {
                    breaks.push(ids.len());
                }
                pending = false;
                ids.push(id);
            }
        }
    }
    (ids, breaks)
}

/// One element of the command bar's order (#2604).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandBarEntry {
    /// A command (`IDM_*`, or the named-command band id of a user-defined command).
    Command(usize),
    /// A separator.
    Separator,
}

/// The effective configuration of the command bar (#2604).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBarLayout {
    /// The order placed directly on the bar.
    pub primary: Vec<CommandBarEntry>,
    /// The order tucked into the "…" overflow.
    pub overflow: Vec<CommandBarEntry>,
}

impl Default for CommandBarLayout {
    /// The default configuration, not empty (so that the command bar does not become empty with
    /// `Effective::default()`).
    fn default() -> Self {
        default_layout()
    }
}

/// The word that stands for a separator in `[command_bar]` (compared with the same normalization
/// as command names).
pub const SEPARATOR_TOKEN: &str = "separator";

/// The default configuration (identical to [`PRIMARY`] / [`PRIMARY_GROUP_BREAKS`] / [`OVERFLOW`]).
pub fn default_layout() -> CommandBarLayout {
    let mut primary = Vec::new();
    for (i, &id) in PRIMARY.iter().enumerate() {
        if PRIMARY_GROUP_BREAKS.contains(&i) {
            primary.push(CommandBarEntry::Separator);
        }
        primary.push(CommandBarEntry::Command(id));
    }
    CommandBarLayout {
        primary,
        overflow: OVERFLOW
            .iter()
            .map(|&id| CommandBarEntry::Command(id))
            .collect(),
    }
}

/// A pure function that builds the effective configuration by overlaying `[command_bar]` on the
/// default (#2604).
///
/// `resolve` is name → command id (built-in command names, aliases, the alias of user-defined
/// commands). If a list is absent, the corresponding default list is used; `Some(vec![])` stays
/// empty. Unknown names, commands not wired to `WM_COMMAND` (`in_palette == false`) and duplicates
/// (first wins in the order primary → overflow, across both lists) are dropped with a warning.
/// Separators are handled after acceptance is decided: consecutive ones are merged into one and
/// those at the start and end are removed.
pub fn resolve_layout(
    config: Option<&CommandBarConfig>,
    mut resolve: impl FnMut(&str) -> Option<usize>,
) -> CommandBarLayout {
    let default = default_layout();
    let separator = command_registry::normalize_word(SEPARATOR_TOKEN);
    let mut seen: Vec<usize> = Vec::new();
    let mut resolve_list = |list: Option<&Vec<String>>,
                            fallback: Vec<CommandBarEntry>,
                            which: &str|
     -> Vec<CommandBarEntry> {
        let mut out = Vec::new();
        let Some(list) = list else {
            // A list that fell back to the default also goes through deduplication. Returning early
            // would keep that list's ids out of `seen` (so the other list could place the default
            // `copy` on top of it), and the default list would also not be checked for duplicates
            // against the other list (writing `new-folder` in `primary` would leave it in the
            // default of the "…" too).
            for e in fallback {
                match e {
                    CommandBarEntry::Command(id) if seen.contains(&id) => {
                        log::info!(
                            "command_bar.{which}: id={id} of the default list is already placed in the other list, so it is removed."
                        );
                    }
                    CommandBarEntry::Command(id) => {
                        seen.push(id);
                        out.push(e);
                    }
                    CommandBarEntry::Separator => out.push(e),
                }
            }
            return normalize_separators(out);
        };
        for s in list {
            if command_registry::normalize_word(s) == separator {
                out.push(CommandBarEntry::Separator);
                continue;
            }
            let Some(id) = resolve(s) else {
                log::warn!("command_bar.{which}: unknown command name '{s}'. Ignoring it.");
                continue;
            };
            if let Some(c) = command_registry::by_id(id)
                && !c.in_palette
            {
                log::warn!(
                    "command_bar.{which}: '{s}' is a command that cannot be run from the command bar. Ignoring it."
                );
                continue;
            }
            if seen.contains(&id) {
                log::warn!(
                    "command_bar.{which}: '{s}' is already placed. Ignoring the later specification."
                );
                continue;
            }
            seen.push(id);
            out.push(CommandBarEntry::Command(id));
        }
        normalize_separators(out)
    };
    let primary = resolve_list(
        config.and_then(|c| c.primary.as_ref()),
        default.primary,
        "primary",
    );
    let overflow = resolve_list(
        config.and_then(|c| c.overflow.as_ref()),
        default.overflow,
        "overflow",
    );
    CommandBarLayout { primary, overflow }
}

/// Merges consecutive separators into one, and removes separators at the start and end.
fn normalize_separators(entries: Vec<CommandBarEntry>) -> Vec<CommandBarEntry> {
    let mut out: Vec<CommandBarEntry> = Vec::with_capacity(entries.len());
    for e in entries {
        if e == CommandBarEntry::Separator
            && matches!(out.last(), None | Some(CommandBarEntry::Separator))
        {
            continue;
        }
        out.push(e);
    }
    if out.last() == Some(&CommandBarEntry::Separator) {
        out.pop();
    }
    out
}

/// The glyph drawn on a bar button. The registry's glyph if it has one; for a user-defined command
/// (the named-command band) the terminal; if neither, a stand-in glyph (a lightning bolt).
pub fn glyph_for(id: usize) -> u16 {
    if let Some(g) = command_registry::by_id(id).and_then(|c| c.glyph) {
        return g;
    }
    if menu::user_alias_cmd_slot(id).is_some() {
        glyph::TERMINAL
    } else {
        glyph::LIGHTNING_BOLT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The primary buttons of the default configuration must have a glyph in the registry.
    ///
    /// Even if one is missing, [`glyph_for`] silently falls back to the stand-in glyph (a
    /// lightning bolt), so it goes unnoticed unless run (every button with a missing glyph would
    /// look like the same lightning bolt). Fail it at declaration time.
    #[test]
    fn every_default_primary_command_has_a_glyph() {
        for e in default_layout().primary {
            let CommandBarEntry::Command(id) = e else {
                continue;
            };
            let c = command_registry::by_id(id)
                .unwrap_or_else(|| panic!("primary button id={id} is not in the registry"));
            assert!(
                c.glyph.is_some(),
                "primary button {} has a glyph",
                c.name_key
            );
        }
    }

    /// A command on the "…" must be in the registry and have a display name that can go in the
    /// menu.
    #[test]
    fn every_overflow_command_has_a_display_name() {
        for &id in OVERFLOW {
            assert!(
                command_registry::by_id(id).is_some(),
                "overflow id={id} is not in the registry"
            );
            assert!(
                !display_name(id).is_empty(),
                "the display name of overflow id={id} is empty"
            );
        }
    }

    /// The same command must not appear on both the bar and the "…". This prevents a leftover like
    /// when `IDM_NAV_UP` was moved from `OVERFLOW` to `PRIMARY` in #1038.
    #[test]
    fn primary_and_overflow_do_not_overlap() {
        for &id in PRIMARY {
            assert!(
                !OVERFLOW.contains(&id),
                "id={id} is listed in both PRIMARY and OVERFLOW"
            );
        }
    }

    /// The same command must not be listed twice within the same list.
    #[test]
    fn each_list_has_no_duplicates() {
        for list in [PRIMARY, OVERFLOW] {
            let mut seen = std::collections::HashSet::new();
            for &id in list {
                assert!(seen.insert(id), "id={id} is listed twice in the same list");
            }
        }
    }

    /// A separator position must be within the primary buttons and meaningful as a group boundary
    /// (not outside the start or end).
    #[test]
    fn group_breaks_point_inside_the_primary_list() {
        for &i in PRIMARY_GROUP_BREAKS {
            assert!(
                i > 0 && i < PRIMARY.len(),
                "separator position {i} is within 1..{}",
                PRIMARY.len()
            );
        }
    }

    /// The navigation group (Back / Forward / Up) must lead the bar, with a separator right after
    /// it (#1038).
    #[test]
    fn navigation_group_leads_the_bar() {
        assert_eq!(
            &PRIMARY[..3],
            &[menu::IDM_NAV_BACK, menu::IDM_NAV_FORWARD, menu::IDM_NAV_UP]
        );
        assert!(
            PRIMARY_GROUP_BREAKS.contains(&3),
            "put a separator between the navigation group and the file-operation group"
        );
    }

    fn by_name_id(n: &str) -> Option<usize> {
        command_registry::by_name(n).map(|c| c.id)
    }

    fn cmd(name: &str) -> CommandBarEntry {
        CommandBarEntry::Command(by_name_id(name).unwrap_or_else(|| panic!("{name}")))
    }

    fn cfg(primary: Option<&[&str]>, overflow: Option<&[&str]>) -> CommandBarConfig {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        CommandBarConfig {
            primary: primary.map(v),
            overflow: overflow.map(v),
        }
    }

    /// The default configuration must be identical to the old constants (PRIMARY /
    /// PRIMARY_GROUP_BREAKS / OVERFLOW).
    #[test]
    fn default_layout_matches_the_previous_constants() {
        use CommandBarEntry::{Command, Separator};
        let l = default_layout();
        assert_eq!(
            l.primary,
            vec![
                Command(menu::IDM_NAV_BACK),
                Command(menu::IDM_NAV_FORWARD),
                Command(menu::IDM_NAV_UP),
                Separator,
                Command(menu::IDM_EDIT_COPY),
                Command(menu::IDM_EDIT_MOVE),
                Command(menu::IDM_EDIT_RENAME),
                Command(menu::IDM_EDIT_DELETE),
            ]
        );
        assert_eq!(l.overflow.len(), 5);
        assert_eq!(
            l.overflow,
            OVERFLOW.iter().map(|&i| Command(i)).collect::<Vec<_>>()
        );
        assert_eq!(CommandBarLayout::default(), l);
    }

    /// Every command of the default configuration must be wired to WM_COMMAND (in_palette).
    #[test]
    fn default_commands_are_wired_to_wm_command() {
        let l = default_layout();
        for e in l.primary.iter().chain(&l.overflow) {
            if let CommandBarEntry::Command(id) = e {
                let c = command_registry::by_id(*id).expect("registry");
                assert!(c.in_palette, "{} is in_palette", c.name_key);
            }
        }
    }

    /// Each list must fall back to the default independently.
    #[test]
    fn missing_lists_fall_back_to_default_per_list() {
        let d = default_layout();
        assert_eq!(resolve_layout(None, by_name_id), d);
        let c = cfg(Some(&["copy"]), None);
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy")]);
        assert_eq!(l.overflow, d.overflow);
    }

    /// `Some(vec![])` does not fall back to the default and stays empty.
    #[test]
    fn empty_list_stays_empty() {
        let c = cfg(Some(&[]), None);
        let l = resolve_layout(Some(&c), by_name_id);
        assert!(l.primary.is_empty());
        assert_eq!(l.overflow, default_layout().overflow);
    }

    /// Unknown names and unwired (in_palette=false) commands must be dropped.
    #[test]
    fn unknown_and_unwired_names_are_skipped() {
        let unwired = command_registry::COMMANDS
            .iter()
            .find(|c| !c.in_palette)
            .expect("there is one command with in_palette=false");
        let unwired_id = unwired.id;
        let c = cfg(Some(&["copy", "no-such", "unwired", "move"]), Some(&[]));
        let l = resolve_layout(Some(&c), |n| {
            if n == "unwired" {
                Some(unwired_id)
            } else {
                by_name_id(n)
            }
        });
        assert_eq!(l.primary, vec![cmd("copy"), cmd("move")]);
    }

    /// For duplicates, the first wins (within a list and across lists).
    #[test]
    fn duplicates_keep_the_first_across_both_lists() {
        let c = cfg(Some(&["copy", "move", "copy"]), Some(&["copy", "rename"]));
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy"), cmd("move")]);
        assert_eq!(l.overflow, vec![cmd("rename")]);
    }

    /// When only one list is written, duplicates must also be removed against the list that fell
    /// back to the default (primary wins). If the defaulted list slipped through, the same command
    /// would appear on both the bar and the "…".
    #[test]
    fn duplicates_are_removed_against_a_defaulted_list() {
        // Write only primary: new-folder is removed from the default overflow.
        let c = cfg(Some(&["go-back", "new-folder"]), None);
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("go-back"), cmd("new-folder")]);
        assert!(!l.overflow.contains(&cmd("new-folder")));
        assert_eq!(l.overflow.len(), default_layout().overflow.len() - 1);

        // Write only overflow: copy in the default primary stays on the bar, and the "…" side
        // drops it.
        let c = cfg(None, Some(&["copy", "toggle-tree"]));
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, default_layout().primary);
        assert_eq!(l.overflow, vec![cmd("toggle-tree")]);
    }

    /// Collapsing consecutive, leading and trailing separators. Separators that became adjacent
    /// because of a dropped command are collapsed too.
    #[test]
    fn separators_are_collapsed_and_trimmed() {
        use CommandBarEntry::Separator;
        let c = cfg(
            Some(&[
                "separator",
                "copy",
                "separator",
                "separator",
                "move",
                "separator",
            ]),
            Some(&[]),
        );
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy"), Separator, cmd("move")]);

        let c = cfg(
            Some(&["copy", "separator", "no-such", "separator", "move"]),
            Some(&[]),
        );
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(l.primary, vec![cmd("copy"), Separator, cmd("move")]);
    }

    /// The separator word ignores case and hyphens (the same normalization as command names).
    #[test]
    fn separator_token_is_case_and_hyphen_insensitive() {
        use CommandBarEntry::Separator;
        let c = cfg(
            Some(&["copy", "Separator", "move", "SEPARATOR", "rename"]),
            Some(&[]),
        );
        let l = resolve_layout(Some(&c), by_name_id);
        assert_eq!(
            l.primary,
            vec![
                cmd("copy"),
                Separator,
                cmd("move"),
                Separator,
                cmd("rename")
            ]
        );
    }

    /// The separator word is looked at before command resolution, so a command word of the same
    /// name would steal the separator. It must not be so.
    #[test]
    fn separator_token_is_not_a_command_word() {
        let sep = command_registry::normalize_word(SEPARATOR_TOKEN);
        for c in command_registry::COMMANDS {
            assert_ne!(command_registry::normalize_word(c.name), sep, "{}", c.name);
            for a in c.aliases {
                assert_ne!(command_registry::normalize_word(a), sep, "{a}");
            }
        }
        assert!(command_registry::by_name(SEPARATOR_TOKEN).is_none());
    }

    /// One with a glyph gets that glyph, a built-in without one gets a lightning bolt, and the
    /// user-defined named-command band gets the terminal.
    #[test]
    fn glyph_for_falls_back() {
        let with = command_registry::COMMANDS
            .iter()
            .find(|c| c.glyph.is_some())
            .expect("has a glyph");
        assert_eq!(Some(glyph_for(with.id)), with.glyph);
        let without = command_registry::COMMANDS
            .iter()
            .find(|c| c.glyph.is_none())
            .expect("there is one built-in command without a glyph");
        assert_eq!(glyph_for(without.id), glyph::LIGHTNING_BOLT);
        assert_eq!(glyph_for(menu::USER_ALIAS_CMD_FIRST), glyph::TERMINAL);
    }

    /// Splitting the default configuration must yield exactly the old constants (`PRIMARY` /
    /// `PRIMARY_GROUP_BREAKS`). The bar's separator positions are taken from here, so if it drifts
    /// the group boundary of #1038 moves.
    #[test]
    fn splitting_the_default_primary_yields_the_previous_breaks() {
        let (ids, breaks) = split_primary(&default_layout().primary);
        assert_eq!(ids, PRIMARY);
        assert_eq!(breaks, PRIMARY_GROUP_BREAKS);
    }

    /// A separator becomes "before the next button". Leading, consecutive and trailing ones make
    /// no position (even if an order that did not go through `resolve_layout` arrives, no dangling
    /// or overlapping rule is made on the bar).
    #[test]
    fn split_primary_ignores_leading_repeated_and_trailing_separators() {
        use CommandBarEntry::{Command, Separator};
        let (ids, breaks) = split_primary(&[
            Separator,
            Command(1),
            Separator,
            Separator,
            Command(2),
            Command(3),
            Separator,
        ]);
        assert_eq!(ids, vec![1, 2, 3]);
        assert_eq!(breaks, vec![1]);
        assert_eq!(split_primary(&[]), (vec![], vec![]));
    }

    /// The display name of a built-in command is exactly the registry's `name_key`.
    #[test]
    fn label_uses_the_registry_for_builtin_commands() {
        crate::tests::i18n::init_i18n();
        let c = command_registry::by_id(menu::IDM_EDIT_COPY).expect("copy");
        assert_eq!(
            label(menu::IDM_EDIT_COPY),
            crate::infrastructure::i18n::tr(c.name_key)
        );
    }
}
