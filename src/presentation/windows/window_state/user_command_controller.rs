//! Launching user-defined external commands (the launcher) (#867, `Ctrl+U`).
//!
//! Lists the external tools registered in the `[[user_commands]]` setting in a popup and launches
//! the chosen one with arguments built from the selection state. It corresponds to the launcher of
//! traditional file managers (the "external commands" of Daina Filer, `B` of AFxW), and is a slot
//! independent of `X` (run by association), `E` (edit) and `V` (the registered viewer, #855).
//!
//! # Why individual entries are not listed on the menu bar
//!
//! The menu bar is built only once at startup ([`menu::create_menu`]). Listing the entries there
//! directly would mean a command added in the settings dialog does not show up until the next
//! startup. The popup is built every time it is pressed, so this staleness structurally cannot
//! happen.
//!
//! # How the target is taken
//!
//! - `$F` / `$N` (the cursor item) are taken from [`NavigationController::get_focused_item`], and
//!   `..` ([`FileType::ParentDir`]) is dropped. The `FileItem` of `..` has a **path that is the
//!   parent folder itself**, so letting it through would make the external tool act on the parent
//!   folder (the same type as #1103 / #1113).
//! - `$MF` (the checked items) comes from [`Pane::get_selected_file_items`], so the exclusion of
//!   `..` follows the central filter (#1274). If nothing is checked, it falls back to the single
//!   cursor row.
//! - Only OS file system paths can be passed to an external process, so items are narrowed by
//!   `local_physical_source_ok` (the same viewpoint as #1278) and folders by
//!   `local_physical_dest_ok` (the same viewpoint as #877). **Mixing the two up makes search
//!   results (`search://`) disagree.**
//!
//! Only the right-click in the tree (#1735) targets **the clicked node** rather than the list.
//! [`MacroTarget`] carries which one it was launched from, and the way the values are made differs
//! at a single place, `macro_values`.
//!
//! # The number of launches (#1345)
//!
//! The default is once, plugging the values above as they are into a single command line (`$MF`
//! passes all of them to one process). Only an entry that writes `per_item` splits into a form that
//! launches **once per checked item**. The decision whether to split is made at a single place,
//! `run_action`, from two materials — the `per_item` setting and **whether the template uses a
//! macro that points at an item** (`CommandMacro::is_per_item`). Without looking at the latter, an
//! entry that uses only `$D` would line up N processes with the same arguments.
//!
//! How many launches to make is held by [`LaunchPlan`] as a sequence of values, and the count gate
//! (`confirm_threshold`) is carried on the same plan. The launching side only consumes the plan in
//! order and holds no judgment.
//!
//! [`menu::create_menu`]: crate::presentation::components::menu::create_menu
//! [`FileType::ParentDir`]: crate::domain::FileType::ParentDir
//! [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items

use super::popup_host::{self, PopupRequest};
use super::{NavigationController, WindowState};
use crate::application::item_condition::ItemCondition;
use crate::application::item_model::MetadataKey;
use crate::domain::config::UserCommandConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::user_command::CommandMacro;
use crate::infrastructure::user_command_launch::{MacroValues, UserCommandError};
use crate::presentation::components::menu;
use std::cell::OnceCell;
use windows::Win32::Foundation::HWND;

/// What actually happens when the launcher (`Ctrl+U`) is pressed.
///
/// The judgment part, which involves neither process launch nor menu display, is cut out here so
/// that it can be verified as a table (the same type as `ViewerAction` of #855).
#[derive(Debug, PartialEq, Eq)]
enum LauncherAction {
    /// Show the popup with this list (the [`MenuEntries`] hold both the ids and the display names).
    Show(MenuEntries),
    /// Report by toast why it cannot be opened.
    Warn(UserCommandBlocked),
}

/// The target against which the candidates listed on the menu are narrowed (`patterns`, #1358 /
/// `when`, #1736).
///
/// **The caller must always state it explicitly** (there is no default). If it could be omitted,
/// a caller added later who thinks it chose "no target" would actually fall to the equivalent of
/// `ActivePane` — a mix-up that arises for the same reason as [`MacroTarget`].
pub struct MenuTarget<'a> {
    /// The display name that `patterns` matches against. `None` at a place where the target is
    /// not determined (the margin of the list).
    name: Option<String>,
    /// The target itself that `when` matches against.
    condition: ConditionTarget<'a>,
}

/// The part of [`MenuTarget`] that distinguishes how `when` is matched.
enum ConditionTarget<'a> {
    /// A place where the target is not determined (the margin of the list). An entry that writes
    /// `when` is not shown.
    None,
    /// Items of the list (equivalent to [`Pane::get_selected_file_items_with_metadata`]). **It is
    /// heavy to fetch again on every call**, so it is held as a lazy closure called once, only when
    /// there is actually a candidate that has `when`. Each item comes with the scanned metadata
    /// (#2578) that the list model holds.
    ///
    /// [`Pane::get_selected_file_items_with_metadata`]: crate::presentation::components::pane::Pane::get_selected_file_items_with_metadata
    Selection(&'a dyn Fn() -> Vec<(FileItem, MetadataKey)>),
    /// The "place" that a tree node or tab points at. It has no real entity other than a name and a
    /// kind (folder).
    Place { name: Option<String> },
}

impl<'a> MenuTarget<'a> {
    /// A place where the target is not determined (the margin of the list).
    pub fn none() -> Self {
        Self {
            name: None,
            condition: ConditionTarget::None,
        }
    }

    /// The target is an item of the list (the `Ctrl+U` launcher / the right-click in the list). A
    /// launch named by an alias or a key binding is not narrowed, so it does not pass through
    /// here.
    ///
    /// `name` is the display name that `patterns` matches against (the cursor item of the pressed
    /// row). `selected` is a closure, called only when there is a candidate that has `when`, that
    /// fetches the selection set (and each item's scanned metadata, #2578).
    pub fn selection(
        name: Option<String>,
        selected: &'a dyn Fn() -> Vec<(FileItem, MetadataKey)>,
    ) -> Self {
        Self {
            name,
            condition: ConditionTarget::Selection(selected),
        }
    }

    /// The target is the place that a tree node or tab points at (#1735 / #1734).
    pub fn place(name: Option<String>) -> Self {
        Self {
            name: name.clone(),
            condition: ConditionTarget::Place { name },
        }
    }
}

/// The entries listed in the popup, and the band ids assigned to that list (#867 / #1440 / #1358).
///
/// # The id is "the position in the displayed list", not the position in the config
///
/// Formerly the index in `config.user_commands()` was added as it was to
/// [`menu::USER_CMD_FIRST`]. Until the narrowing by `patterns` (#1358) came in, the two coincided,
/// but the moment it did they drifted apart — and because **the check against the limit
/// ([`menu::USER_CMD_CAPACITY`]) took effect before the narrowing**, when a matching entry sat
/// beyond the limit, a "popup with no runnable item at all" (only a separator and "N not shown")
/// appeared (PR #1923 review, P3). For the same reason, the right-click menu silently dropped
/// matching entries beyond the limit.
///
/// So the limit is applied **after narrowing**, and the id is the position in the remaining list
/// (the slot). What it resolves against is not a fresh read of `config` but **the list this type
/// itself holds** — it is carried to the confirmation of the selection in `PopupRequest`'s `data`,
/// so the row the user saw and clicked structurally matches the entry that is launched. This is
/// the same practice the tag band (#1317) already takes, and no mix-up occurs even if
/// `config.toml` is reordered while it is open (the hole that PR #1534 / #1733 review P2 closed
/// also stays closed, since there is no room to read it again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntries {
    /// The entries **in the displayed order**. The band id is decided by the position in this
    /// list.
    shown: Vec<UserCommandConfig>,
    /// The number that did not fit in the band (64 slots). **Only entries that passed the
    /// narrowing are counted** — if entries that did not match were also counted as "did not fit",
    /// it would read as if things that should never appear were hidden.
    dropped: usize,
}

impl MenuEntries {
    /// The entries listed in the `Ctrl+U` launcher (every runnable entry is a candidate).
    pub fn for_launcher(config: &crate::domain::config::AppConfig, target: &MenuTarget) -> Self {
        Self::collect(config, target, |_| true)
    }

    /// The entries listed in the right-click menu (#1440 / #1735) (only entries that write `scope`
    /// are candidates).
    pub fn for_context_menu(
        config: &crate::domain::config::AppConfig,
        scope: crate::domain::user_command::ContextMenuScope,
        target: &MenuTarget,
    ) -> Self {
        Self::collect(config, target, |entry| entry.shows_in(scope))
    }

    /// Narrows the candidates and applies the band limit to **the list after narrowing**.
    fn collect(
        config: &crate::domain::config::AppConfig,
        target: &MenuTarget,
        keep: impl Fn(&UserCommandConfig) -> bool,
    ) -> Self {
        // Fetch the selection set only when there is a candidate that has `when` (#1736). The
        // lowercase name of each item is made just once and shared among the entries
        // (`ItemCondition::matcher` is built once per entry).
        let selection: OnceCell<Vec<(FileItem, String, MetadataKey)>> = OnceCell::new();
        let matching: Vec<UserCommandConfig> = config
            .user_commands()
            .into_iter()
            .filter(|entry| keep(entry))
            .filter(|entry| UserCommandController::matches_target(entry, target.name.as_deref()))
            .filter(|entry| UserCommandController::matches_condition(entry, target, &selection))
            .cloned()
            .collect();
        let dropped = matching.len().saturating_sub(menu::USER_CMD_CAPACITY);
        let mut shown = matching;
        shown.truncate(menu::USER_CMD_CAPACITY);
        Self { shown, dropped }
    }

    /// The `(command id, display name)` pairs to add to the menu.
    ///
    /// An entry lacking a display name has already been dropped by `config.user_commands()`, so no
    /// row disappears here (this `filter_map` is not there to avoid building a list that falls to
    /// `unwrap_or_default`; it merely strips the `Option` because of the type).
    pub fn items(&self) -> Vec<(usize, String)> {
        self.shown
            .iter()
            .enumerate()
            .filter_map(|(slot, entry)| {
                entry
                    .display_name()
                    .map(|name| (menu::USER_CMD_FIRST + slot, name.to_string()))
            })
            .collect()
    }

    /// Whether there is no entry to list at all.
    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// The number that did not fit in the band (stated explicitly at the end of the popup).
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// Looks up the entry that a band id points at, from **the list as it was when that id was
    /// assigned**. `None` if the id is outside the band or out of range.
    ///
    /// # The point is that it does not take the settings as an argument
    ///
    /// Formerly it took `&AppConfig` and looked up by the index in `user_commands()`, so "pass the
    /// same snapshot as when the menu was listed" was a convention on the caller. What this type
    /// holds is **the listed entries themselves**, so that convention is guarded by the type.
    pub fn entry_for_command_id(&self, id: usize) -> Option<UserCommandConfig> {
        let slot = menu::user_cmd_index(id)?;
        self.shown.get(slot).cloned()
    }
}

/// What actually happens when an item of the launcher is chosen.
#[derive(Debug, PartialEq, Eq)]
enum RunAction {
    /// Launch according to this plan (the `Box` evens out the size difference from the other
    /// branches).
    Launch(Box<LaunchPlan>),
    /// Report by toast why it cannot be launched.
    Warn(UserCommandBlocked),
}

/// The launch plan (the content of the entry, and the values **for each single launch**, #867 /
/// #1345).
///
/// The count gate ([`confirm_from`](Self::confirm_from)) is carried on the plan for the same
/// reason as in `E` (#1490) — the threshold is a config value, so reading it again on the
/// side-effect side would read the disk twice per keystroke, and the judgment and the gate could
/// see settings of different generations.
#[derive(Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    entry: UserCommandConfig,
    /// The sequence of values, one per launch. **The outer length is the number of launches**, and
    /// for an entry that does not write `per_item` it has just one element (exactly the behavior
    /// before #1345).
    values: Vec<MacroValues>,
    /// If the number of launches is **at least** this number, confirm before launching. `None`
    /// means no confirmation (threshold `0`).
    confirm_from: Option<usize>,
    /// For an entry that uses `$I` (#1537), the material for asking for input before launching.
    /// `None` if it is not used.
    prompt: Option<InputPrompt>,
}

/// The material shown in the input dialog of `$I` (#1537).
#[derive(Debug, PartialEq, Eq)]
struct InputPrompt {
    /// The dialog title (including the entry name).
    title: String,
    /// The initial value of the input field (the name of the cursor item; empty if none).
    initial: String,
}

impl LaunchPlan {
    /// Whether some dialog should be shown before launching (either the input `$I` or the count
    /// confirmation).
    fn needs_dialog(&self) -> bool {
        self.prompt.is_some() || self.needs_confirm()
    }

    /// Distributes the input that was asked for to every launch. Even with `per_item` it is asked
    /// only once, and every launch uses the same value.
    fn fill_input(&mut self, input: std::ffi::OsString) {
        for values in &mut self.values {
            values.input = Some(input.clone());
        }
    }

    /// The number of processes to start. Used for the gate's judgment and its wording.
    ///
    /// What is counted is **the number of launches**, not the number of targets, because what this
    /// gate guards against is the accident of "N processes starting up at once". With `$MF` (N
    /// arguments to one process) the process is one even as the count grows, and the shape of the
    /// accident is different — whether to put a gate on that was already decided in #1371 as
    /// "different intent, so a separate Issue", so it is counted as 1 here. This intentionally
    /// differs from `E` ([`EditPlan::target_count`]), which counts the number of items.
    ///
    /// [`EditPlan::target_count`]:
    ///     crate::presentation::windows::window_state::file_execute_controller::EditPlan
    fn launch_count(&self) -> usize {
        self.values.len()
    }

    /// Whether a confirmation dialog should be shown before launching.
    fn needs_confirm(&self) -> bool {
        self.confirm_from
            .is_some_and(|threshold| self.launch_count() >= threshold)
    }
}

/// The reason an external command cannot be launched (#867).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum UserCommandBlocked {
    /// Not a single external command is registered in the settings.
    NotConfigured,
    /// There are entries, but none matched `patterns` (#1358, the name of the cursor row) or
    /// `when` (#1736, all of the selected items).
    ///
    /// **Not folded into [`NotConfigured`](Self::NotConfigured).** Telling a user who has written
    /// narrowing "nothing is registered" is untrue, and where they must go to fix it (add an entry,
    /// or fix `patterns` / `when`) also differs (the same reason as `NoRuleMatched` of `V`).
    NoneForTarget,
    /// The entry for the alias named by `[keybindings]` no longer exists (#1344).
    ///
    /// It happens when that entry was deleted, or its alias rewritten, in the settings dialog after
    /// startup. Silently doing nothing would look only like "the key stopped working", so the
    /// reason is shown.
    UnknownAlias,
    /// The target is not a local real entity (cloud / archive / pseudo file system / Recycle Bin).
    /// An entry that uses no macro (it only launches an application) is not stopped here.
    NotLocal,
    /// The value of a macro in use cannot be taken from the current state (using `$O` in the
    /// single-pane view, etc.).
    Missing(CommandMacro),
    /// A working-directory macro (`$MF` / `$MO`) points at multiple items (#2395). A working
    /// directory can receive only one.
    MultiValuedWorkingDir(CommandMacro),
    /// `CreateProcessW` failed (the executable does not exist, a typo in the entry).
    LaunchFailed,
}

/// **Where** the value plugged into a macro is taken from (#1735).
///
/// The caller must always **state** one of the two explicitly (there is no default). If whoever
/// adds the next right-click menu could write it without deciding "what is the target", a mix-up
/// would come in on the spot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroTarget {
    /// The list of the active pane (the `Ctrl+U` launcher / the right-click in the list / an
    /// alias).
    ActivePane,
    /// The node right-clicked in the tree (#1735).
    ///
    /// It must not be filled with the focused row of the list — the tree can point at **a place
    /// different** from the active pane, so the external tool would run on a target unrelated to
    /// the node the user clicked (the same type as #1103 / #1113). The node is carried in
    /// `PopupRequest`'s `data`, so even if the selection moves while the menu is open, it stays
    /// the clicked row.
    TreeNode(crate::domain::virtual_path::VirtualPath),
    /// The tab right-clicked in the tab bar (#1734).
    ///
    /// It must not be filled with the active tab — the clicked tab is not necessarily the active
    /// one, and then the external tool would run at a place the user is not looking at (the same
    /// reason as [`TreeNode`](Self::TreeNode)).
    ///
    /// **The pane number is carried along too.** A tab always belongs to one of the panes, and the
    /// "opposite" of `$O` (opposite pane) is the side as seen from that pane. If counted from the
    /// active pane, then when a tab on the inactive side is clicked, `$D` and `$O` could point at
    /// the same pane.
    Tab {
        pane_index: usize,
        path: crate::domain::virtual_path::VirtualPath,
    },
}

pub struct UserCommandController;

impl UserCommandController {
    /// Opens the launcher popup and launches the entry that was chosen (`Ctrl+U`).
    ///
    /// The popup (`popup_host`; both the own popup #853 and the fallback to `TrackPopupMenu`) is
    /// synchronous (it does not return until closed), so the launch happens **after it closes**
    /// (the same form as the breadcrumb flyout of #825).
    ///
    /// **The settings are read only once, and the chosen id is matched against the snapshot taken
    /// when the list was built** (PR #1733 review, P2). The id is a dynamic band
    /// ([`menu::USER_CMD_FIRST`]) that merely mirrors the index in the list order, so if
    /// `config.toml` is reordered while the menu is open, a side that reads it again would point at
    /// **an entry different from the name the user saw and clicked**. As long as the index stays
    /// within the valid range, even a range check cannot prevent it, and what gets launched is an
    /// arbitrary external process. The carrier is `PopupRequest`'s `data` — a slot into which only
    /// values that do not borrow `WindowState` go, which is exactly what is needed here.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread (it does not take
    /// `WindowState` as an argument because it runs the popup's modal loop, #1725. Command dispatch
    /// calls while holding `&mut WindowState`, so it arrives after posting with
    /// `AppMessage::ShowPopupMenu`).
    pub unsafe fn open_launcher(window: HWND) {
        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let config = Self::config(state);
                    let target_name = Self::active_pane_target_name(state);
                    let active_index = state.ui.pane_manager.active_pane_index();
                    let get_selected = || {
                        state.ui.pane_manager.panes[active_index]
                            .get_selected_file_items_with_metadata()
                    };
                    let target = MenuTarget::selection(target_name, &get_selected);
                    let entries = match Self::launcher_action(&config, &target) {
                        LauncherAction::Show(entries) => entries,
                        LauncherAction::Warn(reason) => {
                            Self::warn(state, reason);
                            return None;
                        }
                    };
                    let anchor = popup_host::active_list_anchor(state, window);
                    let builder = Self::build_launcher_menu(state, &entries)?;
                    Some(PopupRequest::new(builder, window, anchor).with_data(entries))
                },
                |state, cmd, entries| {
                    if let Some(entry) = entries.entry_for_command_id(cmd) {
                        Self::run_entry(state, entry, MacroTarget::ActivePane, window);
                    }
                    || {}
                },
            );
        }
    }

    /// The entries listed in the launcher. If there is nothing to list, returns the reason.
    ///
    /// The correspondence between the list and the ids is held by [`MenuEntries`] (the reason the
    /// limit is applied after narrowing and the id is the position in the remaining list is in its
    /// doc). What does not fit in the band is dropped, but **the fact that it was dropped is stated
    /// explicitly on the popup side** (dropping silently would be misread as "everything is
    /// shown").
    ///
    /// It receives the settings rather than reading them itself so that **the id is resolved from
    /// the same snapshot as the one it was listed from** (see the doc of
    /// [`open_launcher`](Self::open_launcher)).
    fn launcher_action(
        config: &crate::domain::config::AppConfig,
        target: &MenuTarget,
    ) -> LauncherAction {
        let runnable = config.user_commands();
        if runnable.is_empty() {
            return LauncherAction::Warn(UserCommandBlocked::NotConfigured);
        }

        let entries = MenuEntries::for_launcher(config, target);
        if entries.is_empty() {
            // There are entries but not one remained = none matched the target (`patterns` /
            // `when`). Do not fold it into "not registered" — where to go to fix it (add an entry,
            // or fix `patterns`) differs, so folding it would give guidance that is untrue (the
            // same as `NoRuleMatched` of `V`).
            //
            // **Do not branch on whether `dropped` is set.** The limit is applied after narrowing,
            // so if not one entry matches, `dropped` is also 0 (formerly this was
            // `items.is_empty() && dropped == 0`, and when a matching entry sat beyond the limit
            // it showed a "popup with no runnable item", PR #1923 review, P3).
            return LauncherAction::Warn(UserCommandBlocked::NoneForTarget);
        }
        LauncherAction::Show(entries)
    }

    /// The entries to put on the right-click menu (#1440 / #1735).
    ///
    /// **The point is that it returns the listed entries themselves.** Both assigning the ids and
    /// resolving them are completed inside [`MenuEntries`], so the caller does not need to promise
    /// to "look up by the same list as the one listed" (formerly it returned `Vec<(id, display
    /// name)>`, with a convention to pass **the same `config`** again at selection). Carry this
    /// value in `PopupRequest`'s `data` until the selection is confirmed.
    ///
    /// What does not fit in the band ([`menu::USER_CMD_CAPACITY`]) is dropped (because an id cannot
    /// be assigned; the same boundary as [`AliasProblem::OutOfBand`] of aliases). **The limit is
    /// applied after narrowing**, so an entry matching both `scope` and `target_name` is never
    /// silently lost just because it sits beyond the limit (PR #1923 review, P3).
    ///
    /// `target` is the pressed target (seen by both `patterns` of #1358 and `when` of #1736). At a
    /// place where the target is not determined (the margin of the list), pass
    /// [`MenuTarget::none`].
    ///
    /// [`AliasProblem::OutOfBand`]:
    ///     crate::presentation::command_registry::user_entries::AliasProblem::OutOfBand
    pub fn context_menu_entries(
        config: &crate::domain::config::AppConfig,
        scope: crate::domain::user_command::ContextMenuScope,
        target: &MenuTarget,
    ) -> MenuEntries {
        MenuEntries::for_context_menu(config, scope, target)
    }

    /// Whether this entry is listed on `target_name` (#1358).
    ///
    /// An entry that does not write `patterns` is **always listed** (the behavior before #1358).
    /// If it does, it is matched with [`NameMatcher`], and it is not listed at a place where the
    /// target is not determined (`None`) — there is no reason to show an entry that says "show only
    /// for this extension" where there is no target.
    ///
    /// **A pattern that cannot be read (only whitespace) is treated as no narrowing.** If it were
    /// dropped here, the entry would vanish from everywhere the moment of a typo, leaving no clue
    /// for fixing it (this is a field that decides only whether to list, so it is aligned with the
    /// same leniency as unknown spellings in `context_menus`).
    ///
    /// [`NameMatcher`]: crate::domain::name_matcher::NameMatcher
    fn matches_target(entry: &UserCommandConfig, target_name: Option<&str>) -> bool {
        use crate::domain::name_matcher::NameMatcher;

        let Some(patterns) = entry.patterns() else {
            return true;
        };
        let Some(matcher) = NameMatcher::parse(patterns) else {
            return true;
        };
        target_name.is_some_and(|name| matcher.matches(name, &name.to_lowercase()))
    }

    /// Whether this entry is listed on `target` (#1736, `when`). It is a separate field from
    /// [`matches_target`](Self::matches_target) (`patterns`), combined with **AND**.
    ///
    /// An entry that does not write `when`, or whose parse result is empty (it writes only
    /// `content:` and the like), is **always listed** (the same leniency as `patterns`, #1446).
    fn matches_condition(
        entry: &UserCommandConfig,
        target: &MenuTarget,
        selection: &OnceCell<Vec<(FileItem, String, MetadataKey)>>,
    ) -> bool {
        let Some(when) = entry.when() else {
            return true;
        };
        // Metadata conditions (#2578) are not dropped; they are evaluated with the values the list
        // has already scanned. No scan is started from here (it does not read every item each time
        // the menu is opened), so an item not yet scanned cannot be confirmed to satisfy it and is
        // a mismatch — that entry is not listed.
        let parsed = ItemCondition::parse_for_listing(when);
        if parsed.condition.is_empty() {
            return true;
        }
        let matcher = parsed.condition.matcher();
        match &target.condition {
            ConditionTarget::None => false,
            ConditionTarget::Selection(get_selected) => {
                let items = selection.get_or_init(|| {
                    get_selected()
                        .into_iter()
                        .map(|(item, metadata)| {
                            let lower = item.name.to_lowercase();
                            (item, lower, metadata)
                        })
                        .collect()
                });
                if items.is_empty() {
                    return false;
                }
                items.iter().all(|(item, lower, metadata)| {
                    matcher.matches_with_metadata(item, lower, metadata.value())
                })
            }
            ConditionTarget::Place { name } => {
                // size / date / attr require a real entity, so matching a "place" that has none
                // against a synthetic `FileItem` always mismatches and the listing silently
                // disappears.
                if !parsed.condition.reads_only_name_and_kind() {
                    return false;
                }
                // A name condition on a target whose name cannot be taken (a drive root, etc.)
                // cannot be judged.
                if name.is_none() && parsed.condition.name().is_some() {
                    return false;
                }
                let synthetic = Self::synthetic_place_item(name.as_deref().unwrap_or(""));
                let lower = synthetic.name.to_lowercase();
                matcher.matches(&synthetic, &lower)
            }
        }
    }

    /// The `FileItem` synthesized for matching a place against `when` (#1736). Apart from the name
    /// and the kind (folder) it has no real entity — size 0, attributes 0, modified None — and it
    /// is used only for conditions where `reads_only_name_and_kind` is true.
    fn synthetic_place_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// The display name of the cursor row of the active pane, which is the target of the narrowing
    /// (#1358).
    ///
    /// `..` ([`FileType::ParentDir`](crate::domain::FileType::ParentDir)) is not made the target —
    /// for the same reason it is dropped from the macro targets, there is no point in showing
    /// entries selectively according to `..`.
    fn active_pane_target_name(state: &WindowState) -> Option<String> {
        let index = state.ui.pane_manager.active_pane_index();
        let item = NavigationController::get_focused_item(state, index)?;
        (item.file_type != crate::domain::FileType::ParentDir).then_some(item.name)
    }

    /// Adds the launcher's items. The display position is **the top left of the active pane's
    /// list** (it is also opened from the keyboard `Ctrl+U` and the command palette, so showing it
    /// at the mouse cursor position could open it "somewhere on another monitor". A corner of the
    /// list is always on screen and near the target of the operation) — that is decided by
    /// [`popup_host::active_list_anchor`].
    fn build_launcher_menu(
        state: &WindowState,
        entries: &MenuEntries,
    ) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        let theme = &state.ui.theme_state.theme;
        let mut builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
            .with_style(MenuPopupStyle::from_theme(theme));
        // **Add the ids that [`MenuEntries`] assigned as they are.** If they were reassigned here
        // in the order added, they would disagree with the list the resolving side
        // (`entry_for_command_id`) sees.
        let items = entries.items();
        let dropped = entries.dropped();
        for (id, name) in &items {
            builder = builder.add_item(*id, name);
        }
        if dropped > 0 {
            builder = builder
                .add_separator()
                // The id of a disabled item is 0, the same as "nothing was chosen".
                .add_disabled_item(0, &crate::fl!("user-commands-truncated", count = dropped));
        }
        Some(builder)
    }

    /// Launches the entry named by an alias (#1344, the route from `[keybindings]`).
    ///
    /// **The point is that it receives the alias, not the index.** The effective binding table is
    /// built once at startup and left in place, so baking the list-order index into it would make
    /// the same key launch a different command the moment entries are reordered in the settings
    /// dialog. Looking it up again here from the settings at that time follows the reordering.
    ///
    /// The lookup goes through [`user_entries::find_by_alias`] — so as not to create a
    /// discrepancy where an alias that does not appear in the palette (it collides with a built-in,
    /// or its form is malformed) works only from the key.
    ///
    /// [`user_entries::find_by_alias`]: crate::presentation::command_registry::user_entries::find_by_alias
    pub fn run_by_alias(state: &mut WindowState, alias: &str, window: HWND) {
        match Self::entry_for_alias(state, alias) {
            Some(entry) => Self::run_entry(state, entry, MacroTarget::ActivePane, window),
            None => Self::warn(state, UserCommandBlocked::UnknownAlias),
        }
    }

    /// The entry an alias points at. It does not launch a process (the judgment part of
    /// [`run_by_alias`]).
    ///
    /// **The settings are read only once.** If alias → index and index → entry were done with
    /// separate reads, then when the config is swapped in the gap, a different entry at the same
    /// index could be launched (PR #1534 review, P2). The window is narrow, but what gets launched
    /// is an arbitrary external process, so "the very entry the alias pointed at" is taken
    /// entirely from a single snapshot.
    ///
    /// [`run_by_alias`]: Self::run_by_alias
    fn entry_for_alias(state: &WindowState, alias: &str) -> Option<UserCommandConfig> {
        use crate::presentation::command_registry::user_entries;

        let config = Self::config(state);
        let found = user_entries::find_by_alias(&config, alias)?;
        config
            .user_commands()
            .get(found.index)
            .map(|entry| (*entry).clone())
    }

    /// Launches one already-resolved entry with the values made from `target`. **Which entry to
    /// launch is not looked up again from here on** — the caller has already fixed it.
    ///
    /// The settings themselves are read only once by `run_action` (the threshold of the count
    /// gate, #1345). What can be said not to be looked up again is **the identity of the entry**;
    /// if that breaks, an external process different from the name the user saw and clicked gets
    /// launched (PR #1733 review, P2). The threshold is a safety setting unrelated to the identity
    /// of the entry, so even if the generation read differs, what it points at does not change.
    ///
    /// `target` has no default so that **each entrance has to decide which target it runs on**
    /// (#1735). If it could be omitted, the next right-click menu added would silently run based
    /// on the active pane, and the external tool would run on a target different from the place
    /// that was pressed.
    pub fn run_entry(
        state: &mut WindowState,
        entry: UserCommandConfig,
        target: MacroTarget,
        window: HWND,
    ) {
        // An entry that has a sequence of built-in commands (#1536) does not start an external
        // process. It uses neither macros nor the target (`target`), and each step acts on the
        // current focus and selection as a built-in command.
        if !entry.steps().is_empty() {
            super::CommandSequenceController::start(state, &entry, window);
            return;
        }
        match Self::run_action(state, entry, &target) {
            RunAction::Launch(plan) => {
                // If a confirmation is needed, ask **after posting** (#1957; the same practice as
                // `handle_edit_file` of `E`). This is a context holding `&mut WindowState`, and
                // `MessageBoxW` delivers the already-posted `AppMessage` to `wnd_proc` on the same
                // thread inside the OS. An entry that does not ask (= almost all of them) is
                // launched as it is, so posting is inserted only when it actually asks.
                if plan.needs_dialog() {
                    use crate::presentation::windows::main_window::app_message::{
                        AppMessage, ModalDialogKind, post_app_message,
                    };
                    post_app_message(
                        window,
                        AppMessage::ShowModalDialog(ModalDialogKind::UserCommandPrompt { plan }),
                    );
                    return;
                }
                if let Some(reason) = Self::run_plan(&plan) {
                    Self::warn(state, reason);
                }
            }
            RunAction::Warn(reason) => Self::warn(state, reason),
        }
    }

    /// Asks for the input (`$I`, #1537) and then the count confirmation (#1345), in that order,
    /// and then launches (the delivery target of [`ModalDialogKind::UserCommandPrompt`]).
    ///
    /// The input is asked first so that a cancel does not go on to the count confirmation. The
    /// input is asked only once even with `per_item`, and the same value is distributed to every
    /// launch.
    ///
    /// The borrow has 2 stages (the same form as `confirm_bulk_edit_and_run` of `E`). The launch
    /// itself does not need `WindowState`, so what is borrowed again after closing is only the
    /// failure notification.
    /// Whether to ask is carried by [`LaunchPlan`], so no judgment remains here.
    ///
    /// [`ModalDialogKind::UserCommandPrompt`]:
    ///     crate::presentation::windows::main_window::app_message::ModalDialogKind::UserCommandPrompt
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub unsafe fn prompt_and_run(window: HWND, mut plan: LaunchPlan) {
        // --- 1. Before opening ---
        let Some((dialog_service, font, history_manager, registered_folder_manager)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                (
                    state.services.dialog_service.clone(),
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                    state.services.history_manager.clone(),
                    state.services.registered_folder_manager.clone(),
                )
            })
        else {
            return;
        };
        // --- 2. While modal: zero borrows ---
        if let Some(prompt) = &plan.prompt {
            match dialog_service.show_input_dialog(
                window,
                &prompt.title,
                &prompt.initial,
                Vec::new(),
                font,
                history_manager,
                registered_folder_manager,
            ) {
                Ok(Some(text)) => plan.fill_input(std::ffi::OsString::from(text)),
                // Canceled. No toast is shown, and it does not go on to the count confirmation.
                Ok(None) => return,
                Err(error) => {
                    log::warn!("the input dialog of the user command failed: {error}");
                    return;
                }
            }
        }
        if plan.needs_confirm() {
            let title = crate::fl!("confirm-user-command-many-title");
            let message = crate::fl!(
                "confirm-user-command-many-message",
                count = plan.launch_count()
            );
            if !dialog_service.show_confirm_dialog(Some(window), &title, &message) {
                return;
            }
        }
        // --- 3. After closing ---
        // The launch does not need `WindowState`, so it is done before borrowing again, and only
        // the notification is left to the re-borrow.
        let reason = Self::run_plan(&plan);
        if let Some(reason) = reason
            && let Some(state) = unsafe { popup_host::state_of(window) }
        {
            Self::warn(state, reason);
        }
    }

    /// Launches in order according to the plan. Returns only **the first failure** (`None` if all
    /// succeed).
    ///
    /// # The rest continue even if one fails midway
    ///
    /// That one failed to launch is no reason not to start the rest — what the user asked for was
    /// "run this against this list", and the decision to give up is not ours (the same as
    /// `run_edit_plan` of `E`). Returning only the first one is because only one toast is shown
    /// (stacking N of them would fill the screen and make the first reason unreadable).
    ///
    /// # "Serial" is the order of launching, not waiting for completion
    ///
    /// [`run_user_command`] returns once it has launched (it does not wait for it to finish).
    /// Waiting would stall the UI thread for as long as the external tool runs, so all that is
    /// guaranteed here is that they are **started in mark order**. A form that waits for the
    /// previous one to complete before starting the next belongs to #1536 (sequences of built-in
    /// commands), to be decided after the job-completion event can be used to drive the sequence.
    ///
    /// [`run_user_command`]: crate::infrastructure::user_command_launch::run_user_command
    fn run_plan(plan: &LaunchPlan) -> Option<UserCommandBlocked> {
        Self::first_failure(plan.values.iter().map(|values| {
            crate::infrastructure::user_command_launch::run_user_command(
                plan.entry.program().unwrap_or_default(),
                plan.entry.args(),
                plan.entry.working_dir(),
                values,
            )
        }))
    }

    /// Extracts only **the first failure** from the sequence of launch results (`None` if all
    /// succeed).
    ///
    /// It is cut out of [`run_plan`](Self::run_plan) because this rule is **the only part that can
    /// be verified without starting a process**. Left buried inside, neither "do not stop midway"
    /// nor "return the first one" could be checked except on a real machine, and nobody would
    /// notice if a `?` were inserted later.
    ///
    /// **The sequence is consumed to the end.** Writing it like `filter_map(Result::err).next()`
    /// would make the lazy iterator stop at the first failure, and **the remaining launches would
    /// not run** — the return value is the same, so neither the type nor a visual check shows a
    /// difference. That is why this is a `for`.
    fn first_failure(
        results: impl Iterator<Item = Result<(), UserCommandError>>,
    ) -> Option<UserCommandBlocked> {
        let mut first = None;
        for result in results {
            if let Err(error) = result {
                first.get_or_insert(match error {
                    UserCommandError::Missing(command_macro) => {
                        UserCommandBlocked::Missing(command_macro)
                    }
                    UserCommandError::MultiValuedWorkingDir(command_macro) => {
                        UserCommandBlocked::MultiValuedWorkingDir(command_macro)
                    }
                    UserCommandError::LaunchFailed => UserCommandBlocked::LaunchFailed,
                });
            }
        }
        first
    }

    /// The body of the launch judgment. It does not start a process; it returns only what should
    /// be done.
    ///
    /// The entry is **received as an argument** (the settings are not read again). If it were
    /// looked up again from an index here, an entry different from the one the caller fixed could
    /// be judged and launched.
    fn run_action(
        state: &WindowState,
        entry: UserCommandConfig,
        target: &MacroTarget,
    ) -> RunAction {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let values = Self::macro_values(state, pane_index, target);

        // Whether it can run is decided by "is there a value to plug into **the macros actually in
        // use**" (PR #1286 review, P2). If it were decided wholesale by whether the active pane is
        // local, an entry that uses only `$O` would be rejected when "the active pane is cloud and
        // the opposite pane is local" — the values are all there, yet it cannot run. An entry that
        // uses no macro (including one that only launches an application, or one that writes the
        // working directory as a fixed path) works wherever the user is.
        let used: Vec<_> = [Some(entry.args()), entry.working_dir()]
            .into_iter()
            .flatten()
            .flat_map(|template| {
                crate::domain::user_command::macros_used(
                    &crate::domain::user_command::parse_template(template),
                )
            })
            .collect();

        // Whether it can run is judged on **the value before splitting**. Every element after the
        // split is a single item, so the conclusion would be the same, but this prevents quietly
        // falling into "the split result has 0 elements = 0 launches, success" when nothing is
        // checked (having no value for `$MF` is `Missing`, not a do-nothing state).
        //
        // `$I` has no value before it is asked, so checking it here would always stop the entry.
        // Whether there is a value after asking (empty input) is rejected by `has_value` on the
        // building side, with the same judgment.
        let missing: Vec<CommandMacro> = used
            .iter()
            .copied()
            .filter(|&m| !m.is_prompted() && !values.has_value(m))
            .collect();
        if let Some(&first) = missing.first() {
            // The reason is chosen by the action the user can take next. If the **side** of the
            // missing macro has no local real entity open at all, it is "local only" (moving the
            // location resolves it); if one is open but there is no value, it shows which macro
            // was not filled (a problem of the selection or the pane layout).
            //
            // The side is looked at per macro (#2396). If looked at wholesale from the origin, when
            // the active pane is cloud and the opposite pane is local, even a missing value of
            // `$OF` (the opposite pane's cursor is on `..`) would become "local only", and the user
            // could not reach the cause.
            //
            // Deciding after looking at **all** the missing macros is so that the reason does not
            // change depending on where they were written. `used` concatenates arguments then the
            // working directory, so deciding by the first alone would give different toasts for
            // argument `$OF` with working directory `$D` and the reverse. If even one side cannot
            // be resolved without moving the location, that is reported first.
            return RunAction::Warn(
                if missing
                    .iter()
                    .all(|&m| Self::is_local_for(state, pane_index, target, m))
                {
                    UserCommandBlocked::Missing(first)
                } else {
                    UserCommandBlocked::NotLocal
                },
            );
        }

        // An entry that writes `per_item` is launched once per checked item (#1345).
        //
        // **Only an entry that uses a macro tied to an item iterates.** Even if an entry that uses
        // only `$D` were launched N times, no launch would relate to the item, and it would just
        // line up N processes with the same arguments (the external tool succeeds, so it is an
        // accident in a form that does not look like one). "Judging by the macros actually in use"
        // is the application of the same rule as the feasibility check just above (PR #1286
        // review, P2).
        //
        // The initial value of `$I` is taken **before splitting**. After the split, the `focused`
        // of each element is replaced by one checked item at a time, so taking it from there would
        // give the name of the first checked item rather than the cursor row (self-review,
        // medium).
        let prompt_initial = Self::prompt_initial(&values);
        let values = if entry.per_item() && used.iter().any(|m| m.is_per_item()) {
            values.per_marked_item()
        } else {
            vec![values]
        };
        // If the split result is empty, **do not launch** (do not turn it into 0 launches and
        // success).
        //
        // The feasibility check just above looks only at "the macros actually in use", so an entry
        // that uses only `$F` / `$N` passes if `focused` exists and reaches here even when `marked`
        // is empty. Letting it through would make `run_plan` loop 0 times and be **completely
        // unresponsive without even a toast** — a form where the user cannot tell whether "the key
        // does not work" or "that is the spec", exactly the form this module consistently avoids.
        //
        // **It is not reachable from the real UI at present** (the entrances of checking in
        // `ItemListController` — `on_checkbox_click` / `on_toggle_check` / `on_toggle_check_all` /
        // pattern mark — all exclude `..` with `is_protected`, so "only `..` is checked" cannot be
        // made). It is placed anyway because that invariant lives on the `itemviews` side and there
        // is no reason for this code to lean on it. If the wall were removed, the symptom would be
        // "unresponsive" = the form whose cause is the hardest to read.
        if values.is_empty() {
            return RunAction::Warn(UserCommandBlocked::Missing(CommandMacro::Marked));
        }

        // An entry that plugs multiple values into the working directory is not launched (#2395).
        // It would become a nonexistent path joined with spaces.
        //
        // The judgment is made on each launch **after splitting**. In each launch of `per_item`,
        // `$MF` points at one item, so it becomes a valid single path (looking before the split
        // would stop even that entry). It stops before the input (`$I`) and the count confirmation
        // to avoid asking and then not launching after all.
        if let Some(command_macro) = values.iter().find_map(|values| {
            crate::infrastructure::user_command_launch::working_dir_conflict(
                entry.working_dir(),
                values,
            )
        }) {
            return RunAction::Warn(UserCommandBlocked::MultiValuedWorkingDir(command_macro));
        }

        // The threshold is read here and carried on the plan. If it were read again on the
        // launching side, the judgment and the gate could see settings of different generations
        // (the same as `EditPlan::confirm_from` of #1490). The settings are read once more, but
        // `run_action` is reached only **when the execution is confirmed**, not on every
        // keystroke, so it corresponds to "after passing the cheap gates" in the doc of `config`.
        let confirm_from = match Self::config(state).user_command_confirm_threshold() {
            0 => None,
            threshold => Some(threshold),
        };
        let prompt = used.iter().any(|m| m.is_prompted()).then(|| InputPrompt {
            title: crate::fl!(
                "user-command-input-title",
                name = entry.display_name().unwrap_or_default()
            ),
            initial: prompt_initial,
        });
        RunAction::Launch(Box::new(LaunchPlan {
            entry,
            values,
            confirm_from,
            prompt,
        }))
    }

    /// The initial value of the input field of `$I` (#1537). It is the name of the cursor item (the
    /// same derivation as `$N`), or empty if there is none.
    ///
    /// The input field accepts only a `String`, so **a name that cannot be represented as a
    /// `String` (containing a lone surrogate) becomes empty**. Filling it with `to_string_lossy`
    /// would make a nonexistent name containing U+FFFD the initial value, and pressing OK as it is
    /// would hand a different name to the external tool.
    fn prompt_initial(values: &MacroValues) -> String {
        values
            .focused_name
            .clone()
            .or_else(|| {
                values
                    .focused
                    .as_deref()
                    .and_then(std::path::Path::file_name)
                    .map(std::ffi::OsStr::to_os_string)
            })
            .and_then(|name| name.into_string().ok())
            .unwrap_or_default()
    }

    /// Collects the values that can be plugged into macros from `target`.
    fn macro_values(state: &WindowState, pane_index: usize, target: &MacroTarget) -> MacroValues {
        match target {
            MacroTarget::ActivePane => Self::pane_macro_values(state, pane_index),
            MacroTarget::TreeNode(vpath) => Self::place_macro_values(state, pane_index, vpath),
            MacroTarget::Tab { pane_index, path } => {
                Self::place_macro_values(state, *pane_index, path)
            }
        }
    }

    /// The values made from a target that points at **a place itself** — the node right-clicked
    /// in the tree (#1735) and the tab right-clicked in the tab bar (#1734).
    ///
    /// # The target is both an "item" and a "place"
    ///
    /// In the list, `$F` (the cursor item) and `$D` (the current folder) are different things, but
    /// a tree node and a tab are **themselves a place**, and there is no separate container whose
    /// contents are being looked into. So both `$F` and `$D` are the pressed target. If `$D` were
    /// the parent folder, a folder the user did not press would become the target, which is
    /// exactly "runs on a different target" of #1103 / #1113.
    ///
    /// **The selection of the list a tab holds (cursor row, checks) is not used.** The list of an
    /// inactive tab is alive, so it is technically possible to fill `$F` / `$MF` from it, but an
    /// external process would run on a selection the user could not see at the moment of the
    /// right-click — opening the same hole from the other side. A tab is treated as a place.
    ///
    /// `$MF` is the single target. Neither the tree nor a tab has multiple checks, so the list
    /// side's rule "if nothing is checked, fall to the single cursor row" is applied as it is
    /// (making it valueless would make only entries that write `$MF` silently not run here).
    ///
    /// `$O` has the same derivation as the list side (the current of the opposite pane). The pane
    /// that is the reference for "opposite" is decided by the caller — the tree belongs to neither
    /// pane, so it counts from the active pane, and a tab counts from the pane it belongs to.
    fn place_macro_values(
        state: &WindowState,
        pane_index: usize,
        vpath: &crate::domain::virtual_path::VirtualPath,
    ) -> MacroValues {
        let node = Self::local_node_path(vpath);
        let (other_focused, other_marked) = Self::other_pane_items(state, pane_index);
        MacroValues {
            focused: node.clone(),
            current_dir: node.clone(),
            focused_name: node.as_deref().and_then(Self::node_name),
            marked: node.into_iter().collect(),
            other_pane: Self::other_pane_dir(state, pane_index),
            other_focused,
            other_marked,
            input: None,
            app_dir: Self::app_dir(),
        }
    }

    /// The `$N` (name) of a tree node.
    ///
    /// **`file_name()` alone is not enough** (PR #1740 review, P2). The tree **holds drive roots**
    /// (`C:\`) **and network share roots** (`\\server\share`) **as selectable nodes**, but their
    /// `Path::file_name()` is `None`. In the list the target is always an item inside the listing,
    /// so it does not fall into this hole, and #867's "directly under a drive has no name" could be
    /// left as it was. Left unhandled, an entry that uses `$N` would stop with "no value can be
    /// taken" only on a drive node — there is a local real entity and `$F` / `$D` are filled, so
    /// the reason is invisible to the user.
    ///
    /// When no name can be taken, the **prefix** (`Component::Prefix`) is used. For `C:\` it is
    /// `C:`, and for a UNC share it is `\\server\share`, both exactly the form in which the OS
    /// writes that root.
    fn node_name(path: &std::path::Path) -> Option<std::ffi::OsString> {
        use std::path::Component;

        if let Some(name) = path.file_name() {
            return Some(name.to_os_string());
        }
        match path.components().next() {
            Some(Component::Prefix(prefix)) => Some(prefix.as_os_str().to_os_string()),
            _ => None,
        }
    }

    /// Takes a tree node as an OS absolute path that can be handed to an external process. `None`
    /// if it cannot be taken (= that node has no value for `$F` / `$N` / `$D` / `$MF`, #1735).
    ///
    /// **There is one judgment** — "is it an absolute path of `VirtualPath::Physical`". Only OS
    /// file system paths can be handed to an external process, because anything else is interpreted
    /// as a different place at the destination. What this excludes is listed here.
    ///
    /// - Pseudo roots (section headings `pinned://` / `drives://` / `cloud://`, synthetic cloud
    ///   roots such as `onedrive-root://`). They ride on `Physical` but have the form
    ///   `scheme://`, so they do not become absolute paths. The other entrances of the tree
    ///   (timestamp change #1527 / attribute change #1620) use `is_pseudo_root_vpath`, but listing
    ///   it here as well **stayed green even when removed** (measured), so it is not placed. The
    ///   set to exclude is pinned by name by the table test of this module,
    ///   `a_tree_node_without_a_local_path_supplies_no_values`.
    /// - Cloud (`GoogleDrive` / SFTP, etc.), inside an archive (`Archive`), and the Recycle Bin
    ///   (`Shell`). They are not even `Physical`.
    fn local_node_path(
        vpath: &crate::domain::virtual_path::VirtualPath,
    ) -> Option<std::path::PathBuf> {
        use crate::domain::virtual_path::VirtualPath;

        match vpath {
            VirtualPath::Physical(path) if path.is_absolute() => Some(path.clone()),
            _ => None,
        }
    }

    /// The current folder of the opposite pane (`$O`). It has a value only in the dual-pane view
    /// and only when that pane is a local real folder. It is the single place that lets list-origin
    /// and tree-origin use **the same derivation**.
    fn other_pane_dir(state: &WindowState, pane_index: usize) -> Option<std::path::PathBuf> {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let panes = &state.ui.pane_manager.panes;
        Self::other_pane_index(state, pane_index)
            .filter(|&other| FileOperationController::local_physical_dest_ok(state, other))
            .and_then(|other| {
                panes
                    .get(other)
                    .map(|pane| pane.get_current_path().fs_boundary_path())
            })
    }

    /// The number of the opposite pane. Only in the dual-pane view (the source of the "opposite"
    /// for every `$O`-family macro).
    fn other_pane_index(state: &WindowState, pane_index: usize) -> Option<usize> {
        (state.ui.pane_manager.panes.len() > 1).then(|| usize::from(pane_index == 0))
    }

    /// The cursor item of the opposite pane (`$OF` / `$OC` / `$OX`) and its checked items (`$MO`).
    ///
    /// `$O` uses `dest_ok` (folder) and `$OF` / `$MO` use `source_ok` (item), the same split as
    /// `$D` / `$F` on the active side. `..` is dropped, and the rule that falls to the cursor item
    /// when nothing is checked follows the same function as the active side
    /// (`get_selected_paths`).
    fn other_pane_items(
        state: &WindowState,
        pane_index: usize,
    ) -> (Option<std::path::PathBuf>, Vec<std::path::PathBuf>) {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let Some(other) = Self::other_pane_index(state, pane_index)
            .filter(|&other| FileOperationController::local_physical_source_ok(state, other))
        else {
            return (None, Vec::new());
        };
        let focused = NavigationController::get_focused_item(state, other)
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path);
        let marked = state
            .ui
            .pane_manager
            .panes
            .get(other)
            .map(|pane| pane.get_selected_paths())
            .unwrap_or_default();
        (focused, marked)
    }

    /// The folder of the NextFiler executable (`$~`).
    fn app_dir() -> Option<std::path::PathBuf> {
        std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
    }

    /// The values made from the list of the active pane.
    fn pane_macro_values(state: &WindowState, pane_index: usize) -> MacroValues {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let source_ok = FileOperationController::local_physical_source_ok(state, pane_index);
        let dest_ok = FileOperationController::local_physical_dest_ok(state, pane_index);
        let panes = &state.ui.pane_manager.panes;
        let (other_focused, other_marked) = Self::other_pane_items(state, pane_index);

        // `..` is dropped (its path is the parent folder itself, so letting it through would act
        // on the parent).
        let focused = source_ok
            .then(|| NavigationController::get_focused_item(state, pane_index))
            .flatten()
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path);

        let marked = if source_ok {
            panes
                .get(pane_index)
                .map(|pane| pane.get_selected_paths())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let current_dir = dest_ok
            .then(|| {
                panes
                    .get(pane_index)
                    .map(|pane| pane.get_current_path().fs_boundary_path())
            })
            .flatten();

        MacroValues {
            focused,
            current_dir,
            marked,
            // An item of the list always has a name (it is the content of a listing, so
            // `file_name()` can be taken), so `$N` is derived from the path. Only the tree origin
            // states the name explicitly (#1735).
            focused_name: None,
            // The opposite pane exists only in the dual-pane view. This one is also limited to a
            // local real folder.
            other_pane: Self::other_pane_dir(state, pane_index),
            other_focused,
            other_marked,
            input: None,
            app_dir: Self::app_dir(),
        }
    }

    /// Whether the **side** from which `command_macro` takes its value has a local real entity
    /// open that can be handed to the macro (if false, the reason for the missing value is
    /// "local only", #2396).
    ///
    /// - The origin side (`$F` / `$N` / `$D` / `$MF`) looks at the origin itself. With a list
    ///   origin, both the cursor side and the current side are looked at because in search results
    ///   (`search://`) the current has no real entity while the items are real local files, and
    ///   conversely in an empty folder with only `..` the current can be handed over even though
    ///   there are no items. Judging by only one of them would make "local but unusable" in one of
    ///   the two. With a tree / tab origin, one node is both the item and the place, so only that
    ///   node is looked at (#1735).
    /// - The opposite-pane side (`$O` family, `$MO`) looks at the opposite pane. The reference for
    ///   "opposite" is the same as the derivation of the values
    ///   ([`macro_values`](Self::macro_values)), and with a tab origin it counts from the pane of
    ///   the clicked tab. That there is no opposite pane in the single-pane view is a problem of
    ///   the pane layout rather than the location, so it returns true (= it shows which macro was
    ///   not filled). The values come from `dest_ok` for `$O` and `source_ok` for `$OF` / `$MO`,
    ///   but the judgment looks at the OR of both, as with `$D` / `$F` on the active side (if the
    ///   opposite pane is a search result, the missing value of `$O` is `Missing($O)` — that place
    ///   itself lists real local files).
    /// - `$I` / `$~` do not depend on the location, so true.
    ///
    /// No default arm is placed in the `match`, so that adding a new macro forces the side to be
    /// decided here.
    fn is_local_for(
        state: &WindowState,
        pane_index: usize,
        target: &MacroTarget,
        command_macro: CommandMacro,
    ) -> bool {
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let pane_is_local = |index: usize| {
            FileOperationController::local_physical_source_ok(state, index)
                || FileOperationController::local_physical_dest_ok(state, index)
        };
        match command_macro {
            CommandMacro::FullPath
            | CommandMacro::Name
            | CommandMacro::Dir
            | CommandMacro::Marked => match target {
                MacroTarget::ActivePane => pane_is_local(pane_index),
                MacroTarget::TreeNode(vpath) | MacroTarget::Tab { path: vpath, .. } => {
                    Self::local_node_path(vpath).is_some()
                }
            },
            CommandMacro::OtherPane
            | CommandMacro::OtherFullPath
            | CommandMacro::OtherName
            | CommandMacro::OtherStem
            | CommandMacro::OtherMarked => {
                let base = match target {
                    MacroTarget::Tab { pane_index, .. } => *pane_index,
                    MacroTarget::ActivePane | MacroTarget::TreeNode(_) => pane_index,
                };
                Self::other_pane_index(state, base).is_none_or(pane_is_local)
            }
            CommandMacro::Input | CommandMacro::AppDir => true,
        }
    }

    /// The settings at that moment. **It has no cache** (reading `config.toml` and parsing the
    /// TOML run), so from a route called on every keystroke, call it after passing cheap gates such
    /// as the word form (#1538).
    pub(crate) fn config(state: &WindowState) -> crate::domain::config::AppConfig {
        state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
    }

    /// Reports by toast why it was not launched.
    ///
    /// **No pointer to a destination** such as "Settings > User commands" goes into the wording —
    /// the toast width is fixed and the excess falls to an ellipsis (measured in #855). Where to
    /// register is visible by opening the settings dialog.
    fn warn(state: &mut WindowState, reason: UserCommandBlocked) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let message = match reason {
            UserCommandBlocked::NotConfigured => crate::fl!("toast-user-command-not-configured"),
            UserCommandBlocked::NoneForTarget => {
                crate::fl!("toast-user-command-none-for-target")
            }
            UserCommandBlocked::UnknownAlias => crate::fl!("toast-user-command-unknown-alias"),
            UserCommandBlocked::NotLocal => crate::fl!("toast-user-command-local-only"),
            UserCommandBlocked::Missing(command_macro) => crate::fl!(
                "toast-user-command-missing-value",
                macro_name = command_macro.spelling()
            ),
            UserCommandBlocked::MultiValuedWorkingDir(command_macro) => crate::fl!(
                "toast-user-command-multi-valued-workdir",
                macro_name = command_macro.spelling()
            ),
            UserCommandBlocked::LaunchFailed => crate::fl!("toast-user-command-failed"),
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{AppConfig, ConfigStore};
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// A `ConfigStore` that returns a fixed `AppConfig`. Used to swap only the registered content.
    struct FixedConfigStore(AppConfig);

    impl ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// A `ConfigStore` that returns a different `AppConfig` for the first load and for later ones.
    ///
    /// Used to detect mechanically "whether the settings are read again" (PR #1534 review, P2). If
    /// they are read again, the index decided on the first load points at a different entry in the
    /// settings of the second load.
    struct SwappingConfigStore {
        first: AppConfig,
        rest: AppConfig,
        loads: std::sync::atomic::AtomicUsize,
    }

    impl ConfigStore for SwappingConfigStore {
        fn load(&self) -> AppConfig {
            if self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                self.first.clone()
            } else {
                self.rest.clone()
            }
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn entry(name: &str, program: &str, args: &str) -> UserCommandConfig {
        UserCommandConfig {
            name: Some(name.to_string()),
            alias: None,
            program: Some(program.to_string()),
            args: (!args.is_empty()).then(|| args.to_string()),
            working_dir: None,
            patterns: None,
            when: None,
            context_menus: None,
            per_item: None,
            steps: None,
        }
    }

    /// One entry that specifies `when` (#1736).
    fn conditioned(name: &str, when: &str) -> UserCommandConfig {
        UserCommandConfig {
            when: Some(when.to_string()),
            ..entry(name, "tool.exe", "")
        }
    }

    /// A [`MenuTarget`] for tests that look at the narrowing by `patterns` (#1358) alone, without
    /// fetching the selection set. It assumes no entry has `when`, so the fetching closure is not
    /// called.
    fn named(name: Option<&str>) -> MenuTarget<'static> {
        fn no_selection() -> Vec<(FileItem, MetadataKey)> {
            panic!(
                "only candidates without `when` exist, so the selection set must not be fetched"
            );
        }
        MenuTarget::selection(name.map(str::to_string), &no_selection)
    }

    fn set_user_commands(state: &mut WindowState, entries: Vec<UserCommandConfig>) {
        let config = AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    fn local_state() -> WindowState {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        create_test_state_with_fs(fs)
    }

    /// Runs the launch judgment with the entry the index points at (the same two stages as the
    /// execution route).
    ///
    /// The body (`run_action`) now receives the entry itself (PR #1534 review, P2). The settings
    /// are not read again, so the entry the caller fixed is always judged as it is.
    fn action_at(state: &WindowState, index: usize) -> Option<RunAction> {
        action_at_for(state, index, &MacroTarget::ActivePane)
    }

    /// Runs the launch judgment with the target specified (tree origin, #1735).
    fn action_at_for(state: &WindowState, index: usize, target: &MacroTarget) -> Option<RunAction> {
        let config = UserCommandController::config(state);
        config
            .user_commands()
            .get(index)
            .map(|entry| UserCommandController::run_action(state, (*entry).clone(), target))
    }

    /// The settings that state returns now (passed to the launcher's listing judgment).
    fn cfg(state: &WindowState) -> AppConfig {
        UserCommandController::config(state)
    }

    fn focus_item(state: &mut WindowState, item: crate::domain::FileItem) {
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(item);
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    fn file_item(name: &str) -> crate::domain::FileItem {
        crate::presentation::windows::window_state::pane_test_support::mk_item(name)
    }

    /// Lines up `names` in the list and **checks all of them** (to make the target of `$MF`,
    /// #1345).
    ///
    /// The focus is put on the first row. `get_selected_file_items` falls to the focused row only
    /// when the check set is empty, so here the check set takes effect.
    fn check_items(state: &mut WindowState, names: &[&str]) {
        let mock = crate::tests::mocks::MockListView::new();
        for name in names {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = names.len() as i32;
        *mock.checked_indices.lock().unwrap() = (0..names.len() as i32).collect();
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// The path of the item that [`file_item`] makes (`C:\\<name>`). Expected values are built from
    /// here.
    fn item_path(name: &str) -> PathBuf {
        file_item(name).path
    }

    /// One entry that writes `per_item`.
    fn per_item_entry(name: &str, args: &str) -> UserCommandConfig {
        UserCommandConfig {
            per_item: Some(true),
            ..entry(name, "tool.exe", args)
        }
    }

    /// Extracts the sequence of values of the plan that the launch judgment returned, as a sequence
    /// of `$F` paths.
    fn launch_paths(action: Option<RunAction>) -> Vec<PathBuf> {
        match action {
            Some(RunAction::Launch(plan)) => plan
                .values
                .iter()
                .map(|values| values.focused.clone().expect("$F should have a value"))
                .collect(),
            other => panic!("it should be launchable, but got {other:?}"),
        }
    }

    /// Builds a state with `[user_command] confirm_threshold` set up (#1345).
    fn set_user_commands_with_threshold(
        state: &mut WindowState,
        entries: Vec<UserCommandConfig>,
        threshold: Option<i64>,
    ) {
        let config = AppConfig {
            user_commands: Some(entries),
            user_command: Some(crate::domain::config::UserCommandOptionsConfig {
                confirm_threshold: threshold,
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
    }

    fn parent_dir_item() -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            "..".to_string(),
            // The FileItem of `..` has a path that is **the parent folder itself** (#1274).
            PathBuf::from("C:\\"),
            crate::domain::FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// Unpacks the launcher's judgment result into the sequence of `(command id, display name)`
    /// and `dropped`. `None` for `Warn`.
    fn shown(action: LauncherAction) -> Option<(Vec<(usize, String)>, usize)> {
        match action {
            LauncherAction::Show(entries) => Some((entries.items(), entries.dropped())),
            LauncherAction::Warn(_) => None,
        }
    }

    /// With no entries, no popup is shown and "not registered" is reported (#867).
    ///
    /// Showing an empty menu would look "broken", and being unresponsive would leave it
    /// indistinguishable from "the key is not working".
    #[test]
    fn the_launcher_reports_when_nothing_is_registered() {
        let state = local_state();
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured),
            "without user_commands in config, it is not registered"
        );

        let mut state = local_state();
        set_user_commands(&mut state, vec![]);
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured),
            "an empty array is also not registered"
        );

        // Entries that cannot run (lacking a display name, etc.; `is_runnable`) cannot be chosen,
        // so even if present they are treated as not registered.
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                entry("", "tool.exe", ""),
                UserCommandConfig {
                    name: Some("名前だけ".to_string()),
                    ..Default::default()
                },
            ],
        );
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured),
            "the launcher does not open with only entries that cannot run"
        );
    }

    /// The launcher's list is the registration order itself (it matches the index of the band id).
    ///
    /// If this drifts, "a command different from the one chosen is launched". The point is that it
    /// is **the compacted list after dropping** incomplete entries, not **skipping** them, and the
    /// execution side looks up the same `user_commands()`.
    #[test]
    fn the_launcher_lists_runnable_entries_in_registration_order() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                entry("差分", "diff.exe", "$D $O"),
                entry("", "broken.exe", ""),
                entry("エディター", "notepad.exe", "$F"),
            ],
        );

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &named(Some("a.txt"))
            )),
            Some((
                vec![
                    (menu::USER_CMD_FIRST, "差分".to_string()),
                    (menu::USER_CMD_FIRST + 1, "エディター".to_string()),
                ],
                0
            ))
        );

        // The index on the execution side points at the same list (the 1st shown = `差分`, not
        // `エディター`).
        focus_item(&mut state, file_item("a.txt"));
        let Some(RunAction::Launch(launch)) = action_at(&state, 1) else {
            panic!("the second entry should be launchable");
        };
        assert_eq!(launch.entry.display_name(), Some("エディター"));
    }

    /// An index not in the band (a late selection after the settings were swapped) launches
    /// nothing.
    #[test]
    fn a_stale_index_launches_nothing() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("エディター", "notepad.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));

        assert!(action_at(&state, 1).is_none());
    }

    // ===== Listing in the right-click menu (#1440) =====

    use crate::domain::user_command::ContextMenuScope;

    /// One entry that specifies the scopes of the right-click menu.
    fn scoped(name: &str, scopes: &[&str]) -> UserCommandConfig {
        UserCommandConfig {
            context_menus: Some(scopes.iter().map(|s| s.to_string()).collect()),
            ..entry(name, "tool.exe", "")
        }
    }

    fn entries(config: &AppConfig, scope: ContextMenuScope) -> MenuEntries {
        UserCommandController::context_menu_entries(config, scope, &named(Some("a.txt")))
    }

    fn items(config: &AppConfig, scope: ContextMenuScope) -> Vec<(usize, String)> {
        entries(config, scope).items()
    }

    fn with(entries: Vec<UserCommandConfig>) -> AppConfig {
        AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        }
    }

    /// **Only entries that wrote that scope** are listed (#1440).
    ///
    /// That entries that do not write `context_menus` (= existing settings files) do not appear in
    /// the right-click menu on their own is what makes this feature opt-in.
    #[test]
    fn only_entries_that_opted_into_the_scope_are_listed() {
        let config = with(vec![
            scoped("項目だけ", &["item"]),
            scoped("余白だけ", &["background"]),
            scoped("両方", &["item", "background"]),
            entry("ランチャー専用", "tool.exe", ""),
            scoped("空の指定", &[]),
            scoped("ツリーだけ", &["tree"]),
            scoped("項目とツリー", &["item", "tree"]),
        ]);

        let names = |scope| {
            items(&config, scope)
                .into_iter()
                .map(|(_, name)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(ContextMenuScope::Item),
            vec!["項目だけ", "両方", "項目とツリー"]
        );
        assert_eq!(
            names(ContextMenuScope::Background),
            vec!["余白だけ", "両方"]
        );
        // The tree (#1735). An entry that wrote a list scope is **not shown in the tree** — where
        // it is shown is the set the user stated explicitly, not every place that can be
        // right-clicked.
        assert_eq!(
            names(ContextMenuScope::Tree),
            vec!["ツリーだけ", "項目とツリー"]
        );
    }

    /// **The id is the position in the listed order**, and resolution goes back to the same list
    /// (#1440 / PR #1923 review, P3).
    ///
    /// It looks not at the number itself but at "passing the id as it is to the launching side
    /// returns to the entry that was listed" — looking only at the number of the id would stay
    /// green if the listing side and the resolving side were written with the same mistake.
    #[test]
    fn the_command_id_points_back_at_the_same_entry() {
        let config = with(vec![
            scoped("先頭", &["item"]),
            entry("あいだ", "tool.exe", ""),
            scoped("あと", &["item"]),
        ]);

        let listed = entries(&config, ContextMenuScope::Item);
        let items = listed.items();
        assert_eq!(
            items
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["先頭", "あと"],
            "an entry that is not listed (a different scope) disappears from the list"
        );
        assert_eq!(
            items.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![menu::USER_CMD_FIRST, menu::USER_CMD_FIRST + 1],
            "the id is assigned by the position in the listed order (after compacting)"
        );

        for (id, name) in items {
            assert_eq!(
                listed
                    .entry_for_command_id(id)
                    .and_then(|e| e.display_name().map(str::to_string)),
                Some(name.clone()),
                "id {id:#x} points at a different entry"
            );
        }
    }

    /// **The launch target is decided from "the settings at the time the menu was listed"** (PR
    /// #1733 review, P2).
    ///
    /// The band id merely mirrors the list-order index, so if `config.toml` is reordered while the
    /// menu is open, a side that reads it again points at an entry different from the name the
    /// user saw and clicked. The index stays within the valid range, so a range check cannot
    /// prevent it — what gets launched is an arbitrary external process.
    ///
    /// `MenuEntries` holding **the listed entries themselves** is what guarantees this property,
    /// but **being satisfied with the type alone lets the same accident come back in a form where
    /// the caller rebuilds it**, so a situation where "the settings listed" and "the settings now"
    /// disagree is made, and what it points at is pinned.
    #[test]
    fn a_reorder_while_the_menu_is_open_does_not_change_the_target() {
        // The settings at the time the menu was built.
        let shown = with(vec![scoped("差分", &["item"]), scoped("端末", &["item"])]);
        let listed = entries(&shown, ContextMenuScope::Item);
        let id = listed.items()[0].0;
        assert_eq!(listed.items()[0].1, "差分");

        // Settings reordered and saved afterwards with an external editor. The same id points at a
        // different entry.
        let reordered = with(vec![scoped("端末", &["item"]), scoped("差分", &["item"])]);
        assert_eq!(
            entries(&reordered, ContextMenuScope::Item)
                .entry_for_command_id(id)
                .and_then(|e| e.display_name().map(str::to_string)),
            Some("端末".to_string()),
            "precondition: the order must be one that points at a different entry when rebuilt"
        );

        // The launch target is decided from the `MenuEntries` of the time of listing.
        assert_eq!(
            listed
                .entry_for_command_id(id)
                .and_then(|e| e.display_name().map(str::to_string)),
            Some("差分".to_string()),
        );
    }

    /// An id outside the band or out of range has no launch target (#1440).
    ///
    /// On a late selection right after the settings were swapped, an `IDM_*` or an id of another
    /// band is not read as an index.
    #[test]
    fn an_id_outside_the_band_resolves_to_nothing() {
        let config = with(vec![scoped("唯一", &["item"])]);
        let listed = entries(&config, ContextMenuScope::Item);

        assert!(listed.entry_for_command_id(menu::USER_CMD_FIRST).is_some());
        // Inside the band but a position with no entry (a late selection).
        assert!(
            listed
                .entry_for_command_id(menu::USER_CMD_FIRST + 1)
                .is_none()
        );
        // Outside the band.
        assert!(
            listed
                .entry_for_command_id(menu::USER_CMD_FIRST - 1)
                .is_none()
        );
        assert!(
            listed
                .entry_for_command_id(menu::USER_CMD_LAST + 1)
                .is_none()
        );
    }

    /// An entry that cannot run (lacks a display name, or does not have exactly one of an
    /// executable and steps) does not consume an index (#1440).
    ///
    /// Since what is scanned is `user_commands()` (a sequence of only the runnable rows), the
    /// criterion is the same as the launcher and the palette. Looking at the raw array, an empty
    /// row in the middle of editing would shift the index.
    #[test]
    fn unrunnable_entries_do_not_shift_the_context_menu_ids() {
        let config = with(vec![
            UserCommandConfig {
                name: Some("打ちかけ".to_string()),
                context_menus: Some(vec!["item".to_string()]),
                ..Default::default() // no program = cannot run
            },
            scoped("使える登録", &["item"]),
        ]);

        assert_eq!(
            items(&config, ContextMenuScope::Item),
            vec![(menu::USER_CMD_FIRST, "使える登録".to_string())],
        );
    }

    /// The limit of the band ([`menu::USER_CMD_CAPACITY`]) applies to **the number of listed
    /// entries** (#1440 / PR #1923 review, P3).
    ///
    /// There are only 64 slots to which an id can be assigned, so anything beyond cannot be listed
    /// (listing it would let a value outside the band flow into `WM_COMMAND`). **Formerly this
    /// limit was applied to "the position in the original sequence"**, so even entries that are not
    /// listed consumed slots, and an entry meeting the conditions beyond the limit was silently
    /// dropped. That the direction of the boundary is not mixed up is checked with a pair: the
    /// count that fits exactly and the count that overflows by one.
    #[test]
    fn the_band_limit_applies_to_the_listed_entries() {
        let exact: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| scoped(&format!("登録{i}"), &["item"]))
            .collect();
        let listed = entries(&with(exact.clone()), ContextMenuScope::Item);
        assert_eq!(listed.items().len(), menu::USER_CMD_CAPACITY);
        assert_eq!(listed.dropped(), 0);
        assert_eq!(
            listed.items().last().unwrap().0,
            menu::USER_CMD_FIRST + menu::USER_CMD_CAPACITY - 1,
            "with exactly the count that fits, the last one uses the last slot of the band"
        );

        let mut overflow = exact;
        overflow.push(scoped("溢れた", &["item"]));
        let listed = entries(&with(overflow), ContextMenuScope::Item);
        assert_eq!(listed.items().len(), menu::USER_CMD_CAPACITY);
        assert_eq!(listed.dropped(), 1);
        assert!(
            listed.items().iter().all(|(_, name)| name != "溢れた"),
            "the one that overflowed is not listed"
        );

        // **Entries that are not listed do not consume slots.** Formerly this resulted in "the last
        // one does not appear".
        let mut fillers: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| entry(&format!("対象外{i}"), "tool.exe", ""))
            .collect();
        fillers.push(scoped("末尾", &["item"]));
        let listed = entries(&with(fillers), ContextMenuScope::Item);
        assert_eq!(
            listed.items(),
            vec![(menu::USER_CMD_FIRST, "末尾".to_string())]
        );
        assert_eq!(listed.dropped(), 0);
    }

    /// Even with settings that have no entries, it just returns empty (the menu adds no separator
    /// either).
    #[test]
    fn an_empty_config_lists_nothing() {
        assert!(items(&AppConfig::default(), ContextMenuScope::Item).is_empty());
    }

    // ===== Naming by alias (#1344) =====

    fn aliased(name: &str, alias: &str) -> UserCommandConfig {
        UserCommandConfig {
            alias: Some(alias.to_string()),
            ..entry(name, "tool.exe", "")
        }
    }

    /// What is looked up from an alias is **the entry itself**, not an index (PR #1534 review,
    /// P2).
    fn resolved(state: &WindowState, alias: &str) -> Option<String> {
        UserCommandController::entry_for_alias(state, alias)
            .and_then(|entry| entry.display_name().map(str::to_string))
    }

    /// **The same entry is launched even after reordering** (the crux of #1344).
    ///
    /// If the bound value of a key were the list-order index, a different command would be launched
    /// the moment entries are swapped in the settings dialog. That the route looking up again from
    /// the alias absorbs the change of the index is verified with an order in which the index
    /// difference actually shows up. **The check is made not by the index but by the display name
    /// of the looked-up entry** — even if the index matches, it is meaningless if what it points at
    /// is a different entry.
    #[test]
    fn an_alias_follows_the_registration_across_a_reorder() {
        let mut state = local_state();

        set_user_commands(
            &mut state,
            vec![aliased("差分", "winmerge"), aliased("端末", "term")],
        );
        assert_eq!(resolved(&state, "winmerge").as_deref(), Some("差分"));

        // Reorder: winmerge moves from index 0 to 1.
        set_user_commands(
            &mut state,
            vec![aliased("端末", "term"), aliased("差分", "winmerge")],
        );
        assert_eq!(resolved(&state, "winmerge").as_deref(), Some("差分"));
        assert_eq!(resolved(&state, "term").as_deref(), Some("端末"));
    }

    /// **From looking up the alias to fixing the launch target is done in a single snapshot** (PR
    /// #1534 review, P2).
    ///
    /// If alias → index and index → entry were done with separate reads, then when the config is
    /// swapped in the gap, a different entry at the same index would be launched. The window is
    /// narrow, but what gets launched is an arbitrary external process, so the real harm of a
    /// mix-up is large.
    ///
    /// A store that returns different settings for the first and second loads is plugged in, and
    /// "not read again" is shown by **an entry that is not mixed into the second settings being
    /// returned**. If it were guaranteed by the structure alone (a single call to `Self::config`),
    /// a later change that reads again inside would stay green.
    #[test]
    fn resolving_an_alias_reads_the_config_only_once() {
        let with = |entries: Vec<UserCommandConfig>| AppConfig {
            user_commands: Some(entries),
            ..Default::default()
        };
        let store = SwappingConfigStore {
            first: with(vec![aliased("差分", "winmerge"), aliased("端末", "term")]),
            // Settings where a different entry sits at the same index 0. If read again, this one
            // would be launched.
            rest: with(vec![
                aliased("すり替え", "swapped"),
                aliased("端末", "term"),
            ]),
            loads: std::sync::atomic::AtomicUsize::new(0),
        };
        let store = Arc::new(store);
        let mut state = local_state();
        state.services.config_repository = Some(store.clone());

        assert_eq!(
            UserCommandController::entry_for_alias(&state, "winmerge")
                .and_then(|e| e.display_name().map(str::to_string))
                .as_deref(),
            Some("差分"),
            "the settings were read again and a different entry was grabbed"
        );
        assert_eq!(
            store.loads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the settings should be loaded only once"
        );
    }

    /// If the alias's entry is gone, nothing is launched (it falls to the side of reporting by
    /// toast).
    #[test]
    fn a_removed_alias_resolves_to_nothing() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![aliased("端末", "term")]);

        assert_eq!(resolved(&state, "winmerge"), None);
        // An alias that collides with a built-in cannot be looked up even if registered (the same
        // judgment as the palette).
        set_user_commands(&mut state, vec![aliased("横取り", "copy")]);
        assert_eq!(resolved(&state, "copy"), None);
    }

    /// The cursor row, the checked items, the current folder and the opposite pane become the
    /// values of macros (#867).
    #[test]
    fn macro_values_come_from_the_current_selection() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));
        push_second_pane(&mut state);

        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.focused, Some(PathBuf::from("C:\\a.txt")));
        assert_eq!(values.marked, vec![PathBuf::from("C:\\a.txt")]);
        assert_eq!(values.current_dir, Some(PathBuf::from("C:\\")));
        assert_eq!(
            values.other_pane,
            Some(PathBuf::from("C:\\")),
            "in the dual-pane view the current of the opposite pane can be taken"
        );
    }

    /// In the single-pane view there is no opposite-pane value (an entry that uses `$O` is
    /// rejected at launch).
    #[test]
    fn the_other_pane_value_is_absent_in_single_pane_mode() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("差分", "diff.exe", "$D $O")]);

        assert_eq!(
            UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane).other_pane,
            None
        );
    }

    /// When the cursor is on `..`, it is not made the value of `$F` (the same type as #1274).
    ///
    /// The `FileItem` of `..` has a path that is the parent folder itself, so letting it through
    /// would make the external tool act on **the parent folder** (in #1103 a duplicate went to the
    /// grandparent folder, and in #1113 Properties opened the parent).
    #[test]
    fn the_parent_dir_row_is_not_a_macro_value() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, parent_dir_item());

        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.focused, None, "`..` is not made the value of $F");
        assert!(values.marked.is_empty(), "`..` does not go into $MF either");
        assert_eq!(
            values.current_dir,
            Some(PathBuf::from("C:\\")),
            "the current folder itself can be handed over"
        );
    }

    /// An entry that uses macros is not launched on non-local locations (cloud / archive / pseudo
    /// file system).
    ///
    /// Only OS file system paths can be handed to an external process, and these items have no
    /// corresponding real entity. Launching with the value left empty would make the external tool
    /// act on a different target.
    #[test]
    fn macro_commands_are_refused_outside_the_local_filesystem() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(
            &mut state,
            vec![
                entry("ツール", "tool.exe", "$F"),
                entry("電卓", "calc.exe", ""),
            ],
        );

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::NotLocal))
        );

        // An entry that uses no macro (it only launches an application) can run wherever the user
        // is.
        let Some(RunAction::Launch(launch)) = action_at(&state, 1) else {
            panic!("an entry without macros should launch regardless of the location");
        };
        assert_eq!(launch.entry.display_name(), Some("電卓"));
    }

    /// An entry in which only the working directory uses a macro is also rejected on non-local
    /// locations.
    ///
    /// Looking only at the argument template, an entry with `working_dir = "$D"` would launch while
    /// still non-local and give a warning for a different reason, "no value" (the cause would not
    /// reach the user).
    #[test]
    fn a_macro_in_the_working_directory_also_requires_a_local_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(
            &mut state,
            vec![UserCommandConfig {
                name: Some("ツール".to_string()),
                alias: None,
                program: Some("tool.exe".to_string()),
                args: None,
                working_dir: Some("$D".to_string()),
                patterns: None,
                when: None,
                context_menus: None,
                per_item: None,
                steps: None,
            }],
        );

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::NotLocal))
        );
    }

    /// Even if the active pane is non-local, an entry that uses only `$O` can launch **when the
    /// opposite pane is local** (PR #1286 review, P2).
    ///
    /// If it were rejected wholesale by looking only at the active pane, it could not run with
    /// "Only local items" even though the values are all there. The judgment is made on **the
    /// values of the macros actually used**.
    #[test]
    fn a_command_using_only_the_other_pane_runs_when_that_pane_is_local() {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(cloud);
        // Install the app's local FS and then add the second pane (the second pane uses this FS).
        state.services.file_system = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        push_second_pane(&mut state);
        set_user_commands(&mut state, vec![entry("逆ペインを開く", "tool.exe", "$O")]);

        assert_eq!(
            UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane).other_pane,
            Some(PathBuf::from("C:\\")),
            "the value of the opposite pane should be available"
        );
        let Some(RunAction::Launch(launch)) = action_at(&state, 0) else {
            panic!("if the opposite pane is local, an entry with only $O should launch");
        };
        assert_eq!(launch.entry.display_name(), Some("逆ペインを開く"));
    }

    /// When a local real entity is open but there is no value, it returns **which macro was not
    /// filled** ("local only" would not tell the user what to do).
    #[test]
    fn a_missing_value_names_the_macro_when_the_pane_is_local() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("差分", "diff.exe", "$D $O")]);

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::OtherPane
            ))),
            "in the single-pane view $O is not filled"
        );
    }

    // ===== The reason for a missing value is decided per side of the macro (#2396) =====

    /// A dual-pane state where the active pane (No. 0) is cloud and the opposite pane (No. 1) is
    /// local. The opposite pane's cursor is placed on `..` (the `$OF` family and `$MO` have no
    /// value).
    fn cloud_active_with_local_other_on_parent_row() -> WindowState {
        let cloud = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(cloud);
        // Install the app's local FS and then add the second pane (the second pane uses this FS).
        state.services.file_system = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        push_second_pane(&mut state);
        put_other_pane_cursor_on_parent_row(&mut state);
        state
    }

    /// A dual-pane state where the active pane (No. 0) is local and the opposite pane (No. 1) is
    /// cloud.
    fn local_active_with_cloud_other() -> WindowState {
        let mut state = local_state();
        let local = state.services.file_system.clone();
        // The second pane uses the app's FS, so swap it to cloud only while adding.
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).web_openable());
        push_second_pane(&mut state);
        state.services.file_system = local;
        state
    }

    fn put_other_pane_cursor_on_parent_row(state: &mut WindowState) {
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(parent_dir_item());
        *mock.item_count.lock().unwrap() = 1;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// Even if the active pane is cloud, when the missing one is a macro on the **opposite-pane
    /// side** and the opposite pane is local, that macro is named (it does not become "local only",
    /// #2396).
    ///
    /// If decided wholesale by the locality of the whole origin, a state where the opposite pane's
    /// cursor is merely on `..` would become "Only local files", and the user could not reach the
    /// cause (the cursor position of the opposite pane).
    #[test]
    fn an_other_pane_macro_names_itself_when_only_the_active_pane_is_cloud() {
        // (template, the macro to be named)
        let cases = [
            ("$OF", CommandMacro::OtherFullPath),
            ("$OC", CommandMacro::OtherName),
            ("$OX", CommandMacro::OtherStem),
            ("$MO", CommandMacro::OtherMarked),
        ];
        for (template, expected) in cases {
            let mut state = cloud_active_with_local_other_on_parent_row();
            set_user_commands(&mut state, vec![entry("ツール", "tool.exe", template)]);
            assert_eq!(
                action_at(&state, 0),
                Some(RunAction::Warn(UserCommandBlocked::Missing(expected))),
                "{template}: the opposite pane is local, so it shows the macro that was not filled"
            );
        }
    }

    /// If the opposite pane is cloud, the missing value of `$O` is "local only" (even if the active
    /// pane is local, #2396).
    ///
    /// The only way to resolve it is to move the opposite pane's location. Showing the macro name
    /// would not help, since it is not a problem the user can resolve by reviewing the selection or
    /// the pane layout.
    #[test]
    fn an_other_pane_macro_is_local_only_when_the_other_pane_is_cloud() {
        let mut state = local_active_with_cloud_other();
        set_user_commands(
            &mut state,
            vec![
                entry("差分", "diff.exe", "$D $O"),
                entry("ツール", "tool.exe", "$OF"),
            ],
        );

        for index in [0, 1] {
            assert_eq!(
                action_at(&state, index),
                Some(RunAction::Warn(UserCommandBlocked::NotLocal)),
                "entry {index}: the opposite pane is cloud, so \"local only\""
            );
        }
    }

    /// When the sides of the missing macros are mixed, "local only" wins regardless of where they
    /// were written (#2396).
    ///
    /// Within a single template the macros in use are lined up in declaration order (the active
    /// side first), but the arguments and the working directory are concatenated with **the
    /// arguments first**. Deciding by the first one alone would give `Missing($OF)` for argument
    /// `$OF` with working directory `$D`, and "local only" would appear only after the user fixed
    /// the opposite pane's cursor — the cause would be visible only in two steps.
    #[test]
    fn a_missing_active_macro_wins_as_local_only_regardless_of_order() {
        let mut state = cloud_active_with_local_other_on_parent_row();
        let with_working_dir = |name: &str, args: &str, working_dir: &str| UserCommandConfig {
            working_dir: Some(working_dir.to_string()),
            ..entry(name, "tool.exe", args)
        };
        set_user_commands(
            &mut state,
            vec![
                with_working_dir("逆ペインが引数", "$OF", "$D"),
                with_working_dir("逆ペインが作業ディレクトリ", "$D", "$OF"),
                entry("同じテンプレート", "tool.exe", "$OF $F"),
            ],
        );

        for index in [0, 1, 2] {
            assert_eq!(
                action_at(&state, index),
                Some(RunAction::Warn(UserCommandBlocked::NotLocal)),
                "entry {index}: the active-side macro cannot be filled without moving the location"
            );
        }
    }

    /// Even with a tree origin, a macro on the opposite-pane side is judged by the locality of the
    /// opposite pane (#2396).
    ///
    /// Even when a cloud node is clicked, if the missing one is `$OF` of the opposite pane (local),
    /// it is named.
    #[test]
    fn a_cloud_tree_node_names_a_missing_other_pane_macro() {
        let mut state = cloud_active_with_local_other_on_parent_row();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$OF")]);

        let node = MacroTarget::TreeNode(VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        });
        assert_eq!(
            action_at_for(&state, 0, &node),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::OtherFullPath
            )))
        );
    }

    /// With a tab origin, "opposite" is judged by counting from **the pane of the clicked tab**
    /// (#2396).
    ///
    /// When a tab of No. 1 (local) is clicked, the opposite pane is No. 0 (cloud), so the missing
    /// value of `$OF` is "local only". An implementation that counts from the active pane (No. 0)
    /// would make the opposite pane No. 1 = local and return `Missing($OF)`.
    #[test]
    fn a_tab_counts_the_other_pane_from_its_own_pane() {
        let mut state = cloud_active_with_local_other_on_parent_row();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$OF")]);

        let tab = MacroTarget::Tab {
            pane_index: 1,
            path: VirtualPath::from_physical(PathBuf::from("C:\\")),
        };
        assert_eq!(
            action_at_for(&state, 0, &tab),
            Some(RunAction::Warn(UserCommandBlocked::NotLocal))
        );
    }

    /// **A working directory with a fixed path is not a macro**, so it can launch even when
    /// non-local.
    ///
    /// If "is the template non-empty" were used as a substitute, even this entry would be rejected
    /// with "Only local items" (merely having a cloud location open would make commands that take
    /// no target unusable).
    #[test]
    fn a_literal_working_directory_does_not_require_a_local_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(
            &mut state,
            vec![UserCommandConfig {
                name: Some("ビルド".to_string()),
                alias: None,
                program: Some("build.exe".to_string()),
                args: None,
                working_dir: Some(r"C:\work".to_string()),
                patterns: None,
                when: None,
                context_menus: None,
                per_item: None,
                steps: None,
            }],
        );

        let Some(RunAction::Launch(launch)) = action_at(&state, 0) else {
            panic!("an entry without macros should launch regardless of the location");
        };
        assert_eq!(launch.entry.display_name(), Some("ビルド"));
    }

    // ===== Right-click in the tree (#1735) =====

    use crate::domain::virtual_path::VirtualPath;

    fn tree_node(path: &str) -> MacroTarget {
        MacroTarget::TreeNode(VirtualPath::Physical(PathBuf::from(path)))
    }

    /// When launched from the tree, `$F` / `$N` / `$D` / `$MF` are taken from **the clicked node**
    /// (#1735).
    ///
    /// It is measured with the active pane opening a different place (`C:\`) and its cursor on a
    /// different item (`C:\a.txt`). If the list-side derivation leaked in, every value would be a
    /// different path from the pane. It also fails for an implementation that makes `$D` "the
    /// parent of the node" (it would become `C:\work`).
    #[test]
    fn tree_macro_values_come_from_the_clicked_node() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));
        push_second_pane(&mut state);

        let node = PathBuf::from("C:\\work\\proj");
        let values = UserCommandController::macro_values(&state, 0, &tree_node("C:\\work\\proj"));
        assert_eq!(values.focused, Some(node.clone()), "$F is the node itself");
        assert_eq!(
            values.current_dir,
            Some(node.clone()),
            "$D is also the node itself (making it the parent would target an unpressed folder)"
        );
        assert_eq!(values.marked, vec![node], "$MF is the single node");
        assert!(
            values.has_value(CommandMacro::Name),
            "$N can be taken from the node name"
        );
        assert_eq!(
            values.other_pane,
            Some(PathBuf::from("C:\\")),
            "only $O has the same derivation as the list side (the current of the opposite pane)"
        );
    }

    /// When launched from a tab, `$F` / `$N` / `$D` / `$MF` are taken from **the clicked tab**
    /// (#1734).
    ///
    /// The foothold is arranged so that "the clicked tab is not active" and "its pane is not
    /// active" — unless both are removed, it would be misread as "carried correctly" through a
    /// route that happens to coincide.
    ///
    /// It also measures at the same time that the reference of `$O` is **the pane of the clicked
    /// tab**. With an implementation that counts from the active pane (No. 0), the opposite pane
    /// would be No. 1, and `$O` would point at that pane's active tab (`C:\\`).
    #[test]
    fn tab_macro_values_come_from_the_clicked_tab() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);
        focus_item(&mut state, file_item("a.txt"));
        push_second_pane(&mut state);

        // No. 0 (the active pane) shows `C:\\left` in front, and No. 1 shows `C:\\`. What is
        // clicked is the **inactive** tab `C:\\right` of No. 1.
        let left = VirtualPath::from_physical(PathBuf::from("C:\\left"));
        state.ui.pane_manager.panes[0].add_tab(left);
        let tabs = state.ui.pane_manager.panes[0].tabs.len();
        state.ui.pane_manager.panes[0].switch_tab(tabs - 1);
        let right = VirtualPath::from_physical(PathBuf::from("C:\\right"));
        state.ui.pane_manager.panes[1].add_tab(right.clone());

        let target = MacroTarget::Tab {
            pane_index: 1,
            path: right,
        };
        let values = UserCommandController::macro_values(&state, 0, &target);

        let clicked = PathBuf::from("C:\\right");
        assert_eq!(
            values.focused,
            Some(clicked.clone()),
            "$F is the location of the clicked tab"
        );
        assert_eq!(
            values.current_dir,
            Some(clicked.clone()),
            "$D is also the location of the clicked tab (neither the active tab nor the active pane)"
        );
        assert_eq!(values.marked, vec![clicked], "$MF is a single item");
        assert!(values.has_value(CommandMacro::Name), "$N can be taken too");
        assert_eq!(
            values.other_pane,
            Some(PathBuf::from("C:\\left")),
            "the \"opposite\" of $O is counted from the pane the clicked tab belongs to"
        );
    }

    /// A node without a real entity supplies no value at all (#1735).
    ///
    /// If it did, strings such as `pinned://` or ID-based synthetic paths would be handed to the
    /// external tool. With zero values, an entry that uses macros stops at the existing "local
    /// only" toast.
    #[test]
    fn a_tree_node_without_a_local_path_supplies_no_values() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$F")]);

        // (description, the clicked node)
        let cases: Vec<(&str, MacroTarget)> = vec![
            ("section heading (pinned)", tree_node("pinned://")),
            ("section heading (drives)", tree_node("drives://")),
            ("section heading (cloud)", tree_node("cloud://")),
            ("synthetic cloud root", tree_node("onedrive-root://")),
            (
                "real cloud folder",
                MacroTarget::TreeNode(VirtualPath::GoogleDrive {
                    segments: vec![
                        ("root".to_string(), "Google Drive".to_string()),
                        ("abc123".to_string(), "資料".to_string()),
                    ],
                }),
            ),
            (
                "Recycle Bin (shell namespace)",
                MacroTarget::TreeNode(VirtualPath::Shell(
                    crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
                )),
            ),
            (
                "inside an archive",
                MacroTarget::TreeNode(VirtualPath::Archive {
                    archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\a.zip"))),
                    internal_path: PathBuf::from("docs"),
                }),
            ),
        ];

        for (desc, target) in cases {
            let values = UserCommandController::macro_values(&state, 0, &target);
            assert_eq!(values.focused, None, "{desc}: $F");
            assert_eq!(values.current_dir, None, "{desc}: $D");
            assert!(values.marked.is_empty(), "{desc}: $MF");
            assert_eq!(
                action_at_for(&state, 0, &target),
                Some(RunAction::Warn(UserCommandBlocked::NotLocal)),
                "{desc}: an entry that uses macros stops at \"local only\""
            );
        }
    }

    /// `$N` is filled even for a drive-root node (PR #1740 review, P2).
    ///
    /// The tree **holds `C:\` as a selectable node**, but its `Path::file_name()` is `None`, so
    /// leaving it to the path would make an entry that uses `$N` stop with `Missing(Name)` only on
    /// a drive node — there is a local real entity and `$F` / `$D` are filled, so the reason is
    /// invisible to the user. It is also pinned as a pair that a list origin (an item always has a
    /// name) does not fall into this hole.
    #[test]
    fn a_drive_root_node_still_supplies_a_name() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("ツール", "tool.exe", "$N")]);

        let values = UserCommandController::macro_values(&state, 0, &tree_node("C:\\"));
        assert_eq!(
            values.focused,
            Some(PathBuf::from("C:\\")),
            "$F is the drive root itself"
        );
        assert_eq!(
            values.focused_name,
            Some(std::ffi::OsString::from("C:")),
            "$N is made from the prefix (`file_name()` is None)"
        );
        assert!(
            matches!(
                action_at_for(&state, 0, &tree_node("C:\\")),
                Some(RunAction::Launch(_))
            ),
            "an entry that uses $N must not stop on a drive node"
        );

        // The root of a UNC share is the same (`\\server\share` has no `file_name()`).
        assert_eq!(
            UserCommandController::macro_values(&state, 0, &tree_node("\\\\server\\share"))
                .focused_name,
            Some(std::ffi::OsString::from("\\\\server\\share"))
        );

        // A node that has a name is path-derived as before (the value does not shift even when
        // stated explicitly).
        assert_eq!(
            UserCommandController::macro_values(&state, 0, &tree_node("C:\\work\\proj"))
                .focused_name,
            Some(std::ffi::OsString::from("proj"))
        );
    }

    /// For a local node, the macro that was not filled is named (not "local only").
    ///
    /// If the tree origin's "is there a local real entity" stayed based on the active pane,
    /// clicking a local node while the pane is cloud would give `NotLocal`.
    #[test]
    fn a_local_tree_node_names_the_missing_macro_even_when_the_pane_is_not_local() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(&mut state, vec![entry("差分", "diff.exe", "$D $O")]);

        assert_eq!(
            action_at_for(&state, 0, &tree_node("C:\\work")),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::OtherPane
            ))),
            "$D is filled from the node, and the only missing one is $O of the single-pane view"
        );
    }

    /// Even if the pane is cloud, an entry run from a local node of the tree can launch (#1735).
    #[test]
    fn a_tree_command_runs_from_a_local_node_while_the_pane_is_elsewhere() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let mut state = create_test_state_with_fs(pane_fs);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        set_user_commands(&mut state, vec![entry("エディター", "notepad.exe", "$F")]);

        let Some(RunAction::Launch(launch)) = action_at_for(&state, 0, &tree_node("C:\\work"))
        else {
            panic!("a local node should be launchable");
        };
        assert_eq!(
            launch.values,
            vec![UserCommandController::macro_values(
                &state,
                0,
                &tree_node("C:\\work")
            )],
            "one launch, with the value derived from the node"
        );
    }

    // ===== Repeated execution per checked item (#1345, `per_item`) =====

    /// An entry that writes `per_item` splits into launches **as many as the checked items**
    /// (#1345).
    ///
    /// The order is the mark order (= the list order). If the order were lost, results would change
    /// for uses such as numbering or "convert in order from the first image". The reason it checks
    /// that each launch's `$MF` is just that one item is that without the split, the worst form
    /// appears: **N launches that each pass all the items**.
    #[test]
    fn per_item_splits_the_launch_once_per_checked_item() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);
        check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("it should be launchable when items are checked");
        };
        assert_eq!(plan.launch_count(), 3);
        assert_eq!(
            plan.values
                .iter()
                .map(|v| v.focused.clone().expect("$F"))
                .collect::<Vec<_>>(),
            ["a.txt", "b.txt", "c.txt"].map(item_path).to_vec(),
            "one item at a time, in mark order"
        );
        for (values, name) in plan.values.iter().zip(["a.txt", "b.txt", "c.txt"]) {
            assert_eq!(
                values.marked,
                vec![item_path(name)],
                "the $MF of each launch is just that one item"
            );
        }
    }

    /// An entry that does not write `per_item` launches only once (the behavior before #1345).
    ///
    /// **The guard for not changing the default.** If it iterated by default, an existing entry
    /// that writes `$MF` would silently start N processes in environments where the settings were
    /// not touched.
    #[test]
    fn without_per_item_the_launch_stays_single() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("まとめて", "tool.exe", "$MF")]);
        check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("it should be launchable when items are checked");
        };
        assert_eq!(plan.launch_count(), 1);
        assert_eq!(
            plan.values[0].marked,
            ["a.txt", "b.txt", "c.txt"].map(item_path).to_vec(),
            "the conventional form that passes all items to one process"
        );
    }

    /// An entry that uses no macro pointing at an item does not iterate even if it writes
    /// `per_item` (#1345).
    ///
    /// Even if it iterated, **no launch would relate to that item**, and it would just line up N
    /// processes with the same arguments (the external tool succeeds, so it is an accident in a
    /// form that does not look like one). It is pinned that the material for the judgment is not
    /// "the number of checks" but "what the template points at".
    #[test]
    fn per_item_does_not_repeat_a_command_that_names_no_item() {
        let mut state = local_state();
        // (description, argument template, working directory, expected number of launches)
        let cases = [
            ("points only at a place", "$D", None, 1),
            ("uses no macro", "--build", None, 1),
            ("only workdir is a place", "--build", Some("$D"), 1),
            ("an argument points at an item", "$F", None, 3),
            ("workdir points at an item", "--build", Some("$N"), 3),
        ];

        for (desc, args, working_dir, expected) in cases {
            set_user_commands(
                &mut state,
                vec![UserCommandConfig {
                    working_dir: working_dir.map(str::to_string),
                    ..per_item_entry("反復", args)
                }],
            );
            check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
            let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
                panic!("{desc}: it should be launchable");
            };
            assert_eq!(plan.launch_count(), expected, "{desc}");
        }
    }

    /// Makes it dual-pane, lines up `names` in the opposite pane, and checks all of them (the
    /// target of `$MO`, #1537).
    fn check_other_items(state: &mut WindowState, names: &[&str]) {
        push_second_pane(state);
        let mock = crate::tests::mocks::MockListView::new();
        for name in names {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = names.len() as i32;
        *mock.checked_indices.lock().unwrap() = (0..names.len() as i32).collect();
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));
    }

    /// It does not launch if the working directory's `$MF` / `$MO` points at multiple items
    /// (#2395).
    ///
    /// If let through, a nonexistent path with the values joined by spaces would be passed to
    /// `CreateProcessW`. It checks that it stops at the launch-judgment stage, before the input
    /// (`$I`) and the count confirmation (it does not become `Launch`).
    #[test]
    fn a_multi_valued_working_directory_blocks_before_launch() {
        // (description, working directory, per_item, checks of the opposite pane, expected macro)
        let cases = [
            ("2 items in $MF", "$MF", false, None, CommandMacro::Marked),
            (
                "2 items in $MO",
                "$MO",
                false,
                Some(&["x", "y"][..]),
                CommandMacro::OtherMarked,
            ),
            // `$MO` is not split by `per_item` (the opposite pane's values stay as they are), so it
            // stops even with per_item.
            (
                "2 items in $MO, per_item",
                "$MO",
                true,
                Some(&["x", "y"][..]),
                CommandMacro::OtherMarked,
            ),
        ];
        for (desc, working_dir, per_item, other, expected) in cases {
            let mut state = local_state();
            check_items(&mut state, &["a", "b"]);
            if let Some(names) = other {
                check_other_items(&mut state, names);
            }
            set_user_commands(
                &mut state,
                vec![UserCommandConfig {
                    working_dir: Some(working_dir.to_string()),
                    per_item: per_item.then_some(true),
                    ..entry("ここで", "tool.exe", "$I $F")
                }],
            );
            assert_eq!(
                action_at(&state, 0),
                Some(RunAction::Warn(UserCommandBlocked::MultiValuedWorkingDir(
                    expected
                ))),
                "{desc}"
            );
        }
    }

    /// It can launch if the working directory's `$MF` / `$MO` points at **one item** (#2395).
    ///
    /// If the judgment were made with `is_multi_valued` or "the value before splitting", even an
    /// entry that launches in a checked folder (one check) or one that launches one item at a time
    /// with `per_item` would be stopped.
    #[test]
    fn a_multi_valued_working_directory_passes_with_per_item_or_one_mark() {
        // (description, working directory, per_item, checks of the active pane, checks of the
        // opposite pane, number of launches)
        let cases = [
            ("$MF, 1 check", "$MF", false, &["a"][..], None, 1),
            (
                "$MF, 2 items with per_item",
                "$MF",
                true,
                &["a", "b"][..],
                None,
                2,
            ),
            (
                "$MO, 1 item in the opposite pane",
                "$MO",
                false,
                &["a"][..],
                Some(&["x"][..]),
                1,
            ),
        ];
        for (desc, working_dir, per_item, marks, other, expected) in cases {
            let mut state = local_state();
            check_items(&mut state, marks);
            if let Some(names) = other {
                check_other_items(&mut state, names);
            }
            set_user_commands(
                &mut state,
                vec![UserCommandConfig {
                    working_dir: Some(working_dir.to_string()),
                    per_item: per_item.then_some(true),
                    ..entry("ここで", "tool.exe", "")
                }],
            );
            let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
                panic!("{desc}: it should be launchable");
            };
            assert_eq!(plan.launch_count(), expected, "{desc}");
        }
    }

    /// With no checks, it falls to the single cursor row (exactly the rule of
    /// `get_selected_file_items`).
    ///
    /// **It is not "0 launches, success".** Being unable to take the target is `Missing`, not a
    /// state of quietly doing nothing — mixing that up would make it "unresponsive when pressed".
    #[test]
    fn per_item_falls_back_to_the_cursor_row_and_never_launches_zero_times() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);

        // No checks, only the cursor → one item.
        focus_item(&mut state, file_item("only.txt"));
        assert_eq!(
            launch_paths(action_at(&state, 0)),
            vec![item_path("only.txt")]
        );

        // The list itself is empty → no launch (with a reason).
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = None;
        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::FullPath
            )))
        );
    }

    /// The count gate compares **the number of launches** with the threshold (#1345 / #1371).
    ///
    /// Falling to the asking side at the boundary (exactly the threshold) is because the meaning
    /// of the threshold is "**at least** this many". `0` means "do not confirm", and without it
    /// working the threshold could not be turned off.
    #[test]
    fn the_confirmation_gate_counts_launches_not_targets() {
        let mut state = local_state();

        // (description, threshold, number of checks, whether it iterates, whether it confirms)
        let cases = [
            ("exactly the threshold", Some(3), 3, true, true),
            ("one below the threshold", Some(4), 3, true, false),
            ("above the threshold", Some(2), 3, true, true),
            ("0 does not confirm", Some(0), 3, true, false),
            // An entry that does not iterate launches once. Even as the count grows it is one
            // process, so it does not ask (whether to put a gate on `$MF` was already decided in
            // #1371 as a separate Issue).
            ("$MF is once however many", Some(2), 5, false, false),
            ("unset is the default of 10", None, 3, true, false),
        ];

        for (desc, threshold, checked, repeats, expects_confirm) in cases {
            let entry = if repeats {
                per_item_entry("変換", "$F")
            } else {
                entry("まとめて", "tool.exe", "$MF")
            };
            set_user_commands_with_threshold(&mut state, vec![entry], threshold);
            let names: Vec<String> = (0..checked).map(|i| format!("f{i}.txt")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            check_items(&mut state, &refs);

            let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
                panic!("{desc}: it should be launchable");
            };
            assert_eq!(plan.needs_confirm(), expects_confirm, "{desc}");
        }
    }

    /// Even with the default (an environment where the settings are not written), it asks at 10
    /// launches or more (#1345 / #1371).
    ///
    /// The row "unset is the default of 10" in the table above looks only at **the side that does
    /// not ask**. If the default value itself were copied rather than taken from the constant,
    /// then when the default changes, only this row would stay green with the old value.
    #[test]
    fn the_default_threshold_still_asks_for_a_large_repeat() {
        use crate::domain::config::DEFAULT_LAUNCH_CONFIRM_THRESHOLD;

        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);
        let names: Vec<String> = (0..DEFAULT_LAUNCH_CONFIRM_THRESHOLD)
            .map(|i| format!("f{i}.txt"))
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        check_items(&mut state, &refs);

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("it should be launchable");
        };
        assert_eq!(
            plan.launch_count(),
            DEFAULT_LAUNCH_CONFIRM_THRESHOLD as usize
        );
        assert!(
            plan.needs_confirm(),
            "it asks at exactly the default threshold"
        );
    }

    /// If the split result has 0 items, it returns a reason instead of being unresponsive (#1345).
    ///
    /// The point is to create the state where **`$F` exists but `$MF` is empty**. The feasibility
    /// check of `run_action` looks only at "the macros actually in use", so a `per_item` entry that
    /// uses only `$F` can slip through it. If it slips through, `run_plan` loops 0 times and is
    /// **completely unresponsive without even a toast**, and the user cannot tell whether "the key
    /// does not work" or "that is the spec".
    ///
    /// The way to make it is to check **only** `..` and put the cursor on a normal row —
    /// [`Pane::get_selected_file_items`] drops `..` centrally (#1274), so `$MF` is empty, and
    /// [`NavigationController::get_focused_item`] looks at the cursor row, so `$F` is filled.
    ///
    /// **This state cannot be made from the real UI** (all the entrances of checking protect `..`).
    /// This builds it from the `Pane` contract side, skipping the view layer, so what is measured
    /// is "even if the protection on the `itemviews` side comes off in the future, this side does
    /// not become unresponsive".
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    #[test]
    fn a_repeat_over_nothing_reports_a_reason_instead_of_doing_nothing() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);

        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(parent_dir_item());
        mock.model_items.lock().unwrap().push(file_item("a.txt"));
        *mock.item_count.lock().unwrap() = 2;
        // Only the `..` row is checked. The cursor is on a normal row.
        *mock.checked_indices.lock().unwrap() = vec![0];
        *mock.selected_index.lock().unwrap() = Some(1);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        // Pin the precondition first (that this state really is "$F present, $MF empty").
        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.focused, Some(item_path("a.txt")), "$F is filled");
        assert!(values.marked.is_empty(), "$MF is empty");

        assert_eq!(
            action_at(&state, 0),
            Some(RunAction::Warn(UserCommandBlocked::Missing(
                CommandMacro::Marked
            ))),
            "it must not become 0 launches and success"
        );
    }

    /// Passes the count gate **from the entry point** (#1345 / #1957).
    ///
    /// The table above looks only at the return value of `run_action`, and the "ask after posting"
    /// branch of `run_entry` never runs even once — even if that branch were deleted entirely, the
    /// table would stay green, and **the safety device would vanish silently so that N processes
    /// start without approval** (the point of #1961, "a test that hits the delivery target directly
    /// does not pass = go through the entry point", applies as it is). So the product's route from
    /// posting to delivery is run with `with_modal_pump`, and `MockDialogService` is made to
    /// answer.
    ///
    /// What is looked at is `confirm_calls` — **"called and refused" and "not called" cannot be
    /// told apart by the return value**, so the fact of having opened is observed in the call list.
    /// Looking even at the count carried in the wording confirms that the plan was not swapped
    /// between posting and delivery.
    ///
    /// The launch itself is not observed here (the test's `WindowState` has no `toast_manager`, and
    /// the failure to launch a nonexistent executable leaves nothing). What runs after approval is
    /// covered by the table of [`first_failure`](UserCommandController::first_failure).
    #[test]
    fn the_confirmation_gate_is_reached_from_the_entry_point() {
        use crate::tests::modal_pump::with_modal_pump;
        crate::tests::i18n::init_i18n();

        let dialogs = crate::tests::mocks::MockDialogService::new();
        let confirm_calls = dialogs.confirm_calls.clone();
        // The first (below the threshold) is expected not to be asked. Queue "No" as the answer
        // of the second.
        dialogs.confirm_results.lock().unwrap().push_back(false);

        let mut state = local_state();
        state.services.dialog_service = Arc::new(dialogs);

        // (description, threshold, expected number of confirmations)
        for (desc, threshold, expected_calls) in
            [("< threshold: no ask", 4, 0), (">= threshold: ask", 3, 1)]
        {
            set_user_commands_with_threshold(
                &mut state,
                vec![per_item_entry("変換", "$F")],
                Some(threshold),
            );
            check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
            let entry = UserCommandController::config(&state).user_commands()[0].clone();
            with_modal_pump(&mut state, |s, w| {
                UserCommandController::run_entry(s, entry, MacroTarget::ActivePane, w);
            });
            assert_eq!(
                confirm_calls.lock().unwrap().len(),
                expected_calls,
                "{desc}"
            );
        }

        let calls = confirm_calls.lock().unwrap();
        let (_, message) = &calls[0];
        assert!(
            message.contains('3'),
            "the wording should carry the number of launches: {message}"
        );
    }

    /// `$I` has no value before it is asked, so the feasibility check does not stop it, and the
    /// plan carries whether input is needed (#1537). The initial value is the name of the cursor
    /// item. It is not carried for an entry that does not use `$I`.
    #[test]
    fn input_macro_does_not_block_and_plans_a_prompt() {
        crate::tests::i18n::init_i18n();
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                entry("尋ねる", "tool.exe", "$I"),
                entry("尋ねない", "tool.exe", "$F"),
            ],
        );
        focus_item(&mut state, file_item("a.txt"));

        match action_at(&state, 0) {
            Some(RunAction::Launch(plan)) => {
                let prompt = plan.prompt.as_ref().expect("$I should ask for input");
                assert_eq!(prompt.initial, "a.txt");
                assert!(prompt.title.contains("尋ねる"), "{}", prompt.title);
                assert!(plan.needs_dialog());
            }
            other => panic!("an entry with only $I should become a launch plan: {other:?}"),
        }
        match action_at(&state, 1) {
            Some(RunAction::Launch(plan)) => {
                assert_eq!(plan.prompt, None);
                assert!(!plan.needs_dialog());
            }
            other => panic!("it should be launchable: {other:?}"),
        }
    }

    /// Even when split by `per_item`, the initial value of `$I` is the name of **the cursor row**
    /// (#1537 self-review, medium).
    ///
    /// Taking it from the values after the split, the `focused` of each element is one checked
    /// item at a time, so the name of the first checked item would appear rather than the cursor
    /// row. Unless the cursor is put on a row different from the checked items, the two coincide
    /// and cannot be measured, so the cursor is on the 3rd row and the checks are on rows 1-2.
    #[test]
    fn the_input_prompt_starts_from_the_cursor_row_even_when_split_per_item() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F $I")]);
        let mock = crate::tests::mocks::MockListView::new();
        for name in ["b.txt", "c.txt", "a.txt"] {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = 3;
        *mock.checked_indices.lock().unwrap() = vec![0, 1];
        *mock.selected_index.lock().unwrap() = Some(2);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

        let Some(RunAction::Launch(plan)) = action_at(&state, 0) else {
            panic!("it should become a launch plan");
        };
        assert_eq!(
            plan.launch_count(),
            2,
            "precondition: it is split into the 2 checked items"
        );
        assert_eq!(
            plan.prompt.as_ref().map(|prompt| prompt.initial.as_str()),
            Some("a.txt")
        );
    }

    /// In the dual-pane view the opposite pane's cursor item and checked items become the values of
    /// `$OF` / `$MO` (#1537).
    #[test]
    fn other_pane_items_supply_other_macros() {
        let mut state = local_state();
        push_second_pane(&mut state);
        // The opposite pane (1): x / y are checked, the cursor is on the first row.
        let mock = crate::tests::mocks::MockListView::new();
        for name in ["x.txt", "y.txt"] {
            mock.model_items.lock().unwrap().push(file_item(name));
        }
        *mock.item_count.lock().unwrap() = 2;
        *mock.checked_indices.lock().unwrap() = vec![0, 1];
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));

        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.other_focused, Some(item_path("x.txt")));
        assert_eq!(
            values.other_marked,
            vec![item_path("x.txt"), item_path("y.txt")]
        );
        // Even with a tree origin, the opposite pane is counted from that reference pane.
        let tree = MacroTarget::TreeNode(crate::domain::virtual_path::VirtualPath::from_physical(
            PathBuf::from("C:\\"),
        ));
        let values = UserCommandController::macro_values(&state, 0, &tree);
        assert_eq!(values.other_focused, Some(item_path("x.txt")));

        // If the opposite pane's cursor is on `..`, there is no $OF.
        let mock = crate::tests::mocks::MockListView::new();
        mock.model_items.lock().unwrap().push(parent_dir_item());
        *mock.item_count.lock().unwrap() = 1;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(mock));
        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.other_focused, None);
    }

    /// In the single-pane view there are no opposite-pane items (#1537).
    #[test]
    fn other_pane_items_are_empty_in_single_pane_mode() {
        let mut state = local_state();
        focus_item(&mut state, file_item("a.txt"));
        let values = UserCommandController::macro_values(&state, 0, &MacroTarget::ActivePane);
        assert_eq!(values.other_focused, None);
        assert!(values.other_marked.is_empty());
    }

    /// The input of `$I` is reached from the entry point, and it asks once each, input then count
    /// confirmation, in that order. Canceling the input does not go on to the count confirmation
    /// (#1537).
    #[test]
    fn the_input_prompt_is_reached_from_the_entry_point() {
        use crate::tests::modal_pump::with_modal_pump;

        // (description, answer to the input, expected number of confirmations). The input is asked
        // only once each time.
        for (desc, answer, expected_confirms) in [
            ("input: count confirmed", Some("x".to_string()), 1),
            ("input canceled: no count confirmation", None, 0),
        ] {
            let dialogs = crate::tests::mocks::MockDialogService::new();
            let input_calls = dialogs.input_calls.clone();
            let confirm_calls = dialogs.confirm_calls.clone();
            dialogs.input_results.lock().unwrap().push_back(answer);
            dialogs.confirm_results.lock().unwrap().push_back(false);

            let mut state = local_state();
            state.services.dialog_service = Arc::new(dialogs);
            set_user_commands_with_threshold(
                &mut state,
                vec![per_item_entry("変換", "$F $I")],
                Some(3),
            );
            check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);
            let entry = UserCommandController::config(&state).user_commands()[0].clone();
            with_modal_pump(&mut state, |s, w| {
                UserCommandController::run_entry(s, entry, MacroTarget::ActivePane, w);
            });
            assert_eq!(
                input_calls.lock().unwrap().len(),
                1,
                "{desc}: the input is asked only once"
            );
            assert_eq!(
                confirm_calls.lock().unwrap().len(),
                expected_confirms,
                "{desc}"
            );
        }
    }

    /// It does not stop at a failure midway, and what it returns is **only the first failure**
    /// (#1345).
    ///
    /// The point is to look at the count as well. A lazy way of writing such as
    /// `filter_map(Result::err).next()` **skips the remaining launches while the return value
    /// stays the same**, so looking only at the return value would pass (on a real machine it
    /// becomes "mark 3 items, the 2nd fails, and the 3rd does not launch").
    #[test]
    fn every_launch_is_attempted_and_only_the_first_failure_is_reported() {
        use std::cell::Cell;

        let attempted = Cell::new(0usize);
        let results = [
            Ok(()),
            Err(UserCommandError::LaunchFailed),
            Err(UserCommandError::Missing(CommandMacro::FullPath)),
            Ok(()),
        ];
        let reason = UserCommandController::first_failure(results.into_iter().inspect(|_| {
            attempted.set(attempted.get() + 1);
        }));

        assert_eq!(
            attempted.get(),
            4,
            "it should keep launching the rest after a failure"
        );
        assert_eq!(
            reason,
            Some(UserCommandBlocked::LaunchFailed),
            "it should return the reason of the 2nd (the first failure)"
        );

        // If all succeed, nothing is reported.
        assert_eq!(
            UserCommandController::first_failure([Ok(()), Ok(())].into_iter()),
            None
        );
        // With none at all (a plan with 0 launches is never made), naturally `None`.
        assert_eq!(
            UserCommandController::first_failure(std::iter::empty()),
            None
        );
    }

    /// A `per_item` entry launched from the tree targets only the single clicked node (#1735).
    ///
    /// The tree has no multiple checks, so the existing rule that makes `$MF` the single node
    /// becomes one launch as it is. If this went to look at the list's check set, it would launch
    /// N times against **the contents of a folder that was not clicked** (the same type as #1103 /
    /// #1113).
    #[test]
    fn a_tree_target_repeats_only_over_the_node_itself() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![per_item_entry("変換", "$F")]);
        check_items(&mut state, &["a.txt", "b.txt", "c.txt"]);

        assert_eq!(
            launch_paths(action_at_for(&state, 0, &tree_node("C:\\work"))),
            vec![PathBuf::from("C:\\work")],
            "the single clicked node, not the list's checks"
        );
    }

    // ===== Narrowing by the target's file name (#1358, `patterns`) =====

    /// One entry that specifies `patterns`.
    fn filtered(name: &str, patterns: &str) -> UserCommandConfig {
        UserCommandConfig {
            patterns: Some(patterns.to_string()),
            ..entry(name, "tool.exe", "")
        }
    }

    /// An entry that does not write `patterns` is **always shown** (settings from before #1358 work
    /// unchanged).
    #[test]
    fn entries_without_patterns_are_always_listed() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![entry("いつでも", "tool.exe", "")]);

        for target in [Some("a.txt"), Some("b.png"), None] {
            assert_eq!(
                shown(UserCommandController::launcher_action(
                    &cfg(&state),
                    &named(target)
                )),
                Some((vec![(menu::USER_CMD_FIRST, "いつでも".to_string())], 0)),
                "target = {target:?}"
            );
        }
    }

    /// An entry that writes `patterns` is shown only for a matching name. It is not shown if there
    /// is no target.
    #[test]
    fn entries_with_patterns_are_listed_only_for_matching_targets() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![filtered("画像", "*.png;*.jpg")]);

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &named(Some("photo.png"))
            )),
            Some((vec![(menu::USER_CMD_FIRST, "画像".to_string())], 0))
        );
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NoneForTarget),
            "if nothing matches, it refuses with \"no match\", not \"not registered\""
        );
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&state), &named(None)),
            LauncherAction::Warn(UserCommandBlocked::NoneForTarget),
            "with no cursor row, an entry with narrowing is not shown"
        );
    }

    /// When there are no entries at all and when none match, the reasons are **different**.
    ///
    /// If folded, a user who has written narrowing would be told "nothing is registered", which is
    /// untrue, and where to go to fix it (add an entry, or fix `patterns`) also differs.
    #[test]
    fn nothing_registered_and_nothing_matching_are_different_reasons() {
        let mut empty = local_state();
        set_user_commands(&mut empty, vec![]);
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&empty), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NotConfigured)
        );

        let mut filtered_out = local_state();
        set_user_commands(&mut filtered_out, vec![filtered("画像", "*.png")]);
        assert_eq!(
            UserCommandController::launcher_action(&cfg(&filtered_out), &named(Some("a.txt"))),
            LauncherAction::Warn(UserCommandBlocked::NoneForTarget)
        );
    }

    /// **Even if narrowing removes an earlier entry, the id points at the listed row** (an accident
    /// of the same type as #1440).
    ///
    /// The launcher used to assign ids by "the position in `config.user_commands()`", which
    /// happened to coincide with the display order while there was no narrowing. Once narrowing
    /// came in with #1358 they no longer coincided, and **an external process different from the
    /// name the user saw and clicked is launched**. The id is passed to the launching side, and it
    /// is checked even that what it points at is the same as the listed entry (looking only at the
    /// number would stay green if the listing side and the resolving side were written with the
    /// same mistake).
    #[test]
    fn filtering_does_not_shift_the_launcher_command_ids() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                filtered("画像だけ", "*.png"),
                entry("いつでも", "notepad.exe", "$F"),
            ],
        );

        let LauncherAction::Show(entries) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt")))
        else {
            panic!("an entry passes the narrowing, so it should be shown");
        };
        let items = entries.items();
        assert_eq!(
            items,
            vec![(menu::USER_CMD_FIRST, "いつでも".to_string())],
            "the first was removed by narrowing, so the remaining one takes the first slot"
        );

        // The id → entry resolution uses the very `entry_for_command_id` that is actually passed
        // after a selection.
        let selected = entries
            .entry_for_command_id(items[0].0)
            .expect("the entry the id points at should be found");
        assert_eq!(selected.display_name(), Some("いつでも"));
    }

    /// **A matching entry beyond the band limit is still reachable** (PR #1923 review, P3).
    ///
    /// Formerly the check against the limit took effect before the narrowing, and with settings
    /// where none of the entries up to the limit (64) match, `items` stayed empty with
    /// `dropped > 0`, and `Shift+X` became a **popup with only a separator and "N not shown", with
    /// no runnable item at all**. The right-click menu silently dropped the same entries.
    #[test]
    fn a_matching_entry_past_the_band_is_still_reachable() {
        let mut state = local_state();
        let mut registrations: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| filtered(&format!("画像{i}"), "*.png"))
            .collect();
        registrations.push(entry("末尾のテキスト", "notepad.exe", "$F"));
        set_user_commands(&mut state, registrations);

        let LauncherAction::Show(entries) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt")))
        else {
            panic!("one entry matches, so it should be shown");
        };
        let items = entries.items();
        assert_eq!(
            items,
            vec![(menu::USER_CMD_FIRST, "末尾のテキスト".to_string())],
            "even beyond the limit, passing the narrowing puts it in the first slot"
        );
        assert_eq!(
            entries.dropped(),
            0,
            "there is no matching entry that did not fit"
        );
        assert_eq!(
            entries
                .entry_for_command_id(items[0].0)
                .and_then(|e| e.display_name().map(str::to_string)),
            Some("末尾のテキスト".to_string())
        );
    }

    /// `dropped` is raised only when the matching entries exceed the limit (only **matching
    /// entries** are counted).
    #[test]
    fn only_matching_entries_are_counted_as_dropped() {
        let mut state = local_state();
        let mut registrations: Vec<UserCommandConfig> = (0..menu::USER_CMD_CAPACITY)
            .map(|i| filtered(&format!("画像{i}"), "*.png"))
            .collect();
        registrations.push(filtered("画像あふれ", "*.png"));
        // An entry that does not write `patterns` matches every target = it would go into both
        // counts, so here it is an "entry that matches only text".
        registrations.push(filtered("テキスト", "*.txt"));
        set_user_commands(&mut state, registrations);

        let LauncherAction::Show(entries) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("photo.png")))
        else {
            panic!("there are matching entries, so it should be shown");
        };
        assert_eq!(entries.items().len(), menu::USER_CMD_CAPACITY);
        assert_eq!(
            entries.dropped(),
            1,
            "1 of the 65 matching entries does not fit"
        );

        // The 64 that do not match are not counted as "did not fit".
        let LauncherAction::Show(text) =
            UserCommandController::launcher_action(&cfg(&state), &named(Some("a.txt")))
        else {
            panic!("there is an entry for text, so it should be shown");
        };
        assert_eq!(text.dropped(), 0);
    }

    /// The right-click menu also goes through the same narrowing (an entry that writes `patterns`
    /// is shown only on a match).
    #[test]
    fn the_context_menu_applies_the_same_filter() {
        let config = with(vec![
            UserCommandConfig {
                patterns: Some("*.png".to_string()),
                ..scoped("画像", &["item"])
            },
            scoped("いつでも", &["item"]),
        ]);

        let names = |target: Option<&str>| {
            UserCommandController::context_menu_entries(
                &config,
                ContextMenuScope::Item,
                &named(target),
            )
            .items()
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>()
        };
        assert_eq!(names(Some("photo.png")), vec!["画像", "いつでも"]);
        assert_eq!(names(Some("a.txt")), vec!["いつでも"]);
        assert_eq!(
            names(None),
            vec!["いつでも"],
            "an entry with narrowing is not shown in the margin where the target is not determined"
        );
    }

    /// A pattern that cannot be read (only whitespace) is treated as **no narrowing**.
    ///
    /// If it were dropped here, the entry would vanish from everywhere the moment of a typo,
    /// leaving no clue for fixing it.
    #[test]
    fn an_unusable_pattern_does_not_hide_the_entry() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![filtered("空白のみ", "   ")]);

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &named(Some("a.txt"))
            )),
            Some((vec![(menu::USER_CMD_FIRST, "空白のみ".to_string())], 0))
        );
    }

    // ===== Narrowing by the item's metadata conditions (#1736, `when`) =====

    fn sized_item(name: &str, size: u64) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            crate::domain::FileType::File,
            size,
            None,
            0,
        )
    }

    /// An entry that has `when` is shown only when **all of the selected items** match (if even one
    /// mismatches, it is not shown).
    #[test]
    fn when_filters_on_every_selected_item() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![conditioned("画像だけ", "type:image")]);

        check_items(&mut state, &["a.png", "b.txt"]);
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(None, &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_none(),
            "with a mix, even one mismatch means it should not be shown"
        );

        check_items(&mut state, &["a.png", "c.png"]);
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(None, &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_some(),
            "it should be shown when all items match"
        );
    }

    /// `patterns` (the display name) and `when` (the metadata) are separate fields combined with
    /// **AND**.
    #[test]
    fn when_and_patterns_both_apply() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![UserCommandConfig {
                patterns: Some("*.png".to_string()),
                when: Some("size:>1KB".to_string()),
                ..entry("組み合わせ", "tool.exe", "")
            }],
        );

        // The name matches but the size does not.
        check_items(&mut state, &["a.png"]);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new({
            let mock = crate::tests::mocks::MockListView::new();
            mock.model_items
                .lock()
                .unwrap()
                .push(sized_item("a.png", 10));
            *mock.item_count.lock().unwrap() = 1;
            *mock.checked_indices.lock().unwrap() = vec![0];
            mock
        }));
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(Some("a.png".to_string()), &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_none(),
            "it is not shown if the size mismatches even when the name matches"
        );

        // The name does not match but the size does.
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new({
            let mock = crate::tests::mocks::MockListView::new();
            mock.model_items
                .lock()
                .unwrap()
                .push(sized_item("a.txt", 5000));
            *mock.item_count.lock().unwrap() = 1;
            *mock.checked_indices.lock().unwrap() = vec![0];
            mock
        }));
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(Some("a.txt".to_string()), &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_none(),
            "it is not shown if the name mismatches even when the size matches"
        );

        // Both match.
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new({
            let mock = crate::tests::mocks::MockListView::new();
            mock.model_items
                .lock()
                .unwrap()
                .push(sized_item("a.png", 5000));
            *mock.item_count.lock().unwrap() = 1;
            *mock.checked_indices.lock().unwrap() = vec![0];
            mock
        }));
        let get_selected =
            || state.ui.pane_manager.panes[0].get_selected_file_items_with_metadata();
        let target = MenuTarget::selection(Some("a.png".to_string()), &get_selected);
        assert!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            ))
            .is_some(),
            "it is shown when both match"
        );
    }

    /// With no target, an entry that has `when` is not shown. An entry without `when` is
    /// unaffected.
    #[test]
    fn when_hides_entry_without_items() {
        let mut state = local_state();
        set_user_commands(
            &mut state,
            vec![
                conditioned("条件あり", "type:file"),
                entry("いつでも", "tool.exe", ""),
            ],
        );

        // There is no target at all (the margin).
        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &MenuTarget::none()
            )),
            Some((vec![(menu::USER_CMD_FIRST, "いつでも".to_string())], 0)),
            "only the entry with a condition is not shown"
        );

        // The selection set is empty.
        let empty = || Vec::new();
        let target = MenuTarget::selection(None, &empty);
        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &target
            )),
            Some((vec![(menu::USER_CMD_FIRST, "いつでも".to_string())], 0)),
            "even with an empty selection, only the entry with a condition is not shown"
        );
    }

    /// A `when` of only I/O tokens (`content:` and the like) has an empty parse result and is
    /// treated as no narrowing.
    #[test]
    fn when_with_only_dropped_tokens_is_no_filter() {
        let mut state = local_state();
        set_user_commands(&mut state, vec![conditioned("落ちるだけ", "content:x")]);

        assert_eq!(
            shown(UserCommandController::launcher_action(
                &cfg(&state),
                &MenuTarget::none()
            )),
            Some((vec![(menu::USER_CMD_FIRST, "落ちるだけ".to_string())], 0)),
            "even with no target, it is shown as no narrowing"
        );
    }

    /// The "place" that a tree node or tab points at is matched by the name and the kind (folder)
    /// only.
    #[test]
    fn place_target_evaluates_name_and_kind_only() {
        let scoped_when = |when: &str| UserCommandConfig {
            when: Some(when.to_string()),
            ..scoped("対象", &["tree"])
        };

        let shows = |when: &str, name: Option<&str>| {
            let config = with(vec![scoped_when(when)]);
            !UserCommandController::context_menu_entries(
                &config,
                ContextMenuScope::Tree,
                &MenuTarget::place(name.map(str::to_string)),
            )
            .is_empty()
        };

        assert!(
            shows("type:folder", Some("docs")),
            "a condition on the kind only is shown"
        );
        assert!(
            !shows("size:>1KB", Some("docs")),
            "a condition that includes size is not shown"
        );
        assert!(
            !shows("type:image", Some("docs")),
            "a place is always synthesized as a folder, so it does not match type:image"
        );
        assert!(
            !shows("*.x", None),
            "a name condition on a target whose name cannot be taken is not shown"
        );
        assert!(
            shows("type:folder", None),
            "without a name condition it is shown even if the name cannot be taken"
        );
    }

    /// A metadata key that holds width `w` as scanned (for the tests of #2578).
    fn scanned_width(w: u32) -> MetadataKey {
        MetadataKey::Scanned(Some(
            crate::domain::item_metadata::MetadataSortValues::from(std::sync::Arc::new(
                crate::domain::item_metadata::ItemMetadata {
                    width: Some(w),
                    ..Default::default()
                },
            )),
        ))
    }

    fn png(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::File,
            1,
            None,
            0,
        )
    }

    /// A metadata condition of `when` is evaluated with the **scanned values** of the selected
    /// items (#2578). It is shown if all items satisfy it, and not shown if even one does not.
    ///
    /// Fails when: `matches_condition` drops the metadata condition as `ItemCondition::parse` does
    /// (the condition becomes empty and it is always shown) / evaluates with `matches` without
    /// passing the values (it is never shown).
    #[test]
    fn when_metadata_evaluates_scanned_selection() {
        let config = with(vec![conditioned("大きい画像", "width:>1000")]);
        let both_wide = || {
            vec![
                (png("a.png"), scanned_width(2000)),
                (png("b.png"), scanned_width(1500)),
            ]
        };
        let target = MenuTarget::selection(None, &both_wide);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_some(),
            "all items satisfy the condition, so it should be shown"
        );

        let one_narrow = || {
            vec![
                (png("a.png"), scanned_width(2000)),
                (png("b.png"), scanned_width(10)),
            ]
        };
        let target = MenuTarget::selection(None, &one_narrow);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_none(),
            "it should not be shown if even one does not satisfy it"
        );
    }

    /// For an unscanned item or one with no value, the metadata condition cannot be confirmed, so
    /// that entry is not shown (#2578. No scan is started each time the menu is opened).
    ///
    /// Fails when: an unscanned item is treated as a match (listing without having confirmed).
    #[test]
    fn when_metadata_hides_when_unscanned() {
        let config = with(vec![conditioned("大きい画像", "width:>1000")]);
        let unscanned = || vec![(png("a.png"), MetadataKey::Unscanned)];
        let target = MenuTarget::selection(None, &unscanned);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_none(),
            "it should not be shown when unscanned"
        );
        let no_value = || vec![(png("a.png"), MetadataKey::Scanned(None))];
        let target = MenuTarget::selection(None, &no_value);
        assert!(
            shown(UserCommandController::launcher_action(&config, &target)).is_none(),
            "it should not be shown with no value either"
        );
    }

    /// If no candidate has `when`, the closure that fetches the selection set is never called.
    /// Even if multiple candidates have it, the fetch is only once (shared through a `OnceCell`).
    #[test]
    fn selection_is_not_collected_without_when() {
        let calls = std::cell::Cell::new(0usize);
        let get_selected = || {
            calls.set(calls.get() + 1);
            Vec::new()
        };

        let config = with(vec![
            scoped("いつでも1", &["item"]),
            scoped("いつでも2", &["item"]),
        ]);
        let target = MenuTarget::selection(None, &get_selected);
        let _ =
            UserCommandController::context_menu_entries(&config, ContextMenuScope::Item, &target);
        assert_eq!(
            calls.get(),
            0,
            "it should not be called if no candidate has when"
        );

        let config = with(vec![
            UserCommandConfig {
                when: Some("type:file".to_string()),
                ..scoped("条件1", &["item"])
            },
            UserCommandConfig {
                when: Some("type:file".to_string()),
                ..scoped("条件2", &["item"])
            },
        ]);
        let target = MenuTarget::selection(None, &get_selected);
        let _ =
            UserCommandController::context_menu_entries(&config, ContextMenuScope::Item, &target);
        assert_eq!(
            calls.get(),
            1,
            "the fetch should be only once even with multiple candidates"
        );
    }
}
