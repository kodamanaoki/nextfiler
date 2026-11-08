//! The editing model of the settings dialog's "Customize › Command bar" (#2605). It does not
//! touch Win32.
//!
//! Edits the bar's order (`primary`) and the "…" order (`overflow`) as a single order with a
//! boundary in between. A move across the boundary (the end of the bar "down" → the start of the
//! "…") is handled here too.
//!
//! Loading goes through the same [`resolve_layout`] as production (so the handling of unknown
//! names, unwired commands and duplicates does not diverge from the bar). The named-command band
//! id of a user-defined command is decided by the construction order of the effective table and
//! cannot be looked up inside the dialog, so a provisional slot that is valid only in here is
//! assigned and then mapped back to the alias.
//!
//! The write-back ([`CommandBarDraft::to_config`]) is assumed to be called **only when there was a
//! change**, and writes both lists with canonical names (command name, alias, `"separator"`). If
//! the order is the same as the default, the whole section is removed (`None`). A hand-written
//! unknown name does not survive once a change is made — the same treatment as editing key
//! bindings.

use crate::domain::config::{AppConfig, CommandBarConfig};
use crate::presentation::command_registry::{self, Category, normalize_word, user_entries};
use crate::presentation::components::menu;
use crate::presentation::glyph_icon::glyph;
use crate::presentation::keyboard::binding::command_for_name;

use super::{CommandBarEntry, CommandBarLayout, SEPARATOR_TOKEN, default_layout, resolve_layout};

/// One element of the order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftItem {
    /// A built-in command (`IDM_*`).
    Builtin(usize),
    /// A user-defined command (the alias as written in the settings).
    User(String),
    /// A separator.
    Separator,
}

impl DraftItem {
    /// The name written to `[command_bar]`.
    pub fn config_name(&self) -> String {
        match self {
            Self::Builtin(id) => command_registry::by_id(*id)
                .map(|c| c.name.to_string())
                .unwrap_or_default(),
            Self::User(alias) => alias.clone(),
            Self::Separator => SEPARATOR_TOKEN.to_string(),
        }
    }

    /// The display name shown in the list. Empty for a separator (the caller applies the notation
    /// for a rule).
    pub fn label(&self) -> String {
        match self {
            Self::Builtin(id) => super::label(*id),
            Self::User(alias) => alias.clone(),
            Self::Separator => String::new(),
        }
    }

    /// The same glyph as the bar draws. `None` for a separator. The named-command band id of a
    /// user-defined command cannot be looked up inside the dialog, so it directly returns the
    /// terminal that [`glyph_for`](super::glyph_for) assigns to the named-command band.
    pub fn glyph(&self) -> Option<u16> {
        match self {
            Self::Builtin(id) => Some(super::glyph_for(*id)),
            Self::User(_) => Some(glyph::TERMINAL),
            Self::Separator => None,
        }
    }
}

/// Which list of the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    /// The order placed directly on the bar.
    Primary,
    /// The order tucked into the "…".
    Overflow,
}

/// One row of the list (the bar's order → the boundary → the "…" order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Item {
        column: Column,
        index: usize,
        item: DraftItem,
    },
    /// The boundary between the bar and the "…". It can be selected, but is not a target of move
    /// or delete.
    Boundary,
}

/// One candidate for adding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub item: DraftItem,
    pub label: String,
}

/// The state while editing the command bar configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBarDraft {
    primary: Vec<DraftItem>,
    overflow: Vec<DraftItem>,
    /// The order at the time it was opened. Used to judge "unchanged".
    initial: (Vec<DraftItem>, Vec<DraftItem>),
    /// The aliases of user-defined commands to show as candidates (in the order registered in the
    /// settings).
    user_aliases: Vec<String>,
}

/// Turns the effective configuration (a sequence of ids) back into an order for editing.
/// `aliases` is the assignment table of provisional slots.
fn items_of(entries: &[CommandBarEntry], aliases: &[String]) -> Vec<DraftItem> {
    entries
        .iter()
        .filter_map(|e| match *e {
            CommandBarEntry::Separator => Some(DraftItem::Separator),
            CommandBarEntry::Command(id) => match menu::user_alias_cmd_slot(id) {
                Some(slot) => aliases.get(slot).cloned().map(DraftItem::User),
                None => Some(DraftItem::Builtin(id)),
            },
        })
        .collect()
}

fn default_items() -> (Vec<DraftItem>, Vec<DraftItem>) {
    let CommandBarLayout { primary, overflow } = default_layout();
    (items_of(&primary, &[]), items_of(&overflow, &[]))
}

/// Whether `items[index]` survives [`normalized`] (asks the same rule about a single element).
fn survives(items: &[DraftItem], index: usize) -> bool {
    if items[index] != DraftItem::Separator {
        return true;
    }
    // Only a separator that has a command before it (not the 2nd or later of a run, nor at the
    // start) and also a command after it (not at the end) survives. Of a run, the first one stays.
    let previous_is_command = index > 0 && items[index - 1] != DraftItem::Separator;
    let has_command_after = items[index + 1..]
        .iter()
        .any(|i| *i != DraftItem::Separator);
    previous_is_command && has_command_after
}

/// Merges runs of separators into one and removes those at the start and end (the same rule as the
/// loading side's `normalize_separators`).
fn normalized(items: &[DraftItem]) -> Vec<DraftItem> {
    let mut out: Vec<DraftItem> = Vec::with_capacity(items.len());
    for item in items {
        if *item == DraftItem::Separator && matches!(out.last(), None | Some(DraftItem::Separator))
        {
            continue;
        }
        out.push(item.clone());
    }
    if out.last() == Some(&DraftItem::Separator) {
        out.pop();
    }
    out
}

impl CommandBarDraft {
    /// Builds it from the settings' `[command_bar]`.
    pub fn from_config(config: &AppConfig) -> Self {
        let mut aliases: Vec<String> = Vec::new();
        let layout = resolve_layout(config.command_bar.as_ref(), |name| {
            if let Some(c) = command_for_name(name) {
                return Some(c.id);
            }
            let entry = user_entries::find_by_alias(config, name)?;
            let slot = match aliases.iter().position(|a| *a == entry.alias) {
                Some(slot) => slot,
                None => {
                    if aliases.len() >= menu::USER_ALIAS_CMD_CAPACITY {
                        return None;
                    }
                    aliases.push(entry.alias);
                    aliases.len() - 1
                }
            };
            Some(menu::USER_ALIAS_CMD_FIRST + slot)
        });
        let primary = items_of(&layout.primary, &aliases);
        let overflow = items_of(&layout.overflow, &aliases);
        Self {
            initial: (primary.clone(), overflow.clone()),
            primary,
            overflow,
            user_aliases: user_entries::user_entries(config)
                .into_iter()
                .map(|e| e.alias)
                .collect(),
        }
    }

    pub fn primary(&self) -> &[DraftItem] {
        &self.primary
    }

    pub fn overflow(&self) -> &[DraftItem] {
        &self.overflow
    }

    fn column(&self, column: Column) -> &Vec<DraftItem> {
        match column {
            Column::Primary => &self.primary,
            Column::Overflow => &self.overflow,
        }
    }

    fn column_mut(&mut self, column: Column) -> &mut Vec<DraftItem> {
        match column {
            Column::Primary => &mut self.primary,
            Column::Overflow => &mut self.overflow,
        }
    }

    /// The rows of the list (the bar's order → the boundary → the "…" order).
    pub fn rows(&self) -> Vec<Row> {
        let item_rows = |column: Column, items: &[DraftItem]| {
            items
                .iter()
                .enumerate()
                .map(move |(index, item)| Row::Item {
                    column,
                    index,
                    item: item.clone(),
                })
                .collect::<Vec<_>>()
        };
        let mut rows = item_rows(Column::Primary, &self.primary);
        rows.push(Row::Boundary);
        rows.extend(item_rows(Column::Overflow, &self.overflow));
        rows
    }

    fn is_placed(&self, item: &DraftItem) -> bool {
        self.primary.contains(item) || self.overflow.contains(item)
    }

    /// The commands that can be added. Built-in commands wired to `WM_COMMAND` (in category order,
    /// then declaration order) and user-defined commands that have an alias. Ones already placed
    /// are not shown (placing the same command twice would only get the later one dropped on
    /// loading, so it is not offered in the first place).
    ///
    /// `filter` is a case-insensitive partial match, and an entry is kept if it matches either the
    /// display name or the command name (ignoring `-` / `_`).
    pub fn candidates(&self, filter: &str) -> Vec<Candidate> {
        let needle = filter.trim().to_lowercase();
        let word = normalize_word(filter.trim());
        let builtin = Category::ALL.iter().flat_map(|category| {
            command_registry::COMMANDS
                .iter()
                .filter(move |c| c.category == *category && c.in_palette)
                .map(|c| DraftItem::Builtin(c.id))
        });
        let user = self.user_aliases.iter().cloned().map(DraftItem::User);
        builtin
            .chain(user)
            .filter(|item| !self.is_placed(item))
            .map(|item| Candidate {
                label: item.label(),
                item,
            })
            .filter(|c| {
                needle.is_empty()
                    || c.label.to_lowercase().contains(&needle)
                    || normalize_word(&c.item.config_name()).contains(&word)
            })
            .collect()
    }

    /// Adds a command to `column` at `at` (the insertion position; the end if `None`). Does nothing
    /// if it is already placed. Returns the position where it was added. A separator is added with
    /// [`insert_separator`](Self::insert_separator).
    pub fn add(&mut self, column: Column, at: Option<usize>, item: DraftItem) -> Option<usize> {
        if item == DraftItem::Separator || self.is_placed(&item) {
            return None;
        }
        let list = self.column_mut(column);
        let at = at.map_or(list.len(), |i| i.min(list.len()));
        list.insert(at, item);
        Some(at)
    }

    /// Whether a separator can be added to `column` at `at` (the insertion position).
    ///
    /// The order is always held with its separators tidied (no runs, none at the start or end).
    /// Positions that would vanish on tidying — the start or end of a list, or next to an existing
    /// separator — are not allowed. If it could be added, it would show in the preview but not on
    /// the bar, and would still count as an order change and rewrite `[command_bar]`.
    pub fn can_insert_separator(&self, column: Column, at: usize) -> bool {
        let list = self.column(column);
        at > 0
            && at < list.len()
            && list[at - 1] != DraftItem::Separator
            && list[at] != DraftItem::Separator
    }

    /// Adds a separator to `column` at `at` (the insertion position). Does nothing at a position
    /// where it cannot be added.
    pub fn insert_separator(&mut self, column: Column, at: usize) -> Option<usize> {
        if !self.can_insert_separator(column, at) {
            return None;
        }
        self.column_mut(column).insert(at, DraftItem::Separator);
        Some(at)
    }

    pub fn remove(&mut self, column: Column, index: usize) {
        let list = self.column_mut(column);
        if index < list.len() {
            list.remove(index);
        }
        self.normalize();
    }

    /// Tidies the separators (when a delete or move left separators adjacent or at an end).
    fn normalize(&mut self) {
        self.primary = normalized(&self.primary);
        self.overflow = normalized(&self.overflow);
    }

    /// Cleanup after a move: tidies the separators and returns the position where the moved
    /// element sits after tidying.
    ///
    /// Tidying can remove a separator before the moved element, so returning the position from
    /// before tidying would point at a different row (moving copy down in `[copy, separator,
    /// move]` → `[copy, move]`, yet the 1st = move would be selected, and the following operation
    /// would act on a different command). When the moved element itself vanished (a separator that
    /// ended up at an end), it returns the row that closed up into that place (or the end of the
    /// list if there is none).
    fn settle(&mut self, (column, index): (Column, usize)) -> (Column, usize) {
        let before = self.column(column).clone();
        self.normalize();
        let after = self.column(column);
        // The number of elements that remain up to the pre-tidying index is the position after
        // tidying. Vanished elements are not counted.
        let kept_before = before[..index]
            .iter()
            .enumerate()
            .filter(|(i, _)| survives(&before, *i))
            .count();
        (column, kept_before.min(after.len().saturating_sub(1)))
    }

    /// Up by one. The start of the "…" moves to the end of the bar. Returns where it moved to.
    pub fn move_up(&mut self, column: Column, index: usize) -> Option<(Column, usize)> {
        if index >= self.column(column).len() {
            return None;
        }
        match (column, index) {
            (Column::Primary, 0) => None,
            (Column::Overflow, 0) => {
                let item = self.overflow.remove(0);
                self.primary.push(item);
                Some(self.settle((Column::Primary, self.primary.len() - 1)))
            }
            (_, i) => {
                self.column_mut(column).swap(i - 1, i);
                Some(self.settle((column, i - 1)))
            }
        }
    }

    /// Down by one. The end of the bar moves to the start of the "…". Returns where it moved to.
    pub fn move_down(&mut self, column: Column, index: usize) -> Option<(Column, usize)> {
        let len = self.column(column).len();
        if index >= len {
            return None;
        }
        match column {
            Column::Primary if index + 1 == len => {
                let item = self.primary.remove(index);
                self.overflow.insert(0, item);
                Some(self.settle((Column::Overflow, 0)))
            }
            Column::Overflow if index + 1 == len => None,
            _ => {
                self.column_mut(column).swap(index, index + 1);
                Some(self.settle((column, index + 1)))
            }
        }
    }

    /// Resets to the default order.
    pub fn reset_to_default(&mut self) {
        (self.primary, self.overflow) = default_items();
    }

    /// Whether the order changed since it was opened. What is compared is the forms with the
    /// separators tidied (loading happens after `resolve_layout` has tidied, so `initial` is
    /// already in tidied form).
    pub fn is_dirty(&self) -> bool {
        (normalized(&self.primary), normalized(&self.overflow))
            != (self.initial.0.clone(), self.initial.1.clone())
    }

    /// Makes the current order (in the tidied form `is_dirty` compares) the baseline, after it
    /// was saved (Apply keeps the dialog open, #3003). Reverting afterwards is a change again.
    pub fn mark_saved(&mut self) {
        self.initial = (normalized(&self.primary), normalized(&self.overflow));
    }

    /// The `[command_bar]` to write back. `None` (remove the section) if it is the same as the
    /// default once the separators are tidied.
    pub fn to_config(&self) -> Option<CommandBarConfig> {
        let primary = normalized(&self.primary);
        let overflow = normalized(&self.overflow);
        if (primary.clone(), overflow.clone()) == default_items() {
            return None;
        }
        let names = |items: &[DraftItem]| items.iter().map(DraftItem::config_name).collect();
        Some(CommandBarConfig {
            primary: Some(names(&primary)),
            overflow: Some(names(&overflow)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::UserCommandConfig;

    fn builtin(name: &str) -> DraftItem {
        DraftItem::Builtin(
            command_registry::by_name(name)
                .unwrap_or_else(|| panic!("{name}"))
                .id,
        )
    }

    fn config_with(primary: Option<&[&str]>, overflow: Option<&[&str]>) -> AppConfig {
        let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        AppConfig {
            command_bar: Some(CommandBarConfig {
                primary: primary.map(v),
                overflow: overflow.map(v),
            }),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("WinMerge".into()),
                program: Some("winmerge.exe".into()),
                alias: Some("wm".into()),
                ..Default::default()
            }]),
            ..Default::default()
        }
    }

    /// Passes the written config through the same resolution as production (`resolve_layout`) and
    /// turns it back into a draft.
    fn reload(draft: &CommandBarDraft, base: &AppConfig) -> CommandBarDraft {
        let mut config = base.clone();
        config.command_bar = draft.to_config();
        CommandBarDraft::from_config(&config)
    }

    /// With no settings it is the default order, and merely opening does not count as a change.
    #[test]
    fn from_default_config_is_the_default_layout_and_clean() {
        let draft = CommandBarDraft::from_config(&AppConfig::default());
        let (primary, overflow) = default_items();
        assert_eq!(draft.primary(), primary.as_slice());
        assert_eq!(draft.overflow(), overflow.as_slice());
        assert!(!draft.is_dirty());
        assert!(draft.primary().contains(&DraftItem::Separator));
    }

    /// Even a hand-written setting containing an unknown name is judged unchanged if nothing is
    /// done (OK does not write it back).
    #[test]
    fn unchanged_draft_does_not_touch_config() {
        let config = config_with(Some(&["copy", "no-such", "wm"]), Some(&[]));
        let draft = CommandBarDraft::from_config(&config);
        assert_eq!(
            draft.primary(),
            &[builtin("copy"), DraftItem::User("wm".into())]
        );
        assert!(!draft.is_dirty());
    }

    /// Resetting to the default writes `None` (removes the section).
    #[test]
    fn reset_to_default_writes_none() {
        let mut draft = CommandBarDraft::from_config(&config_with(Some(&["copy"]), None));
        assert!(draft.to_config().is_some());
        draft.reset_to_default();
        assert!(draft.is_dirty());
        assert_eq!(draft.to_config(), None);
    }

    /// After a save the saved order is the baseline: reverting to the opened order is a change
    /// again (Apply keeps the dialog open, #3003).
    #[test]
    fn a_saved_draft_is_dirty_again_when_reverted() {
        let mut draft = CommandBarDraft::from_config(&AppConfig::default());
        let last = draft.primary().len();
        draft.add(Column::Primary, None, DraftItem::User("wm".into()));
        assert!(draft.is_dirty());
        draft.mark_saved();
        assert!(!draft.is_dirty());
        draft.remove(Column::Primary, last);
        assert!(draft.is_dirty());
    }

    /// Re-reading the written settings returns the same order (after tidying the separators). It
    /// is written with canonical names.
    #[test]
    fn written_config_resolves_back_to_the_draft() {
        let base = config_with(None, None);
        let mut draft = CommandBarDraft::from_config(&base);
        draft.add(Column::Primary, None, DraftItem::User("wm".into()));
        assert_eq!(draft.insert_separator(Column::Overflow, 1), Some(1));
        draft.move_down(Column::Primary, 0);

        let written = draft.to_config().expect("differs from the default");
        assert!(
            written
                .primary
                .as_ref()
                .unwrap()
                .contains(&"wm".to_string())
        );
        assert!(
            written
                .overflow
                .as_ref()
                .unwrap()
                .contains(&SEPARATOR_TOKEN.to_string())
        );
        let again = reload(&draft, &base);
        assert_eq!(again.primary(), normalized(draft.primary()).as_slice());
        assert_eq!(again.overflow(), normalized(draft.overflow()).as_slice());
    }

    /// A separator cannot be added at a position that vanishes on tidying (the ends of a list, next
    /// to a separator), and separators that ended up at an end or adjacent to each other through a
    /// delete or move are tidied on the spot. If the tidied result is the same as when it was
    /// opened, there is no change.
    #[test]
    fn separators_only_go_where_they_survive() {
        let config = config_with(Some(&["copy", "move"]), Some(&[]));
        let mut draft = CommandBarDraft::from_config(&config);
        assert_eq!(draft.insert_separator(Column::Primary, 0), None, "start");
        assert_eq!(draft.insert_separator(Column::Primary, 2), None, "end");
        assert_eq!(
            draft.insert_separator(Column::Overflow, 0),
            None,
            "empty list"
        );
        assert_eq!(draft.insert_separator(Column::Primary, 1), Some(1));
        assert_eq!(
            draft.insert_separator(Column::Primary, 1),
            None,
            "before a separator"
        );
        assert_eq!(
            draft.insert_separator(Column::Primary, 2),
            None,
            "after a separator"
        );
        assert_eq!(
            draft.to_config().unwrap().primary.unwrap(),
            vec!["copy".to_string(), SEPARATOR_TOKEN.into(), "move".into()]
        );

        // Removing the separator that was added returns to the state at open time (no change).
        draft.remove(Column::Primary, 1);
        assert!(!draft.is_dirty());

        // Removing the command after a separator also removes the separator left at the end.
        draft.insert_separator(Column::Primary, 1);
        draft.remove(Column::Primary, 2);
        assert_eq!(draft.primary(), &[builtin("copy")]);

        // Moving a separator to the start makes it vanish.
        draft.add(Column::Primary, None, builtin("move"));
        draft.insert_separator(Column::Primary, 1);
        draft.move_up(Column::Primary, 1);
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
    }

    /// Even if a move makes a separator vanish, the returned position points at the moved command
    /// itself (the P2 of PR#2817).
    #[test]
    fn move_returns_where_the_moved_command_lands_after_normalizing() {
        let config = config_with(Some(&["copy", "separator", "move"]), Some(&["delete"]));
        let mut draft = CommandBarDraft::from_config(&config);
        // Down: [separator, copy, move] → the leading separator vanishes giving [copy, move]. copy
        // is at 0.
        let to = draft.move_down(Column::Primary, 0).unwrap();
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(to, (Column::Primary, 0));

        // Up: moving move up in [copy, separator, move] → [copy, move, separator] → [copy, move].
        let mut draft = CommandBarDraft::from_config(&config);
        let to = draft.move_up(Column::Primary, 2).unwrap();
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(to, (Column::Primary, 1));

        // When the separator itself is moved to the start and vanishes, it points at the row that
        // closed up into that place.
        let mut draft = CommandBarDraft::from_config(&config);
        let to = draft.move_up(Column::Primary, 1).unwrap();
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(to, (Column::Primary, 0));

        // When lifted across the boundary to the end of the bar, it points at the moved element
        // regardless of how the bar's separators are handled.
        let mut draft = CommandBarDraft::from_config(&config);
        let to = draft.move_up(Column::Overflow, 0).unwrap();
        assert_eq!(draft.primary().get(to.1), Some(&builtin("delete")));
    }

    /// Moves across the boundary: "down" at the end of the bar goes to the start of the "…", and
    /// "up" at the start of the "…" goes to the end of the bar.
    #[test]
    fn move_crosses_the_boundary_both_ways() {
        let mut draft =
            CommandBarDraft::from_config(&config_with(Some(&["copy", "move"]), Some(&["delete"])));
        assert_eq!(
            draft.move_down(Column::Primary, 1),
            Some((Column::Overflow, 0))
        );
        assert_eq!(draft.primary(), &[builtin("copy")]);
        assert_eq!(draft.overflow(), &[builtin("move"), builtin("delete")]);

        assert_eq!(
            draft.move_up(Column::Overflow, 0),
            Some((Column::Primary, 1))
        );
        assert_eq!(draft.primary(), &[builtin("copy"), builtin("move")]);
        assert_eq!(draft.overflow(), &[builtin("delete")]);

        assert_eq!(
            draft.move_up(Column::Primary, 0),
            None,
            "the start of the bar does not move"
        );
        assert_eq!(
            draft.move_down(Column::Overflow, 0),
            None,
            "the end of the \"…\" does not move"
        );
        assert_eq!(
            draft.move_up(Column::Primary, 1),
            Some((Column::Primary, 0))
        );
        assert_eq!(draft.primary(), &[builtin("move"), builtin("copy")]);
    }

    /// Commands already placed and commands not wired to `WM_COMMAND` do not appear as candidates.
    #[test]
    fn candidates_exclude_placed_and_unwired_commands() {
        crate::tests::i18n::init_i18n();
        let draft = CommandBarDraft::from_config(&AppConfig::default());
        let candidates = draft.candidates("");
        for c in &candidates {
            assert!(!draft.is_placed(&c.item), "{c:?} is already placed");
            if let DraftItem::Builtin(id) = c.item {
                assert!(command_registry::by_id(id).unwrap().in_palette, "{c:?}");
            }
        }
        let wired = command_registry::COMMANDS
            .iter()
            .filter(|c| c.in_palette)
            .count();
        let placed = draft
            .primary()
            .iter()
            .chain(draft.overflow())
            .filter(|i| **i != DraftItem::Separator)
            .count();
        assert_eq!(candidates.len(), wired - placed);

        let mut draft = draft;
        let first = candidates[0].item.clone();
        draft.add(Column::Primary, None, first.clone());
        assert!(!draft.candidates("").iter().any(|c| c.item == first));
        assert_eq!(
            draft.add(Column::Overflow, None, first),
            None,
            "cannot be placed twice"
        );
    }

    /// The filter matches both the display name and the command name (ignoring separators).
    #[test]
    fn candidates_filter_by_display_and_command_name() {
        crate::tests::i18n::init_i18n();
        let draft = CommandBarDraft::from_config(&AppConfig::default());
        let refresh = builtin("refresh");
        assert!(
            draft
                .candidates("REFRESH")
                .iter()
                .any(|c| c.item == refresh)
        );
        let label = refresh.label();
        assert!(draft.candidates(&label).iter().any(|c| c.item == refresh));
        assert!(draft.candidates("zzz-no-such-command").is_empty());
    }

    /// A user-defined command that has an alias appears as a candidate.
    #[test]
    fn user_alias_commands_are_candidates() {
        crate::tests::i18n::init_i18n();
        let draft = CommandBarDraft::from_config(&config_with(None, None));
        let user = DraftItem::User("wm".into());
        assert!(draft.candidates("").iter().any(|c| c.item == user));
        assert_eq!(user.glyph(), Some(glyph::TERMINAL));
    }

    /// The rows are the bar's order → the boundary → the "…" order, with exactly one boundary.
    #[test]
    fn rows_put_the_boundary_between_the_columns() {
        let draft = CommandBarDraft::from_config(&config_with(Some(&["copy"]), Some(&["delete"])));
        assert_eq!(
            draft.rows(),
            vec![
                Row::Item {
                    column: Column::Primary,
                    index: 0,
                    item: builtin("copy"),
                },
                Row::Boundary,
                Row::Item {
                    column: Column::Overflow,
                    index: 0,
                    item: builtin("delete"),
                },
            ]
        );
    }
}
