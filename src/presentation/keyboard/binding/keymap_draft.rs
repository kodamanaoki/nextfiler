//! A Win32-independent pure model that holds the editing state of the key bindings editing panel
//! (#1409).
//!
//! [`KeymapDraft`] copies "the binding table in effect now" (the result of
//! [`merge::build_effective`]) as a list of [`DraftBinding`] and applies the user's edits
//! (assign, delete, reset to default) to that list. The UI holds only the receivers for display and
//! input; collision detection and replacement are all decided here.
//!
//! ## Encoding (how it is written back to `[keybindings]` in `config.toml`)
//!
//! What is saved is **only the difference from the default table** ([`KeymapDraft::to_entries`]).
//! The default is built by [`merge::build_effective`] from a config with `keybindings = None` (with
//! the `keyboard_layout` remapping and the removal of the incremental search reservations applied),
//! so the defaults of the US layout do not become a difference. The difference is built per
//! (first stroke, second stroke) by comparing the default side's set of bindings D with the draft
//! side's E. For a group that differs, the following candidates are tried in order, and the first
//! one whose result, **simulating on that group the same procedure as merge (flat value -> list ->
//! tree)**, matches E is taken: a flat `""` (E is empty) / a flat name (E is one non-strict binding
//! with the command's intrinsic scope) / sections only / a flat name + sections / a flat `""` +
//! sections. If none matches, a warning is logged and the last one is taken (the draft leaves no
//! collisions through [`assign`](KeymapDraft::assign), so this normally does not happen).
//!
//! - **No write-back when nothing changed**: if [`KeymapDraft::is_dirty`] is false, the caller
//!   writes nothing to `config.toml` (so that a hand-written `[keybindings]` is not reformatted and
//!   broken).
//! - **On a change, hand-written entries that were not in effect do not survive**: entries that
//!   merge ignored, such as an unknown command name or a binding to a reserved key, are not in
//!   the draft, so they disappear on write-back.

use super::merge::{self, Effective};
use super::{Chord, IncrementalSearchKeys, Scope, parse};
use crate::domain::config::{AppConfig, KeybindingEntry};
use crate::presentation::command_registry;
use crate::presentation::components::menu;
use std::collections::BTreeMap;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

/// The command a binding is assigned to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A built-in command (`menu::IDM_*`).
    Builtin(usize),
    /// A user-defined command (an alias; the registration order index is not an identity, #1344).
    User(String),
}

impl Target {
    /// The value written to `[keybindings]`. The command name for Builtin, the alias for User.
    pub fn config_name(&self) -> String {
        match self {
            Self::Builtin(id) => command_registry::by_id(*id)
                .map(|c| c.name.to_string())
                .unwrap_or_default(),
            Self::User(alias) => alias.clone(),
        }
    }

    /// The command's intrinsic scope. `Command::scope` for Builtin, `Any` for User.
    pub fn intrinsic_scope(&self) -> Scope {
        match self {
            Self::Builtin(id) => command_registry::by_id(*id).map_or(Scope::Any, |c| c.scope),
            Self::User(_) => Scope::Any,
        }
    }
}

/// A key sequence of 1 or 2 strokes (two-stroke sequence, #1351).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeySeq {
    pub first: Chord,
    pub then: Option<Chord>,
}

impl KeySeq {
    /// The key string of `[keybindings]`. Normalized by [`parse::format_chord`]; the two strokes
    /// are joined with a single half-width space.
    pub fn to_config_key(&self) -> String {
        match self.then {
            Some(then) => format!(
                "{} {}",
                parse::format_chord(self.first),
                parse::format_chord(then)
            ),
            None => parse::format_chord(self.first),
        }
    }

    /// The notation for display on screen.
    pub fn display(&self) -> String {
        parse::display_sequence(self.first, self.then)
    }
}

/// How the scope is chosen at binding time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeChoice {
    /// The flat section (the command's intrinsic scope, `strict_scope = false`). Redefines that key
    /// in every context.
    Both,
    /// The `[keybindings.list]` section (`strict_scope = true`).
    List,
    /// The `[keybindings.tree]` section (`strict_scope = true`).
    Tree,
}

/// One binding in the draft (a `Binding` with its command replaced by a [`Target`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftBinding {
    pub seq: KeySeq,
    pub scope: Scope,
    pub strict: bool,
    pub target: Target,
}

/// Why a binding is not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// The first stroke is a reserved key (including the trigger modifiers of the incremental
    /// search).
    Reserved,
    /// The second stroke is `Esc` (used for canceling).
    EscapeAsSecond,
    /// A scope that cannot be chosen for that command (assigning a command dedicated to the
    /// opposite side to a section, etc.).
    ScopeNotAllowed,
}

/// The result of [`KeymapDraft::check`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssignCheck {
    pub rejection: Option<Rejection>,
    /// Existing bindings that the new binding removes or re-points (for the UI's "this will
    /// replace" warning).
    pub displaced: Vec<DraftBinding>,
}

/// The key binding table being edited.
#[derive(Clone, Debug)]
pub struct KeymapDraft {
    bindings: Vec<DraftBinding>,
    defaults: Vec<DraftBinding>,
    initial: Vec<DraftBinding>,
    isearch: IncrementalSearchKeys,
}

impl KeymapDraft {
    /// Builds it from the config. `bindings` is the effective table of [`merge::build_effective`],
    /// and `defaults` is the effective table of the config with `[keybindings]` removed.
    pub fn from_config(config: &AppConfig) -> Self {
        let bindings = drafts_from(&merge::build_effective(config));
        let mut bare = config.clone();
        bare.keybindings = None;
        let defaults = drafts_from(&merge::build_effective(&bare));
        Self {
            initial: bindings.clone(),
            bindings,
            defaults,
            isearch: IncrementalSearchKeys::from_config(config),
        }
    }

    pub fn bindings(&self) -> &[DraftBinding] {
        &self.bindings
    }

    pub fn bindings_for(&self, target: &Target) -> Vec<DraftBinding> {
        self.bindings
            .iter()
            .filter(|b| &b.target == target)
            .cloned()
            .collect()
    }

    pub fn defaults_for(&self, target: &Target) -> Vec<DraftBinding> {
        self.defaults
            .iter()
            .filter(|b| &b.target == target)
            .cloned()
            .collect()
    }

    /// The scopes that can be chosen for that command. 3 choices if the intrinsic scope is `Any`;
    /// a `List`- or `Tree`-only command gets just the flat section.
    pub fn allowed_choices(target: &Target) -> &'static [ScopeChoice] {
        match target.intrinsic_scope() {
            Scope::Any => &[ScopeChoice::Both, ScopeChoice::List, ScopeChoice::Tree],
            Scope::List | Scope::Tree => &[ScopeChoice::Both],
        }
    }

    /// Checks whether the binding is allowed and which existing bindings it replaces (the draft
    /// is not changed).
    pub fn check(&self, seq: KeySeq, choice: ScopeChoice, target: &Target) -> AssignCheck {
        if let Some(rejection) = self.reject(seq, choice, target) {
            return AssignCheck {
                rejection: Some(rejection),
                displaced: Vec::new(),
            };
        }
        let mut scratch = self.bindings.clone();
        let displaced = place(
            &mut scratch,
            new_binding(seq, choice, target),
            choice == ScopeChoice::Both,
        );
        AssignCheck {
            rejection: None,
            displaced,
        }
    }

    /// Assigns. The new binding wins; existing bindings of the same key and prefix collisions
    /// are removed or re-pointed.
    pub fn assign(
        &mut self,
        seq: KeySeq,
        choice: ScopeChoice,
        target: Target,
    ) -> Result<(), Rejection> {
        if let Some(rejection) = self.reject(seq, choice, &target) {
            return Err(rejection);
        }
        place(
            &mut self.bindings,
            new_binding(seq, choice, &target),
            choice == ScopeChoice::Both,
        );
        Ok(())
    }

    /// Removes the one exactly matching binding.
    pub fn remove(&mut self, binding: &DraftBinding) {
        if let Some(i) = self.bindings.iter().position(|b| b == binding) {
            self.bindings.remove(i);
        }
    }

    /// Resets that command's bindings to the default. Each default binding keeps its scope /
    /// strict, and is added after removing its collisions with other commands.
    pub fn reset_command(&mut self, target: &Target) {
        self.bindings.retain(|b| &b.target != target);
        for d in self.defaults_for(target) {
            place(&mut self.bindings, d, false);
        }
    }

    pub fn reset_all(&mut self) {
        self.bindings = self.defaults.clone();
    }

    /// Whether it changed since it was opened (ignoring order).
    pub fn is_dirty(&self) -> bool {
        !same_multiset(&self.bindings, &self.initial)
    }

    /// Makes the current bindings the baseline `is_dirty` compares with, after they were saved
    /// (Apply keeps the dialog open, #3003). Reverting afterwards is a change again.
    pub fn mark_saved(&mut self) {
        self.initial = self.bindings.clone();
    }

    /// Builds `[keybindings]` from the difference from the default. `None` if there is no
    /// difference (the section is not written at all).
    pub fn to_entries(&self) -> Option<BTreeMap<String, KeybindingEntry>> {
        let mut seqs: Vec<KeySeq> = Vec::new();
        for b in self.defaults.iter().chain(&self.bindings) {
            if !seqs.contains(&b.seq) {
                seqs.push(b.seq);
            }
        }

        let mut flat: BTreeMap<String, KeybindingEntry> = BTreeMap::new();
        let mut list: BTreeMap<String, String> = BTreeMap::new();
        let mut tree: BTreeMap<String, String> = BTreeMap::new();

        for seq in seqs {
            let d = group(&self.defaults, seq);
            let e = group(&self.bindings, seq);
            if same_multiset(&d, &e) {
                continue;
            }
            let plan = choose_plan(&d, &e, seq);
            let key = seq.to_config_key();
            match &plan.flat {
                Some(Val::Disable) => {
                    flat.insert(key.clone(), KeybindingEntry::Command(String::new()));
                }
                Some(Val::Set(t)) => {
                    flat.insert(key.clone(), KeybindingEntry::Command(t.config_name()));
                }
                None => {}
            }
            for (map, val) in [(&mut list, &plan.list), (&mut tree, &plan.tree)] {
                match val {
                    Some(Val::Disable) => {
                        map.insert(key.clone(), String::new());
                    }
                    Some(Val::Set(t)) => {
                        map.insert(key.clone(), t.config_name());
                    }
                    None => {}
                }
            }
        }

        if !list.is_empty() {
            flat.insert("list".to_string(), KeybindingEntry::Section(list));
        }
        if !tree.is_empty() {
            flat.insert("tree".to_string(), KeybindingEntry::Section(tree));
        }
        (!flat.is_empty()).then_some(flat)
    }

    fn reject(&self, seq: KeySeq, choice: ScopeChoice, target: &Target) -> Option<Rejection> {
        if parse::is_reserved_with(seq.first, self.isearch) {
            return Some(Rejection::Reserved);
        }
        if seq.then.is_some_and(|t| t.key == VK_ESCAPE.0) {
            return Some(Rejection::EscapeAsSecond);
        }
        if !Self::allowed_choices(target).contains(&choice) {
            return Some(Rejection::ScopeNotAllowed);
        }
        None
    }
}

/// Turns the effective table into the draft's list. Ids in the named band are re-resolved to
/// aliases.
fn drafts_from(eff: &Effective) -> Vec<DraftBinding> {
    eff.table
        .iter()
        .filter_map(|b| {
            let target = match menu::user_alias_cmd_slot(b.command) {
                Some(slot) => Target::User(eff.user_aliases.get(slot)?.clone()),
                None => Target::Builtin(b.command),
            };
            Some(DraftBinding {
                seq: KeySeq {
                    first: b.chord,
                    then: b.then,
                },
                scope: b.scope,
                strict: b.strict_scope,
                target,
            })
        })
        .collect()
}

fn new_binding(seq: KeySeq, choice: ScopeChoice, target: &Target) -> DraftBinding {
    let (scope, strict) = match choice {
        ScopeChoice::Both => (target.intrinsic_scope(), false),
        ScopeChoice::List => (Scope::List, true),
        ScopeChoice::Tree => (Scope::Tree, true),
    };
    DraftBinding {
        seq,
        scope,
        strict,
        target: target.clone(),
    }
}

/// Removes the bindings that match `hits` and overlap `scope`. If `scope` is `Any`, every scope.
/// For `List` / `Tree`, that scope is removed, and an `Any` binding is re-pointed to the opposite
/// side as strict (the same rule as [`merge::remove_scope_binding`]). The original bindings that
/// were removed or re-pointed are pushed to `displaced`.
fn remove_overlapping(
    bindings: &mut Vec<DraftBinding>,
    scope: Scope,
    hits: impl Fn(&KeySeq) -> bool,
    displaced: &mut Vec<DraftBinding>,
) {
    let mut kept = Vec::with_capacity(bindings.len());
    for mut b in std::mem::take(bindings) {
        if !hits(&b.seq) {
            kept.push(b);
        } else if scope == Scope::Any || b.scope == scope {
            displaced.push(b);
        } else if b.scope == Scope::Any {
            displaced.push(b.clone());
            b.scope = merge::opposite_scope(scope);
            b.strict = true;
            kept.push(b);
        } else {
            kept.push(b);
        }
    }
    *bindings = kept;
}

/// Places a new binding. It is added after removing existing bindings of the same key and
/// two-stroke prefix collisions. If `flat_all` is true, the same key is removed from every scope
/// (the meaning of the flat section). Returns the bindings that were removed or re-pointed
/// (excluding those with the same target, key and scope as the new binding).
fn place(bindings: &mut Vec<DraftBinding>, new: DraftBinding, flat_all: bool) -> Vec<DraftBinding> {
    let mut displaced = Vec::new();
    let seq = new.seq;
    let same_scope = if flat_all { Scope::Any } else { new.scope };
    remove_overlapping(bindings, same_scope, |s| *s == seq, &mut displaced);
    match seq.then {
        // Two strokes: drop the single stroke with the same chord as the first stroke.
        Some(_) => remove_overlapping(
            bindings,
            new.scope,
            |s| s.then.is_none() && s.first == seq.first,
            &mut displaced,
        ),
        // Single stroke: drop the two-stroke sequences that have it as the first stroke.
        None => remove_overlapping(
            bindings,
            new.scope,
            |s| s.then.is_some() && s.first == seq.first,
            &mut displaced,
        ),
    }
    displaced.retain(|b| !(b.target == new.target && b.seq == new.seq && b.scope == new.scope));
    bindings.push(new);
    displaced
}

fn group(bindings: &[DraftBinding], seq: KeySeq) -> Vec<DraftBinding> {
    bindings.iter().filter(|b| b.seq == seq).cloned().collect()
}

fn same_multiset(a: &[DraftBinding], b: &[DraftBinding]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut rest = b.to_vec();
    for x in a {
        match rest.iter().position(|y| y == x) {
            Some(i) => {
                rest.swap_remove(i);
            }
            None => return false,
        }
    }
    true
}

/// The value written for one key.
#[derive(Clone, Debug)]
enum Val {
    /// The empty string (disabling).
    Disable,
    Set(Target),
}

/// How one group (the same key sequence) is written. `None` means nothing is written to that
/// section.
#[derive(Clone, Debug, Default)]
struct Plan {
    flat: Option<Val>,
    list: Option<Val>,
    tree: Option<Val>,
}

/// Simulates, starting from the default side `d`, the procedure that merge applies to this group
/// (flat value -> list -> tree).
fn simulate(d: &[DraftBinding], seq: KeySeq, plan: &Plan) -> Vec<DraftBinding> {
    let mut state = d.to_vec();
    match &plan.flat {
        Some(Val::Disable) => state.clear(),
        Some(Val::Set(t)) => {
            state.clear();
            state.push(DraftBinding {
                seq,
                scope: t.intrinsic_scope(),
                strict: false,
                target: t.clone(),
            });
        }
        None => {}
    }
    for (section, val) in [(Scope::List, &plan.list), (Scope::Tree, &plan.tree)] {
        let mut sink = Vec::new();
        match val {
            Some(Val::Disable) => remove_overlapping(&mut state, section, |_| true, &mut sink),
            Some(Val::Set(t)) => {
                let scope = t.intrinsic_scope();
                // merge does not assign a command dedicated to the opposite side to a section (it
                // warns and ignores it).
                if scope != Scope::Any && scope != section {
                    continue;
                }
                remove_overlapping(&mut state, section, |_| true, &mut sink);
                state.push(DraftBinding {
                    seq,
                    scope: section,
                    strict: true,
                    target: t.clone(),
                });
            }
            None => {}
        }
    }
    state
}

/// Tries the candidates in order and returns the first way of writing whose simulated result
/// matches `e`.
fn choose_plan(d: &[DraftBinding], e: &[DraftBinding], seq: KeySeq) -> Plan {
    let strict_at = |scope: Scope| e.iter().find(|b| b.strict && b.scope == scope);
    let non_strict: Vec<&DraftBinding> = e.iter().filter(|b| !b.strict).collect();
    let set_of = |b: Option<&DraftBinding>| b.map(|b| Val::Set(b.target.clone()));

    let mut candidates: Vec<Plan> = Vec::new();
    // 1) A flat "".
    if e.is_empty() {
        candidates.push(Plan {
            flat: Some(Val::Disable),
            ..Plan::default()
        });
    }
    // 2) A flat name.
    if let [only] = e
        && !only.strict
        && only.scope == only.target.intrinsic_scope()
    {
        candidates.push(Plan {
            flat: Some(Val::Set(only.target.clone())),
            ..Plan::default()
        });
    }
    // 3) Sections only. A strict binding goes to its section; a scope that was in the default and
    // is gone gets "" in its section.
    let section_only = |scope: Scope| match strict_at(scope) {
        Some(b) if d.contains(b) => None,
        Some(b) => Some(Val::Set(b.target.clone())),
        None if d.iter().any(|x| x.scope == scope) && !e.iter().any(|x| x.scope == scope) => {
            Some(Val::Disable)
        }
        None => None,
    };
    candidates.push(Plan {
        flat: None,
        list: section_only(Scope::List),
        tree: section_only(Scope::Tree),
    });
    // 4) A flat name (one non-strict binding) + sections.
    if let [one] = non_strict.as_slice() {
        candidates.push(Plan {
            flat: Some(Val::Set(one.target.clone())),
            list: set_of(strict_at(Scope::List)),
            tree: set_of(strict_at(Scope::Tree)),
        });
    }
    // 5) A flat "" + sections.
    let fallback = Plan {
        flat: Some(Val::Disable),
        list: set_of(strict_at(Scope::List)),
        tree: set_of(strict_at(Scope::Tree)),
    };
    candidates.push(fallback.clone());

    for plan in candidates {
        if same_multiset(&simulate(d, seq, &plan), e) {
            return plan;
        }
    }
    log::warn!(
        "keymap_draft: could not encode the binding of '{}' into [keybindings]; writing an approximation.",
        seq.display()
    );
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::UserCommandConfig;
    use crate::presentation::keyboard::constants::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_F2, VK_F5};

    /// `J` has no default binding (there is no constant for it in constants).
    const KEY_J: u16 = b'J' as u16;

    fn one(chord: Chord) -> KeySeq {
        KeySeq {
            first: chord,
            then: None,
        }
    }

    fn two(first: Chord, then: Chord) -> KeySeq {
        KeySeq {
            first,
            then: Some(then),
        }
    }

    fn builtin(id: usize) -> Target {
        Target::Builtin(id)
    }

    /// A config with a hand-written `[keybindings]` that is not in the defaults.
    fn hand_written_config() -> AppConfig {
        let mut map = BTreeMap::new();
        map.insert(
            "J".to_string(),
            KeybindingEntry::Command("new_folder".into()),
        );
        map.insert("F2".to_string(), KeybindingEntry::Command(String::new()));
        AppConfig {
            keybindings: Some(map),
            ..Default::default()
        }
    }

    fn config_with_user() -> AppConfig {
        AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("My Tool".into()),
                alias: Some("mytool".into()),
                program: Some("tool.exe".into()),
                ..Default::default()
            }]),
            ..Default::default()
        }
    }

    fn us_config() -> AppConfig {
        AppConfig {
            keyboard_layout: Some("us".into()),
            ..Default::default()
        }
    }

    /// The draft re-read after putting the draft's `to_entries` into the config.
    fn reload(config: &AppConfig, draft: &KeymapDraft) -> KeymapDraft {
        let mut c = config.clone();
        c.keybindings = draft.to_entries();
        KeymapDraft::from_config(&c)
    }

    fn assert_round_trip(config: &AppConfig, draft: &KeymapDraft, label: &str) {
        let back = reload(config, draft);
        assert!(
            same_multiset(draft.bindings(), back.bindings()),
            "{label}: the bindings changed in the round trip\n draft={:#?}\n back={:#?}",
            draft.bindings(),
            back.bindings()
        );
    }

    /// Fails on an encoding mix-up (the choice between a flat value and a section, splitting `Any`,
    /// two strokes, user aliases, per-layout defaults).
    #[test]
    fn round_trips_through_build_effective() {
        let mut configs: Vec<(&str, AppConfig)> = vec![
            ("default", AppConfig::default()),
            ("us", us_config()),
            ("hand_written", hand_written_config()),
            ("user", config_with_user()),
        ];
        let mut us_user = config_with_user();
        us_user.keyboard_layout = Some("us".into());
        configs.push(("us_user", us_user));

        type Op = fn(&mut KeymapDraft);
        let ops: Vec<(&str, Op)> = vec![
            ("flat assign", |d| {
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_DIR_NEW),
                )
                .unwrap();
            }),
            ("flat steals default key", |d| {
                d.assign(
                    one(Chord::plain(VK_F2.0)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("list section on Any key", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("tree section on Any key", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::Tree,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("both sections split Any", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::Tree,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("section on fresh key", |d| {
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Tree,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("section over scoped default", |d| {
                // I has separate defaults for List (IDM_FILE_INFO) and Tree (IDM_TREE_INFO).
                d.assign(
                    one(Chord::plain(KEY_I)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("flat over scoped defaults", |d| {
                d.assign(
                    one(Chord::plain(KEY_I)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("two-stroke", |d| {
                d.assign(
                    two(Chord::plain(KEY_J), Chord::plain(KEY_K)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
            }),
            ("two-stroke on existing single prefix", |d| {
                d.assign(
                    two(Chord::plain(KEY_K), Chord::plain(KEY_N)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("scoped two-stroke on Any single", |d| {
                d.assign(
                    two(Chord::plain(KEY_K), Chord::plain(KEY_N)),
                    ScopeChoice::List,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("single on existing prefix", |d| {
                d.assign(
                    two(Chord::plain(KEY_J), Chord::plain(KEY_K)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_EDIT_COPY),
                )
                .unwrap();
            }),
            ("remove default", |d| {
                // Do nothing if the hand-written config has already disabled F2.
                if let Some(b) = d
                    .bindings_for(&builtin(menu::IDM_EDIT_RENAME_INLINE))
                    .first()
                    .cloned()
                {
                    d.remove(&b);
                }
            }),
            ("remove scoped default", |d| {
                let b = d.bindings_for(&builtin(menu::IDM_TREE_INFO))[0].clone();
                d.remove(&b);
            }),
            ("remove one of split", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                let b = d.bindings_for(&builtin(menu::IDM_DIR_NEW))[0].clone();
                d.remove(&b);
            }),
            ("reset_command after steal", |d| {
                d.assign(
                    one(Chord::plain(VK_F2.0)),
                    ScopeChoice::Both,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.reset_command(&builtin(menu::IDM_EDIT_RENAME_INLINE));
            }),
            ("reset_command scoped", |d| {
                d.assign(
                    one(Chord::plain(KEY_I)),
                    ScopeChoice::List,
                    builtin(menu::IDM_FILE_NEW),
                )
                .unwrap();
                d.reset_command(&builtin(menu::IDM_FILE_INFO));
            }),
            ("user alias flat", |d| {
                d.assign(
                    one(Chord::plain(KEY_J)),
                    ScopeChoice::Both,
                    Target::User("mytool".into()),
                )
                .unwrap();
            }),
            ("user alias section", |d| {
                d.assign(
                    one(Chord::plain(KEY_K)),
                    ScopeChoice::Tree,
                    Target::User("mytool".into()),
                )
                .unwrap();
            }),
            ("user alias two-stroke", |d| {
                d.assign(
                    two(Chord::plain(KEY_J), Chord::plain(VK_F5.0)),
                    ScopeChoice::Both,
                    Target::User("mytool".into()),
                )
                .unwrap();
            }),
        ];

        for (cname, config) in &configs {
            for (oname, op) in &ops {
                // In a config with no default alias, a User binding is not rejected but vanishes
                // on re-read, so it is skipped.
                if oname.starts_with("user") && !cname.contains("user") {
                    continue;
                }
                let mut draft = KeymapDraft::from_config(config);
                op(&mut draft);
                assert_round_trip(config, &draft, &format!("{cname} / {oname}"));
            }
        }
    }

    /// Fails if an untouched draft becomes dirty (initialization mixing up the defaults and the
    /// initial state). The same holds when there are hand-written keybindings.
    #[test]
    fn untouched_draft_is_not_dirty() {
        assert!(!KeymapDraft::from_config(&AppConfig::default()).is_dirty());
        assert!(!KeymapDraft::from_config(&hand_written_config()).is_dirty());
        assert!(!KeymapDraft::from_config(&us_config()).is_dirty());
    }

    /// A binding makes it dirty, and returning to the same content (even in a different order)
    /// makes it not dirty again.
    #[test]
    fn dirty_follows_content_not_order() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        d.assign(
            one(Chord::plain(KEY_J)),
            ScopeChoice::Both,
            builtin(menu::IDM_DIR_NEW),
        )
        .unwrap();
        assert!(d.is_dirty());
        d.reset_all();
        assert!(!d.is_dirty());
    }

    /// After a save the saved bindings are the baseline: reverting to the opened ones is a change
    /// again (Apply keeps the dialog open, #3003).
    #[test]
    fn a_saved_draft_is_dirty_again_when_reverted() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        d.assign(
            one(Chord::plain(KEY_J)),
            ScopeChoice::Both,
            builtin(menu::IDM_DIR_NEW),
        )
        .unwrap();
        d.mark_saved();
        assert!(!d.is_dirty());
        d.reset_all();
        assert!(d.is_dirty());
    }

    /// Fails if reset_all keeps the hand-written overrides (does not return to the defaults).
    #[test]
    fn reset_all_yields_no_entries() {
        let mut d = KeymapDraft::from_config(&hand_written_config());
        assert!(
            d.to_entries().is_some(),
            "a config with hand-written entries differs from the defaults"
        );
        d.reset_all();
        assert!(d.to_entries().is_none());
    }

    /// Fails if the already-remapped defaults of the US layout are written out as a difference.
    #[test]
    fn us_layout_default_produces_no_diff() {
        assert!(
            KeymapDraft::from_config(&us_config())
                .to_entries()
                .is_none()
        );
    }

    /// Fails if a binding does not replace the existing binding, or does not report the
    /// replacement.
    #[test]
    fn assign_replaces_and_reports_displaced() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let f2 = one(Chord::plain(VK_F2.0));
        let rename = builtin(menu::IDM_EDIT_RENAME_INLINE);
        let check = d.check(f2, ScopeChoice::Both, &builtin(menu::IDM_FILE_NEW));
        assert_eq!(check.rejection, None);
        assert_eq!(check.displaced.len(), 1);
        assert_eq!(check.displaced[0].target, rename);
        assert!(
            !d.bindings_for(&rename).is_empty(),
            "check does not change the draft"
        );

        d.assign(f2, ScopeChoice::Both, builtin(menu::IDM_FILE_NEW))
            .unwrap();
        assert!(d.bindings_for(&rename).iter().all(|b| b.seq != f2));
        assert!(
            d.bindings_for(&builtin(menu::IDM_FILE_NEW))
                .iter()
                .any(|b| b.seq == f2)
        );
    }

    /// Fails if the two-stroke sequence remains after a single stroke is placed on an existing
    /// prefix (the reverse of the prefix winning).
    #[test]
    fn single_on_a_prefix_removes_the_sequence() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let seq2 = two(Chord::plain(KEY_J), Chord::plain(KEY_K));
        d.assign(seq2, ScopeChoice::Both, builtin(menu::IDM_FILE_NEW))
            .unwrap();
        let check = d.check(
            one(Chord::plain(KEY_J)),
            ScopeChoice::Both,
            &builtin(menu::IDM_EDIT_COPY),
        );
        assert_eq!(check.displaced.len(), 1);
        d.assign(
            one(Chord::plain(KEY_J)),
            ScopeChoice::Both,
            builtin(menu::IDM_EDIT_COPY),
        )
        .unwrap();
        assert!(d.bindings().iter().all(|b| b.seq != seq2));
    }

    /// Fails if the single stroke remains after a two-stroke sequence is placed over an existing
    /// single stroke.
    #[test]
    fn sequence_removes_the_single_on_its_prefix() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let k = one(Chord::plain(KEY_K));
        assert!(d.bindings().iter().any(|b| b.seq == k));
        d.assign(
            two(Chord::plain(KEY_K), Chord::plain(KEY_N)),
            ScopeChoice::Both,
            builtin(menu::IDM_EDIT_COPY),
        )
        .unwrap();
        assert!(d.bindings().iter().all(|b| b.seq != k));
    }

    /// Fails if, when the default key of an `Any` binding is taken by a one-sided section, the
    /// original command does not remain on the opposite side as strict.
    #[test]
    fn scoped_assign_splits_any() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let k = one(Chord::plain(KEY_K));
        d.assign(k, ScopeChoice::List, builtin(menu::IDM_FILE_NEW))
            .unwrap();
        let dir_new = d.bindings_for(&builtin(menu::IDM_DIR_NEW));
        assert!(
            dir_new
                .iter()
                .any(|b| b.seq == k && b.scope == Scope::Tree && b.strict),
            "{dir_new:?}"
        );
        let new_file = d.bindings_for(&builtin(menu::IDM_FILE_NEW));
        assert!(
            new_file
                .iter()
                .any(|b| b.seq == k && b.scope == Scope::List && b.strict)
        );
    }

    /// Fails if a reserved key or an `Esc` second stroke is accepted.
    #[test]
    fn reserved_and_escape_second_are_rejected() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let t = builtin(menu::IDM_FILE_NEW);
        assert_eq!(
            d.assign(one(Chord::shift(KEY_K)), ScopeChoice::Both, t.clone()),
            Err(Rejection::Reserved)
        );
        assert_eq!(
            d.assign(
                two(Chord::plain(KEY_X), Chord::plain(VK_ESCAPE.0)),
                ScopeChoice::Both,
                t.clone()
            ),
            Err(Rejection::EscapeAsSecond)
        );
        assert_eq!(
            d.check(one(Chord::shift(KEY_K)), ScopeChoice::Both, &t)
                .rejection,
            Some(Rejection::Reserved)
        );
        assert!(!d.is_dirty());
    }

    /// Fails if a Tree choice is allowed for a List-only command.
    #[test]
    fn list_only_command_cannot_take_tree_choice() {
        let mut d = KeymapDraft::from_config(&AppConfig::default());
        let list_only = builtin(menu::IDM_FILE_INFO);
        assert_eq!(list_only.intrinsic_scope(), Scope::List);
        assert_eq!(
            KeymapDraft::allowed_choices(&list_only),
            &[ScopeChoice::Both]
        );
        assert_eq!(
            d.assign(one(Chord::plain(KEY_J)), ScopeChoice::Tree, list_only),
            Err(Rejection::ScopeNotAllowed)
        );
    }

    /// Fails if the stringification does not round-trip with parse, or the two strokes are not
    /// joined by a single space.
    #[test]
    fn key_seq_config_key_round_trips() {
        let s = two(Chord::ctrl(KEY_X), Chord::shift(KEY_K));
        assert_eq!(s.to_config_key(), "Ctrl+X Shift+K");
        assert_eq!(
            parse::parse_key_sequence(&s.to_config_key()).unwrap(),
            (s.first, s.then)
        );
    }
}
