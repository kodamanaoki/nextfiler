//! The content model of the shortcut list (cheat sheet) (#906).
//!
//! This builds the "category → row" sequence that is passed to the dialog opened with `F1`
//! ([`IDM_HELP_SHORTCUTS`](crate::presentation::components::menu::IDM_HELP_SHORTCUTS))
//! ([`shortcut_help_dialog`](crate::presentation::dialogs::shortcut_help_dialog)). It is pure
//! data generation that touches Win32 not at all, so the content itself can be pinned by unit
//! tests.
//!
//! ## Why the sources are separated
//!
//! The rows come from 3 sources.
//!
//! 1. **The binding table** ([`binding::effective`]) — chord → Command ID. The key notation is
//!    derived from it mechanically, so whether the default assignment changes or it is
//!    re-assigned in `[keybindings]` of `config.toml` (#41), the list follows without any
//!    work. The display name is looked up in [`command_registry`] from the Command ID (the
//!    single registry of #876).
//! 2. **[`SPECIAL_KEYS`]** (hand-written) — keys that are not in the binding table: the mode
//!    launches `/` `:` `S`, `Enter` / `Esc` / `Tab` / `Backspace`, and `↑` `↓` `←` `→`, which are
//!    the tree's own defaults (the `Shift+Q` that the
//!    [`GlobalKeyHandler`](super::handlers::global) used to handle with a fixed action was removed
//!    in #2585). **They exist as a table nowhere**, so this is the only place that lists them.
//! 3. **The rows of the incremental search** ([`isearch_entries`]) — the launch modifiers change
//!    with `[incremental_search]` (#1380), so they are built from the effective values, not
//!    written by hand.
//!
//! The danger of the hand-written side going stale is closed by the test
//! `special_keys_never_shadow_the_binding_table`. It fails when a listed chord comes to be "not a
//! reserved key and also resolvable from the binding table" (i.e. when it is listed twice).
//!
//! [`command_registry`]: crate::presentation::command_registry

use super::binding::{self, Category, Chord, IncrementalSearchKeys, Modifiers, Scope, parse};
use super::constants::{KEY_A, KEY_COLON, KEY_S, KEY_SLASH, KEY_Z};
use crate::infrastructure::i18n::{tr, tr_args};
use crate::presentation::command_registry;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_OEM_4, VK_OEM_6, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutEntry {
    /// The key notation. Multiple assignments are joined with [`parse::KEY_SEPARATOR`].
    pub keys: String,
    /// The display name of the action (already resolved through i18n).
    pub description: String,
    /// A note on "where the focus must be for it to work". `None` if focus-independent.
    pub note: Option<String>,
}

impl ShortcutEntry {
    /// The string to show in the action column. If there is a note, it is added in parentheses.
    ///
    /// **The parentheses are put out to i18n together with the typesetting.** If `（）` were
    /// hard-coded here, full-width parentheses would appear in the English UI too (punctuation
    /// differs per language). The composition itself is made a Fluent message, and each locale
    /// decides: Japanese uses `（）`, English uses half-width parentheses with a preceding space.
    pub fn description_with_note(&self) -> String {
        match &self.note {
            Some(note) => tr_args(
                "shortcut-entry-note",
                &[
                    ("description", self.description.clone()),
                    ("note", note.clone()),
                ],
            ),
            None => self.description.clone(),
        }
    }
}

/// One heading and the rows under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutCategory {
    pub category: Category,
    /// The heading (already resolved through i18n).
    pub title: String,
    pub entries: Vec<ShortcutEntry>,
}

/// One key that is not in the binding table (an element of [`SPECIAL_KEYS`]).
struct SpecialKey {
    category: Category,
    /// The key notation. The key does not go through the binding table, so this is canonical.
    keys: &'static str,
    /// The i18n key of the action.
    label_key: &'static str,
    /// The i18n key of the focus note (`shortcut-scope-*`). `None` if not needed.
    note_key: Option<&'static str>,
    /// The chords this row stands for. They are not used for display, and 2 places read them:
    ///
    /// - `special_keys_never_shadow_the_binding_table` — detecting a double listing.
    /// - [`build_with`] — the check that leaves out a row that overlaps a launch modifier of the
    ///   incremental search (#1380).
    guards: &'static [Chord],
}

const fn sk(
    category: Category,
    keys: &'static str,
    label_key: &'static str,
    note_key: Option<&'static str>,
    guards: &'static [Chord],
) -> SpecialKey {
    SpecialKey {
        category,
        keys,
        label_key,
        note_key,
        guards,
    }
}

/// A helper that builds the `guards` of [`SPECIAL_KEYS`] (the constructors of `Chord` are private
/// functions inside [`binding`](super::binding), so a struct literal is used here).
const fn g(key: u16, ctrl: bool, shift: bool) -> Chord {
    Chord {
        key,
        ctrl,
        shift,
        alt: false,
    }
}

/// A note only for when the tree has focus.
const NOTE_TREE: Option<&str> = Some("shortcut-scope-tree");
/// A note only for when typing in the address bar (Omnibar).
const NOTE_ADDRESS_BAR: Option<&str> = Some("shortcut-scope-address-bar");
/// A note only for when the list is shown grouped (#880).
const NOTE_LIST_GROUP: Option<&str> = Some("shortcut-scope-list-group");
/// A note only for when the preview pane (body) has focus (#1362).
const NOTE_PREVIEW: Option<&str> = Some("shortcut-scope-preview");
/// A note only for when typing in the find bar of the preview (#1362).
const NOTE_PREVIEW_FIND: Option<&str> = Some("shortcut-scope-preview-find");
/// A note only for when the preview shows an image (#1488).
const NOTE_PREVIEW_IMAGE: Option<&str> = Some("shortcut-scope-preview-image");

/// The canonical source of the keys that are not in the binding table (#906).
///
/// The sources are `docs/dev/specs/operations/keyboard.md` and "keys not put in the table
/// (special tier)" at the head of [`binding`](super::binding). When adding one here, make sure
/// that its chord is either [`parse::is_reserved`] or unbound (i.e. that it does not double up
/// with the binding table side). A test watches for it mechanically.
const SPECIAL_KEYS: &[SpecialKey] = &[
    // ---- Navigation ----
    sk(
        Category::Navigation,
        "Enter",
        "shortcut-special-open",
        None,
        &[g(VK_RETURN.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "Backspace",
        "shortcut-special-parent",
        None,
        &[g(VK_BACK.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "Tab / Shift+Tab",
        "shortcut-special-cycle-focus",
        None,
        // `Tab` is reserved regardless of modifiers (`parse::is_reserved`). `Shift+Tab` goes the
        // other way around (#1532), so both are put in the list and in the collision detection.
        &[g(VK_TAB.0, false, false), g(VK_TAB.0, false, true)],
    ),
    sk(
        Category::Navigation,
        "↑ / ↓",
        "shortcut-special-tree-move",
        NOTE_TREE,
        &[g(VK_UP.0, false, false), g(VK_DOWN.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "→",
        "shortcut-special-tree-expand",
        NOTE_TREE,
        &[g(VK_RIGHT.0, false, false)],
    ),
    sk(
        Category::Navigation,
        "←",
        "shortcut-special-tree-collapse",
        NOTE_TREE,
        &[g(VK_LEFT.0, false, false)],
    ),
    // ---- View ----
    // Collapsing / expanding a group heading (#1292). It is the same chord as ←/→ of the tree, but
    // the focus where it works differs (that one is the tree, this one is the list while shown
    // grouped), so it is put out as a separate row.
    sk(
        Category::View,
        "←",
        "shortcut-special-group-collapse",
        NOTE_LIST_GROUP,
        &[g(VK_LEFT.0, false, false)],
    ),
    sk(
        Category::View,
        "→",
        "shortcut-special-group-expand",
        NOTE_LIST_GROUP,
        &[g(VK_RIGHT.0, false, false)],
    ),
    // In-body search of the preview (#1362). `/` and `Enter` are the same chords as the rows
    // above, but the focus where they work differs (those are the list, these are the preview), so
    // they are put out as separate rows — handled the same as ←/→ of the grouped display.
    sk(
        Category::View,
        "/",
        "shortcut-special-preview-find",
        NOTE_PREVIEW,
        &[g(KEY_SLASH, false, false)],
    ),
    sk(
        Category::View,
        "Enter / Shift+Enter",
        "shortcut-special-preview-find-step",
        NOTE_PREVIEW_FIND,
        &[g(VK_RETURN.0, false, false), g(VK_RETURN.0, false, true)],
    ),
    // Rotating an image (#1488). `[` / `]` are symbols that `parse::key_to_vk` does not accept as
    // a chord, so they cannot be written in `[keybindings]` = they never collide with the binding
    // table permanently. So even if they are listed here, not a single key the user can assign is
    // lost.
    sk(
        Category::View,
        "[ / ]",
        "shortcut-special-preview-rotate",
        NOTE_PREVIEW_IMAGE,
        &[g(VK_OEM_4.0, false, false), g(VK_OEM_6.0, false, false)],
    ),
    // ---- Other (input modes, help) ----
    sk(
        Category::Misc,
        "/",
        "shortcut-special-filter",
        None,
        &[g(KEY_SLASH, false, false)],
    ),
    // Holding the matching word of the instant filter (#1347). Shift+Enter while typing moves the
    // current matching word into the held filter (pressing it with the input empty clears it).
    sk(
        Category::Misc,
        "Shift+Enter",
        "shortcut-special-filter-hold",
        NOTE_ADDRESS_BAR,
        &[g(VK_RETURN.0, false, true)],
    ),
    sk(
        Category::Misc,
        "S",
        "shortcut-special-search",
        None,
        &[g(KEY_S, false, false)],
    ),
    sk(
        Category::Misc,
        ":",
        "shortcut-special-palette",
        None,
        &[g(KEY_COLON, false, false)],
    ),
    // The 2 rows of the incremental search are not placed here. The launch modifiers change with
    // the settings (#1380), so [`isearch_entries`] builds the notation from the effective values
    // and inserts it right after this point (after the `:` row).
    sk(
        Category::Misc,
        "Escape",
        "shortcut-special-exit-confirm",
        None,
        &[g(VK_ESCAPE.0, false, false)],
    ),
    sk(
        Category::Misc,
        "Ctrl+Backspace",
        "shortcut-special-word-delete",
        NOTE_ADDRESS_BAR,
        &[g(VK_BACK.0, true, false)],
    ),
];

/// The position where the rows of the incremental search are inserted (right after the row of
/// this i18n key).
const ISEARCH_ROWS_AFTER: &str = "shortcut-special-palette";

/// Builds the whole content of the list. A category that became empty is dropped (when all of
/// it was cleared in the settings).
pub fn build() -> Vec<ShortcutCategory> {
    build_with(binding::isearch_keys())
}

/// The body of [`build`]. It takes the launch modifiers of the incremental search as an argument
/// (#1380. The global cannot be swapped from a test).
fn build_with(keys: IncrementalSearchKeys) -> Vec<ShortcutCategory> {
    Category::ALL
        .iter()
        .filter_map(|&category| {
            let mut entries: Vec<ShortcutEntry> = command_registry::COMMANDS
                .iter()
                .filter(|c| c.category == category)
                .flat_map(bound_entries)
                .collect();
            for s in SPECIAL_KEYS.iter().filter(|s| s.category == category) {
                // With a setting where a launch modifier overlaps this key (a chord listed in
                // `guards` becomes a launch key), pressing that key starts the search, so the row
                // is not put out.
                if s.guards
                    .iter()
                    .any(|&chord| keys.direction(chord).is_some())
                {
                    continue;
                }
                entries.push(ShortcutEntry {
                    keys: s.keys.to_string(),
                    description: tr(s.label_key),
                    note: s.note_key.map(tr),
                });
                if s.label_key == ISEARCH_ROWS_AFTER {
                    entries.extend(isearch_entries(keys));
                }
            }
            if category == Category::FileOps {
                entries.extend(user_command_entries());
            }
            (!entries.is_empty()).then_some(ShortcutCategory {
                category,
                title: tr(category.title_key()),
                entries,
            })
        })
        .collect()
}

/// The rows of the incremental search (#1380). Built from the effective values of the launch
/// modifiers as in `Alt+A 〜 Alt+Z`, and a direction with no assignment is left out with its row.
fn isearch_entries(keys: IncrementalSearchKeys) -> Vec<ShortcutEntry> {
    let range = |m: Modifiers| {
        let at = |key| {
            parse::display_chord(Chord {
                key,
                ctrl: m.ctrl,
                shift: m.shift,
                alt: m.alt,
            })
        };
        format!("{} 〜 {}", at(KEY_A), at(KEY_Z))
    };
    let mut entries: Vec<ShortcutEntry> = [
        (keys.forward, "shortcut-special-incremental-search"),
        (keys.backward, "shortcut-special-incremental-search-back"),
    ]
    .into_iter()
    .filter_map(|(m, label_key)| {
        m.map(|m| ShortcutEntry {
            keys: range(m),
            description: tr(label_key),
            note: None,
        })
    })
    .collect();
    // Operations that work only during a search (#2293). They are fixed outside the binding table
    // (the modal layer of `keyboard/search.rs`), so the notation is fixed too. If neither
    // direction has an assignment, the search itself never starts, so they are not put out.
    if !entries.is_empty() {
        entries.extend(
            ISEARCH_OPS_ROWS
                .iter()
                .map(|&(keys, label_key)| ShortcutEntry {
                    keys: keys.to_string(),
                    description: tr(label_key),
                    note: Some(tr(NOTE_ISEARCH)),
                }),
        );
    }
    entries
}

/// The rows of the operations that work only during an incremental search (#2293).
/// `(notation, i18n key)`.
const ISEARCH_OPS_ROWS: &[(&str, &str)] = &[
    ("↑ / ↓", "shortcut-special-isearch-move"),
    ("Ctrl+Space", "shortcut-special-isearch-mark-all"),
    ("Tab", "shortcut-special-isearch-match-mode"),
    ("Shift+Space", "shortcut-special-isearch-marked-only"),
];

/// The note only for during an incremental search (#2293).
const NOTE_ISEARCH: &str = "shortcut-scope-isearch";

/// The rows of the bindings where `[keybindings]` names a user-defined command (#1344).
///
/// Without these, for a user who assigned `K` to `win-merge`, the `K` row would **disappear
/// entirely** from the list (the default "New Folder" is cleared, and the named target is in a
/// dedicated id band that is not in [`command_registry`]). A key that actually works would look
/// like "no assignment", so the list would be lying. The built-in commands side is picked up by
/// [`bound_entries`], so it is not handled here.
///
/// The text put out is the alias itself. The display name ("Take diff") cannot be known without
/// reading the settings, and the generation of the list is to be kept a pure function that
/// touches neither Win32 nor I/O. The alias is a name that is also shown alongside the row in the
/// palette, so it alone identifies the registration.
fn user_command_entries() -> Vec<ShortcutEntry> {
    let mut rows: Vec<(String, Vec<String>)> = Vec::new();
    for b in binding::effective().iter() {
        let Some(alias) = binding::user_command_alias(b.command) else {
            continue;
        };
        // Multiple chords can be assigned to the same alias (there is one slot). Put them in one
        // row.
        match rows.iter_mut().find(|(a, _)| *a == alias) {
            Some((_, keys)) => keys.push(parse::display_sequence(b.chord, b.then)),
            None => rows.push((alias, vec![parse::display_sequence(b.chord, b.then)])),
        }
    }
    rows.into_iter()
        .map(|(alias, keys)| ShortcutEntry {
            keys: keys.join(parse::KEY_SEPARATOR),
            description: tr_args("shortcut-user-command", &[("alias", alias)]),
            note: None,
        })
        .collect()
}

/// The rows that come from the binding table. Empty if no key is assigned at all.
///
/// **A command with no default key drops out here** — a menu / palette-only command such as
/// `copy-path` or `toggle-hidden` appears in the list from the moment the user assigns it in
/// `[keybindings]` (#1530). The same holds when it was disabled by assigning `""` in
/// `config.toml`.
///
/// **All** bindings that point at a command are put out. In `[keybindings.list]` /
/// `[keybindings.tree]` (#1351), an `Any` command can have a binding specific to one context, so
/// the rows are split by the **scope of the binding**, not by the command's scope, and the note
/// is put out from there too (bindings with the same scope are put in one row). A two-stroke
/// sequence (`X K`) is put out in a notation that joins the 2 strokes with a space.
fn bound_entries(command: &command_registry::Command) -> Vec<ShortcutEntry> {
    bound_entries_in(&binding::effective(), command)
}

/// The body of [`bound_entries`]. It takes the binding table to look up explicitly (so that a
/// test can check the list after an assignment without touching the global effective table).
fn bound_entries_in(
    table: &[binding::Binding],
    command: &command_registry::Command,
) -> Vec<ShortcutEntry> {
    [Scope::Any, Scope::List, Scope::Tree]
        .into_iter()
        .filter_map(|scope| {
            let keys: Vec<String> = table
                .iter()
                .filter(|b| b.command == command.id && b.scope == scope)
                .map(|b| parse::display_sequence(b.chord, b.then))
                .collect();
            (!keys.is_empty()).then(|| ShortcutEntry {
                keys: keys.join(parse::KEY_SEPARATOR),
                description: tr(command.name_key),
                note: scope_note(scope),
            })
        })
        .collect()
}

/// The note of the focus context. `Any` "works anywhere", so none is attached.
fn scope_note(scope: Scope) -> Option<String> {
    match scope {
        Scope::Any => None,
        Scope::List => Some(tr("shortcut-scope-list")),
        Scope::Tree => Some(tr("shortcut-scope-tree")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::menu;
    use crate::presentation::keyboard::binding::BINDINGS;
    use crate::presentation::keyboard::binding::merge;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_F1};

    /// The row of one command (at most 1 row for a single-scope binding). For checking the default
    /// table.
    fn bound_entry(command: &command_registry::Command) -> Option<ShortcutEntry> {
        bound_entries(command).into_iter().next()
    }

    /// Builds the effective table from a config (without touching the global effective table).
    fn effective_table(flat: &[(&str, &str)], tree: &[(&str, &str)]) -> Vec<binding::Binding> {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let mut map: std::collections::BTreeMap<String, KeybindingEntry> = flat
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect();
        if !tree.is_empty() {
            map.insert(
                "tree".to_string(),
                KeybindingEntry::Section(
                    tree.iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            );
        }
        merge::build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        })
        .table
    }

    /// A two-stroke sequence is put out in a notation that joins the 2 strokes with a space. If
    /// `bound_entries_in` dropped `then`, only `X` would be put out, and it would look like a
    /// single stroke that does not actually work.
    #[test]
    fn sequence_binding_is_listed_as_two_strokes() {
        let table = effective_table(&[("X K", "new-folder")], &[]);
        let cmd = binding::command_for_name("new-folder").expect("new-folder");
        let entries = bound_entries_in(&table, cmd);
        assert_eq!(entries.len(), 1);
        // The default single stroke K is the same command too. It appears in the same row,
        // alongside the two-stroke sequence.
        assert_eq!(entries[0].keys, "K / X K");
    }

    /// When an `Any` command is assigned to the tree only in `[keybindings.tree]`, the note is
    /// attached by the scope of the binding (this prevents the regression where the note
    /// disappears because the command's scope is `Any`).
    #[test]
    fn scoped_user_binding_appears_with_its_note() {
        let table = effective_table(&[], &[("F", "refresh")]);
        let cmd = binding::command_for_name("refresh").expect("refresh");
        let tree_row = bound_entries_in(&table, cmd)
            .into_iter()
            .find(|e| e.keys.split(parse::KEY_SEPARATOR).any(|k| k == "F"))
            .expect("the F row appears");
        assert_eq!(tree_row.note, scope_note(Scope::Tree));
        assert!(tree_row.note.is_some());
    }

    /// Enumerates all the i18n keys the list references (for checking missed translations).
    fn all_message_keys() -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = Category::ALL.iter().map(|c| c.title_key()).collect();
        keys.extend([
            "shortcut-entry-note",
            "shortcut-scope-list",
            "shortcut-scope-tree",
            "shortcut-scope-address-bar",
            // The rows of the incremental search (#1380) are not in SPECIAL_KEYS, so list them
            // separately.
            "shortcut-special-incremental-search",
            "shortcut-special-incremental-search-back",
            NOTE_ISEARCH,
        ]);
        keys.extend(ISEARCH_OPS_ROWS.iter().map(|&(_, label)| label));
        for s in SPECIAL_KEYS {
            keys.push(s.label_key);
            if let Some(n) = s.note_key {
                keys.push(n);
            }
        }
        for c in command_registry::COMMANDS {
            keys.push(c.name_key);
        }
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Every command that can appear in the list has an i18n key for its display name (#906 /
    /// #1530).
    ///
    /// If the format is broken, [`bound_entries`] passes an undefined key to `tr()`, and on a real
    /// machine `No localization for id: "…"` appears in the row. At the start of #906 there were 15
    /// commands not registered in the registry. **Now that every command in the registry can be
    /// assigned (#1530), the scan target is also widened from the catalog to the registry** — the
    /// 49 that were not listed also appear in the list the moment they are assigned.
    #[test]
    fn every_command_has_a_display_name() {
        for c in command_registry::COMMANDS {
            assert!(
                c.name_key.starts_with("cmd-") || c.name_key.starts_with("menu-"),
                "'{}' has name_key '{}', which is not in the format of a display name key",
                c.name,
                c.name_key
            );
        }
    }

    /// Every default binding appears somewhere in the list (#906).
    ///
    /// This prevents a binding from disappearing from the list although it exists, through a
    /// miss in the category dispatch (such as forgetting to put it in `Category::ALL`). In a unit
    /// test where i18n is not initialized the description becomes the key itself, so the matching
    /// is done on the key notation only.
    #[test]
    fn every_default_binding_appears_in_the_sheet() {
        let sheet = build();
        let shown: Vec<&str> = sheet
            .iter()
            .flat_map(|c| c.entries.iter())
            .flat_map(|e| e.keys.split(parse::KEY_SEPARATOR))
            .collect();
        for bnd in BINDINGS {
            let keys = parse::display_chord(bnd.chord);
            assert!(
                shown.contains(&keys.as_str()),
                "the default binding {keys} does not appear in the list"
            );
        }
    }

    /// The hand-written [`SPECIAL_KEYS`] never double up with the binding table (#906).
    ///
    /// What may be listed is only either a "reserved key (never reaches the binding table)" or an
    /// "unbound" one. When one of them is promoted to a real binding in the future (as `F5` was
    /// in #1044), this fails and prompts the removal of the hand-written side.
    #[test]
    fn special_keys_never_shadow_the_binding_table() {
        for s in SPECIAL_KEYS {
            for &chord in s.guards {
                let reserved = parse::is_reserved(chord);
                let unbound = [Scope::List, Scope::Tree]
                    .iter()
                    .all(|&scope| binding::command_for(chord, scope).is_none());
                assert!(
                    reserved || unbound,
                    "{chord:?} of special key '{}' can also be looked up from the binding table \
                     (double listing)",
                    s.keys
                );
            }
        }
    }

    /// The rows of the incremental search follow the effective values of the launch modifiers
    /// (#1380).
    ///
    /// With the default (the forward direction is `Shift` since #2585) and with `Alt` /
    /// `Alt+Shift`, that notation appears, and a direction with no assignment disappears with its
    /// row. The former `Shift+Q` (Cloud Management) row was removed in #2585, so it appears under
    /// no setting.
    #[test]
    fn isearch_rows_follow_settings() {
        crate::tests::i18n::init_i18n();
        fn keys_of(sheet: &[ShortcutCategory], label: &str) -> Vec<String> {
            let description = tr(label);
            sheet
                .iter()
                .flat_map(|c| c.entries.iter())
                .filter(|e| e.description == description)
                .map(|e| e.keys.clone())
                .collect()
        }
        let m = |ctrl, shift, alt| Some(Modifiers { ctrl, shift, alt });
        const FWD: &str = "shortcut-special-incremental-search";
        const BACK: &str = "shortcut-special-incremental-search-back";
        const MARK_ALL: &str = "shortcut-special-isearch-mark-all";
        const MATCH_MODE: &str = "shortcut-special-isearch-match-mode";
        const MARKED_ONLY: &str = "shortcut-special-isearch-marked-only";
        const MOVE: &str = "shortcut-special-isearch-move";

        let sheet = build_with(IncrementalSearchKeys::default());
        assert_eq!(keys_of(&sheet, FWD), ["Shift+A 〜 Shift+Z"]);
        assert_eq!(keys_of(&sheet, BACK), ["Ctrl+Shift+A 〜 Ctrl+Shift+Z"]);
        assert!(
            sheet
                .iter()
                .flat_map(|c| c.entries.iter())
                .all(|e| e.keys != "Shift+Q"),
            "the Shift+Q (Cloud Management) row was removed in #2585"
        );
        // Operations only during a search (#2293). The same chords as `search_ops_action` in
        // `keyboard/search.rs`.
        assert_eq!(keys_of(&sheet, MARK_ALL), ["Ctrl+Space"]);
        assert_eq!(keys_of(&sheet, MATCH_MODE), ["Tab"]);
        assert_eq!(keys_of(&sheet, MARKED_ONLY), ["Shift+Space"]);
        assert_eq!(keys_of(&sheet, MOVE), ["↑ / ↓"]);

        let sheet = build_with(IncrementalSearchKeys {
            forward: m(false, false, true),
            backward: m(false, true, true),
        });
        assert_eq!(keys_of(&sheet, FWD), ["Alt+A 〜 Alt+Z"]);
        assert_eq!(keys_of(&sheet, BACK), ["Alt+Shift+A 〜 Alt+Shift+Z"]);

        let sheet = build_with(IncrementalSearchKeys {
            forward: None,
            backward: None,
        });
        assert!(keys_of(&sheet, FWD).is_empty());
        assert!(keys_of(&sheet, BACK).is_empty());
        assert!(
            keys_of(&sheet, MARK_ALL).is_empty(),
            "with a setting where the search never starts, the rows of the operations during a \
             search are not put out either (#2293)"
        );

        // A user who explicitly set `forward = "Ctrl"` (the default before #2585).
        let sheet = build_with(IncrementalSearchKeys {
            forward: m(true, false, false),
            backward: None,
        });
        assert_eq!(keys_of(&sheet, FWD), ["Ctrl+A 〜 Ctrl+Z"]);
        assert!(keys_of(&sheet, BACK).is_empty());
    }

    /// Every category of [`SPECIAL_KEYS`] is in [`Category::ALL`] (= no row disappears).
    #[test]
    fn special_key_categories_are_all_listed() {
        for s in SPECIAL_KEYS {
            assert!(
                Category::ALL.contains(&s.category),
                "special key '{}' has category {:?}, which is not in Category::ALL",
                s.keys,
                s.category
            );
        }
    }

    /// The i18n keys the list uses exist in both Japanese and English (the acceptance condition of
    /// #906, "both Japanese and English supported").
    ///
    /// `include_str!` is resolved at compile time relative to this source. This prevents a merge
    /// with the translation added to only one of them.
    #[test]
    fn every_message_key_is_translated_in_both_locales() {
        let ja = include_str!("../../../assets/i18n/ja/nextfiler.ftl");
        let en = include_str!("../../../assets/i18n/en/nextfiler.ftl");
        for key in all_message_keys() {
            for (lang, src) in [("ja", ja), ("en", en)] {
                assert!(
                    src.lines().any(|l| l
                        .strip_prefix(key)
                        .is_some_and(|rest| rest.starts_with(" ="))),
                    "i18n key '{key}' is missing from {lang}"
                );
            }
        }
    }

    /// Arrows are displayed as symbols (the notation of tooltips goes through the same function).
    /// Everything else is exactly the canonical form of `format_chord`, and this also checks that
    /// the round trip is not broken.
    #[test]
    fn arrows_are_displayed_as_symbols() {
        let alt = |key| Chord {
            key,
            ctrl: false,
            shift: false,
            alt: true,
        };
        assert_eq!(parse::display_chord(alt(VK_LEFT.0)), "Alt+←");
        assert_eq!(parse::display_chord(alt(VK_RIGHT.0)), "Alt+→");
        assert_eq!(
            parse::display_chord(g(VK_DELETE.0, false, true)),
            "Shift+Delete"
        );
        let plain_delete = g(VK_DELETE.0, false, false);
        assert_eq!(
            parse::display_chord(plain_delete),
            parse::format_chord(plain_delete)
        );
    }

    /// A command with several keys is put in one row (delete = `D / Delete`).
    #[test]
    fn multiple_chords_share_one_row() {
        let delete = binding::command_for_name("delete").expect("delete is in the registry");
        let entry = bound_entry(delete).expect("it has a default key");
        assert_eq!(entry.keys, "D / Delete");
        assert_eq!(
            entry.note, None,
            "no note is attached to a focus-independent one"
        );
    }

    /// A focus-dependent command carries a note. `I` has the list version and the tree version
    /// side by side in separate rows.
    #[test]
    fn focus_scoped_commands_carry_a_note() {
        let by_name = |name: &str| {
            binding::command_for_name(name)
                .and_then(bound_entry)
                .unwrap_or_else(|| panic!("a row for '{name}' cannot be built"))
        };
        let list = by_name("information");
        let tree = by_name("folder-information");
        assert_eq!(list.keys, "I");
        assert_eq!(tree.keys, "I");
        assert!(list.note.is_some(), "a list-only command needs a note");
        assert!(tree.note.is_some(), "a tree-only command needs a note");
        assert_ne!(list.note, tree.note, "the note tells which context it is");
    }

    /// `F1` (the entry point of this Issue) itself appears in the "Other" category.
    #[test]
    fn the_help_key_itself_is_listed() {
        let misc = build()
            .into_iter()
            .find(|c| c.category == Category::Misc)
            .expect("the Other category exists");
        assert!(
            misc.entries.iter().any(|e| e.keys == "F1"),
            "F1 itself does not appear in the list"
        );
        assert_eq!(
            binding::command_for(g(VK_F1.0, false, false), Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
    }

    /// An empty category is dropped together with its heading (so that when everything was cleared
    /// in the settings, the heading alone does not remain).
    #[test]
    fn built_categories_are_never_empty() {
        for c in build() {
            assert!(
                !c.entries.is_empty(),
                "the heading '{}' has no content",
                c.title
            );
        }
    }
}
