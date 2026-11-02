//! Layers the config file's `[keybindings]` over the default binding table
//! ([`BINDINGS`](super::BINDINGS)) to build the effective binding table (#41).
//!
//! ## Override semantics
//!
//! The config consists of a map of `"chord" = "command name"` (the flat section) and, layered after
//! it, per-context sub-tables `[keybindings.list]` / `[keybindings.tree]` (#1351). A chord that is
//! not listed stays at its default.
//!
//! **The flat section**: specifying a chord **redefines it in every focus context** (all scopes of
//! the default bindings for that chord are removed, then one binding is added with the command
//! name's intrinsic scope). It is a model that declares "what that key does"; use the sections
//! below when the list and the tree should get different commands.
//!
//! **The sections**: after all the flat entries are layered, `list` and then `tree` are layered
//! (if a flat entry and a section touch the same chord, **the section wins**). A chord written in a
//! section replaces **only that scope**:
//! - The binding of that scope for the same chord is removed. If the same chord has a
//!   `Scope::Any` binding, it is re-pointed to the opposite scope (List <-> Tree) and kept (this
//!   preserves the invariant that `scoped` and `Any` do not coexist on the same chord). The
//!   re-pointed other half becomes `strict_scope`.
//! - The new binding has `scope = the section's scope` and `strict_scope = true` (the intercept
//!   lane does not take this key in the view of the opposite side).
//! - An empty string value disables only that scope (for `Any`, the other half remains as above).
//! - It is allowed if the command's intrinsic scope is `Any` or the section's scope. A command
//!   dedicated to the opposite side is warned about and ignored. A user-defined command (whose
//!   scope is `Any`) is allowed.
//! - A section name other than `list` / `tree` is warned about and ignored.
//!
//! ## Two-stroke sequences (#1351)
//!
//! A key can be written as `"X K"` (whitespace-separated, up to 2 strokes), in the flat section and
//! in the sections alike. Parsing is [`parse::parse_key_sequence`]. The unit of override, disabling
//! and duplication is not the chord alone but **(first stroke, second stroke)** — overriding `"X"`
//! or giving it an empty value touches only the single-stroke `X` and does not touch `"X K"`.
//! - As with a single stroke, if the first stroke is a reserved key
//!   ([`parse::is_reserved_with`]), it is warned about and ignored. **For the second stroke only
//!   `Esc` (used for canceling) is rejected.** `Enter` / `Tab` / `Ctrl`+letter are not first
//!   strokes, so they are allowed.
//! - **It cannot coexist with a single stroke of the same first stroke; the prefix wins.** After
//!   all the sections are layered, `sweep_prefix_conflicts` runs exactly once and removes the
//!   single strokes whose scope overlaps a two-stroke binding (a two-stroke `Any` removes the
//!   single strokes of every scope; a two-stroke `List` / `Tree` removes the single strokes of
//!   that scope. If the single stroke is `Any`, it is re-pointed to the opposite side and kept as
//!   `strict_scope`). It does not depend on the order written or on the iteration order of the
//!   BTreeMap.
//!
//! ## Naming user-defined commands (#1344)
//!
//! A value that cannot be looked up as a built-in command name is resolved as an alias given in
//! `[[user_commands]]` ([`user_entries::find_by_alias`]). However, the binding value **does not
//! bake in the registration order index**. The effective table stays as it is until
//! `[keybindings]` is re-read, so reordering the registrations in the settings dialog would make
//! the same index point to a different registration. Instead, the alias string is pushed to
//! [`Effective::user_aliases`], and its slot is bound as a band id of
//! [`menu::USER_ALIAS_CMD_FIRST`]. At key press it is resolved as slot -> alias -> the settings of
//! that moment.
//!
//! ## Fallback (does not prevent startup)
//!
//! Each of the following is logged with `log::warn!`, **only that entry is ignored**, and the rest
//! are applied:
//! - A chord string that cannot be parsed
//! - A command name that is in neither the
//!   [`command_registry`](crate::presentation::command_registry) nor the user-defined commands ->
//!   that chord stays at its default (the lookup is
//!   [`command_for_name`](super::command_for_name); the separators `-` / `_` and letter case are
//!   ignored, and the old names from before #1355 are also accepted)
//! - An assignment to a reserved key ([`parse::is_reserved_with`], including the trigger modifiers
//!   of the incremental search (#1380)) (it has no effect because the special tier consumes it
//!   first)
//! - A duplicate specification of the same chord in a different notation (the later specification
//!   wins)
//! - User-defined command assignments in a number that does not fit in the named band
//!   ([`menu::USER_ALIAS_CMD_CAPACITY`])
//!
//! An entry whose value is an empty string disables that chord (removes the default binding).
//!
//! ## Mouse gestures (#1436)
//!
//! `[mouse_gestures]` of `config.toml` is also resolved by the same function
//! ([`build_effective`]). `bindings` is layered over
//! [`crate::domain::mouse_gesture::DEFAULT_GESTURE_BINDINGS`], and command name resolution shares
//! [`resolve_target`] — the alias table of user-defined commands ([`Effective::user_aliases`]) uses
//! the same slots as `[keybindings]`. If `mouse_gestures.enabled` is false, [`Effective::gestures`]
//! is empty.
//!
//! ## Command bar (#2604)
//!
//! The name resolution of `[command_bar]` also goes through the same [`resolve_target`]
//! ([`Effective::command_bar`]). The slots of user-defined commands share the same `user_aliases`
//! as `[keybindings]` and the gestures. Resolution happens last (after the gestures and the double
//! click) so that existing slot numbers do not change.

use super::parse;
use super::{Binding, Chord, IncrementalSearchKeys, Modifiers, Scope};
use crate::domain::config::{AppConfig, KeybindingEntry, KeyboardLayout};
use crate::domain::mouse_gesture::{DEFAULT_GESTURE_BINDINGS, Gesture};
use crate::presentation::command_registry::user_entries;
use crate::presentation::components::menu;
use crate::presentation::components::toolbar::commands::{self, CommandBarLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

/// The effective binding table and the aliases of the user-defined commands it names (#1344).
#[derive(Debug, Clone, Default)]
pub struct Effective {
    /// The effective table of chord -> command id.
    pub table: Vec<Binding>,
    /// The aliases lined up in the slot order of the [`menu::USER_ALIAS_CMD_FIRST`] band. Used for
    /// resolution at key press.
    pub user_aliases: Vec<String>,
    /// The effective table of gesture -> command id (#1436). The same gesture keeps one entry, the
    /// later one winning.
    pub gestures: Vec<(Gesture, usize)>,
    /// The effective table of modifier key -> command id on double click (#1737). The same modifier
    /// is kept to one entry (when they overlap through different notations, the one that sorts
    /// later in the lexical order of the notation remains, not the one written later — a warning is
    /// issued).
    pub double_clicks: Vec<(Modifiers, usize)>,
    /// The effective configuration of the command bar (#2604). The slots of user-defined commands
    /// share the same `user_aliases` as `[keybindings]` and the gestures — a button click sends
    /// `WM_COMMAND` with a synchronous `SendMessageW`, so the slot resolves against the version at
    /// the time of the press.
    pub command_bar: CommandBarLayout,
}

/// Builds the effective binding table by overriding the default table with `[keybindings]` of
/// `config.toml`.
///
/// The default is [`BINDINGS`](super::BINDINGS) with the `keyboard_layout` remapping
/// ([`layout_moves`](super::layout_moves), #1529) applied. If there is no `[keybindings]`, that is
/// returned as it is.
pub fn build_effective(config: &AppConfig) -> Effective {
    let mut table: Vec<Binding> = super::BINDINGS.to_vec();
    // Per-layout defaults (#1529). They are applied before `[keybindings]`, so the user's explicit
    // specification wins.
    let layout = KeyboardLayout::from_config_value(config.keyboard_layout.as_deref());
    for &(from, to) in super::layout_moves(layout) {
        for b in table.iter_mut().filter(|b| b.chord == from) {
            b.chord = to;
        }
    }

    // Build the incremental search trigger modifiers (#1380) directly from the config. The global
    // [`super::isearch_keys`] is not read here — `init_from_config` fixes this function's return
    // value before storing it into the global, so reading it would always give the default before
    // initialization (tests also call `build_effective` directly, without the global).
    let isearch_keys = IncrementalSearchKeys::from_config(config);
    // Remove the default bindings that fall into the reserved range (trigger modifiers + A-Z,
    // including the Ctrl+Alt band). Depending on the settings, the Ctrl+letter bindings of the
    // default table (for example Ctrl+K/M/D/B/O/U when forward="Ctrl" is given explicitly) would
    // otherwise become wholly unreachable.
    //
    // Among the removed bindings, those that were set aside from the `Shift` tier in #2585 are put
    // back to their pre-move chord if that chord does not hit a reservation
    // ([`super::LEGACY_SHIFT_FALLBACKS`]). A user who keeps choosing `Ctrl` has the `Shift` tier
    // free, so the assignments from before #2585 stay usable as they were. No warning is issued —
    // it is not a line the user wrote.
    let mut restored: Vec<Binding> = Vec::new();
    table.retain(|b| {
        if !parse::is_reserved_with(b.chord, isearch_keys) {
            return true;
        }
        log::info!(
            "incremental_search: removing the default binding {:?} because it falls into the reserved range of the trigger modifiers.",
            b.chord
        );
        if let Some(&(_, legacy)) = super::LEGACY_SHIFT_FALLBACKS
            .iter()
            .find(|(moved, _)| *moved == b.chord)
            && !parse::is_reserved_with(legacy, isearch_keys)
        {
            restored.push(Binding {
                chord: legacy,
                ..b.clone()
            });
        }
        false
    });
    table.extend(restored);

    let mut user_aliases: Vec<String> = Vec::new();

    if let Some(overrides) = config.keybindings.as_ref() {
        // It is a BTreeMap, so the key order is deterministic.
        let mut seen: Vec<(Chord, Option<Chord>)> = Vec::new();
        for (chord_str, entry) in overrides {
            // Sub-tables are applied by `apply_section` after all the flat values are layered
            // (#1351).
            let command_name = match entry {
                KeybindingEntry::Command(name) => name,
                KeybindingEntry::Section(_) => {
                    if section_scope(chord_str).is_none() {
                        log::warn!(
                            "keybindings: unknown section '[keybindings.{chord_str}]' (only list / tree). Ignoring this section."
                        );
                    }
                    continue;
                }
            };
            let (chord, then) = match parse::parse_key_sequence(chord_str) {
                Ok(c) => c,
                Err(msg) => {
                    log::warn!("keybindings: {msg} cannot be parsed. Ignoring this entry.");
                    continue;
                }
            };

            if seen.contains(&(chord, then)) {
                log::warn!(
                    "keybindings: chord '{chord_str}' duplicates an earlier chord. Overwriting with the later specification."
                );
            }
            seen.push((chord, then));

            let name = command_name.trim();
            if name.is_empty() {
                // Disable: remove the bindings of this (chord, then) from every scope.
                table.retain(|b| !(b.chord == chord && b.then == then));
                continue;
            }

            // Look up the built-in command name first, then the alias of a user-defined command
            // (#1344). The built-in comes first to use the same order as the word-space collision
            // check (`user_entries::resolve`), which lets the built-in win.
            let Some((scope, command)) = resolve_target(config, name, &mut user_aliases) else {
                log::warn!(
                    "keybindings: unknown command name '{name}' (chord '{chord_str}'). Falling back to the default."
                );
                continue;
            };

            if !key_sequence_allowed("keybindings", chord_str, chord, then, isearch_keys) {
                continue;
            }

            // A valid override: remove the default bindings of this (chord, then) from every
            // scope, then add one with the intrinsic scope.
            table.retain(|b| !(b.chord == chord && b.then == then));
            table.push(Binding {
                chord,
                scope,
                command,
                strict_scope: false,
                then,
            });
        }

        // The per-context sections (#1351). They are layered in the order list -> tree after the
        // flat values, so if they touch the same chord, the section wins.
        for section_scope in [Scope::List, Scope::Tree] {
            for (name, entry) in overrides {
                if let KeybindingEntry::Section(entries) = entry
                    && self::section_scope(name) == Some(section_scope)
                {
                    apply_section(
                        config,
                        &mut table,
                        section_scope,
                        entries,
                        isearch_keys,
                        &mut user_aliases,
                    );
                }
            }
        }
    }

    // Sweep the single strokes that collide with a two-stroke prefix exactly once, after all the
    // sections are layered.
    sweep_prefix_conflicts(&mut table);

    let gestures = resolve_gestures(config, &mut user_aliases);
    let double_clicks = resolve_double_clicks(config, &mut user_aliases);
    // Resolve last so that existing slot numbers do not change.
    let command_bar = commands::resolve_layout(config.command_bar.as_ref(), |name| {
        resolve_target(config, name, &mut user_aliases).map(|(_, id)| id)
    });

    Effective {
        table,
        user_aliases,
        gestures,
        double_clicks,
        command_bar,
    }
}

/// Looks up the scope from the name of a `[keybindings]` sub-table. `None` for anything other than
/// `list` / `tree`.
pub(super) fn section_scope(name: &str) -> Option<Scope> {
    match name.trim().to_ascii_lowercase().as_str() {
        "list" => Some(Scope::List),
        "tree" => Some(Scope::Tree),
        _ => None,
    }
}

/// The opposite side of `List` <-> `Tree`. `Any` has no opposite side.
pub(super) fn opposite_scope(scope: Scope) -> Scope {
    match scope {
        Scope::List => Scope::Tree,
        Scope::Tree => Scope::List,
        Scope::Any => Scope::Any,
    }
}

/// Removes from the table only the bindings of `chord` for `scope` (#1351). If the same chord has
/// an `Any` binding, it is re-pointed to the opposite scope and kept as `strict_scope` (this
/// preserves the invariant that `scoped` and `Any` do not coexist on the same chord).
///
/// Only bindings whose `(chord, then)` matches are targeted (a two-stroke sequence is a different
/// binding even when the first stroke is the same, #1351).
pub(super) fn remove_scope_binding(
    table: &mut Vec<Binding>,
    chord: Chord,
    then: Option<Chord>,
    scope: Scope,
) {
    table.retain(|b| !(b.chord == chord && b.then == then && b.scope == scope));
    let other = opposite_scope(scope);
    for b in table
        .iter_mut()
        .filter(|b| b.chord == chord && b.then == then && b.scope == Scope::Any)
    {
        b.scope = other;
        b.strict_scope = true;
    }
}

/// Warns and returns `false` if the first stroke is a reserved key or the second stroke is `Esc`
/// (used for canceling) (#1351).
///
/// The second stroke is not put through the reservation check ([`parse::is_reserved_with`]):
/// `Enter` / `Tab` / `Ctrl`+letter are keys that the special tier consumes first as single
/// strokes, but after a prefix dispatch picks them up as the second stroke.
fn key_sequence_allowed(
    label: &str,
    chord_str: &str,
    chord: Chord,
    then: Option<Chord>,
    isearch_keys: IncrementalSearchKeys,
) -> bool {
    if parse::is_reserved_with(chord, isearch_keys) {
        log::warn!(
            "{label}: chord '{chord_str}' is a reserved key, so the assignment does not take effect. Ignoring it."
        );
        return false;
    }
    if then.is_some_and(|t| t.key == VK_ESCAPE.0) {
        log::warn!(
            "{label}: the second-stroke Esc of chord '{chord_str}' is used for canceling, so the assignment does not take effect. Ignoring it."
        );
        return false;
    }
    true
}

/// Removes from the table the single-stroke bindings whose scope overlaps a two-stroke prefix
/// (#1351).
///
/// The prefix wins. For a two-stroke binding `(p, scope s)`, the single strokes with the same chord
/// as the first stroke `p` are handled as follows:
/// - If `s` is `Any`, they are removed for every scope.
/// - If `s` is `List` / `Tree`, the single stroke of that scope is removed, and an `Any` single
///   stroke is re-pointed to the opposite side and kept as `strict_scope`
///   ([`remove_scope_binding`]). A single stroke dedicated to the opposite side is kept.
///
/// It is called exactly once after all the sections are layered, so it does not depend on the order
/// written or on the BTreeMap iteration order (`"X"` < `"X K"`).
fn sweep_prefix_conflicts(table: &mut Vec<Binding>) {
    let prefixes: Vec<(Chord, Scope)> = table
        .iter()
        .filter(|b| b.then.is_some())
        .map(|b| (b.chord, b.scope))
        .collect();
    for (prefix, scope) in prefixes {
        let overlaps = |b: &Binding| {
            b.then.is_none()
                && b.chord == prefix
                && (scope == Scope::Any || b.scope == scope || b.scope == Scope::Any)
        };
        if !table.iter().any(overlaps) {
            continue;
        }
        log::warn!(
            "keybindings: '{}' is used as the first stroke of a two-stroke sequence, so removing the single-stroke assignment of the same key ({scope:?}).",
            parse::display_chord(prefix)
        );
        if scope == Scope::Any {
            table.retain(|b| !(b.then.is_none() && b.chord == prefix));
        } else {
            remove_scope_binding(table, prefix, None, scope);
        }
    }
}

/// Layers one section, `[keybindings.list]` / `[keybindings.tree]` (`section`), over the table
/// (#1351).
///
/// A chord in the section replaces only the scope of `section`. A command dedicated to the opposite
/// side, a reserved key, an unparsable chord and an unknown command name are each logged with
/// `log::warn!` and only that entry is ignored, as in the flat section.
fn apply_section(
    config: &AppConfig,
    table: &mut Vec<Binding>,
    section: Scope,
    entries: &std::collections::BTreeMap<String, String>,
    isearch_keys: IncrementalSearchKeys,
    user_aliases: &mut Vec<String>,
) {
    for (chord_str, command_name) in entries {
        let (chord, then) = match parse::parse_key_sequence(chord_str) {
            Ok(c) => c,
            Err(msg) => {
                log::warn!("keybindings.{section:?}: {msg} cannot be parsed. Ignoring this entry.");
                continue;
            }
        };

        let name = command_name.trim();
        if name.is_empty() {
            remove_scope_binding(table, chord, then, section);
            continue;
        }

        let Some((scope, command)) = resolve_target(config, name, user_aliases) else {
            log::warn!(
                "keybindings.{section:?}: unknown command name '{name}' (chord '{chord_str}'). Falling back to the default."
            );
            continue;
        };

        if scope != Scope::Any && scope != section {
            log::warn!(
                "keybindings.{section:?}: '{name}' is a {scope:?}-only command, so it cannot be assigned to this section (chord '{chord_str}'). Ignoring it."
            );
            continue;
        }

        if !key_sequence_allowed(
            &format!("keybindings.{section:?}"),
            chord_str,
            chord,
            then,
            isearch_keys,
        ) {
            continue;
        }

        remove_scope_binding(table, chord, then, section);
        table.push(Binding {
            chord,
            scope: section,
            command,
            strict_scope: true,
            then,
        });
    }
}

/// The effective gesture table made by layering `[mouse_gestures]` of `config.toml` over the
/// default (#1436).
///
/// An empty table if disabled (`mouse_gestures_enabled() == false`). `bindings` is layered over the
/// default table ([`DEFAULT_GESTURE_BINDINGS`]). An entry whose value is only whitespace removes
/// that gesture's assignment, and command name resolution uses [`resolve_target`], shared with
/// `[keybindings]` (the same alias of a user-defined command gets the same slot).
fn resolve_gestures(config: &AppConfig, aliases: &mut Vec<String>) -> Vec<(Gesture, usize)> {
    if !config.mouse_gestures_enabled() {
        return Vec::new();
    }

    let mut resolved: Vec<(Gesture, usize)> = Vec::new();

    for &(notation, command_name) in DEFAULT_GESTURE_BINDINGS {
        let gesture = Gesture::parse(notation).expect("default gesture notations are always valid");
        let Some((_, command)) = resolve_target(config, command_name, aliases) else {
            continue;
        };
        upsert_gesture(&mut resolved, gesture, command);
    }

    if let Some(overrides) = config
        .mouse_gestures
        .as_ref()
        .and_then(|c| c.bindings.as_ref())
    {
        for (notation, command_name) in overrides {
            let gesture = match Gesture::parse(notation) {
                Ok(g) => g,
                Err(msg) => {
                    log::warn!(
                        "mouse_gestures: '{notation}' cannot be parsed ({msg}). Ignoring this entry."
                    );
                    continue;
                }
            };

            let name = command_name.trim();
            if name.is_empty() {
                resolved.retain(|(g, _)| *g != gesture);
                continue;
            }

            let Some((_, command)) = resolve_target(config, name, aliases) else {
                log::warn!(
                    "mouse_gestures: unknown command name '{name}' (gesture '{notation}'). Ignoring it."
                );
                continue;
            };
            upsert_gesture(&mut resolved, gesture, command);
        }
    }

    resolved
}

/// Reflects (gesture, command) while keeping the same gesture in `resolved` to one entry.
/// If it already exists, the value is replaced (the later one wins); otherwise it is added.
fn upsert_gesture(resolved: &mut Vec<(Gesture, usize)>, gesture: Gesture, command: usize) {
    if let Some(slot) = resolved.iter().position(|(g, _)| *g == gesture) {
        resolved[slot].1 = command;
    } else {
        resolved.push((gesture, command));
    }
}

/// The effective double-click table resolved from `[navigation.double_click]` of `config.toml`
/// (#1737).
///
/// Resolves "modifier key notation -> command name" with [`parse::parse_modifiers`] and command
/// name resolution ([`resolve_target`], shared with `[keybindings]` / `[mouse_gestures]`). No
/// modifier (`"none"` / an empty string; [`parse::parse_modifiers`] gives `Ok(None)`) means "no
/// assignment", not "disable the assignment" — a double click on an item without a modifier keeps
/// open / navigate as the default action, and this setting only **adds** per-modifier assignments
/// on top of it, so there is nothing to assign to. A command whose resolved scope is
/// [`Scope::Tree`] is ignored (a double click is an entry point only for the list, so a command
/// dedicated to the tree can never work).
fn resolve_double_clicks(config: &AppConfig, aliases: &mut Vec<String>) -> Vec<(Modifiers, usize)> {
    let mut resolved: Vec<(Modifiers, usize)> = Vec::new();

    let Some(overrides) = config
        .navigation
        .as_ref()
        .and_then(|c| c.double_click.as_ref())
    else {
        return resolved;
    };

    for (notation, command_name) in overrides {
        let mods = match parse::parse_modifiers(notation) {
            Ok(Some(m)) => m,
            Ok(None) => {
                log::warn!(
                    "navigation.double_click: '{notation}' has no modifier, so the assignment cannot take effect. Ignoring it."
                );
                continue;
            }
            Err(msg) => {
                log::warn!(
                    "navigation.double_click: '{notation}' cannot be parsed ({msg}). Ignoring this entry."
                );
                continue;
            }
        };

        let name = command_name.trim();
        if name.is_empty() {
            continue;
        }

        let Some((scope, command)) = resolve_target(config, name, aliases) else {
            log::warn!(
                "navigation.double_click: unknown command name '{name}' (modifier '{notation}'). Ignoring it."
            );
            continue;
        };

        if scope == Scope::Tree {
            log::warn!(
                "navigation.double_click: '{name}' is a tree-only command, so it cannot be assigned to a double click in the list (modifier '{notation}'). Ignoring it."
            );
            continue;
        }

        if let Some(slot) = resolved.iter().position(|(m, _)| *m == mods) {
            // The table is a `BTreeMap`, so iteration is in the lexical order of the notation, not
            // in the order written. The user cannot predict which one remains, so this is reported
            // instead of silently overwriting.
            log::warn!(
                "navigation.double_click: '{notation}' is the same modifier combination as another notation. Overwriting with '{name}'."
            );
            resolved[slot].1 = command;
        } else {
            resolved.push((mods, command));
        }
    }

    resolved
}

/// Decides (scope, command id) from a command name. `None` if it cannot be looked up.
///
/// If it hits a user-defined command (#1344), it is registered in `aliases` and the
/// [`menu::USER_ALIAS_CMD_FIRST`] band id of that slot is returned. **Even if the same alias is
/// assigned to several chords, there is one slot** (with separate slots, several ids would point to
/// the same command and the return values of `command_for` could not be compared with each other).
///
/// The scope is [`Scope::Any`]. Whether a user-defined command can run is decided not by which
/// side has the focus but by whether the values of the argument macros are available
/// (`UserCommandController` decides it at launch and shows the reason in a toast).
fn resolve_target(
    config: &AppConfig,
    name: &str,
    aliases: &mut Vec<String>,
) -> Option<(Scope, usize)> {
    if let Some(command) = super::command_for_name(name) {
        return Some((command.scope, command.id));
    }

    let entry = user_entries::find_by_alias(config, name)?;
    if let Some(slot) = aliases.iter().position(|a| *a == entry.alias) {
        return Some((Scope::Any, menu::USER_ALIAS_CMD_FIRST + slot));
    }
    if aliases.len() >= menu::USER_ALIAS_CMD_CAPACITY {
        log::warn!(
            "keybindings / mouse_gestures / command_bar: assignments to user-defined commands exceeded the limit ({}). Ignoring '{name}'.",
            menu::USER_ALIAS_CMD_CAPACITY
        );
        return None;
    }
    aliases.push(entry.alias);
    Some((Scope::Any, menu::USER_ALIAS_CMD_FIRST + aliases.len() - 1))
}

#[cfg(test)]
mod tests {
    use super::super::{Binding, Chord, Modifiers, Scope, command_for_in};
    use crate::domain::config::{AppConfig, KeybindingEntry, UserCommandConfig};
    use crate::presentation::components::menu;
    use crate::presentation::keyboard::constants::*;
    use std::collections::BTreeMap;

    /// A thin wrapper for tests that look only at the binding table ([`super::build_effective`]
    /// also returns the alias table since #1344).
    fn build_effective(config: &AppConfig) -> Vec<Binding> {
        super::build_effective(config).table
    }

    /// A helper that builds an AppConfig from a keybindings map.
    fn config_with(pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            keybindings: Some(keybindings(pairs)),
            ..Default::default()
        }
    }

    fn keybindings(pairs: &[(&str, &str)]) -> BTreeMap<String, KeybindingEntry> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect()
    }

    /// A string -> string map (for `[mouse_gestures]` / `[navigation.double_click]`).
    fn string_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// A helper that builds an AppConfig with user-defined commands that have aliases (#1344).
    fn config_with_user_commands(pairs: &[(&str, &str)], user: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            keybindings: Some(keybindings(pairs)),
            user_commands: Some(
                user.iter()
                    .map(|(display, alias)| UserCommandConfig {
                        name: Some(display.to_string()),
                        alias: Some(alias.to_string()),
                        program: Some("tool.exe".to_string()),
                        ..Default::default()
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn no_config_returns_defaults() {
        let table = build_effective(&AppConfig::default());
        assert_eq!(table.len(), super::super::BINDINGS.len());
    }

    #[test]
    fn override_rebinds_chord_to_new_command() {
        // Assign new_folder to J (the virtual key code of 'J' is the same as the ASCII capital).
        let table = build_effective(&config_with(&[("J", "new_folder")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(b'J' as u16), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        // The default K -> new_folder remains (a different chord was not touched).
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// An assignment dedicated to `Shift` is intercepted and reaches dispatch (#1494).
    ///
    /// When it was found in #1381 the situation was the reverse: the intercept check picked up
    /// `Shift` bindings indiscriminately, so **the plain key was swallowed as collateral**
    /// (assigning `Shift+F` also intercepted the plain `F` and it was swallowed at the forwarding
    /// destination. A letter that is unbound does nothing in the list or the tree anyway — there is
    /// no jump to the first character, #2348 — so no difference shows on screen, but for a
    /// non-letter it takes away the control's default for the plain key). Splitting off the `Shift`
    /// lane fixed it, so the same shape as the `Ctrl` version (below) is pinned here too. Mixing it
    /// back into [`intercept_in_view_of`](super::super::intercept_in_view_of) without splitting the
    /// lane makes this fail.
    #[test]
    fn binding_a_shift_only_chord_reaches_dispatch_without_swallowing_the_plain_key() {
        use super::super::{intercept_in_view_of, intercept_shift_in_view_of};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F8;
        // `Shift`+letter is reserved for the incremental search (#2585), so an assignment dedicated
        // to `Shift` is checked on `F8`, which is not a letter. By default `F8` is a free key that
        // is on neither lane.
        assert!(!intercept_in_view_of(
            super::super::BINDINGS,
            VK_F8.0,
            Scope::List
        ));
        assert!(!intercept_shift_in_view_of(
            super::super::BINDINGS,
            VK_F8.0,
            Scope::List
        ));

        let table = build_effective(&config_with(&[("Shift+F8", "toggle-hidden")]));
        // With Shift pressed it is intercepted, and dispatch at the forwarding destination can look
        // up the command.
        assert!(intercept_shift_in_view_of(&table, VK_F8.0, Scope::List));
        assert_eq!(
            command_for_in(&table, Chord::shift(VK_F8.0), Scope::List),
            Some(menu::IDM_VIEW_SHOW_HIDDEN)
        );
        // The plain `F8` stays unbound and is not intercepted either (it passes through to the
        // control's default).
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F8.0), Scope::List),
            None
        );
        assert!(!intercept_in_view_of(&table, VK_F8.0, Scope::List));
    }

    /// A key that has a binding on the plain side is picked up by the no-modifier lane even when
    /// the `Shift` tier has an assignment (#1494).
    ///
    /// If the no-modifier lane is changed into a form that "looks up only when `Shift` is not
    /// pressed", then with only `K` (New Folder) assigned, `Shift+K` passes through before the
    /// intercept and never reaches the modifier fallback of [`command_for_in`]. The default
    /// table's `Shift+C` / `Shift+M` and the like survive thanks to this lane, and the `Shift` lane
    /// takes effect only **when the plain key is free**.
    #[test]
    fn plain_lane_still_covers_the_shift_step_of_a_bound_key() {
        use super::super::{intercept_in_view_of, intercept_shift_in_view_of};
        // `K` has only the no-modifier binding (`Shift+K` is the same command through the modifier
        // fallback).
        assert!(intercept_in_view_of(
            super::super::BINDINGS,
            KEY_K,
            Scope::List
        ));
        assert!(!intercept_shift_in_view_of(
            super::super::BINDINGS,
            KEY_K,
            Scope::List
        ));
        assert_eq!(
            command_for_in(super::super::BINDINGS, Chord::shift(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// An assignment dedicated to `Ctrl` is intercepted and reaches dispatch (#1574).
    ///
    /// The intercept check used to exclude `Ctrl` bindings indiscriminately, so an assignment such
    /// as `Ctrl+F6`, where **the key has no non-`Ctrl` binding**, was not intercepted and just
    /// passed through to the control's default (it does not hit `is_reserved` either, so no warning
    /// appears at startup).
    ///
    /// It also checks that **the plain key is not swallowed as collateral** (the counterpart of
    /// `binding_a_shift_only_chord_reaches_dispatch_without_swallowing_the_plain_key`). Fixing it
    /// by mixing `Ctrl` bindings into `intercept_in_view_of` without splitting the lane makes this
    /// fail.
    #[test]
    fn binding_a_ctrl_only_chord_reaches_dispatch_without_swallowing_the_plain_key() {
        use super::super::{intercept_ctrl_in_view_of, intercept_in_view_of};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F7;
        // By default `F7` is a free key that is on neither lane. `F6` became the default key of
        // `focus-other-pane` in #1404, so the representative unbound key was moved to `F7`.
        assert!(!intercept_in_view_of(
            super::super::BINDINGS,
            VK_F7.0,
            Scope::List
        ));
        assert!(!intercept_ctrl_in_view_of(
            super::super::BINDINGS,
            VK_F7.0,
            Scope::List
        ));

        let table = build_effective(&config_with(&[("Ctrl+F7", "toggle-hidden")]));
        // With Ctrl pressed it is intercepted, and dispatch at the forwarding destination can look
        // up the command.
        assert!(intercept_ctrl_in_view_of(&table, VK_F7.0, Scope::List));
        assert_eq!(
            command_for_in(&table, Chord::ctrl(VK_F7.0), Scope::List),
            Some(menu::IDM_VIEW_SHOW_HIDDEN)
        );
        // The plain `F7` stays unbound and is not intercepted either (it passes through to the
        // control's default).
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F7.0), Scope::List),
            None
        );
        assert!(!intercept_in_view_of(&table, VK_F7.0, Scope::List));
    }

    /// `F11` can be picked up again (the migration path of #1531). When the preview was unified
    /// into `F3`, `F11` left both the reserved set and the default bindings, so a user who wants to
    /// keep the old habit can restore it by writing one line. If it were still reserved, this
    /// override would be rejected by `is_reserved` and never enter the table.
    #[test]
    fn f11_can_be_rebound_to_preview() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
        let table = build_effective(&config_with(&[("F11", "preview")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F11.0), Scope::List),
            Some(menu::IDM_VIEW_PREVIEW)
        );
    }

    #[test]
    fn override_replaces_existing_chord_meaning() {
        // Replace K with new_file. K -> new_folder goes away and K becomes new_file.
        let table = build_effective(&config_with(&[("K", "new_file")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_FILE_NEW)
        );
    }

    #[test]
    fn empty_value_unbinds_chord() {
        let table = build_effective(&config_with(&[("D", "")]));
        // The delete binding of D goes away. The delete binding of the Delete key is a different
        // chord, so it remains.
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::List),
            None
        );
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_DELETE.0), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
    }

    /// A command without a default key can be assigned (#1530).
    ///
    /// Before #1530 `toggle-hidden` was not listed in `COMMAND_CATALOG`, so even if this setting
    /// was written it was discarded as an "unknown command name" with a warning in the log.
    #[test]
    fn commands_without_a_default_key_can_be_bound() {
        let table = build_effective(&config_with(&[
            ("H", "toggle-hidden"),
            ("Shift+F5", "batch-rename"),
        ]));
        // The scope is declared `Any`, so it works whichever of the list and the tree has the
        // focus.
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for_in(&table, Chord::plain(b'H' as u16), scope),
                Some(menu::IDM_VIEW_SHOW_HIDDEN),
                "H does not resolve to show-hidden-files in {scope:?}"
            );
        }
        // An assignment dedicated to Shift is settled by exact match (it does not fall to the plain
        // F5 = refresh). `Shift`+letter is reserved for the incremental search (#2585), so it is
        // checked with `Shift+F5`.
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F5;
        assert_eq!(
            command_for_in(&table, Chord::shift(VK_F5.0), Scope::List),
            Some(menu::IDM_BATCH_RENAME)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F5.0), Scope::List),
            Some(menu::IDM_VIEW_REFRESH),
            "the default F5 (refresh) is intact"
        );
    }

    #[test]
    fn unknown_command_keeps_default() {
        // An unknown command name -> that chord stays at its default.
        let table = build_effective(&config_with(&[("K", "does_not_exist")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    #[test]
    fn unparseable_chord_is_ignored() {
        // An unparsable chord -> ignored. The other defaults are intact.
        let table = build_effective(&config_with(&[("Alt+Nope", "delete")]));
        assert_eq!(table.len(), super::super::BINDINGS.len());
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_C), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
    }

    #[test]
    fn reserved_chord_is_rejected() {
        // An assignment to a reserved key (S) is ignored, and S is not bound.
        let table = build_effective(&config_with(&[("S", "delete")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_S), Scope::List),
            None
        );
    }

    /// An assignment to a key of the pass-through set (arrows / `PageUp` / `PageDown` / `F10`)
    /// enters the effective table and **is intercepted by the exact-match lane** (#1575).
    ///
    /// A bare `PageUp` used to be discarded as reserved, and the arrows and `F10` entered the table
    /// but were on no lane and never arrived. Here it checks not only that "it enters the table"
    /// but also that [`intercept_exact_in_view_of`] can look it up — nothing happens if it enters
    /// the table but is not looked up, and that was the very symptom of #1575.
    #[test]
    fn pass_through_keys_can_be_bound_and_are_intercepted() {
        use super::super::intercept_exact_in_view_of;
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F10, VK_LEFT, VK_PRIOR};
        let table = build_effective(&config_with(&[
            ("Left", "go-up"),
            ("PageUp", "delete"),
            ("F10", "toggle-hidden"),
        ]));
        for (chord, command) in [
            (Chord::plain(VK_LEFT.0), menu::IDM_NAV_UP),
            (Chord::plain(VK_PRIOR.0), menu::IDM_EDIT_DELETE),
            (Chord::plain(VK_F10.0), menu::IDM_VIEW_SHOW_HIDDEN),
        ] {
            assert_eq!(
                command_for_in(&table, chord, Scope::List),
                Some(command),
                "{chord:?} is not in the effective table"
            );
            assert!(
                intercept_exact_in_view_of(&table, chord, Scope::List),
                "{chord:?} cannot be looked up in the exact-match lane (it is not intercepted and just passes through)"
            );
        }
        // Ctrl+PageUp (the default of tab operations) is intact.
        assert_eq!(
            command_for_in(&table, Chord::ctrl(VK_PRIOR.0), Scope::List),
            Some(menu::IDM_TAB_PREV)
        );
    }

    /// Keys of the pass-through set are taken **only when the modifiers being pressed match
    /// exactly** (#1575).
    ///
    /// An ordinary command key is intercepted by a per-vkey lane, so it also catches "modifier
    /// tiers that were not assigned" such as `Shift+↑`. Carrying the same property over to the
    /// arrows would lose the range selection of `Shift+↑` the moment `Up` is assigned, so only this
    /// lane is exact-match. A mutation that swaps `intercept_exact_in_view_of` for
    /// `intercept_in_view_of` fails here.
    #[test]
    fn binding_an_arrow_does_not_swallow_its_other_modifier_steps() {
        use super::super::intercept_exact_in_view_of;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_UP;
        let table = build_effective(&config_with(&[("Up", "go-up")]));
        assert!(intercept_exact_in_view_of(
            &table,
            Chord::plain(VK_UP.0),
            Scope::List
        ));
        // Shift+↑ (range selection) / Ctrl+↑ are not intercepted = they stay at the control's
        // default.
        for chord in [Chord::shift(VK_UP.0), Chord::ctrl(VK_UP.0)] {
            assert!(
                !intercept_exact_in_view_of(&table, chord, Scope::List),
                "{chord:?} must not be taken as well"
            );
        }
    }

    /// Keys of the pass-through set are decided by **exact match on the `Alt` tier too** (#1575; a
    /// point raised in the review of PR#1602).
    ///
    /// An `Alt` combination goes through the `WM_SYSKEYDOWN` route, so it used to be picked up by
    /// [`intercept_alt_in_view`], which works per vkey and is blind to scope. Left like that, the
    /// promise "exactly the chord that was written, only on the side that has the focus" **breaks
    /// only on the `Alt` tier** — even if only `Alt+PageUp` is assigned, the modifier fallback of
    /// [`command_for_in`] makes `Shift+Alt+PageUp` the same command, and a List-only assignment
    /// swallows the same key on the tree side too.
    ///
    /// The default history navigation (`Alt+←` / `Alt+→`) is `Scope::Any`, so it can be looked up
    /// by exact match = intact.
    #[test]
    fn binding_an_alt_pass_through_chord_stays_exact() {
        use super::super::{intercept_alt_in_view_of, intercept_exact_in_view_of};
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_PRIOR};
        let table = build_effective(&config_with(&[("Alt+PageUp", "mark-invert")]));
        let alt_pgup = Chord {
            key: VK_PRIOR.0,
            ctrl: false,
            shift: false,
            alt: true,
        };
        assert!(intercept_exact_in_view_of(&table, alt_pgup, Scope::List));
        // The tier with Shift added is unbound. The exact-match lane does not look it up (the
        // per-vkey Alt lane does).
        let shift_alt_pgup = Chord {
            shift: true,
            ..alt_pgup
        };
        assert!(
            !intercept_exact_in_view_of(&table, shift_alt_pgup, Scope::List),
            "Shift+Alt+PageUp must not be taken as well"
        );
        assert!(
            intercept_alt_in_view_of(&table, VK_PRIOR.0, Scope::List),
            "the per-vkey Alt lane would look it up (= it must not be handed to that lane)"
        );
        // It is a List-only command, so the tree side passes through.
        assert!(
            !intercept_exact_in_view_of(&table, alt_pgup, Scope::Tree),
            "Alt+PageUp on the tree side must not be taken"
        );
        // The default history navigation (Scope::Any) can be looked up by exact match = intact.
        assert!(intercept_exact_in_view_of(
            &table,
            Chord::alt(VK_LEFT.0),
            Scope::Tree
        ));
    }

    /// The intercept of pass-through set keys is decided by **exact match on the scope too**
    /// (#1575).
    ///
    /// Even if `Left` is assigned to a list-only command, the tree's `←` (collapse) survives. The
    /// other lanes do not look at the scope (`intercept_in_view` looks only at the vkey), so this
    /// property is specific to this lane. Losing an arrow hurts by an order of magnitude more, so
    /// only this lane is made strict.
    #[test]
    fn binding_an_arrow_in_one_scope_leaves_the_other_scope_alone() {
        use super::super::intercept_exact_in_view_of;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_LEFT;
        // `mark-invert` is a command with the List-only scope.
        let table = build_effective(&config_with(&[("Left", "mark-invert")]));
        assert!(intercept_exact_in_view_of(
            &table,
            Chord::plain(VK_LEFT.0),
            Scope::List
        ));
        assert!(
            !intercept_exact_in_view_of(&table, Chord::plain(VK_LEFT.0), Scope::Tree),
            "the tree's ← must not be taken"
        );
    }

    /// An assignment of `Shift+Q` is ignored by default because it falls into the reserved band of
    /// the incremental search trigger modifiers, and it enters the effective table if the trigger
    /// modifiers are changed (#2585).
    ///
    /// It used to be a test of the fixed reservation "GlobalKeyHandler holds it without going
    /// through the table" (category B of `is_reserved_with`). #2585 removed that hard-coded
    /// handling, so the only ground for the reservation is now the trigger modifiers — unless it is
    /// checked that the chord enters under a setting without the trigger modifier, a revival of the
    /// fixed reservation would go unnoticed.
    #[test]
    fn shift_q_follows_the_isearch_reservation_only() {
        let table = build_effective(&config_with(&[("Shift+Q", "copy")]));
        // Check that no row for Shift+Q enters the effective table itself (`command_for_in` makes
        // an unbound chord with a modifier fall back to the bare key, so the lookup result cannot
        // decide it).
        assert!(!table.iter().any(|b| b.chord == Chord::shift(KEY_Q)));
        // The default of a bare Q (the bookmark toggle) is unchanged.
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_Q), Scope::List),
            Some(menu::IDM_TOGGLE_REGISTERED_FOLDER)
        );

        let table = build_effective(&config_with_isearch_forward("Alt", &[("Shift+Q", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_Q), Scope::List),
            Some(menu::IDM_EDIT_COPY),
            "Shift+Q can be assigned if the trigger modifier is Alt"
        );
    }

    #[test]
    fn scope_specific_command_lands_in_its_scope() {
        // Assign tree_info to O -> effective in the tree, not in the list.
        let table = build_effective(&config_with(&[("O", "tree_info")]));
        let o = b'O' as u16;
        assert_eq!(
            command_for_in(&table, Chord::plain(o), Scope::Tree),
            Some(menu::IDM_TREE_INFO)
        );
        assert_eq!(command_for_in(&table, Chord::plain(o), Scope::List), None);
    }

    #[test]
    fn same_command_on_multiple_chords() {
        // Assign delete to B in addition to D (the default). Both work.
        let table = build_effective(&config_with(&[("B", "delete")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_B), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
    }

    // ===== Naming user-defined commands (#1344) =====

    /// A registration named by its alias is bound as an id in the named band.
    #[test]
    fn a_user_command_alias_binds_to_the_alias_band() {
        let config = config_with_user_commands(&[("B", "winmerge")], &[("差分", "winmerge")]);
        let effective = super::build_effective(&config);

        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List),
            Some(menu::USER_ALIAS_CMD_FIRST)
        );
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
    }

    /// **It points to the same registration after reordering** (the crux of #1344).
    ///
    /// If the binding value were `USER_CMD_FIRST + index` (the launcher's order), the moment the
    /// registrations are swapped in the settings dialog the same key would launch a different
    /// command. The effective table is built once at startup and left as it is, so baking the order
    /// in here could not be fixed. What a slot points to is the alias string, so the id does not
    /// change when the order changes.
    #[test]
    fn reordering_the_registrations_does_not_change_the_binding() {
        let before = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge")],
            &[("差分", "winmerge"), ("端末", "term")],
        ));
        let after = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge")],
            // Reordered: winmerge moves from index 0 to 1.
            &[("端末", "term"), ("差分", "winmerge")],
        ));

        assert_eq!(before.user_aliases, after.user_aliases);
        assert_eq!(
            command_for_in(&before.table, Chord::plain(KEY_B), Scope::List),
            command_for_in(&after.table, Chord::plain(KEY_B), Scope::List),
        );
    }

    /// The built-in command name is looked up first, and a user-defined command cannot cut in on a
    /// built-in one.
    ///
    /// `user_entries::resolve` drops aliases that collide with a built-in name, so `find_by_alias`
    /// does not return them either, but the order itself is pinned here too (loosening only one of
    /// the two would make them disagree).
    #[test]
    fn builtin_names_win_over_user_aliases() {
        let config = config_with_user_commands(&[("B", "copy")], &[("横取り", "copy")]);
        let effective = super::build_effective(&config);

        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
        assert!(effective.user_aliases.is_empty());
    }

    /// Even if the same alias is assigned to several chords, there is one slot.
    ///
    /// With separate slots, two ids would point to the same registration and the return values of
    /// `command_for` could not be compared with each other ("are this key and that key the same
    /// command?" could not be decided).
    #[test]
    fn one_alias_takes_one_slot_however_many_chords_point_at_it() {
        let effective = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge"), ("Shift+B", "winmerge")],
            &[("差分", "winmerge")],
        ));

        assert_eq!(effective.user_aliases.len(), 1);
        let id = Some(menu::USER_ALIAS_CMD_FIRST);
        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List),
            id
        );
        assert_eq!(
            command_for_in(&effective.table, Chord::shift(KEY_B), Scope::List),
            id
        );
    }

    /// An alias that is not adopted (malformed) cannot be used for naming either, and that chord
    /// stays at its default.
    #[test]
    fn an_unusable_alias_keeps_the_default_binding() {
        let effective = super::build_effective(&config_with_user_commands(
            &[("K", "My Tool")],
            &[("登録", "My Tool")],
        ));

        assert_eq!(
            command_for_in(&effective.table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert!(effective.user_aliases.is_empty());
    }

    /// Naming works in both the tree and the list (`Scope::Any`).
    #[test]
    fn a_user_command_binding_works_in_every_focus() {
        let effective = super::build_effective(&config_with_user_commands(
            &[("B", "winmerge")],
            &[("差分", "winmerge")],
        ));

        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for_in(&effective.table, Chord::plain(KEY_B), scope),
                Some(menu::USER_ALIAS_CMD_FIRST),
                "{scope:?}"
            );
        }
    }

    #[test]
    fn overriding_a_chord_redefines_all_scopes() {
        // By default I is info in the list and tree_info in the tree. Replacing I with copy
        // removes the I bindings of both scopes and I becomes copy (Any) (a known limitation).
        let table = build_effective(&config_with(&[("I", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_I), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_I), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );
    }

    // --- Per-layout defaults (#1529) ---

    fn config_with_layout(layout: Option<&str>, pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            keyboard_layout: layout.map(str::to_string),
            keybindings: (!pairs.is_empty()).then(|| keybindings(pairs)),
            ..Default::default()
        }
    }

    fn as_tuples(table: &[Binding]) -> Vec<(Chord, Scope, usize)> {
        table
            .iter()
            .map(|b| (b.chord, b.scope, b.command))
            .collect()
    }

    /// JIS, unset and unknown values give the default table itself (no remapping). Pins that the
    /// default is not silently changed for a layout other than JIS.
    #[test]
    fn jis_unset_and_unknown_layouts_keep_the_default_table() {
        for layout in [None, Some("jis"), Some("de")] {
            let table = build_effective(&config_with_layout(layout, &[]));
            assert_eq!(
                as_tuples(&table),
                as_tuples(super::super::BINDINGS),
                "{layout:?}"
            );
        }
    }

    /// On US, pinning moves from `^` (`VK_OEM_7` = the US `'`) to `=` (the same physical position
    /// as the JIS `^`), and `VK_OEM_7` becomes free. The intercept is also derived from the
    /// remapped table.
    #[test]
    fn us_layout_moves_pin_folder_to_equal() {
        use super::super::intercept_in_view_of;
        let table = build_effective(&config_with_layout(Some("us"), &[]));
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for_in(&table, Chord::plain(KEY_EQUAL), scope),
                Some(menu::IDM_PIN_FOLDER),
                "{scope:?}"
            );
            assert_eq!(
                command_for_in(&table, Chord::plain(KEY_CARET), scope),
                None,
                "{scope:?}"
            );
        }
        assert!(intercept_in_view_of(&table, KEY_EQUAL, Scope::List));
        assert!(!intercept_in_view_of(&table, KEY_CARET, Scope::List));
        // The `Shift` tier follows to the remapping destination too (the ground for the statement
        // in keyboard.md that "on US `Shift+=` is taken and `Shift+^` is free").
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_EQUAL), Scope::List),
            Some(menu::IDM_PIN_FOLDER)
        );
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_CARET), Scope::List),
            None
        );
        // The remapping is only the one pin row. The other bindings are the same as the default
        // table.
        let jis = as_tuples(super::super::BINDINGS);
        let us = as_tuples(&table);
        assert_eq!(jis.len(), us.len());
        let changed: Vec<_> = jis.iter().zip(&us).filter(|(a, b)| a != b).collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
    }

    /// A remapping destination must be unused with every modifier in the default table, and must
    /// not be a reserved key. If a default is added to `=` in the future, this fails before two
    /// commands compete for the same key on US.
    #[test]
    fn layout_move_targets_are_unused_in_the_default_table() {
        use super::super::{BINDINGS, intercept_in_view_of, layout_moves, parse};
        use crate::domain::config::KeyboardLayout;
        for layout in [KeyboardLayout::Jis, KeyboardLayout::Us] {
            for &(from, to) in layout_moves(layout) {
                assert!(
                    BINDINGS.iter().any(|b| b.chord == from),
                    "{layout:?}: the remapping source {from:?} is not in the default table"
                );
                assert!(
                    !BINDINGS.iter().any(|b| b.chord.key == to.key),
                    "{layout:?}: the virtual key of the remapping destination {to:?} is used in the default table"
                );
                assert!(
                    !intercept_in_view_of(BINDINGS, to.key, Scope::List),
                    "{layout:?}"
                );
                assert!(
                    !parse::is_reserved(to),
                    "{layout:?}: {to:?} is a reserved key"
                );
            }
        }
    }

    /// An explicit `[keybindings]` specification is layered after the remapping, so the user's
    /// specification wins.
    #[test]
    fn user_keybindings_win_over_the_layout_move() {
        // Disabling `=` leaves no pin key even on US.
        let table = build_effective(&config_with_layout(Some("us"), &[("=", "")]));
        assert!(
            !table.iter().any(|b| b.command == menu::IDM_PIN_FOLDER),
            "{:?}",
            as_tuples(&table)
        );
        // Writing it back to `^` (VK_OEM_7) makes it look up on that key too.
        let table = build_effective(&config_with_layout(Some("us"), &[("^", "pin-folder")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_CARET), Scope::List),
            Some(menu::IDM_PIN_FOLDER)
        );
        // Assigning `=` to a different command makes that one win.
        let table = build_effective(&config_with_layout(Some("us"), &[("=", "copy")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_EQUAL), Scope::List),
            Some(menu::IDM_EDIT_COPY)
        );
    }

    // ===== Incremental search trigger modifiers (#1380) =====

    fn config_with_isearch_forward(forward: &str, pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            incremental_search: Some(crate::domain::config::IncrementalSearchConfig {
                forward: Some(forward.to_string()),
                backward: None,
                match_mode: None,
            }),
            keybindings: (!pairs.is_empty()).then(|| keybindings(pairs)),
            ..Default::default()
        }
    }

    // ===== Mouse gestures (#1436) =====

    fn config_with_gestures(pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            mouse_gestures: Some(crate::domain::config::MouseGestureConfig {
                enabled: None,
                on_items: None,
                bindings: Some(string_map(pairs)),
            }),
            ..Default::default()
        }
    }

    /// The default effective table (the forward direction is `Shift` since #2585) has no
    /// `Shift`+letter binding at all, and the set-aside destinations `Ctrl+K/M/D/B/O/U` are in it
    /// as they are. Non-letter `Shift+F4` / `Shift+Delete` and bare letters are not caught as
    /// collateral.
    #[test]
    fn default_isearch_keeps_ctrl_letter_defaults_and_no_shift_letters() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_F4};

        let table = build_effective(&AppConfig::default());
        for key in KEY_A..=KEY_Z {
            assert!(
                !table.iter().any(|b| b.chord == Chord::shift(key)),
                "Shift+{} remains in the default effective table (the reserved band of the incremental search)",
                char::from(key as u8)
            );
        }
        for (&(moved, _), command) in super::super::LEGACY_SHIFT_FALLBACKS.iter().zip([
            menu::IDM_TRANSFER_REGISTERED_COPY,
            menu::IDM_TRANSFER_REGISTERED_MOVE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
            menu::IDM_PANE_SYNC_FROM_OTHER,
            menu::IDM_TOOLS_USER_COMMANDS,
        ]) {
            assert_eq!(
                command_for_in(&table, moved, Scope::List),
                Some(command),
                "{moved:?} is not in effect as a set-aside destination"
            );
        }
        assert!(table.iter().any(|b| b.chord == Chord::shift(VK_F4.0)));
        assert!(table.iter().any(|b| b.chord == Chord::shift(VK_DELETE.0)));
        for key in [KEY_C, KEY_D, KEY_L, KEY_M, KEY_O, KEY_X] {
            assert!(
                table.iter().any(|b| b.chord == Chord::plain(key)),
                "the bare {} disappeared as collateral",
                char::from(key as u8)
            );
        }
    }

    /// A user who set `forward = "Ctrl"` explicitly (the config migration of #2585): the set-aside
    /// destination `Ctrl`+letter hits the reservation and is removed, and instead the pre-move
    /// `Shift+C/M/D/L/O/X` come back with the same commands.
    ///
    /// It fails when the restoration is forgotten (only this user loses the keys of 6 commands),
    /// when the restoration destination is mixed up, or when the restoration beats the user's
    /// `[keybindings]` (the restoration is part of the default, and the user's lines should be
    /// layered over it afterwards).
    #[test]
    fn explicit_ctrl_forward_restores_legacy_shift_defaults() {
        let table = build_effective(&config_with_isearch_forward("Ctrl", &[]));
        for &(moved, legacy) in super::super::LEGACY_SHIFT_FALLBACKS {
            assert!(
                !table.iter().any(|b| b.chord == moved),
                "{moved:?} is in the reserved band of the Ctrl trigger modifier, so it should be removed"
            );
            let expected = command_for_in(super::super::BINDINGS, moved, Scope::List);
            assert!(
                expected.is_some(),
                "precondition: {moved:?} is in the default table"
            );
            assert_eq!(
                command_for_in(&table, legacy, Scope::List),
                expected,
                "the pre-move command is not back on {legacy:?}"
            );
        }
        // The List-only transfer comes back together with its scope (in the tree it falls to the
        // copy of C, the same as before #2585).
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_C), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );

        // The user's lines are layered after the restored defaults.
        let table = build_effective(&config_with_isearch_forward(
            "Ctrl",
            &[("Shift+C", "new_file")],
        ));
        assert_eq!(
            command_for_in(&table, Chord::shift(KEY_C), Scope::List),
            Some(menu::IDM_FILE_NEW)
        );
    }

    /// For a user who set `forward = "Ctrl"` explicitly, the 10 `Ctrl`+letter keys handed out in
    /// #2587 also hit the reservation and are removed, and they go back nowhere (they are newly
    /// created, not set aside, so there is no restoration destination). `Ctrl+Z` / `Ctrl+Y` are
    /// removed too, so this user's Undo / Redo come from the menu and the palette (`Z` / `Y` were
    /// dropped in #2586).
    ///
    /// It fails when any of the 10 is put in [`super::super::LEGACY_SHIFT_FALLBACKS`] and moved
    /// back to the `Shift` tier (`Shift`+letter is not reserved in this setting, so it would take
    /// effect), or when the removal of the reservation is missed.
    #[test]
    fn explicit_ctrl_forward_drops_a4_defaults_without_fallback() {
        const A4: [u16; 10] = [
            KEY_A, KEY_C, KEY_F, KEY_L, KEY_T, KEY_V, KEY_W, KEY_X, KEY_Y, KEY_Z,
        ];
        let defaults = build_effective(&AppConfig::default());
        let table = build_effective(&config_with_isearch_forward("Ctrl", &[]));
        for key in A4 {
            let name = char::from(key as u8);
            let Some(command) = defaults
                .iter()
                .find(|b| b.chord == Chord::ctrl(key))
                .map(|b| b.command)
            else {
                panic!("precondition: Ctrl+{name} is in the default effective table");
            };
            assert!(
                !table.iter().any(|b| b.chord == Chord::ctrl(key)),
                "Ctrl+{name} is in the reserved band of the Ctrl trigger modifier, so it should be removed"
            );
            // The chords that command has are only those that were in the default table other than
            // Ctrl+letter (`Ctrl+Insert` for the `new-tab` of `Ctrl+T`). If it came back somewhere,
            // there would be more.
            let kept = |t: &[Binding]| -> Vec<Chord> {
                t.iter()
                    .filter(|b| b.command == command)
                    .map(|b| b.chord)
                    .filter(|c| !(c.ctrl && !c.shift && !c.alt && A4.contains(&c.key)))
                    .collect()
            };
            assert_eq!(
                kept(&table),
                kept(&defaults),
                "the command of Ctrl+{name} came back on a different chord"
            );
        }
        for command in [menu::IDM_EDIT_UNDO, menu::IDM_EDIT_REDO] {
            assert!(
                !table.iter().any(|b| b.command == command),
                "with forward = \"Ctrl\" there is no key for Undo / Redo"
            );
        }
    }

    /// For a user who made the trigger modifier `Alt`, neither `Ctrl` nor `Shift` is reserved, so
    /// the set-aside destination `Ctrl`+letter works as it is and the old `Shift` tier is not
    /// restored (one command is not made to occupy two keys).
    #[test]
    fn alt_isearch_keeps_ctrl_defaults_without_legacy_shift() {
        let table = build_effective(&config_with_isearch_forward("Alt", &[]));
        for &(moved, legacy) in super::super::LEGACY_SHIFT_FALLBACKS {
            assert!(
                table.iter().any(|b| b.chord == moved),
                "{moved:?} disappeared"
            );
            assert!(
                !table.iter().any(|b| b.chord == legacy),
                "{legacy:?} was restored"
            );
        }
    }

    fn gesture_id(effective: &super::Effective, notation: &str) -> Option<usize> {
        let gesture = crate::domain::mouse_gesture::Gesture::parse(notation).unwrap();
        effective
            .gestures
            .iter()
            .find(|(g, _)| *g == gesture)
            .map(|(_, id)| *id)
    }

    #[test]
    fn gestures_default_resolves_three() {
        let effective = super::build_effective(&AppConfig::default());
        assert_eq!(effective.gestures.len(), 3);
        assert_eq!(
            gesture_id(&effective, "L"),
            crate::presentation::command_registry::by_name("go-back").map(|c| c.id)
        );
        assert_eq!(
            gesture_id(&effective, "R"),
            crate::presentation::command_registry::by_name("go-forward").map(|c| c.id)
        );
        assert_eq!(
            gesture_id(&effective, "U"),
            crate::presentation::command_registry::by_name("go-up").map(|c| c.id)
        );
    }

    #[test]
    fn gestures_override_and_add() {
        let effective = super::build_effective(&config_with_gestures(&[
            ("L", "refresh"),
            ("UD", "refresh"),
        ]));
        assert_eq!(effective.gestures.len(), 4);
        assert_eq!(gesture_id(&effective, "L"), Some(menu::IDM_VIEW_REFRESH));
        assert_eq!(gesture_id(&effective, "UD"), Some(menu::IDM_VIEW_REFRESH));
        // The default R / U are intact.
        assert_eq!(
            gesture_id(&effective, "R"),
            crate::presentation::command_registry::by_name("go-forward").map(|c| c.id)
        );
        assert_eq!(
            gesture_id(&effective, "U"),
            crate::presentation::command_registry::by_name("go-up").map(|c| c.id)
        );
    }

    #[test]
    fn gestures_empty_value_removes_default() {
        let effective = super::build_effective(&config_with_gestures(&[("U", "")]));
        assert_eq!(effective.gestures.len(), 2);
        assert_eq!(gesture_id(&effective, "U"), None);
    }

    #[test]
    fn gestures_disabled_yields_empty() {
        let config = AppConfig {
            mouse_gestures: Some(crate::domain::config::MouseGestureConfig {
                enabled: Some(false),
                on_items: None,
                bindings: None,
            }),
            ..Default::default()
        };
        let effective = super::build_effective(&config);
        assert!(effective.gestures.is_empty());
    }

    #[test]
    fn gestures_invalid_entry_skipped_others_kept() {
        let effective = super::build_effective(&config_with_gestures(&[
            ("LX", "go-back"),
            ("D", "refresh"),
        ]));
        // The 3 defaults remain as they are, and "D" is added. "LX" cannot be parsed, so it is
        // ignored.
        assert_eq!(effective.gestures.len(), 4);
        assert_eq!(gesture_id(&effective, "D"), Some(menu::IDM_VIEW_REFRESH));
        assert_eq!(
            gesture_id(&effective, "L"),
            crate::presentation::command_registry::by_name("go-back").map(|c| c.id)
        );
    }

    #[test]
    fn gestures_share_user_alias_slot_with_keybindings() {
        let config = AppConfig {
            keybindings: Some(keybindings(&[("B", "winmerge")])),
            mouse_gestures: Some(crate::domain::config::MouseGestureConfig {
                enabled: None,
                on_items: None,
                bindings: Some(string_map(&[("D", "winmerge")])),
            }),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("差分".to_string()),
                alias: Some("winmerge".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let effective = super::build_effective(&config);
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
        let keybinding_id = command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List);
        assert_eq!(keybinding_id, Some(menu::USER_ALIAS_CMD_FIRST));
        assert_eq!(gesture_id(&effective, "D"), keybinding_id);
    }

    #[test]
    fn gestures_resolved_without_keybindings_section() {
        // Even without `[keybindings]` (no early return), the default gestures are resolved.
        let config = AppConfig {
            keybindings: None,
            ..Default::default()
        };
        let effective = super::build_effective(&config);
        assert_eq!(effective.gestures.len(), 3);
    }

    // ===== Per-modifier command assignment for double click (#1737) =====

    fn config_with_double_clicks(pairs: &[(&str, &str)]) -> AppConfig {
        AppConfig {
            navigation: Some(crate::domain::config::NavigationConfig {
                blank_double_click_go_up: None,
                double_click: Some(string_map(pairs)),
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn double_click_resolves_names_and_aliases() {
        let config = AppConfig {
            navigation: Some(crate::domain::config::NavigationConfig {
                blank_double_click_go_up: None,
                double_click: Some(string_map(&[
                    ("Ctrl", "open-in-new-tab"),
                    ("Alt+Shift", "properties"),
                    ("shift+alt", "winmerge"),
                ])),
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            keybindings: Some(keybindings(&[("B", "winmerge")])),
            user_commands: Some(vec![UserCommandConfig {
                name: Some("差分".to_string()),
                alias: Some("winmerge".to_string()),
                program: Some("tool.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let effective = super::build_effective(&config);

        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        let alt_shift = Modifiers {
            ctrl: false,
            shift: true,
            alt: true,
        };

        assert_eq!(
            effective
                .double_clicks
                .iter()
                .find(|(m, _)| *m == ctrl)
                .map(|(_, id)| *id),
            crate::presentation::command_registry::by_name("open-in-new-tab").map(|c| c.id)
        );

        // "Alt+Shift" and "shift+alt" (different notations) are the same modifier, so they merge
        // into one entry, and the one that sorts later in the lexical order of the notation,
        // "shift+alt" (lower case comes after upper case), remains.
        let alt_shift_id = effective
            .double_clicks
            .iter()
            .find(|(m, _)| *m == alt_shift)
            .map(|(_, id)| *id);
        assert_eq!(alt_shift_id, Some(menu::USER_ALIAS_CMD_FIRST));
        // The alias of a user command shares the same slot as `[keybindings]`.
        let keybinding_id = command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List);
        assert_eq!(keybinding_id, Some(menu::USER_ALIAS_CMD_FIRST));
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
    }

    #[test]
    fn double_click_skips_unknown_invalid_and_tree_only() {
        // Look up a tree-only command dynamically from command_registry.
        let tree_only_name = crate::presentation::command_registry::COMMANDS
            .iter()
            .find(|c| c.scope == Scope::Tree)
            .map(|c| c.name)
            .expect("there is no Scope::Tree command");

        let effective = super::build_effective(&config_with_double_clicks(&[
            ("Ctrl", "no-such-command"),
            ("Win", "properties"),
            ("none", "properties"),
            ("Alt", tree_only_name),
        ]));

        assert!(
            effective.double_clicks.is_empty(),
            "{:?}",
            effective.double_clicks
        );
    }

    #[test]
    fn double_click_empty_by_default() {
        let effective = super::build_effective(&AppConfig::default());
        assert!(effective.double_clicks.is_empty());
    }

    // ===== Per-context sections (#1351) =====

    /// A helper that builds an AppConfig from the flat section + the `list` / `tree` sections.
    fn config_with_sections(
        flat: &[(&str, &str)],
        list: &[(&str, &str)],
        tree: &[(&str, &str)],
    ) -> AppConfig {
        let mut map = keybindings(flat);
        if !list.is_empty() {
            map.insert(
                "list".to_string(),
                KeybindingEntry::Section(string_map(list)),
            );
        }
        if !tree.is_empty() {
            map.insert(
                "tree".to_string(),
                KeybindingEntry::Section(string_map(tree)),
            );
        }
        AppConfig {
            keybindings: Some(map),
            ..Default::default()
        }
    }

    fn id_of(name: &str) -> usize {
        super::super::command_for_name(name)
            .unwrap_or_else(|| panic!("{name} should be an existing command name"))
            .id
    }

    /// `[keybindings.list]` replaces only the List binding and leaves the Tree default (the tree
    /// version of properties). If a section is treated again like the flat section, which
    /// "redefines all scopes", the Tree `I` disappears and this fails.
    #[test]
    fn list_section_rebinds_only_the_list_scope() {
        let table = build_effective(&config_with_sections(&[], &[("I", "copy")], &[]));
        let i = Chord::plain(KEY_I);
        assert_eq!(command_for_in(&table, i, Scope::List), Some(id_of("copy")));
        assert_eq!(
            command_for_in(&table, i, Scope::Tree),
            Some(menu::IDM_TREE_INFO),
            "the Tree default remains"
        );
        let added = table
            .iter()
            .find(|b| b.chord == i && b.scope == Scope::List)
            .expect("the List I");
        assert!(added.strict_scope, "a section binding is strict");
    }

    /// Overriding an `Any` binding in one section re-points it to the opposite side and keeps it
    /// as strict.
    #[test]
    fn section_splits_an_any_binding_into_the_other_scope() {
        let table = build_effective(&config_with_sections(&[], &[], &[("K", "rename")]));
        let k = Chord::plain(KEY_K);
        assert_eq!(
            command_for_in(&table, k, Scope::Tree),
            Some(id_of("rename"))
        );
        assert_eq!(
            command_for_in(&table, k, Scope::List),
            Some(menu::IDM_DIR_NEW),
            "the default new_folder remains on the List side"
        );
        let rest = table
            .iter()
            .find(|b| b.chord == k && b.scope == Scope::List)
            .expect("the re-pointed List K");
        assert!(rest.strict_scope);
        assert!(
            !table.iter().any(|b| b.chord == k && b.scope == Scope::Any),
            "the Any K does not remain"
        );
    }

    /// An empty value in a section disables only that scope (for `Any`, the other half remains as
    /// strict).
    #[test]
    fn empty_value_in_section_unbinds_only_that_scope() {
        let table = build_effective(&config_with_sections(&[], &[("K", "  ")], &[]));
        let k = Chord::plain(KEY_K);
        assert_eq!(command_for_in(&table, k, Scope::List), None);
        assert_eq!(
            command_for_in(&table, k, Scope::Tree),
            Some(menu::IDM_DIR_NEW)
        );
        let rest = table
            .iter()
            .find(|b| b.chord == k)
            .expect("the Tree-side K remains");
        assert_eq!(rest.scope, Scope::Tree);
        assert!(rest.strict_scope);

        // Emptying a scope-specific default (the List I) in the list section leaves only the Tree
        // I.
        let table = build_effective(&config_with_sections(&[], &[("I", "")], &[]));
        let i = Chord::plain(KEY_I);
        assert_eq!(command_for_in(&table, i, Scope::List), None);
        assert_eq!(
            command_for_in(&table, i, Scope::Tree),
            Some(menu::IDM_TREE_INFO)
        );
    }

    /// A command dedicated to the opposite side cannot be assigned to a section, and the whole
    /// entry is ignored (it stays at the default).
    #[test]
    fn tree_only_command_in_list_section_is_ignored() {
        let table = build_effective(&config_with_sections(
            &[],
            &[("I", "folder-information")],
            &[("A", "information")],
        ));
        let i = Chord::plain(KEY_I);
        assert_eq!(
            command_for_in(&table, i, Scope::List),
            Some(menu::IDM_FILE_INFO),
            "a Tree-only command in the list section is ignored"
        );
        assert_eq!(table.len(), super::super::BINDINGS.len());
        assert!(table.iter().all(|b| !b.strict_scope));
    }

    /// A section name other than `list` / `tree` is ignored, and the default table does not change.
    #[test]
    fn unknown_section_name_is_ignored() {
        let mut map = keybindings(&[]);
        map.insert(
            "grid".to_string(),
            KeybindingEntry::Section(string_map(&[("K", "rename")])),
        );
        let table = build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        });
        assert_eq!(table.len(), super::super::BINDINGS.len());
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert!(table.iter().all(|b| !b.strict_scope));
    }

    /// If the flat section and a section touch the same chord, the section wins (they are layered
    /// in the order flat section -> list -> tree).
    #[test]
    fn flat_then_section_order_section_wins() {
        let table = build_effective(&config_with_sections(
            &[("K", "copy")],
            &[("K", "rename")],
            &[],
        ));
        let k = Chord::plain(KEY_K);
        assert_eq!(
            command_for_in(&table, k, Scope::List),
            Some(id_of("rename"))
        );
        assert_eq!(
            command_for_in(&table, k, Scope::Tree),
            Some(id_of("copy")),
            "the flat copy (Any) is re-pointed to the Tree side and remains"
        );
    }

    /// Even after sections are layered, a scope-specific binding and an `Any` binding do not
    /// coexist on the same chord. A `strict_scope` binding never becomes `Any`.
    #[test]
    fn sections_keep_scoped_and_any_disjoint() {
        let table = build_effective(&config_with_sections(
            &[("N", "copy"), ("D", "")],
            &[("K", "rename"), ("I", "copy"), ("B", "")],
            &[("K", "copy"), ("X", "rename"), ("A", "")],
        ));
        for bs in table.iter().filter(|b| b.scope != Scope::Any) {
            let clash = table
                .iter()
                .any(|o| o.scope == Scope::Any && o.chord == bs.chord);
            assert!(
                !clash,
                "chord {:?}: a scope-specific binding and an Any binding clash",
                bs.chord
            );
        }
        assert!(
            table
                .iter()
                .filter(|b| b.strict_scope)
                .all(|b| b.scope != Scope::Any)
        );
        // The same (chord, scope) is not listed twice.
        for (i, a) in table.iter().enumerate() {
            assert!(
                !table[i + 1..]
                    .iter()
                    .any(|o| o.chord == a.chord && o.scope == a.scope),
                "chord {:?} / {:?} is duplicated",
                a.chord,
                a.scope
            );
        }
    }

    // ===== Two-stroke sequences (#1351) =====

    fn seq(table: &[Binding], first: Chord, second: Chord, scope: Scope) -> Option<usize> {
        super::super::sequence_command_in(table, first, second, scope)
    }

    /// The two-stroke binding enters, and the default single stroke with the same first stroke
    /// (`X` = execute) loses to the prefix and disappears.
    #[test]
    fn sequence_binds_and_prefix_evicts_the_single_binding() {
        let table = build_effective(&config_with(&[("X K", "new-folder")]));
        let (x, k) = (Chord::plain(KEY_X), Chord::plain(KEY_K));
        assert_eq!(seq(&table, x, k, Scope::List), Some(menu::IDM_DIR_NEW));
        assert_eq!(command_for_in(&table, x, Scope::List), None);
        assert_eq!(command_for_in(&table, x, Scope::Tree), None);
        // Control: the single-stroke K on the second-stroke side is intact.
        assert_eq!(
            command_for_in(&table, k, Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// Even if a single stroke and a two-stroke sequence are written together, the single stroke
    /// disappears regardless of key order (in the BTreeMap "X" < "X K").
    #[test]
    fn sequence_wins_regardless_of_key_order() {
        for (single, seq_key) in [("X", "X K"), ("X", "X A"), ("Shift+F5", "Shift+F5 A")] {
            let table = build_effective(&config_with(&[(single, "copy"), (seq_key, "new-folder")]));
            let chord = super::parse::parse_chord(single).unwrap();
            assert_eq!(
                command_for_in(&table, chord, Scope::List),
                if chord.shift {
                    // Shift+F5 disappears, and the default F5 that it falls back to through the
                    // modifier fallback remains because it is not a first stroke.
                    Some(menu::IDM_VIEW_REFRESH)
                } else {
                    None
                },
                "{single} / {seq_key}"
            );
            assert!(table.iter().any(|b| b.then.is_some()));
        }
        // Specify the reverse order (it is a BTreeMap so the result should be the same, but confirm
        // with a different chord where the "A X" side comes first).
        let table = build_effective(&config_with(&[("D", "copy"), ("D A", "new-folder")]));
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_D), Scope::Tree),
            None
        );
    }

    /// A two-stroke binding whose first stroke is a reserved key does not enter the table.
    #[test]
    fn reserved_prefix_is_rejected() {
        let table = build_effective(&config_with(&[
            ("Shift+A K", "new-folder"),
            ("Ctrl+Shift+A K", "new-folder"),
            ("Enter K", "new-folder"),
        ]));
        assert!(table.iter().all(|b| b.then.is_none()));
        // `Ctrl`+letter is not reserved by default (#2585), so it can be used as a first stroke.
        let table = build_effective(&config_with(&[("Ctrl+A K", "new-folder")]));
        assert!(table.iter().any(|b| b.then.is_some()));
    }

    /// A second-stroke `Esc` does not enter because it is used for canceling.
    #[test]
    fn escape_as_second_stroke_is_rejected() {
        let table = build_effective(&config_with(&[("X Esc", "new-folder")]));
        assert!(table.iter().all(|b| b.then.is_none()));
        // It was rejected, so the default single-stroke X remains.
        assert_eq!(
            command_for_in(&table, Chord::plain(KEY_X), Scope::List),
            Some(menu::IDM_FILE_EXECUTE)
        );
    }

    /// A reserved key (Enter etc.) can be used as the second stroke.
    #[test]
    fn reserved_second_stroke_is_allowed() {
        let table = build_effective(&config_with(&[("X Enter", "new-folder")]));
        assert_eq!(
            seq(
                &table,
                Chord::plain(KEY_X),
                Chord::plain(windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN.0),
                Scope::List
            ),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// A `[tree]` two-stroke sequence removes only the Tree single stroke, and the List
    /// single-stroke X remains as strict.
    #[test]
    fn scoped_sequence_leaves_other_scope_single_binding() {
        let table = build_effective(&config_with_sections(&[], &[], &[("X K", "refresh")]));
        let (x, k) = (Chord::plain(KEY_X), Chord::plain(KEY_K));
        assert_eq!(command_for_in(&table, x, Scope::Tree), None);
        assert_eq!(
            command_for_in(&table, x, Scope::List),
            Some(menu::IDM_FILE_EXECUTE)
        );
        let rest = table
            .iter()
            .find(|b| b.chord == x && b.then.is_none())
            .expect("the List single-stroke X");
        assert_eq!(rest.scope, Scope::List);
        assert!(rest.strict_scope);
        assert_eq!(seq(&table, x, k, Scope::Tree), Some(id_of("refresh")));
        assert_eq!(seq(&table, x, k, Scope::List), None);
    }

    /// The same (prefix, then) is one entry, the later one winning. An empty value for the single
    /// stroke `X` does not remove the two-stroke `X K`.
    #[test]
    fn sequence_override_is_per_prefix_and_then() {
        let table = build_effective(&config_with_sections(
            &[("X K", "new-folder")],
            &[("X K", "copy")],
            &[],
        ));
        let (x, k) = (Chord::plain(KEY_X), Chord::plain(KEY_K));
        assert_eq!(seq(&table, x, k, Scope::List), Some(id_of("copy")));
        assert_eq!(seq(&table, x, k, Scope::Tree), Some(menu::IDM_DIR_NEW));
        assert_eq!(
            table.iter().filter(|b| b.then == Some(k)).count(),
            2,
            "one each for List and Tree"
        );

        let table = build_effective(&config_with(&[("X K", "new-folder"), ("X", "")]));
        assert_eq!(seq(&table, x, k, Scope::List), Some(menu::IDM_DIR_NEW));
        let table = build_effective(&config_with(&[("X K", "new-folder"), ("X K", "")]));
        assert!(table.iter().all(|b| b.then.is_none()));
    }

    // ===== Command bar (#2604) =====

    /// Without the section, the default configuration.
    #[test]
    fn command_bar_defaults_without_section() {
        assert_eq!(
            super::build_effective(&AppConfig::default()).command_bar,
            super::commands::default_layout()
        );
    }

    /// The slot of the named band is shared with `[keybindings]`, and the same alias is pushed only
    /// once.
    #[test]
    fn command_bar_user_alias_shares_the_keybinding_slot() {
        let mut config = config_with_user_commands(&[("B", "winmerge")], &[("差分", "winmerge")]);
        config.command_bar = Some(crate::domain::config::CommandBarConfig {
            primary: Some(vec!["winmerge".to_string()]),
            overflow: None,
        });
        let effective = super::build_effective(&config);
        let key_id = command_for_in(&effective.table, Chord::plain(KEY_B), Scope::List)
            .expect("B is winmerge");
        assert_eq!(
            effective.command_bar.primary,
            vec![super::commands::CommandBarEntry::Command(key_id)]
        );
        assert_eq!(
            menu::user_alias_cmd_slot(key_id),
            Some(0),
            "the slot is the same as the keybinding's"
        );
        assert_eq!(effective.user_aliases, vec!["winmerge".to_string()]);
    }

    /// Built-in command names (including aliases) and the separator word are resolved.
    #[test]
    fn command_bar_resolves_builtin_names() {
        use super::commands::CommandBarEntry::{Command, Separator};
        let config = AppConfig {
            command_bar: Some(crate::domain::config::CommandBarConfig {
                primary: Some(vec![
                    "copy".to_string(),
                    "separator".to_string(),
                    "go-up".to_string(),
                ]),
                overflow: None,
            }),
            ..Default::default()
        };
        assert_eq!(
            super::build_effective(&config).command_bar.primary,
            vec![
                Command(menu::IDM_EDIT_COPY),
                Separator,
                Command(menu::IDM_NAV_UP)
            ]
        );
    }
}
