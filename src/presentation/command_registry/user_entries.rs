//! The alias layer of user-defined commands (#1344).
//!
//! Puts the English-word name (`alias`) attached to each registration of `[[user_commands]]`
//! (#867) into **the same word space** as the built-in commands. It lines up as a first-class
//! candidate in the palette (`:`) and can also be addressed by name from `[keybindings]`.
//!
//! # Why the accept / reject decision is gathered in this one place
//!
//! If the palette and the key bindings decided accept / reject separately, mismatches would
//! appear such as "it shows in the palette but does not work from the key" and "a word that should
//! have lost to a built-in works only from the key". Both go through [`resolve`].
//!
//! # Built-ins win
//!
//! An alias that collides with the word space of the built-in commands (command names + aliases,
//! globally unique since #1355) is **not adopted**. If the user side won instead, `copy` or
//! `delete` could be silently replaced with an external tool, and a mix-up of destructive
//! operations could not be diagnosed. The dropped word is returned as [`AliasConflict`], and the
//! caller uses it for `log::warn!` and for the validation in the settings dialog.

use crate::domain::config::{AppConfig, UserCommandConfig};
use crate::presentation::command_registry::{COMMANDS, is_well_formed_word, normalize_word};
use crate::presentation::components::menu;
use std::collections::HashSet;
use std::sync::OnceLock;

/// One user-defined command that can be addressed by name from the palette and the key bindings.
///
/// **The order index is merely "the position in the current settings" and is not the identity of
/// the registration.** What is passed from here to execution is always [`alias`](Self::alias);
/// the index is used only for the accept / reject decision (the limit of the band) and for
/// matching against the launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEntry {
    /// The order in `config.user_commands()` (the sequence of only the registrations that can be
    /// run).
    pub index: usize,
    /// The alias as written in the settings. **The only stable identifier that points at a
    /// registration.**
    pub alias: String,
    /// The display name that also appears in the launcher. It becomes the left side of a row in
    /// the palette.
    pub display: String,
}

/// The reason an alias cannot be adopted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasProblem {
    /// The word form violates the convention (`^[a-z0-9]+(-[a-z0-9]+)*$`).
    Malformed,
    /// Collides with the word space of the built-in commands (command names, aliases).
    Builtin,
    /// Collides with the alias of a user-defined command that came earlier (the one written
    /// first wins).
    Duplicate,
    /// It is at a position that does not fit in the band ([`menu::USER_CMD_CAPACITY`]), so an id
    /// cannot be assigned in the first place.
    OutOfBand,
}

impl AliasProblem {
    /// The i18n key that explains the reason (`user-command-alias-*`).
    pub fn message_key(self) -> &'static str {
        match self {
            AliasProblem::Malformed => "user-command-alias-malformed",
            AliasProblem::Builtin => "user-command-alias-builtin",
            AliasProblem::Duplicate => "user-command-alias-duplicate",
            AliasProblem::OutOfBand => "user-command-alias-out-of-band",
        }
    }
}

/// One alias that could not be adopted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasConflict {
    /// The order in `config.user_commands()` (the sequence of only the registrations that can be
    /// run).
    ///
    /// The same basis as [`UserEntry::index`]. The same alias can appear on several rows, so which
    /// row is meant is identified here rather than by the string (the settings dialog uses it to
    /// look up "was this row adopted").
    pub index: usize,
    /// The alias as written in the settings.
    pub alias: String,
    /// The display name of that registration (to show the user which row is meant).
    pub display: String,
    /// The reason it was dropped.
    pub problem: AliasProblem,
}

/// The normalized set of the word space of the built-in commands (command names + aliases).
///
/// `COMMANDS` is static, so it is built only once. The palette calls [`resolve`] on every
/// keystroke, so normalizing every word here each time would repeat the same allocation on every
/// keystroke.
fn builtin_words() -> &'static HashSet<String> {
    static WORDS: OnceLock<HashSet<String>> = OnceLock::new();
    WORDS.get_or_init(|| {
        COMMANDS
            .iter()
            .flat_map(|c| std::iter::once(c.name).chain(c.aliases.iter().copied()))
            .map(normalize_word)
            .collect()
    })
}

/// From the settings, obtains in one pass the registrations that can be addressed by name and the
/// aliases that could not be adopted (#1344).
///
/// What it scans is `config.user_commands()` — **the same sequence the launcher lines up**, and
/// the index is based on it too. If another sequence (the raw array `config.user_commands`) were
/// used, a registration in the middle of editing that lacks a display name or an executable
/// would shift the index, and a different command from the one chosen in the palette would be
/// launched.
///
/// A registration without an alias is counted neither as adopted nor as a conflict (launcher-only,
/// as before).
pub fn resolve(config: &AppConfig) -> (Vec<UserEntry>, Vec<AliasConflict>) {
    let mut entries: Vec<UserEntry> = Vec::new();
    let mut conflicts: Vec<AliasConflict> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();

    for (index, entry) in config.user_commands().iter().enumerate() {
        let Some(alias) = entry.alias() else {
            continue;
        };
        let display = entry.display_name().unwrap_or_default().to_string();
        let mut reject = |problem| {
            conflicts.push(AliasConflict {
                index,
                alias: alias.to_string(),
                display: display.clone(),
                problem,
            })
        };

        let word = match classify(alias, &taken) {
            Ok(word) => word,
            Err(problem) => {
                reject(problem);
                continue;
            }
        };
        if index >= menu::USER_CMD_CAPACITY {
            reject(AliasProblem::OutOfBand);
            continue;
        }
        taken.insert(word);

        entries.push(UserEntry {
            index,
            alias: alias.to_string(),
            display,
        });
    }

    (entries, conflicts)
}

/// Decides whether one alias can be used, and if so returns the normalized word.
///
/// `taken` is the normalized words **already held by other registrations**. Because [`resolve`]
/// and the input check of the settings dialog go through this same function, "the dialog accepted
/// it but it does not show in the palette" (or the reverse) cannot happen.
fn classify(alias: &str, taken: &HashSet<String>) -> Result<String, AliasProblem> {
    if !is_well_formed_word(alias) {
        return Err(AliasProblem::Malformed);
    }
    let word = normalize_word(alias);
    if builtin_words().contains(&word) {
        return Err(AliasProblem::Builtin);
    }
    if taken.contains(&word) {
        return Err(AliasProblem::Duplicate);
    }
    Ok(word)
}

/// Passes **the whole with the edited registration inserted at its original position** through
/// [`resolve`] and sees whether that row's alias would be adopted (#1344). Returns `None` if it
/// can be used, and the reason if not.
///
/// For the input check of the settings dialog. `entries` is all the registrations before editing
/// (the raw array `config.user_commands`), `editing` is the position of the row being edited
/// (`None` for an addition), and `candidate` is the registration about to be saved.
///
/// **The key point is to go through [`resolve`] instead of rebuilding the decision by hand** (PR
/// #1534 review P2 ×2). A form that "collects the aliases of the other rows and classifies from
/// the top" would differ from the registry's effective sequence in 3 ways:
///
/// 1. It counts rows that cannot be run (such as a missing `program`) — at run time those rows
///    are ignored, so another runnable row can use the same word, yet only the UI rejects it as
///    Duplicate
/// 2. Editing the **first** of a duplicate pair (the row that wins on the effective side) treats
///    the losing row behind it as first-wins, so it cannot be saved even though its contents were
///    not changed
/// 3. It cannot see the limit of the band ([`AliasProblem::OutOfBand`]) — because the position of
///    a registration is decided by the order of the list, not by the value of the input field. An
///    alias attached at a position beyond the 64th is silently dropped by `resolve`, so if the UI
///    accepted it, it would become "it could be saved but appears neither in the palette nor on
///    the keys"
pub fn validate_in_context(
    entries: &[UserCommandConfig],
    editing: Option<usize>,
    candidate: &UserCommandConfig,
) -> Option<AliasProblem> {
    let alias = candidate.alias()?;

    // Build the whole "this is what it becomes if saved" with the candidate inserted.
    let mut all = entries.to_vec();
    let pos = match editing.filter(|i| *i < all.len()) {
        Some(i) => {
            all[i] = candidate.clone();
            i
        }
        None => {
            all.push(candidate.clone());
            all.len() - 1
        }
    };

    // If the candidate itself is a registration that cannot be run, it does not appear in the
    // sequence of `resolve`. Check only the word form and the built-ins (the check of the
    // required fields runs first, so normally the dialog does not get here).
    if !all[pos].is_runnable() {
        return classify(alias, &HashSet::new()).err();
    }

    // The position in the sequence of only the registrations that can be run. The same basis as
    // the index `resolve` assigns.
    let runnable_index = all[..pos].iter().filter(|e| e.is_runnable()).count();
    let config = AppConfig {
        user_commands: Some(all),
        ..Default::default()
    };
    let (accepted, conflicts) = resolve(&config);
    if accepted.iter().any(|e| e.index == runnable_index) {
        return None;
    }
    conflicts
        .iter()
        .find(|c| c.index == runnable_index)
        .map(|c| c.problem)
}

/// Returns only the registrations that can be addressed by name (the adopted part of [`resolve`]).
pub fn user_entries(config: &AppConfig) -> Vec<UserEntry> {
    resolve(config).0
}

/// Looks up a registration from an alias. Separators (`-` / `_`) and case are ignored.
///
/// Used for resolution when a key is pressed. It looks up again from **the settings at that
/// moment**, so what it points at does not change even if the order is rearranged in the settings
/// dialog. An alias that was not adopted (collides with a built-in, malformed word form) gives
/// `None` — so as not to create the mismatch where something that does not show in the palette
/// works only from the key.
pub fn find_by_alias(config: &AppConfig, alias: &str) -> Option<UserEntry> {
    let want = normalize_word(alias);
    (!want.is_empty())
        .then(|| {
            user_entries(config)
                .into_iter()
                .find(|e| normalize_word(&e.alias) == want)
        })
        .flatten()
}

/// The user-defined command that the string confirmed in the address field points at (#1538).
/// `None` if it points at none — the caller resolves it **as a path, as before**.
///
/// The equivalent of Total Commander's Alias: typing `np` and pressing Enter launches the editor.
/// This is a route where merely typing an alias launches an arbitrary external process, so the
/// decision is placed in this one place.
///
/// # 3 conditions that suppress misfires
///
/// 1. **The word form matches the convention ([`is_well_formed_word`]).** Input that contains
///    `\` `/` `:` `.` `%` `~`, whitespace or uppercase letters is structurally out of scope. It
///    does not launch "because it could not be resolved as a path" but "**because it does not
///    have the shape of a path**" — if the failure of resolution were the material, a mistyped
///    path would fall straight into launching an external process. That **the given string is not
///    tidied here** (not even leading or trailing whitespace is dropped) is also part of this
///    condition: rewriting the input before the gate would make the set of "out of scope" differ
///    from the caller's normalization (PR #1647 review P2)
/// 2. **Exact match only.** The lookup is [`find_by_alias`] = the same rule as the palette and
///    `[keybindings]`, and does not go through the palette's prefix match / substring match
///    scoring ([`best_score`])
/// 3. **Only registered aliases.** Writing an alias is itself the consent to this feature
///    (`alias` is an optional field, #1344). If none is written, nothing happens
///
/// # It does not touch the file system
///
/// "If a folder of the same name actually exists, prefer it" is **not included** in the
/// decision. An existence check (`Path::exists` and the like) stalls the UI thread for tens of
/// seconds on an unreachable network drive (measured in #881 / #1192). Path priority is decided
/// by shape. Enter in the address field goes through normalization first, so for a 1-character
/// input the drive letter completion (`n` → `N:\`) wins, and by the time it gets here it is
/// already out of the word form.
///
/// # Delaying the loading of the settings
///
/// `load_config` is taken **as a closure** so that the gate on the word form sits before the
/// loading of the settings. `ConfigRepository::load` has no cache and runs the reading of
/// `config.toml` and the TOML parse, so it is not run every time a path is typed.
///
/// [`best_score`]: crate::presentation::command_registry::best_score
pub fn address_input_command(
    input: &str,
    load_config: impl FnOnce() -> AppConfig,
) -> Option<UserEntry> {
    if !is_well_formed_word(input) {
        return None;
    }
    find_by_alias(&load_config(), input)
}

/// The reason one element of the sequence of built-in commands (#1536) cannot be run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepProblem {
    /// A name that is not in the word space of the built-in commands (command names, aliases).
    /// The alias of a user command also falls here — what can be written in the sequence is only
    /// built-in commands.
    Unknown(String),
    /// A built-in command, but it cannot be run by name (not listed in the palette =
    /// `WM_COMMAND` not wired).
    NotRunnable(String),
}

impl StepProblem {
    /// The i18n key that explains the reason (`user-command-step-*`).
    pub fn message_key(&self) -> &'static str {
        match self {
            StepProblem::Unknown(_) => "user-command-step-unknown",
            StepProblem::NotRunnable(_) => "user-command-step-not-runnable",
        }
    }

    /// The name that had the problem (as written).
    pub fn name(&self) -> &str {
        match self {
            StepProblem::Unknown(name) | StepProblem::NotRunnable(name) => name,
        }
    }
}

/// Resolves the sequence of built-in commands (#1536) **all at once** into the built-in commands
/// to run.
///
/// If even one name cannot be resolved, it returns the first such name and does not start a
/// single step of the sequence (if it ran partway and then stopped, the user would have to trace
/// from the screen what had been done). The run time and the input check of the settings dialog
/// go through this same function — deciding separately would show up as the mismatch "it could be
/// saved but does not work" (the same reason as [`resolve`]).
///
/// The matching is [`by_name`](super::by_name) = the same rule as the palette and `[keybindings]`
/// (ignores separators and case, and also looks up aliases). Only commands listed in the palette
/// can be run by name, so an unlisted one is rejected as [`StepProblem::NotRunnable`].
pub fn resolve_steps(steps: &[&str]) -> Result<Vec<&'static super::Command>, StepProblem> {
    steps
        .iter()
        .map(|&step| match super::by_name(step) {
            Some(command) if command.in_palette => Ok(command),
            Some(_) => Err(StepProblem::NotRunnable(step.to_string())),
            None => Err(StepProblem::Unknown(step.to_string())),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::UserCommandConfig;

    /// The sequence (#1536) is resolved into built-in commands all at once. If even one cannot be
    /// looked up, it returns the first name. The alias of a user command is not a built-in, so it
    /// cannot be looked up (no recursion).
    #[test]
    fn resolve_steps_resolves_builtin_names_all_or_nothing() {
        let resolved = resolve_steps(&["select-all", "Clipboard_Copy"]).expect("resolve");
        assert_eq!(
            resolved.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![menu::IDM_EDIT_SELECT_ALL, menu::IDM_CLIPBOARD_COPY],
            "separators and case are ignored"
        );

        assert_eq!(
            resolve_steps(&["select-all", "win-merge", "no-such"]).err(),
            Some(StepProblem::Unknown("win-merge".to_string())),
            "returns the first name that could not be looked up"
        );

        let hidden = COMMANDS
            .iter()
            .find(|c| !c.in_palette)
            .expect("there is a command that is not listed in the palette");
        assert_eq!(
            resolve_steps(&[hidden.name]).err(),
            Some(StepProblem::NotRunnable(hidden.name.to_string()))
        );
    }

    /// One registration with an alias.
    fn entry(name: &str, alias: Option<&str>) -> UserCommandConfig {
        UserCommandConfig {
            name: Some(name.to_string()),
            alias: alias.map(str::to_string),
            program: Some("tool.exe".to_string()),
            ..Default::default()
        }
    }

    fn config_with(entries: Vec<UserCommandConfig>) -> AppConfig {
        AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        }
    }

    /// Only registrations that have an alias become addressable by name. The index matches the
    /// launcher's order.
    #[test]
    fn only_aliased_entries_become_addressable() {
        let config = config_with(vec![
            entry("差分", Some("winmerge")),
            entry("エディター", None),
            entry("端末", Some("term")),
        ]);
        let (entries, conflicts) = resolve(&config);

        assert!(conflicts.is_empty(), "{conflicts:?}");
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.index, e.alias.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (0, "winmerge"),
                // A registration without an alias also consumes an index (to match the launcher's
                // order).
                (2, "term"),
            ]
        );
    }

    /// A word typed in the address field points at a command only when it exactly matches a
    /// registered alias (#1538).
    #[test]
    fn address_input_runs_only_on_a_registered_alias() {
        let config = || config_with(vec![entry("エディター", Some("np"))]);

        assert_eq!(
            address_input_command("np", config).map(|e| e.alias),
            Some("np".to_string())
        );
        // Leading and trailing whitespace is not dropped. Tidying here would turn input that the
        // caller's normalization saw as "the shape of a path" back into a word afterwards (PR
        // #1647 review P2).
        assert!(address_input_command("  np  ", config).is_none());
        assert!(address_input_command("np ", config).is_none());
        // Separators are squeezed the same way as `find_by_alias` (the same word space as the
        // palette and the key bindings).
        let hyphened = || config_with(vec![entry("差分", Some("win-merge"))]);
        assert!(address_input_command("winmerge", hyphened).is_some());
        // A word with no registration does not point at a command = it is resolved as a path, as
        // before.
        assert!(address_input_command("zzz", config).is_none());
    }

    /// Input in the shape of a path does not become a launch target even if it contains a
    /// spelling that could match an alias (#1538).
    ///
    /// **It launches not "because it could not be resolved as a path" but "because it does not
    /// have the shape of a path".** If the failure of resolution were the material, a mistyped
    /// path would fall straight into launching an external process.
    #[test]
    fn path_shaped_input_never_runs_a_command() {
        let config = || {
            config_with(vec![
                entry("エディター", Some("np")),
                entry("端末", Some("term")),
            ])
        };

        for input in [
            "C:\\np",
            "np\\",
            "np/",
            "\\\\server\\np",
            "sftp://host/np",
            "search://C:/?q=np",
            ".np",
            "np.txt",
            "%TEMP%",
            "~np",
            "np term",
            " np ",
            " np",
            "NP",
            "np_",
            "",
            "   ",
        ] {
            assert!(
                address_input_command(input, config).is_none(),
                "'{input}' has become a launch target"
            );
        }
    }

    /// The gate on the word form sits before the loading of the settings (#1538).
    ///
    /// `ConfigRepository::load` has no cache and runs the reading of `config.toml` and the TOML
    /// parse. That it is not run every time a path is typed is pinned by the number of calls.
    #[test]
    fn a_path_shaped_input_does_not_read_the_config() {
        let loads = std::cell::Cell::new(0);
        let load = |input: &str| {
            address_input_command(input, || {
                loads.set(loads.get() + 1);
                config_with(vec![entry("エディター", Some("np"))])
            })
        };

        assert!(load("C:\\Users\\user").is_none());
        assert!(load("gdrive://root:Google%20Drive").is_none());
        assert_eq!(loads.get(), 0, "the settings are read for path input");

        assert!(load("np").is_some());
        assert_eq!(loads.get(), 1);
    }

    /// An alias that does not show in the palette does not work from keystrokes either (#1538).
    ///
    /// Since the lookup is delegated to [`find_by_alias`], a word that collided with a built-in,
    /// a malformed word form and one beyond the limit of the band are not adopted here either.
    /// Writing a separate lookup would create a word that "is not in the palette but launches only
    /// from the address field".
    #[test]
    fn aliases_the_palette_dropped_do_not_run_from_the_address_bar() {
        // It collides with the built-in `copy`, so it is not adopted (the built-in wins).
        let shadowing = || config_with(vec![entry("横取り", Some("copy"))]);
        assert!(address_input_command("copy", shadowing).is_none());

        // For a duplicate, the one written first wins, and it cannot be looked up by the display
        // name of the loser.
        let duplicated = || {
            config_with(vec![
                entry("こちら", Some("tool")),
                entry("あちら", Some("t-o-o-l")),
            ])
        };
        assert_eq!(
            address_input_command("tool", duplicated).map(|e| e.display),
            Some("こちら".to_string())
        );
    }

    /// A registration that cannot be run (lacks a display name, or does not have exactly one of an
    /// executable and steps) does not consume an index.
    ///
    /// If this looked at the raw array instead of `config.user_commands()`, an empty row in the
    /// middle of editing would shift the index and show up as "a different command from the one
    /// chosen in the palette is launched".
    #[test]
    fn unrunnable_entries_do_not_shift_the_index() {
        let config = config_with(vec![
            UserCommandConfig {
                name: Some("打ちかけ".to_string()),
                alias: Some("wip".to_string()),
                ..Default::default()
            },
            entry("差分", Some("winmerge")),
        ]);
        let (entries, _) = resolve(&config);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].alias, "winmerge");
        assert_eq!(entries[0].index, 0);
    }

    /// An alias that collides with the word space of the built-in commands is not adopted (the
    /// built-in wins).
    ///
    /// The same for a command name (`copy`) and an alias (`cp`). The matching uses the form with
    /// hyphens removed, so `newfolder` is regarded as the same word as `new-folder` (a spelling
    /// with uppercase letters is dropped earlier at the word form stage, so it does not get
    /// here).
    #[test]
    fn builtin_words_win() {
        for alias in ["copy", "cp", "newfolder", "new-folder"] {
            let config = config_with(vec![entry("横取り", Some(alias))]);
            let (entries, conflicts) = resolve(&config);
            assert!(entries.is_empty(), "'{alias}' has been adopted");
            assert_eq!(
                conflicts.iter().map(|c| c.problem).collect::<Vec<_>>(),
                vec![AliasProblem::Builtin],
                "'{alias}'"
            );
        }
    }

    /// For a duplicate between user-defined ones, the one written first wins.
    #[test]
    fn the_first_of_duplicate_aliases_wins() {
        let config = config_with(vec![
            entry("こちら", Some("tool")),
            // A spelling that differs only in separators is also the same word.
            entry("あちら", Some("t-o-o-l")),
        ]);
        let (entries, conflicts) = resolve(&config);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display, "こちら");
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].problem, AliasProblem::Duplicate);
        assert_eq!(conflicts[0].display, "あちら");
    }

    /// An alias whose word form violates the convention is not adopted.
    #[test]
    fn malformed_aliases_are_rejected() {
        for alias in [
            "Tool",
            "my tool",
            "tool_x",
            "-tool",
            "tool-",
            "a--b",
            "ツール",
        ] {
            let config = config_with(vec![entry("登録", Some(alias))]);
            let (entries, conflicts) = resolve(&config);
            assert!(entries.is_empty(), "'{alias}' has been adopted");
            assert_eq!(
                conflicts.iter().map(|c| c.problem).collect::<Vec<_>>(),
                vec![AliasProblem::Malformed],
                "'{alias}'"
            );
        }
    }

    /// A registration at a position that does not fit in the band cannot have an alias (because an
    /// id cannot be assigned).
    #[test]
    fn entries_beyond_the_band_cannot_be_addressed() {
        let mut entries: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| entry(&format!("登録{i}"), None))
            .collect();
        entries.push(entry("溢れた", Some("overflow")));

        let (accepted, conflicts) = resolve(&config_with(entries));
        assert!(accepted.is_empty());
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].problem, AliasProblem::OutOfBand);
    }

    /// The lookup from an alias ignores separators and case, and returns only the adopted part.
    #[test]
    fn find_by_alias_matches_the_registry_rules() {
        let config = config_with(vec![
            entry("差分", Some("win-merge")),
            entry("横取り", Some("copy")),
        ]);

        assert_eq!(
            find_by_alias(&config, "winmerge").map(|e| e.display),
            Some("差分".to_string())
        );
        assert_eq!(
            find_by_alias(&config, "WIN_MERGE").map(|e| e.display),
            Some("差分".to_string())
        );
        // A word that lost to a built-in cannot be looked up from the key either (so as not to
        // create a mismatch with the palette).
        assert_eq!(find_by_alias(&config, "copy"), None);
        assert_eq!(find_by_alias(&config, ""), None);
        assert_eq!(find_by_alias(&config, "unknown"), None);
    }

    // ===== Input check of the settings dialog (PR #1534 review P2 ×2) =====

    /// One registration about to be added.
    fn candidate(alias: &str) -> UserCommandConfig {
        entry("候補", Some(alias))
    }

    /// The plain decision (word form, built-in, duplicate) agrees with [`resolve`].
    #[test]
    fn validate_in_context_agrees_with_resolve() {
        assert_eq!(
            validate_in_context(&[], None, &candidate("win-merge")),
            None
        );
        assert_eq!(
            validate_in_context(&[], None, &candidate("Win Merge")),
            Some(AliasProblem::Malformed)
        );
        assert_eq!(
            validate_in_context(&[], None, &candidate("copy")),
            Some(AliasProblem::Builtin)
        );
        assert_eq!(
            validate_in_context(&[entry("既存", Some("t-o-o-l"))], None, &candidate("tool")),
            Some(AliasProblem::Duplicate)
        );
        // A registration without an alias needs no check at all.
        assert_eq!(validate_in_context(&[], None, &entry("無名", None)), None);
    }

    /// **A row that cannot be run does not hold its word.**
    ///
    /// What `resolve` scans is `config.user_commands()` (only the rows that can be run), so even
    /// if a hand-written config has an `alias = "tool"` that lacks `program`, another runnable row
    /// can use `tool` at run time. If only the UI rejected it as Duplicate, the reason it cannot be
    /// saved would differ from the actual state.
    #[test]
    fn an_unrunnable_row_does_not_reserve_its_alias() {
        let broken = UserCommandConfig {
            name: Some("打ちかけ".to_string()),
            alias: Some("tool".to_string()),
            ..Default::default() // no program = cannot be run
        };
        assert_eq!(
            validate_in_context(&[broken], None, &candidate("tool")),
            None
        );
    }

    /// **The first of a duplicate pair (the row that wins on the effective side) can be saved
    /// without changing its contents.**
    ///
    /// With a form that "collects the aliases other than its own", the losing row behind it would
    /// be treated as first-wins, and when only the arguments are fixed without changing the alias,
    /// it would be rejected by its own word.
    #[test]
    fn the_winning_row_of_a_duplicate_pair_can_still_be_saved() {
        let rows = vec![entry("勝ち", Some("tool")), entry("負け", Some("tool"))];
        // The first (index 0) is the row adopted on the effective side. It passes even if edited.
        assert_eq!(
            validate_in_context(&rows, Some(0), &candidate("tool")),
            None
        );
        // The one behind (index 1) is the row that was losing from the start. It stays Duplicate.
        assert_eq!(
            validate_in_context(&rows, Some(1), &candidate("tool")),
            Some(AliasProblem::Duplicate)
        );
    }

    /// **The limit of the band is also rejected here.**
    ///
    /// An alias attached at a position beyond the 64th is dropped by `resolve` as `OutOfBand`, so
    /// if the UI accepted it, it would become "it could be saved but appears neither in the
    /// palette nor in the key bindings".
    #[test]
    fn a_row_beyond_the_band_is_rejected_at_input_time() {
        let full: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| entry(&format!("登録{i}"), None))
            .collect();
        assert_eq!(
            validate_in_context(&full, None, &candidate("overflow")),
            Some(AliasProblem::OutOfBand)
        );
        // With one fewer it fits exactly (that the direction of the boundary is not mixed up).
        assert_eq!(
            validate_in_context(&full[..full.len() - 1], None, &candidate("overflow")),
            None
        );
    }

    /// Even for settings with no registration it merely returns empty and does not count it as a
    /// problem.
    #[test]
    fn an_empty_config_yields_nothing() {
        let (entries, conflicts) = resolve(&AppConfig::default());
        assert!(entries.is_empty());
        assert!(conflicts.is_empty());
    }
}
