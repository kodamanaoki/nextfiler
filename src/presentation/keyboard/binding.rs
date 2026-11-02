//! The binding table of chord (modifier keys + virtual key) -> Command ID (`IDM_*`) (#878).
//!
//! "Which key does what" used to be spread over 3 layers (the intercept check
//! `key_mapping::should_handle_*` / the order-dependent pipeline `handler::dispatch` / `match`
//! statements per purpose); it is gathered here in this one table.
//! [`dispatch`](super::handler::KeyboardHandler) builds a chord from the key input, looks up the
//! Command ID with [`command_for`], and merges it into the `WM_COMMAND` route
//! ([`command_handler`]). The intercept check is also derived from this table as
//! [`intercept_in_view`].
//!
//! This puts things in a state where "adding or changing a key takes an edit in one place, the
//! binding table", and #41 (key customization) was implemented as turning this table into a config
//! file.
//!
//! ## Customization through the config file (#41)
//!
//! [`BINDINGS`] is the default assignment (the immutable single source). [`reload_from_config`]
//! layers `[keybindings]` of `config.toml` (`"chord" = "command name"`) over the default and stores
//! the effective binding table in [`RUNTIME`] (at startup and on every OK of the settings dialog,
//! #1409). [`command_for`] / [`intercept_in_view`] look up the effective table ([`table`], or
//! [`BINDINGS`] when uninitialized). Merging and validation are in [`merge`], and parsing of chord
//! strings is in [`parse`]. The mapping of command name -> `(scope, IDM)` is held by
//! [`command_registry`] (#1530; it used to be held by a separate table in this module,
//! `COMMAND_CATALOG`, and the 49 commands not listed there could not be assigned a key).
//!
//! [`command_handler`]: crate::presentation::command_handler
//!
//! ## Keys not put in the table (the special tier)
//!
//! The following do not fit a fixed chord -> command mapping because of mode transitions, text
//! consumption and the focus-context cascade, so they remain on the special tier of
//! [`dispatch`](super::handler::KeyboardHandler): `/`, `:` and `S` (Omnibar launch), the
//! incremental search (text input of letters), and `Enter`, `Esc`, `Tab` and `Backspace`. Also,
//! `Tab`, `1` to `3` and `Ctrl`+tab operations are intercepted by [`GlobalKeyHandler`] (the
//! `Ctrl`+tab operation bindings in this table define the execution destination after reaching
//! `dispatch`). The hard-coded handling of `Shift+Q` (cloud management) was removed in #2585.
//!
//! The trigger modifiers of the incremental search are by default `Shift` (forward) / `Ctrl+Shift`
//! (backward), but they can be changed to `Ctrl` / `Alt` etc. with `[incremental_search]` in
//! `config.toml` (#1380) ([`IncrementalSearchKeys`]). The reserved range
//! ([`parse::is_reserved_with`]) follows this effective value. The default of the forward
//! direction was moved from `Ctrl` to `Shift` in #2585 (the new assignment table of #2584), and the
//! default bindings that were on the `Shift` tier were set aside to the `Ctrl` tier
//! ([`LEGACY_SHIFT_FALLBACKS`]). An unassigned `Ctrl`+letter does not fall back to the bare letter
//! and does nothing ([`relaxations`]).
//!
//! [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
//!
//! ## Note on the physical layout (design note for the #41 UI)
//!
//! [`KEY_COLON`](super::constants::KEY_COLON) / [`KEY_CARET`](super::constants::KEY_CARET) are
//! expressed as virtual key codes (`VK_OEM_*`) and carry key-cap labels (`:` / `^`) that assume the
//! JIS physical layout. The same `VK_OEM_1` corresponds to the physical `;` key on the ANSI layout,
//! so when presenting keys to the user in the key customization UI of #41, "the virtual key code"
//! and "the key-cap label that depends on the physical layout" must be handled separately (this
//! table holds the virtual key code). Not only the label but **the physical position also
//! shifts**: `VK_OEM_7` is the `^` of the top row on JIS and the `'` of the home row on US.
//!
//! ## Two-stroke sequences (#1351)
//!
//! Like `"X K" = "cmd"`, the first stroke (the prefix) and the second stroke can be written
//! separated by whitespace (up to 2 strokes). A binding whose [`Binding::then`] is `Some` is such a
//! one, and `chord` represents the first stroke.
//!
//! - The lookup of a single stroke ([`command_for`] / [`focus_independent_command_for`]) looks only
//!   at bindings whose `then` is `None`. A two-stroke binding never acts as a single stroke.
//! - Whether something is a prefix is [`is_prefix`] (exact match only, no modifier fallback), and
//!   the second stroke is resolved by [`sequence_command`] (the same modifier fallback as
//!   [`command_for`]; `Alt` is not dropped).
//! - The intercept lanes decide by the chord of the first stroke, so a prefix is also intercepted
//!   in the lane of its modifier. The exact-match lane for pass-through set keys
//!   ([`intercept_exact_in_view`]) picks up exact matches of prefixes in addition to exact matches
//!   of single strokes.
//! - It does not coexist with a single-stroke binding of the same first stroke (the prefix wins;
//!   [`merge`] sweeps it).
//!
//! The pending state after the first stroke is pressed (waiting for the second stroke, canceling,
//! timeout) is the responsibility of the dispatch side (M3).
//!
//! ## Per-layout defaults (#1529)
//!
//! [`BINDINGS`] is the default that assumes JIS. Only the keys that differ by layout are remapped
//! with the difference table of [`layout_moves`] (the default table is not held twice in full, once
//! per layout). The layout is detected on first launch and saved to `keyboard_layout` in
//! `config.toml`, and [`merge::build_effective`] applies the difference **before** layering
//! `[keybindings]` (the user's explicit specification wins in the end). Effectively only `^`
//! (pinning) differs; `:` arrives as either `;` or `:` even on US because the special tier does not
//! look at `Shift`, and `/` and `\` have the same key-cap label on US too.

pub mod keymap_draft;
pub mod merge;
pub mod parse;

use super::constants::*;
use crate::domain::config::{AppConfig, KeyboardLayout};
use crate::presentation::command_registry;
use crate::presentation::components::menu;
use crate::presentation::components::toolbar::commands::{self, CommandBarLayout};
use std::sync::{Arc, RwLock};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DELETE, VK_DOWN, VK_END, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_HOME, VK_INSERT,
    VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SPACE,
};

/// The focus context and the list headings. Their definitions live alongside the command
/// definitions (#1530), so they are re-exported here to keep calls on the binding table side short.
pub use crate::presentation::command_registry::{Category, Scope};

/// A pair of modifier keys + a virtual key. `ctrl` / `shift` / `alt` are whether each is pressed.
///
/// A key combined with `alt` arrives as `WM_SYSKEYDOWN`, not `WM_KEYDOWN`, so the receiver has a
/// separate route on the [`KeyEventFilter`](crate::presentation::key_event_filter) side (#1037).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    /// The virtual key code (`VK_*` / `KEY_*` of [`constants`](super::constants)).
    pub key: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Chord {
    /// No modifier.
    const fn plain(key: u16) -> Self {
        Self {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        }
    }
    /// `Shift` only.
    const fn shift(key: u16) -> Self {
        Self {
            key,
            ctrl: false,
            shift: true,
            alt: false,
        }
    }
    /// `Ctrl` only.
    const fn ctrl(key: u16) -> Self {
        Self {
            key,
            ctrl: true,
            shift: false,
            alt: false,
        }
    }
    /// `Alt` only.
    const fn alt(key: u16) -> Self {
        Self {
            key,
            ctrl: false,
            shift: false,
            alt: true,
        }
    }
    /// `Ctrl+Shift`.
    const fn ctrl_shift(key: u16) -> Self {
        Self {
            key,
            ctrl: true,
            shift: true,
            alt: false,
        }
    }

    /// Whether this chord's modifiers **exactly match** `m` (all three of ctrl/alt/shift match).
    fn modifiers_match(&self, m: Modifiers) -> bool {
        self.ctrl == m.ctrl && self.shift == m.shift && self.alt == m.alt
    }
}

/// Whether `Ctrl`/`Shift`/`Alt` are pressed (a pair of modifiers only, without a key; #1380).
///
/// The value held by the incremental search trigger modifiers ([`IncrementalSearchKeys`]). The
/// difference from [`Chord`] is that it has no key — the incremental search starts with a modifier
/// + **any letter** of A-Z, so it is expressed in a form that is not tied to a specific key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// One binding: chord x focus context -> Command ID (`menu::IDM_*`).
#[derive(Clone, Debug)]
pub struct Binding {
    pub chord: Chord,
    pub scope: Scope,
    pub command: usize,
    /// Whether the 4 per-vkey lanes (no modifier, `Shift`, `Ctrl`, `Alt`) among the 5 intercept
    /// lanes (`intercept_*_in_view`) look at `scope` (#1351). The remaining exact-match lane
    /// (`intercept_exact_in_view`) does not depend on this value and always looks up the exact
    /// match of the chord, scope-specific first and then `Any` (`lookup_exact`).
    ///
    /// The default table and the flat `[keybindings]` are `false` (the lanes are per vkey and do
    /// not look at the scope — the current behavior that swallows the `List`-only `Space` / `Home`
    /// in the tree). Only the bindings of `[keybindings.list]` / `[keybindings.tree]` are `true`,
    /// and in the view of the opposite side they are not intercepted and pass through to the
    /// control's default. A `true` binding never has `scope` `Any`.
    pub strict_scope: bool,
    /// The second stroke of a two-stroke sequence (#1351). If `Some`, `chord` is the **prefix**
    /// (the first stroke), and the single-stroke lookup ([`command_for`] etc.) does not look at
    /// this binding. Only [`sequence_command`] / [`is_prefix`] look it up. The default table is
    /// all `None`.
    pub then: Option<Chord>,
}

const fn b(chord: Chord, scope: Scope, command: usize) -> Binding {
    Binding {
        chord,
        scope,
        command,
        strict_scope: false,
        then: None,
    }
}

impl Binding {
    /// Whether this binding is effective in an intercept lane for a view of `scope`. Always true
    /// unless `strict_scope` (as before, the scope is not looked at).
    fn lane_applies(&self, scope: Scope) -> bool {
        !self.strict_scope || self.scope == scope
    }
}

/// The single source of the **default** of all key bindings (the user can override it, #41).
///
/// Scope rules (a faithful reproduction of #878):
/// - **Any**: a command whose execution destination chooses its target depending on the focus, or a
///   focus-independent command.
/// - **List**: only when the list has the focus. In the tree it is intercepted but unbound, so it
///   is a no-op (equivalent to the current "swallowing"). Corresponds to the current behavior in
///   which `Space` / `Home` are blocked in the tree.
/// - **Tree**: only when the tree has the focus, with a behavior separate from the list (`I` / `A`
///   / `T`).
pub const BINDINGS: &[Binding] = &[
    // ===== Focus-independent (Any) =====
    // File operations (the execution destination chooses the target by last_focused_pane, or always
    // targets the active pane).
    b(Chord::plain(KEY_K), Scope::Any, menu::IDM_DIR_NEW),
    b(Chord::plain(KEY_N), Scope::Any, menu::IDM_FILE_NEW),
    b(Chord::plain(KEY_X), Scope::Any, menu::IDM_FILE_EXECUTE),
    b(Chord::plain(KEY_B), Scope::Any, menu::IDM_FILE_DUPLICATE),
    b(Chord::plain(KEY_D), Scope::Any, menu::IDM_EDIT_DELETE),
    b(Chord::plain(VK_DELETE.0), Scope::Any, menu::IDM_EDIT_DELETE),
    // Permanent deletion (#862). `Shift+Delete` follows Explorer, and since it is settled first by
    // the exact shift match it does not fall to the ordinary deletion through the shift fallback.
    // The letter side was `Shift+D` following AFxW, but #2585 handed `Shift`+letter over to the
    // incremental search, so it moved to `Ctrl+D` (keeping the `D` of deletion).
    b(
        Chord::shift(VK_DELETE.0),
        Scope::Any,
        menu::IDM_EDIT_DELETE_PERMANENT,
    ),
    b(
        Chord::ctrl(KEY_D),
        Scope::Any,
        menu::IDM_EDIT_DELETE_PERMANENT,
    ),
    b(Chord::plain(KEY_C), Scope::Any, menu::IDM_EDIT_COPY),
    b(Chord::plain(KEY_M), Scope::Any, menu::IDM_EDIT_MOVE),
    b(Chord::plain(KEY_R), Scope::Any, menu::IDM_EDIT_RENAME),
    // `F2` is the standard Windows rename key. As in Explorer, it is bound to **edit in place**
    // (#899). `R` and the menu's dialog route coexist, and when inline editing cannot start (tree,
    // multiple selection, `..`) it falls back to the same behavior as `IDM_EDIT_RENAME`.
    b(
        Chord::plain(VK_F2.0),
        Scope::Any,
        menu::IDM_EDIT_RENAME_INLINE,
    ),
    b(
        Chord::plain(KEY_Q),
        Scope::Any,
        menu::IDM_TOGGLE_REGISTERED_FOLDER,
    ),
    b(Chord::plain(KEY_CARET), Scope::Any, menu::IDM_PIN_FOLDER),
    // Undo / Redo. They used to be the plain `Z` / `Y`, but to avoid Undo running on a mistyped
    // key they were removed (#2586) and unified into `Ctrl+Z` / `Ctrl+Y` (#2587).
    b(Chord::ctrl(KEY_Z), Scope::Any, menu::IDM_EDIT_UNDO),
    b(Chord::ctrl(KEY_Y), Scope::Any, menu::IDM_EDIT_REDO),
    // Exchange with the OS clipboard (#872 / #873; the keys are from #2587). A behavior separate
    // from the inter-pane transfer `C` / `M`, given the same letters as Explorer. Copy / Cut are
    // `FollowsFocus` (in the tree the selected node is the target), and the destination of Paste is
    // the current folder of the active pane, as with the menu.
    b(Chord::ctrl(KEY_C), Scope::Any, menu::IDM_CLIPBOARD_COPY),
    b(Chord::ctrl(KEY_X), Scope::Any, menu::IDM_CLIPBOARD_CUT),
    b(Chord::ctrl(KEY_V), Scope::Any, menu::IDM_CLIPBOARD_PASTE),
    // Open in the registered viewer (#855). `V` = View in the FD / AFxW style. A slot for a
    // view-only application independent of `X` (run by association) and `E` (edit); the target is
    // the single focused file.
    //
    // This `V` originally belonged to the text copy of the path (#863). #855 was filed before #863,
    // and `V` = View is the very habit of FD / AFxW-family file managers, so it was returned to its
    // original assignment. The path copy (`copy_path` / `copy_name`) loses its default key, but can
    // be run from the command palette and the context menu, and can be reassigned to any chord with
    // `[keybindings]` (it is kept in the catalog).
    b(Chord::plain(KEY_V), Scope::Any, menu::IDM_FILE_VIEW),
    // Launcher for user-defined external commands (#867). Until #2585 it sat on `Shift+X` as the
    // counterpart of `X` (run by association). `Shift`+letter was handed over to the incremental
    // search, so it moved to `Ctrl+U` (User commands) — `Ctrl+X` goes to Cut (#2587).
    b(
        Chord::ctrl(KEY_U),
        Scope::Any,
        menu::IDM_TOOLS_USER_COMMANDS,
    ),
    // Path synchronization of the 2 panes (#869). The reverse direction moved from `Shift+O` to
    // `Ctrl+O` in #2585 (it can be remembered as a pair with `O`).
    b(
        Chord::plain(KEY_O),
        Scope::Any,
        menu::IDM_PANE_SYNC_TO_OTHER,
    ),
    b(
        Chord::ctrl(KEY_O),
        Scope::Any,
        menu::IDM_PANE_SYNC_FROM_OTHER,
    ),
    // View modes. The digit tier has `1` / `2` / `3`, which share one meaning.
    //
    // Focusing the address bar (`focus-address-bar`) gave up its default key `4` in #1526. Although
    // it sat in the same digit tier, its meaning differs from the view mode switch, and the
    // inventory of #1379 judged that its purpose overlaps with `L` (the go-to dialog). The ways to
    // reach it from the keyboard are cycling with `Tab` / `Shift+Tab` (#1532; stopping by enters
    // edit mode) and the command palette (`in_palette` was set in #1526), and it can be reassigned
    // from `[keybindings]` as `focus-address-bar` (#1530).
    b(Chord::plain(KEY_1), Scope::Any, menu::IDM_VIEW_SINGLE_PANE),
    b(Chord::plain(KEY_2), Scope::Any, menu::IDM_VIEW_DUAL_PANE),
    b(Chord::plain(KEY_3), Scope::Any, menu::IDM_VIEW_TREE),
    // Refresh (#1044). `F5`, standard in Explorer and general file managers. The execution
    // destination is `IDM_VIEW_REFRESH` (re-enumeration of the active pane), the same as the menu
    // View > Refresh, and even when the tree has the focus the target is the active pane, so `Any`.
    b(Chord::plain(VK_F5.0), Scope::Any, menu::IDM_VIEW_REFRESH),
    // Toggling the preview pane (#795 / #1531). Follows `F3` (View) of Total Commander / AFxW /
    // FD. `Space` is already the selection toggle (`IDM_SELECT_TOGGLE`) and the core of the
    // AFxW / FD-family feel, so it is not taken. The preview target is the selection of the active
    // pane, so `Any` so that it also works when the tree has the focus.
    //
    // Before #1531, `F3` was the Quick Look popup and `F11` was the right pane, splitting two keys
    // across things with the same generation route but different containers. The popup was
    // abolished and consolidated into this one key, and `F11` was also removed from the reserved
    // set and left unassigned (writing `"F11" = "preview"` in `[keybindings]` restores the old
    // habit).
    b(Chord::plain(VK_F3.0), Scope::Any, menu::IDM_VIEW_PREVIEW),
    // The keyboard shortcut list (#906). `F1`, the help key common to Windows. The list is built
    // from this table itself, so the display follows automatically even if assignments, this one
    // included, change. `Any` so that it opens regardless of the focus (the same dialog in the tree
    // too).
    b(Chord::plain(VK_F1.0), Scope::Any, menu::IDM_HELP_SHORTCUTS),
    // Open the terminal here (#877 / #1494). `Shift+F4`, following Dolphin's Tools > Open
    // Terminal. The target is the current folder of the active pane, so the same behavior is fine
    // even when the tree has the focus, hence `Any`.
    //
    // The first application of the rule decided in the inventory of #1379, "do not hand out plain
    // alphanumerics; take from the `Shift` tier and the function tier", **leaving the plain `F4`
    // free**. That holds because of the intercept `Shift` lane ([`intercept_shift_in_view`]);
    // without the lane even the plain `F4` would be swallowed, and the point of returning to
    // pass-through in #1576 would be lost.
    b(
        Chord::shift(VK_F4.0),
        Scope::Any,
        menu::IDM_TOOLS_OPEN_TERMINAL,
    ),
    // One-key focus switch to the opposite pane (#1404). `F6` is the key common to Windows for
    // "moving between panes". The same behavior (it only moves to the opposite pane) is fine even
    // when the tree has the focus, hence `Any`.
    b(
        Chord::plain(VK_F6.0),
        Scope::Any,
        menu::IDM_PANE_FOCUS_OTHER,
    ),
    // Navigation.
    b(Chord::plain(KEY_L), Scope::Any, menu::IDM_NAV_GOTO),
    // Focusing the address bar (#2587). What #1526 left as "an alternative key will be considered
    // separately" when it removed `4`: `Ctrl+L`, the same as browsers / Explorer.
    b(Chord::ctrl(KEY_L), Scope::Any, menu::IDM_OMNIBAR_EDIT),
    // Search mode (#2587). `S` stays, and `Ctrl+F`, the same as Explorer / browsers, becomes the
    // second entry point.
    b(Chord::ctrl(KEY_F), Scope::Any, menu::IDM_OMNIBAR_SEARCH),
    // The bookmark list. Moved from `Shift+L` to `Ctrl+B` (Bookmarks) in #2585. `Ctrl+L` goes to
    // the address bar (#2587), and `Alt+D` cannot be used because it is the mnemonic of the
    // "Directory" menu.
    b(
        Chord::ctrl(KEY_B),
        Scope::Any,
        menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
    ),
    b(Chord::plain(KEY_BACKSLASH), Scope::Any, menu::IDM_NAV_ROOT),
    // History back / forward (#1037). `Alt+←` / `Alt+→`, standard in Explorer / browsers. The
    // execution destination is `IDM_NAV_BACK` / `IDM_NAV_FORWARD`, the same as the mouse side
    // buttons (#900), and the target is the active pane. Because they use Alt they arrive through
    // `WM_SYSKEYDOWN` ([`intercept_alt_in_view`]).
    b(Chord::alt(VK_LEFT.0), Scope::Any, menu::IDM_NAV_BACK),
    b(Chord::alt(VK_RIGHT.0), Scope::Any, menu::IDM_NAV_FORWARD),
    // The history list popup (#1389). The same exact-match lane.
    b(
        Chord::alt(VK_DOWN.0),
        Scope::Any,
        menu::IDM_NAV_HISTORY_LIST,
    ),
    // Cycling to the previous / next valid drive (#1491). `Ctrl+←` / `Ctrl+→`, the same as AFxW.
    //
    // The arrows are in the pass-through set ([`is_pass_through_key`]), so these 2 rows take effect
    // by going through the **exact-match lane** [`intercept_exact_in_view`] (#1575), not the `Ctrl`
    // lane. Therefore the plain `←`/`→`, `Shift+←` (range selection) and `Ctrl+Shift+←` are none of
    // them caught, and stay at the control's default
    // (`pass_through_lane_only_steals_the_exact_drive_cycle_chords`).
    //
    // The `Ctrl` tier was chosen because it follows both of the 2 principles of #1379: it is not a
    // modifier + letter, so it does not touch the permanent reservation (principle 2), and it does
    // not consume the scarce plain-press / `Shift` tier (the band that principle 1 says cannot be
    // handed out).
    //
    // [`is_pass_through_key`]: crate::presentation::keyboard::key_mapping::is_pass_through_key
    b(Chord::ctrl(VK_LEFT.0), Scope::Any, menu::IDM_NAV_PREV_DRIVE),
    b(
        Chord::ctrl(VK_RIGHT.0),
        Scope::Any,
        menu::IDM_NAV_NEXT_DRIVE,
    ),
    // Tab operations (with Ctrl; GlobalKeyHandler intercepts them and forwards them to dispatch).
    b(Chord::ctrl(VK_INSERT.0), Scope::Any, menu::IDM_TAB_NEW),
    b(Chord::ctrl(VK_F4.0), Scope::Any, menu::IDM_TAB_CLOSE),
    b(Chord::ctrl(VK_PRIOR.0), Scope::Any, menu::IDM_TAB_PREV),
    b(Chord::ctrl(VK_NEXT.0), Scope::Any, menu::IDM_TAB_NEXT),
    // The conventional letters are free, so they are added as a second entry point (#2587).
    // `Ctrl+Insert` / `Ctrl+F4` stay. The interception of `GlobalKeyHandler` covers only the 4 keys
    // above; these arrive through the `Ctrl` lane of the list / tree.
    b(Chord::ctrl(KEY_T), Scope::Any, menu::IDM_TAB_NEW),
    b(Chord::ctrl(KEY_W), Scope::Any, menu::IDM_TAB_CLOSE),
    // The tab list popup (#1392). Positioned as the pair of the history list (`Alt+↓`, #1389); this
    // one is `Ctrl+↓`.
    //
    // `↓` is also in the pass-through set ([`is_pass_through_key`]), so this row takes effect by
    // going through the same **exact-match lane** as the drive cycling above
    // ([`intercept_exact_in_view`], #1575), not the `Ctrl` lane. Therefore the plain `↓`, `Shift+↓`
    // (range selection) and `Ctrl+Shift+↓` are none of them caught, and stay at the control's
    // default. All that is lost is the default of `Ctrl+↓` itself — the same cursor movement as the
    // plain press in both the list and the tree (`input::handle_keydown` / `handle_tree_keydown`
    // do not look at `Ctrl`. The native TreeView's "scroll one line without moving the caret" was
    // lost in #480, #2348).
    //
    // The reason for choosing the `Ctrl` tier is the same as the drive cycling above: it is not a
    // modifier + letter, so it does not touch the permanent reservation (#1379 principle 2), and it
    // does not consume the scarce plain-press / `Shift` tier (the band that principle 1 says cannot
    // be handed out). The domain of the free key list (4 letters, 6 digits) is only the
    // no-modifier / `Shift` tier to begin with, so this assignment does not take from it. TC's
    // `Ctrl+Shift+A` cannot be adopted because `Ctrl+Shift`+letter touches the permanent
    // reservation of modifier + letter (principle 2).
    //
    // [`is_pass_through_key`]: crate::presentation::keyboard::key_mapping::is_pass_through_key
    b(Chord::ctrl(VK_DOWN.0), Scope::Any, menu::IDM_TAB_LIST),
    // Cursor jump to the first / last item (#1390). `Home`/`End`/`Shift+Home` are already assigned
    // in #1379 to toggling and inverting all marks, so the jumps are placed on `Ctrl`.
    // `Ctrl+Home`/`Ctrl+End` are not a modifier + letter, so they do not touch the reservation of
    // the incremental search (#1379 principle 2).
    //
    // `Scope::Any` rather than `Scope::List` because the intercept lane
    // (`intercept_ctrl_in_view`) grabs per key without looking at the scope — if it were assigned
    // only to `List`, the tree's `Ctrl+End` (currently passed through and moving to the last node)
    // would also be intercepted yet have no binding, and nothing would happen. The handler side
    // dispatches according to the focus (tree / list).
    //
    // `Ctrl+Shift+Home`/`Ctrl+Shift+End` are assigned together. If only `Ctrl+Home`/`Ctrl+End`
    // were handed out, `Ctrl+Shift+Home` (currently mark inversion through the modifier fallback)
    // and `Ctrl+Shift+End` (currently range selection to the end) would turn into "a jump without
    // range selection". They are made explicit as the range-selection versions.
    b(Chord::ctrl(VK_HOME.0), Scope::Any, menu::IDM_CURSOR_FIRST),
    b(Chord::ctrl(VK_END.0), Scope::Any, menu::IDM_CURSOR_LAST),
    b(
        Chord::ctrl_shift(VK_HOME.0),
        Scope::Any,
        menu::IDM_EXTEND_TO_FIRST,
    ),
    b(
        Chord::ctrl_shift(VK_END.0),
        Scope::Any,
        menu::IDM_EXTEND_TO_LAST,
    ),
    // ===== List-focus only (List) =====
    b(
        Chord::plain(VK_SPACE.0),
        Scope::List,
        menu::IDM_SELECT_TOGGLE,
    ),
    b(
        Chord::plain(VK_HOME.0),
        Scope::List,
        menu::IDM_SELECT_ALL_TOGGLE,
    ),
    // Bulk marking by pattern (#860). `G` for input, `Shift+Home` for inversion. `Shift+Home`
    // requires an explicit binding; without it the shift fallback drops to `Home` (toggle all
    // marks).
    //
    // The toggle of the previous pattern (`mark-pattern-toggle`) and the folder compare mark
    // (`compare-mark`, #861) gave up their default keys (`End` / `W`) in #1525. Both have narrow
    // triggering conditions — "meaningful only right after confirming with `G`" and "effective only
    // in 2-pane view" — and the inventory of #1379 judged that they do not justify occupying a
    // plain alphanumeric. The permanent entry points are the Edit menu and the command palette, and
    // they can be reassigned from `[keybindings]` as `mark-pattern-toggle` / `compare-mark`
    // (#1530).
    b(Chord::plain(KEY_G), Scope::List, menu::IDM_MARK_PATTERN),
    b(Chord::shift(VK_HOME.0), Scope::List, menu::IDM_MARK_INVERT),
    // Select all (#2587). `Home` (toggle all marks) stays, and the one that does not toggle is
    // placed on `Ctrl+A`. It is `List`-only because the execution destination always selects all in
    // the active pane's list — pressing it in the tree would change only the selection of a list
    // that is not visible. In the tree it is intercepted by the `Ctrl` lane and does nothing.
    b(Chord::ctrl(KEY_A), Scope::List, menu::IDM_EDIT_SELECT_ALL),
    b(Chord::plain(KEY_E), Scope::List, menu::IDM_FILE_EDIT),
    b(Chord::plain(KEY_I), Scope::List, menu::IDM_FILE_INFO),
    b(Chord::plain(KEY_A), Scope::List, menu::IDM_FILE_PROPERTIES),
    b(Chord::plain(KEY_T), Scope::List, menu::IDM_FILE_TIMESTAMP),
    b(Chord::plain(KEY_P), Scope::List, menu::IDM_FILE_COMPRESS),
    b(Chord::plain(KEY_U), Scope::List, menu::IDM_FILE_EXTRACT),
    // Transfer to a bookmark. Moved from `Shift+C` / `Shift+M` in #2585. `Ctrl+C` goes to the
    // clipboard (#2587), so copy is `K` (Kopy), which sounds the same as `C`. Move keeps `M`.
    //
    // It stays `List`-only and rides the `Ctrl` lane ([`intercept_ctrl_in_view`]), so pressing it
    // in the tree is intercepted and does nothing because it is unbound. #2587 decided to leave it
    // like this — the command itself is `List`-only and has no entry point for sending a tree node
    // to a bookmark.
    b(
        Chord::ctrl(KEY_K),
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_COPY,
    ),
    b(
        Chord::ctrl(KEY_M),
        Scope::List,
        menu::IDM_TRANSFER_REGISTERED_MOVE,
    ),
    // ===== Tree-focus only (Tree, a behavior separate from the list) =====
    b(Chord::plain(KEY_I), Scope::Tree, menu::IDM_TREE_INFO),
    b(Chord::plain(KEY_A), Scope::Tree, menu::IDM_TREE_ATTRIBUTES),
    b(Chord::plain(KEY_T), Scope::Tree, menu::IDM_TREE_TIMESTAMP),
];

/// `(new chord, pre-move chord)` of the default bindings that were set aside from the `Shift` tier
/// in #2585.
///
/// For a user who set the incremental search trigger modifier explicitly to `forward = "Ctrl"`, the
/// new chord hits a reservation and does not arrive, so [`merge::build_effective`] puts it back to
/// the pre-move chord (it is not put back under a setting where the destination hits a
/// reservation). `Shift+Q` (cloud management) is not here because it was removed rather than set
/// aside.
pub(crate) const LEGACY_SHIFT_FALLBACKS: &[(Chord, Chord)] = &[
    (Chord::ctrl(KEY_K), Chord::shift(KEY_C)),
    (Chord::ctrl(KEY_M), Chord::shift(KEY_M)),
    (Chord::ctrl(KEY_D), Chord::shift(KEY_D)),
    (Chord::ctrl(KEY_B), Chord::shift(KEY_L)),
    (Chord::ctrl(KEY_O), Chord::shift(KEY_O)),
    (Chord::ctrl(KEY_U), Chord::shift(KEY_X)),
];

/// The old command names that could be used in `[keybindings]` of `config.toml` before #1355.
///
/// The 22 whose spelling also changed when the command names were unified into the unique names of
/// [`command_registry`](crate::presentation::command_registry). So as not to silently break
/// existing config files, [`command_for_name`] looks here too only when the lookup by the current
/// name failed.
///
/// Old names that differ only in separator characters, like `delete_permanent`, are not needed
/// here — the lookup is done by [`command_registry::by_name`] ignoring `-` / `_`, so they match
/// automatically. Old names with the same spelling as a current alias are not needed either
/// (`info` / `quick_look` were dropped by this, #1528) — `by_name` looks at aliases too.
/// **Do not grow this table** (write new commands with the current name from the start. When
/// changing a spelling, keeping the old name as an alias achieves compatibility on the side of
/// [`command_registry::COMMANDS`] alone).
const DEPRECATED_COMMAND_NAMES: &[(&str, usize)] = &[
    (
        "toggle_registered_folder",
        menu::IDM_TOGGLE_REGISTERED_FOLDER,
    ),
    ("pane_sync_to_other", menu::IDM_PANE_SYNC_TO_OTHER),
    ("pane_sync_from_other", menu::IDM_PANE_SYNC_FROM_OTHER),
    ("view_single_pane", menu::IDM_VIEW_SINGLE_PANE),
    ("view_dual_pane", menu::IDM_VIEW_DUAL_PANE),
    ("view_tree", menu::IDM_VIEW_TREE),
    ("omnibar_edit", menu::IDM_OMNIBAR_EDIT),
    ("nav_goto", menu::IDM_NAV_GOTO),
    (
        "registered_folders_dialog",
        menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
    ),
    ("nav_root", menu::IDM_NAV_ROOT),
    ("nav_back", menu::IDM_NAV_BACK),
    ("nav_forward", menu::IDM_NAV_FORWARD),
    ("tab_new", menu::IDM_TAB_NEW),
    ("tab_close", menu::IDM_TAB_CLOSE),
    ("tab_prev", menu::IDM_TAB_PREV),
    ("tab_next", menu::IDM_TAB_NEXT),
    ("shortcuts_help", menu::IDM_HELP_SHORTCUTS),
    ("registered_copy", menu::IDM_TRANSFER_REGISTERED_COPY),
    ("registered_move", menu::IDM_TRANSFER_REGISTERED_MOVE),
    ("tree_info", menu::IDM_TREE_INFO),
    ("tree_attributes", menu::IDM_TREE_ATTRIBUTES),
    ("tree_timestamp", menu::IDM_TREE_TIMESTAMP),
];

/// Looks up the command definition from a command name written in `[keybindings]` of `config.toml`
/// (#41).
///
/// It looks up by the current command names and aliases ([`command_registry::by_name`]; aliases
/// have been looked at since #1528), and if nothing is found it looks at
/// [`DEPRECATED_COMMAND_NAMES`]. Both ignore the separators (`-` / `_`) and letter case — so as not
/// to reject a spelling like `nav-back`, which is just an old name rewritten in the new style.
///
/// **Every command in the registry can be looked up** (#1530). Formerly this searched
/// `COMMAND_CATALOG`, and the 49 commands not listed there (`batch-rename` / `toggle-hidden` /
/// `open-terminal` …) returned `None` on the grounds that, even if the name exists, the scope
/// cannot be decided. [`command_registry::Command::scope`] now holds the scope for every command,
/// so that gatekeeper is gone, and "removing the default key" no longer means "making it
/// impossible ever to assign again".
///
/// Note that the direction is the reverse of [`command_for`], which looks up a Command ID from a
/// chord (that one is used at run time; this one is used only once, when the settings are loaded).
pub fn command_for_name(name: &str) -> Option<&'static command_registry::Command> {
    command_registry::by_name(name).or_else(|| {
        let q = command_registry::normalize_word(name);
        DEPRECATED_COMMAND_NAMES
            .iter()
            .find(|(old, _)| command_registry::normalize_word(old) == q)
            .and_then(|&(_, id)| command_registry::by_id(id))
    })
}

/// The default remapping for the US layout (#1529). `(the JIS default chord, the chord on US)`.
///
/// The JIS `^` key (`VK_OEM_7`) becomes the `'` of the home row on US, which breaks the design
/// intent (#657) of "a `^` that can be pressed alone without a modifier". The remapping
/// destination is `=` (`VK_OEM_PLUS`, scan code 0x0D) at **the same physical position** as the JIS
/// `^` key, so the hand's memory carries over as it is. The remapping source `VK_OEM_7` becomes
/// free on US (one command is not made to occupy two keys).
const US_MOVES: &[(Chord, Chord)] = &[(Chord::plain(KEY_CARET), Chord::plain(KEY_EQUAL))];

/// The per-layout default remapping table (#1529). JIS (and a layout that could not be detected)
/// is the default table itself.
pub fn layout_moves(layout: KeyboardLayout) -> &'static [(Chord, Chord)] {
    match layout {
        KeyboardLayout::Jis => &[],
        KeyboardLayout::Us => US_MOVES,
    }
}

/// The set of effective input values resolved from the settings (#1409).
///
/// **The 6 are swapped as one value.** The slots of the named band of user-defined commands
/// ([`user_command_alias`]) are pushed shared by the 3 tables `[keybindings]`, `[mouse_gestures]`
/// and double click, so if only the binding table is renewed, a gesture looks up the new alias
/// table with an old slot number and **a different command launches**. The incremental search
/// trigger modifiers also decide the reserved range removed from the binding table, so they are
/// aligned in the same version.
#[derive(Debug)]
struct Runtime {
    table: Vec<Binding>,
    /// The aliases of user-defined commands named by `[keybindings]` and others (#1344). In slot
    /// order.
    user_aliases: Vec<String>,
    isearch: IncrementalSearchKeys,
    gestures: Vec<(crate::domain::mouse_gesture::Gesture, usize)>,
    gesture_on_items: crate::domain::config::GestureOnItems,
    double_clicks: Vec<(Modifiers, usize)>,
    /// The effective configuration of the command bar (#2604).
    command_bar: CommandBarLayout,
}

/// The effective values. [`reload_from_config`] swaps them at startup and on OK of the settings
/// dialog (`SettingsChanged`). When unset (tests and startup without settings), each accessor falls
/// to the default.
///
/// It used to be 6 `OnceLock`s, and `[keybindings]` was not re-read without a restart. Keys can now
/// be edited from the settings dialog (#1409), so it was made swappable so that a save takes effect
/// at once. A reader only clones one `Arc` per key press.
static RUNTIME: RwLock<Option<Arc<Runtime>>> = RwLock::new(None);

fn runtime() -> Option<Arc<Runtime>> {
    RUNTIME.read().ok().and_then(|g| g.clone())
}

/// A reference to the effective binding table (the return value of [`effective`]). Even if it is
/// read in the middle of a swap, the version in hand stays alive to the end.
pub struct Table(Option<Arc<Runtime>>);

impl std::ops::Deref for Table {
    type Target = [Binding];

    fn deref(&self) -> &[Binding] {
        self.0.as_ref().map_or(BINDINGS, |r| r.table.as_slice())
    }
}

/// Gets the effective binding table. Returns it if configured, otherwise the default [`BINDINGS`].
///
/// The keyboard shortcut list (#906) reads here, so keys reassigned in `config.toml` appear in the
/// list as they are (reading the default table [`BINDINGS`] directly would not reflect the
/// settings).
pub fn effective() -> Table {
    Table(runtime())
}

/// An internal alias of [`effective`] (to keep the call sites within this module short).
fn table() -> Table {
    effective()
}

/// Layers `[keybindings]` of `config.toml` over the default and fixes the effective input values
/// (#41).
///
/// Called right after the config load in [`main`](crate) and by each window that received a
/// settings change (`SettingsChanged`, #1409). It may be called any number of times, and the last
/// call wins. The warnings of the merge result are logged by [`merge::build_effective`] with
/// `log::warn!`.
pub fn reload_from_config(config: &AppConfig) {
    let merge::Effective {
        table,
        user_aliases,
        gestures,
        double_clicks,
        command_bar,
    } = merge::build_effective(config);
    let next = Arc::new(Runtime {
        table,
        user_aliases,
        isearch: IncrementalSearchKeys::from_config(config),
        gestures,
        gesture_on_items: config.gesture_on_items(),
        double_clicks,
        command_bar,
    });
    if let Ok(mut slot) = RUNTIME.write() {
        *slot = Some(next);
    }
}

/// The effective configuration of the command bar (#2604). The default configuration if
/// uninitialized.
///
/// On a settings change (`SettingsChanged`) the bar looks this up again **after**
/// [`reload_from_config`]. The slots of user-defined commands are numbers per version of the
/// table, so the bar must always get its order from this function (it does not resolve the config
/// itself).
pub fn command_bar() -> CommandBarLayout {
    match runtime() {
        Some(r) => r.command_bar.clone(),
        None => commands::default_layout(),
    }
}

/// Initialization at startup (an alias of [`reload_from_config`], to keep the caller's intent in
/// the name).
pub fn init_from_config(config: &AppConfig) {
    reload_from_config(config);
}

/// The launch direction of the incremental search (#1380).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchDirection {
    /// Next candidate (forward).
    Forward,
    /// Previous candidate (backward).
    Backward,
}

/// The trigger modifier keys of the incremental search (#1380). The effective value resolved from
/// the `[incremental_search]` section. The default is `Shift` for forward and `Ctrl+Shift` for
/// backward.
///
/// The forward default was moved from `Ctrl` to `Shift` in #2585 (the new assignment table of
/// #2584). The config is not rewritten: a user who has not written `forward` moves to the new
/// default, and a user who set `forward = "Ctrl"` explicitly keeps the `Ctrl`+letter reservation
/// with that value (the set-aside destination in that case is [`LEGACY_SHIFT_FALLBACKS`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IncrementalSearchKeys {
    /// Forward (next candidate). `None` means no assignment.
    pub forward: Option<Modifiers>,
    /// Backward (previous candidate). `None` means no assignment.
    pub backward: Option<Modifiers>,
}

impl Default for IncrementalSearchKeys {
    fn default() -> Self {
        Self {
            forward: Some(Modifiers {
                ctrl: false,
                shift: true,
                alt: false,
            }),
            backward: Some(Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            }),
        }
    }
}

impl IncrementalSearchKeys {
    /// Builds the effective value from `[incremental_search]` of `config.toml`.
    ///
    /// Unset (no section at all, or `forward`/`backward` is `None`) falls to the default. An
    /// uninterpretable string is returned to the default for that direction with `log::warn!`. If
    /// forward and backward end up as the same combination, backward is made `None` with
    /// `log::warn!` (because assigning both to the same key could not be told apart at key press).
    pub fn from_config(config: &AppConfig) -> Self {
        let defaults = Self::default();
        let Some(isearch) = config.incremental_search.as_ref() else {
            return defaults;
        };

        // The outer `None` means "not written" (the default is applied below), and `Some(None)` is
        // an explicit no assignment.
        let written_forward = match isearch.forward.as_deref().map(parse::parse_modifiers) {
            None => None,
            Some(Ok(m)) => Some(m),
            Some(Err(msg)) => {
                log::warn!("incremental_search.forward: {msg} Reverting to the default (Shift).");
                Some(defaults.forward)
            }
        };
        let backward = match isearch.backward.as_deref().map(parse::parse_modifiers) {
            None => defaults.backward,
            Some(Ok(m)) => m,
            Some(Err(msg)) => {
                log::warn!(
                    "incremental_search.backward: {msg} Reverting to the default (Ctrl+Shift)."
                );
                defaults.backward
            }
        };

        // A user who has not written `forward` is moved to the new default (`Shift`) (#2585).
        // However, if `backward` was written with the same combination as that new default, the
        // forward direction at the time of writing was the old default `Ctrl`. Applying the new
        // default would silently drop backward in the collision resolution below, and the meaning
        // of `Shift`+letter would also flip from backward to forward, so only in this case the old
        // default `Ctrl` is applied (the defaults of the `Shift` tier also come back through
        // [`LEGACY_SHIFT_FALLBACKS`]).
        let forward = match written_forward {
            Some(f) => f,
            None if backward.is_some() && backward == defaults.forward => {
                log::info!(
                    "incremental_search: forward is unset and backward equals the default forward (Shift), so applying the previous default Ctrl to forward."
                );
                Some(Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                })
            }
            None => defaults.forward,
        };

        if let (Some(f), Some(bwd)) = (forward, backward)
            && f == bwd
        {
            log::warn!(
                "incremental_search: forward and backward are the same combination ({f:?}). Disabling backward."
            );
            return Self {
                forward: Some(f),
                backward: None,
            };
        }

        Self { forward, backward }
    }

    /// Which direction's trigger key `chord` is. A pure function that returns `Some` only when the
    /// key is A-Z (0x41..=0x5A) and the modifiers exactly match the assigned side.
    pub fn direction(&self, chord: Chord) -> Option<SearchDirection> {
        if !(0x41..=0x5A).contains(&chord.key) {
            return None;
        }
        if self.forward.is_some_and(|m| chord.modifiers_match(m)) {
            return Some(SearchDirection::Forward);
        }
        if self.backward.is_some_and(|m| chord.modifiers_match(m)) {
            return Some(SearchDirection::Backward);
        }
        None
    }
}

/// Gets the effective value of the incremental search trigger modifier keys (#1380). The default
/// [`IncrementalSearchKeys::default`] when uninitialized (tests, before startup).
pub fn isearch_keys() -> IncrementalSearchKeys {
    runtime().map(|r| r.isearch).unwrap_or_default()
}

/// Returns the direction if `chord` is an incremental search trigger key (the global version of
/// [`IncrementalSearchKeys::direction`]).
pub fn isearch_direction(chord: Chord) -> Option<SearchDirection> {
    isearch_keys().direction(chord)
}

/// Gets the effective gesture table (#1436). If uninitialized, computes each time the table
/// resolved from the default [`AppConfig::default`] (so that the default gestures work even in
/// tests and startup without settings).
fn gesture_table() -> Vec<(crate::domain::mouse_gesture::Gesture, usize)> {
    match runtime() {
        Some(r) => r.gestures.clone(),
        None => merge::build_effective(&AppConfig::default()).gestures,
    }
}

/// Gets the effective per-modifier-key command table for a double click on an item (#1737). If
/// uninitialized, computes each time the table resolved from the default [`AppConfig::default`]
/// (the same shape as [`gesture_table`]; the default is empty).
fn double_click_table() -> Vec<(Modifiers, usize)> {
    match runtime() {
        Some(r) => r.double_clicks.clone(),
        None => merge::build_effective(&AppConfig::default()).double_clicks,
    }
}

/// The command id assigned to `mods` (#1737). Exact match only. `None` if unassigned.
pub fn double_click_command(mods: Modifiers) -> Option<usize> {
    double_click_table()
        .iter()
        .find(|(m, _)| *m == mods)
        .map(|(_, command)| *command)
}

/// The command id assigned to `g`. `None` if unassigned.
pub fn gesture_command(g: &crate::domain::mouse_gesture::Gesture) -> Option<usize> {
    gesture_table()
        .iter()
        .find(|(gesture, _)| gesture == g)
        .map(|(_, command)| *command)
}

/// Whether mouse gestures are enabled (even a single one).
pub fn gestures_enabled() -> bool {
    !gesture_table().is_empty()
}

/// The default action when the right button is pressed on an item of the list (#1436). When
/// uninitialized, [`GestureOnItems::Drag`](crate::domain::config::GestureOnItems::Drag).
pub fn gesture_on_items() -> crate::domain::config::GestureOnItems {
    runtime()
        .map(|r| r.gesture_on_items)
        .unwrap_or(crate::domain::config::GestureOnItems::Drag)
}

/// Looks up, from an id in the named band ([`menu::USER_ALIAS_CMD_FIRST`]), the alias of the
/// user-defined command that was written in `[keybindings]` (#1344). An id outside the band gives
/// `None`.
///
/// **What this returns is only the alias string; it does not decide which registration it is.**
/// The executing side looks it up again from the settings of that moment, so it follows a reorder
/// in the settings dialog.
///
/// A slot is a number per version of the effective table, and rebuilding the table can make it
/// point to a different alias. So the id is resolved here **within the version it was obtained
/// in**: a key press is resolved synchronously, and the mouse gestures and double clicks, which
/// defer execution by posting, resolve to the alias before posting and carry that
/// (`gesture::run_command`, #1409).
pub fn user_command_alias(command: usize) -> Option<String> {
    let slot = menu::user_alias_cmd_slot(command)?;
    runtime()?.user_aliases.get(slot).cloned()
}

/// Looks up the exact match of `chord` in the given binding table, scope-specific first and then
/// `Any`.
fn lookup_exact(table: &[Binding], chord: Chord, scope: Scope) -> Option<usize> {
    let singles = || table.iter().filter(|b| b.then.is_none());
    singles()
        .find(|b| b.chord == chord && b.scope == scope)
        .or_else(|| singles().find(|b| b.chord == chord && b.scope == Scope::Any))
        .map(|b| b.command)
}

/// Whether `chord` is bound as the **prefix** (first stroke) of a two-stroke sequence (#1351).
///
/// Exact match only (no modifier fallback). It looks only at `scope`-specific or `Any` bindings.
/// If true, dispatch does not resolve it as a single stroke and waits for the second stroke (the
/// pending state is on the dispatch side).
pub fn is_prefix(chord: Chord, scope: Scope) -> bool {
    is_prefix_in(&table(), chord, scope)
}

/// The body of [`is_prefix`]. It takes the binding table to look up explicitly.
fn is_prefix_in(table: &[Binding], chord: Chord, scope: Scope) -> bool {
    table.iter().any(|b| {
        b.then.is_some() && b.chord == chord && (b.scope == scope || b.scope == Scope::Any)
    })
}

/// Looks up the Command ID bound to the two-stroke sequence `prefix` -> `second` (#1351).
///
/// The second stroke is matched with the same modifier fallback as [`command_for`]
/// ([`relaxations`]: exact match -> remove `Shift` -> remove `Ctrl` -> remove both; `Alt` is not
/// dropped, and `Ctrl` is not dropped for `Ctrl`+letter). Scope-specific first and then `Any` (the
/// same priority as [`lookup_exact`]).
pub fn sequence_command(prefix: Chord, second: Chord, scope: Scope) -> Option<usize> {
    sequence_command_in(&table(), prefix, second, scope)
}

/// The body of [`sequence_command`]. It takes the binding table to look up explicitly.
pub(crate) fn sequence_command_in(
    table: &[Binding],
    prefix: Chord,
    second: Chord,
    scope: Scope,
) -> Option<usize> {
    let exact = |then: Chord, scope: Scope| {
        table
            .iter()
            .find(|b| b.chord == prefix && b.then == Some(then) && b.scope == scope)
            .map(|b| b.command)
    };
    relaxations(second).find_map(|c| exact(c, scope).or_else(|| exact(c, Scope::Any)))
}

/// The sequence of chords tried by the modifier fallback (shared by [`command_for`] /
/// [`sequence_command`]).
///
/// In the order `exact match -> drop Shift -> drop Ctrl -> drop both`. However, **for
/// `Ctrl`+letter the 2 steps that drop `Ctrl` are not tried** (#2585). Until #2585 `Ctrl`+letter
/// was reserved by the incremental search and never reached here, so the route that falls to the
/// bare letter had not surfaced. Now that the reservation has moved to `Shift`, dropping it would
/// make an unassigned `Ctrl+R` act as `R` (Rename) and `Ctrl+N` as `N` (New File). Non-letters
/// (`Ctrl+F6` -> `F6`, `Ctrl+Delete` -> `Delete`, etc.) are dropped as before.
fn relaxations(chord: Chord) -> impl Iterator<Item = Chord> {
    let keeps_ctrl = chord.ctrl && (0x41..=0x5A).contains(&chord.key);
    [
        chord,
        Chord {
            shift: false,
            ..chord
        },
        Chord {
            ctrl: false,
            ..chord
        },
        Chord {
            ctrl: false,
            shift: false,
            ..chord
        },
    ]
    .into_iter()
    .enumerate()
    .filter(move |&(i, _)| !keeps_ctrl || i < 2)
    .map(|(_, c)| c)
}

/// Looks up the Command ID bound to `chord` (with focus `scope`).
///
/// If there is no exact match, it retries with the modifiers dropped step by step (the **modifier
/// fallback**): `exact match -> drop Shift -> drop Ctrl -> drop both`. This is a faithful
/// reproduction of the old dispatch:
/// - **Shift fallback**: shift-specific bindings such as `Shift+Home` and `Shift+Delete` are
///   settled first by exact match, while other command keys (`F5` etc.) ignore shift. Example:
///   `Shift+F5` goes to `F5` (Refresh). `Shift`+letter is consumed by the incremental search
///   before this function by default, so it does not arrive (#2585; until then `Shift+K` fell to
///   the New Folder of `K`).
/// - **Ctrl fallback**: the old dispatch handled non-letter command keys
///   (`Space/Home/End/Delete/1..4/\`) by vkey alone and ignored Ctrl. `Ctrl+Delete` = delete,
///   `Ctrl+Space` = selection toggle, `Ctrl+1` = single pane, etc. are kept as they are.
///   `Ctrl`-specific tab operations (`Ctrl+Insert` etc.) are settled first by exact match, so they
///   do not break. **Only `Ctrl`+letter is not dropped** (#2585, [`relaxations`]) — if it is not
///   assigned, nothing happens.
///
/// The fallback only **drops** modifiers and never adds them, so a bare key (a bare `Insert`, etc.)
/// never mistakenly looks up a `Ctrl`-specific binding (`Ctrl+Insert`).
///
/// **`Alt` is not dropped** (#1037). Dropping it would turn `Alt+K` into `K` (New Folder) and take
/// all the menu bar mnemonics (`Alt`+letter). For the same reason, `Ctrl+Alt`+letter (AltGr on
/// international layouts) no longer falls to a bare-letter command either.
pub fn command_for(chord: Chord, scope: Scope) -> Option<usize> {
    command_for_in(&table(), chord, scope)
}

/// The body of [`command_for`]. It takes the binding table to look up explicitly (so that tests and
/// the verification of the merge result before [`init_from_config`] can look up without touching
/// the global [`RUNTIME`]).
fn command_for_in(table: &[Binding], chord: Chord, scope: Scope) -> Option<usize> {
    relaxations(chord).find_map(|c| lookup_exact(table, c, scope))
}

/// Whether this key should be intercepted (suppressing the control's default and sending it to
/// dispatch) when the list / tree view has the focus. It targets **keys that have even one
/// no-modifier binding**.
///
/// There are 5 intercept lanes. **For the upper 4, the lane to look up is decided by the modifiers
/// at the time of the press**, so assigning only one modifier tier does not take the defaults of
/// the other tiers. Only the 5th is decided by the target key:
///
/// | Lane | Route | Check |
/// | --- | --- | --- |
/// | No modifier | `WM_KEYDOWN` | This function |
/// | With `Shift` | `WM_KEYDOWN` (only when `Shift` is pressed) | [`intercept_shift_in_view`] |
/// | With `Ctrl` | `WM_KEYDOWN` (only when `Ctrl` is pressed) | [`intercept_ctrl_in_view`] |
/// | With `Alt` | `WM_SYSKEYDOWN` (`KF_ALTDOWN`) | [`intercept_alt_in_view`] |
/// | Pass-through set keys (arrows / `PageUp` / `PageDown` / `F10`) | **All routes** (`WM_KEYDOWN` / `WM_SYSKEYDOWN`) | [`intercept_exact_in_view`] |
///
/// A pass-through set key is decided **regardless of the modifier tier** by the 5th lane alone, and
/// the upper 4 do not look at that key (#1575). The 5th looks up only by exact match of chord +
/// scope, not per vkey, so assigning `Up` does not take `Shift+↑` (range selection), and assigning
/// `Alt+←` (history navigation) does not catch `Shift+Alt+←`.
///
/// **This function is consulted regardless of whether `Shift` is pressed.** Otherwise the modifier
/// fallback is cut off before the intercept — with only `K` (New Folder) assigned, pressing
/// `Shift+K` would let [`command_for`] drop `Shift` and fall to `K`, but it would pass through
/// before getting there. Conversely, `Shift`-specific bindings are the job of
/// [`intercept_shift_in_view`] and do not catch the plain press as collateral (#1494).
///
/// Ctrl-specific bindings (the tab operations `Insert` / `F4` / `PageUp` / `PageDown`) are excluded
/// from this function so that a **bare press** is left to the control's page movement and the like.
/// The intercept on the `Ctrl` side is the job of [`intercept_ctrl_in_view`] (#1574; there used to
/// be no Ctrl lane, and unless the key had a separate non-Ctrl binding, a `Ctrl`-specific
/// assignment never arrived at all). The 4 in the default table are picked up by
/// [`GlobalKeyHandler`] before this check, so this division of labor does not change the actual
/// behavior.
///
/// Alt-specific bindings (`←` / `→` of history navigation, #1037) are also excluded. This function
/// is consulted on the `WM_KEYDOWN` route ([`should_handle_in_list_view`]), where keys combined
/// with Alt do not arrive. Including them would take even the no-modifier `←` / `→` from the
/// control's default (column movement, expand/collapse). The intercept on the Alt side is the job
/// of [`intercept_alt_in_view`].
///
/// [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
/// [`should_handle_in_list_view`]: super::key_mapping::should_handle_in_list_view
///
/// **`scope` is looked at only by `strict_scope` bindings (`[keybindings.list]` /
/// `[keybindings.tree]`, #1351)**. Bindings of the default table and the flat section do not look
/// at the scope, as before.
pub fn intercept_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_in_view_of(&table(), vkey, scope)
}

/// The body of [`intercept_in_view`]. It takes the binding table to look up explicitly (for the
/// same reason as [`command_for_in`]: so that the merge result can be verified without touching
/// the global [`RUNTIME`]).
///
/// **The check is per vkey, but `Shift` bindings are not included.** If they were, assigning only
/// `Shift+F` in `[keybindings]` would make even the plain `F` a target of interception, and since
/// `F` itself stays unbound it would be swallowed at the forwarding destination (the plain press,
/// which would reach the control's default if passed through, is swallowed whether or not a default
/// exists. Note that an unbound letter does nothing in the list or the tree anyway — there is no
/// jump to the first character, #2348). The `Shift` tier is looked up by
/// [`intercept_shift_in_view_of`] only when `Shift` is pressed (#1494).
fn intercept_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table.iter().any(|b| {
        b.chord.key == vkey
            && !b.chord.shift
            && !b.chord.ctrl
            && !b.chord.alt
            && b.lane_applies(scope)
    })
}

/// Whether this key should be intercepted **with `Shift`** from the list / tree view (#1494).
///
/// The `Shift` version of [`intercept_in_view`], targeting only keys that have a `Shift`-specific
/// binding. By **having the caller consult it only when `Shift` is pressed**, a `Shift`-specific
/// assignment does not take the plain press (the control's default, or a separate assignment
/// written on the plain side) — the same shape as [`intercept_ctrl_in_view`]: splitting the lanes
/// is itself the mechanism that protects a bare press.
///
/// Before this existed, [`intercept_in_view`] caught `Shift` bindings indiscriminately, so
/// assigning only the `Shift` tier left the plain press **doing nothing, without even the control's
/// default**. The `Shift` bindings of the default table (at the time `Shift+C` / `Shift+M` /
/// `Shift+O` / `Shift+X` / `Shift+L` / `Shift+D` / `Shift+Home`; the 6 letters moved to the `Ctrl`
/// tier in #2585) all had a binding on the plain side as well, so it did not surface, and it
/// surfaced when `Shift+F4` (open the terminal here) became the first **`Shift`-specific default
/// binding with the plain press left free** (the suppression of a bare `F4` had just been removed
/// in #1576, and the equation of `free_keys` detects this mismatch).
///
/// `Ctrl` bindings are excluded (the job of [`intercept_ctrl_in_view`]). The same kind of hole, in
/// which a `Ctrl+Shift`-specific assignment catches a bare press of the `Ctrl` tier, remains in
/// that lane (the default table has no instance, so it appears only when written in
/// `[keybindings]`).
///
/// `scope` is looked at only by `strict_scope` bindings (the same as [`intercept_in_view`], #1351).
pub fn intercept_shift_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_shift_in_view_of(&table(), vkey, scope)
}

/// The body of [`intercept_shift_in_view`]. It takes the binding table to look up explicitly (for
/// the same reason as [`intercept_in_view_of`]: so that the merge result can be verified without
/// touching the global [`RUNTIME`]).
fn intercept_shift_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table.iter().any(|b| {
        b.chord.key == vkey
            && b.chord.shift
            && !b.chord.ctrl
            && !b.chord.alt
            && b.lane_applies(scope)
    })
}

/// Whether this key should be intercepted **with `Ctrl`** from the list / tree view (#1574).
///
/// The Ctrl version of [`intercept_in_view`], targeting only keys that have a `Ctrl` binding. Keys
/// combined with `Ctrl` arrive as `WM_KEYDOWN`, unlike `Alt`, so the receiver stays on the same
/// per-control handler route as [`should_handle_in_list_view`]. By **having the caller consult it
/// only when `Ctrl` is pressed**, a `Ctrl`-specific assignment does not take a bare press (the
/// control's default, such as `Insert` / `PageUp`).
///
/// Before this existed, [`intercept_in_view`] excluded `Ctrl` bindings indiscriminately, so a
/// **`Ctrl`-specific assignment such as `"Ctrl+F6" = "toggle-hidden"` was not intercepted and never
/// reached dispatch** (it worked only when the key had a separate non-`Ctrl` binding, riding along
/// with that one). Even for the same kind of "modifier-specific assignment", `Alt` worked because
/// [`intercept_alt_in_view`] derives it from the table, which made them asymmetric.
///
/// `Alt` bindings are excluded (the job of the `WM_SYSKEYDOWN` route; it also means that
/// `Ctrl+Alt`+letter = AltGr on international layouts does not fall into this route).
///
/// [`should_handle_in_list_view`]: super::key_mapping::should_handle_in_list_view
///
/// `scope` is looked at only by `strict_scope` bindings (the same as [`intercept_in_view`], #1351).
pub fn intercept_ctrl_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_ctrl_in_view_of(&table(), vkey, scope)
}

/// The body of [`intercept_ctrl_in_view`]. It takes the binding table to look up explicitly (for
/// the same reason as [`intercept_in_view_of`]: so that the merge result can be verified without
/// touching the global [`RUNTIME`]).
///
/// **The check is per vkey and does not look at `Shift`.** It has the same property as
/// [`intercept_in_view_of`]: assigning only `Ctrl+Shift+F6` also makes `Ctrl+F6` a target of
/// interception, and that one is swallowed while still unbound. Narrowing it here by looking at
/// `Shift` would conversely cut the modifier fallback off before the intercept — with only
/// `Ctrl+F6` assigned, pressing `Ctrl+Shift+F6` would let [`command_for`] drop `Shift` and fall to
/// `Ctrl+F6`, but it would pass through before getting there.
fn intercept_ctrl_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table
        .iter()
        .any(|b| b.chord.key == vkey && b.chord.ctrl && !b.chord.alt && b.lane_applies(scope))
}

/// Commands that may run even while typing in the Omnibar / address bar (#906).
///
/// The binding table is reached only when [`KeyEventFilter`] routes the key to the list / tree;
/// while the address bar is being edited or in each Omnibar mode (filter / search / mark / command)
/// a dedicated handler receives it and that is the end of it. Only the commands listed here are
/// picked up by [`GlobalKeyHandler`] **before the focus check**, so that they work in those input
/// fields too.
///
/// Help is what one looks up "when one has lost track of where one is", so it should work
/// precisely when the hands have stopped in an input field. Conversely, adding refresh (`F5`) or
/// edit in place (`F2`) here is not done, because the list would move or editing would start in
/// the middle of typing a path.
///
/// # Toggling the preview (`F3`) is here too (#1362)
///
/// As a result of the preview pane **becoming able to hold the focus** in #1362, `F3` stopped
/// arriving only while one is in the body (a read-only EDIT) or in the search input field — only
/// the list / tree lanes look up the binding table, and the preview lane consumes only `/` and
/// `Esc`, so `F3` falls to the EDIT and is discarded (measured). **Not being able to close the
/// pane one is in** is a one-way state of "can open but cannot close", so it is made independent
/// of the focus, like help. As a by-product `F3` also works while the address bar is being edited
/// (it used to do nothing for the same reason).
///
/// Unlike `F5`, which moves the list, toggling the preview **does not touch what is being typed**
/// (the focus returns to the list only when closing, and does not move when opening), so it does
/// not conflict with the "not listed" criterion above either.
///
/// # The only exception: inline rename in the view (#899 / #1050)
///
/// Only while a name is being edited in place, [`KeyEventFilter`] cuts it off **even earlier** than
/// this tier. This is because the moment the focus moves by creating a modal, the EDIT receives
/// `WM_KILLFOCUS` (`wparam` ≠ NULL) and enters the **confirm route** of `inline_edit` (measured:
/// the EDIT is destroyed; if a name has been typed, **that rename is confirmed**). A rename running
/// just from trying to look at help is worse than `F1` not working. There is also the option of
/// getting by with the same "park" as deactivation, but the return destination after closing the
/// dialog is the main window, so it does not ride the restorer of the park (`refocus_if_parked` =
/// starting from the list's `WM_SETFOCUS`).
///
/// # The preview advance (`preview-next` / `preview-prev`) is here too (#1408)
///
/// The same kind of one-way state as `F3` exists for the advance too. The preview is designed to
/// follow the list's cursor, so when reading the body and thinking "on to the next file" is
/// **exactly the moment one wants to advance**, neither the list's arrow keys nor the command
/// palette (`:`) arrive there (`:` is handled only when the list / tree has the focus). The only
/// entry point left is the right click of the preview.
///
/// **The list's cursor moving resembles `F5`, but what separates listing from not listing is
/// "whether what moves is the pressing person's intent or collateral".** When `F5` (refresh) or
/// `F2` (edit in place) is pressed in the middle of typing a path, the list moves or editing starts
/// **regardless of what is being typed**. Advancing is an operation whose very purpose is to
/// "advance", and only what was pressed happens (if the preview is closed, it merely returns a
/// toast).
///
/// **No default binding is handed out.** The policy of this repository is not to hand out keys
/// even when there are free ones (#1379 / #1574), so even if listed here it is not looked up until
/// the user assigns it to a function key in `[keybindings]` (`focus_independent_command_for` goes
/// through [`command_for`], so without a binding it stays `None`). Since `F11` was released from
/// the reservation in #1531, writing `F11 = "preview-next"` / `"Shift+F11" = "preview-prev"` gives
/// "page-turning reading". The start / stop of the slideshow (`preview-slideshow`, #2015) is listed
/// for the same reason.
///
/// `F6` (#1404): moving to the opposite pane only does "what the pressing person intended", and
/// the use is the moment one wants to jump to the opposite pane in one key from address bar editing
/// or the preview body. Unlike `F5`/`F2`, the list does not move as collateral of typing, and it is
/// listed here for the same reason as the advance ([`menu::IDM_PREVIEW_NEXT`]). The absolute
/// left / right designation (`focus-left-pane` / `focus-right-pane`) has the same property, so it
/// is listed together — these hand out no default key, so, like the advance, they are looked up
/// only when the user assigns them to a function key. **Without listing, "works from the address
/// bar too" would hold only for `F6`**, and a user who wrote `"F7" = "focus-left-pane"` would see
/// nothing happen when pressing it while editing a path.
///
/// [`KeyEventFilter`]: crate::presentation::key_event_filter
pub const FOCUS_INDEPENDENT_COMMANDS: &[usize] = &[
    menu::IDM_HELP_SHORTCUTS,
    menu::IDM_VIEW_PREVIEW,
    menu::IDM_PREVIEW_NEXT,
    menu::IDM_PREVIEW_PREV,
    menu::IDM_PREVIEW_SLIDESHOW,
    menu::IDM_PANE_FOCUS_OTHER,
    menu::IDM_PANE_FOCUS_LEFT,
    menu::IDM_PANE_FOCUS_RIGHT,
];

/// Those of [`FOCUS_INDEPENDENT_COMMANDS`] for which **no default binding is handed out** (#1408).
///
/// A command that is on the allow list but cannot be looked up in the default table cannot be told
/// apart, if left alone, as "the id was written wrong" or "intentionally not handed out". By
/// stating it here, `focus_independent_commands_are_bound` can fail only on the former.
///
/// **Because this is a table for checking, it is `#[cfg(test)]`.** It is not used in product-side
/// branches — "no default binding" shows up naturally as [`command_for`] returning `None`, so there
/// is no reason to look it up at run time.
#[cfg(test)]
const FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING: &[usize] = &[
    menu::IDM_PREVIEW_NEXT,
    menu::IDM_PREVIEW_PREV,
    menu::IDM_PREVIEW_SLIDESHOW,
    menu::IDM_PANE_FOCUS_LEFT,
    menu::IDM_PANE_FOCUS_RIGHT,
];

/// The Command ID (#906) if this `chord` looks up a command that may be intercepted even when an
/// input field has the focus.
///
/// **Limited to function keys.** The commands of [`FOCUS_INDEPENDENT_COMMANDS`] can be reassigned
/// to any chord by #41, so matching the command alone is not enough. A user who assigned
/// `shortcuts_help` to `K` or `Space` could no longer type that character into the address bar.
/// If it is narrowed to keys that produce no characters (`F1` to `F24`), reassignment does not take
/// keystrokes from input fields — in that case help opens only from the list / tree (the route as
/// before).
///
/// **`scope` is passed the pane that last had the focus** (the destination to return to from the
/// input field) (#1351). When an `Any` binding is rewritten on one side only with
/// `[keybindings.list]` / `[keybindings.tree]`, the side that was not rewritten is re-pointed not
/// to `Any` but to the opposite scope. Looking up with `Any` alone would make `F3` (toggling the
/// preview) vanish from the address bar and the preview's search field even though the user wrote
/// only on the list side, going back to the one-way state of "cannot close the pane one is in".
/// Looking up with the scope keeps the default (`Any`) resolvable as before, and after a split the
/// assignment of the pane to return to takes effect.
pub fn focus_independent_command_for(chord: Chord, scope: Scope) -> Option<usize> {
    focus_independent_command_for_in(&table(), chord, scope)
}

/// For a `chord` pressed in the list / tree, the Command ID if the global tier may take it first as
/// a focus-independent command (#1351).
///
/// **It yields to the prefix of a two-stroke sequence.** The merge removes only the exact-match
/// single stroke, so even if `"Shift+F1 K"` is written the default `F1` (help) remains, and
/// [`focus_independent_command_for`] would look up `Shift+F1` -> `F1` through the modifier
/// fallback. The global tier is before `dispatch`, so unless it yields here, pressing `Shift+F1` in
/// the list would open help and could not enter the wait. A two-stroke sequence is not started in
/// an input field (the address bar etc.), so there [`focus_independent_command_for`] is used as it
/// is.
pub fn focus_independent_command_in_view(chord: Chord, scope: Scope) -> Option<usize> {
    focus_independent_command_in_view_of(&table(), chord, scope)
}

/// The body of [`focus_independent_command_in_view`]. It takes the binding table to look up
/// explicitly.
fn focus_independent_command_in_view_of(
    table: &[Binding],
    chord: Chord,
    scope: Scope,
) -> Option<usize> {
    if is_prefix_in(table, chord, scope) {
        return None;
    }
    focus_independent_command_for_in(table, chord, scope)
}

/// The body of [`focus_independent_command_for`]. It takes the binding table to look up explicitly
/// (for the same reason as [`command_for_in`]: so that the result with **a table the user
/// assigned** can be checked without touching the global [`RUNTIME`] — for a command that hands out
/// no default binding (the advance of #1408), unless the behavior after assignment is pinned, a
/// test would only ever see "always `None`").
fn focus_independent_command_for_in(
    table: &[Binding],
    chord: Chord,
    scope: Scope,
) -> Option<usize> {
    if !is_function_key(chord.key) {
        return None;
    }
    let command = command_for_in(table, chord, scope)?;
    FOCUS_INDEPENDENT_COMMANDS
        .contains(&command)
        .then_some(command)
}

/// Whether it is `F1` to `F24` (keys that produce no characters).
fn is_function_key(vkey: u16) -> bool {
    (VK_F1.0..=VK_F1.0 + 23).contains(&vkey)
}

/// Whether this key should be intercepted **with `Alt`** (`WM_SYSKEYDOWN`) from the list / tree
/// view (#1037).
///
/// The Alt version of [`intercept_in_view`], targeting only keys that have an Alt binding. The
/// matching key is forwarded to the main window by
/// [`KeyEventFilter`](crate::presentation::key_event_filter), and
/// [`dispatch`](super::handler::KeyboardHandler) looks up [`command_for`] with a chord that
/// includes `alt` (the per-scope resolution is its job).
///
/// **Pass-through set keys (arrows / `PageUp` / `PageDown` / `F10`) do not come here** (#1575). The
/// caller routes them to [`intercept_exact_in_view`] before this. This function is per vkey and
/// does not look at `Shift` / `Ctrl` / scope, so if it were used for a key whose main use is the
/// control's default, an `Alt+PageUp` assignment would catch even `Shift+Alt+PageUp`. The default
/// history navigation (`Alt+←` / `Alt+→`) is also in the pass-through set, so what this function
/// actually looks up now is only non-pass-through keys for which the user assigned an `Alt`
/// combination.
///
/// `scope` is looked at only by `strict_scope` bindings (the same as [`intercept_in_view`], #1351).
pub fn intercept_alt_in_view(vkey: u16, scope: Scope) -> bool {
    intercept_alt_in_view_of(&table(), vkey, scope)
}

/// The body of [`intercept_alt_in_view`]. It takes the binding table to look up explicitly (for the
/// same reason as [`command_for_in`]: so that the merge result can be verified without touching
/// the global [`RUNTIME`]).
fn intercept_alt_in_view_of(table: &[Binding], vkey: u16, scope: Scope) -> bool {
    table
        .iter()
        .any(|b| b.chord.key == vkey && b.chord.alt && b.lane_applies(scope))
}

/// Whether a **pass-through set key** (arrows / `PageUp` / `PageDown` / `F10`) should be
/// intercepted (#1575).
///
/// Unlike the other 4 lanes, it looks up only by **exact match of chord + `scope`, not per vkey**.
/// For these keys the control's default (cursor movement, range selection, expand/collapse, page
/// movement, menu bar activation) is the main use, and catching them as collateral through the
/// modifier fallback loses too much — the moment `Up` is assigned, even the range selection of
/// `Shift+↑` would be taken, and since `Shift+↑` is unbound the command of `Up` would run through
/// the fallback (collateral on the `Shift` tier; see the note of [`intercept_in_view_of`]). With an
/// exact match, it takes **only when there is one entry the user explicitly assigned for the
/// modifiers being pressed and the focus**, and otherwise passes through to the control's default
/// as before.
///
/// # Reserved keys do not come here
///
/// [`is_navigation_key`](super::key_mapping::is_navigation_key) also includes `Tab` / `Enter` /
/// `Backspace`, but these are category A of [`parse::is_reserved`] and [`merge`] does not put them
/// in the table, so in principle this lane can never look them up. **The gatekeeper of the
/// reservation is itself the safety device of this lane.**
///
/// # `Alt` combinations go through here too
///
/// Pass-through set keys are decided on the `Alt` tier by this function too, and are not handed to
/// the per-vkey lane of [`intercept_alt_in_view`]. Mixing them would break the promise only on the
/// `Alt` tier — even if only `Alt+PageUp` is assigned, the modifier fallback of [`command_for`]
/// makes `Shift+Alt+PageUp` the same command, and a List-only assignment swallows even the tree
/// side's `Alt+←`. The default history navigation (`Alt+←` / `Alt+→` are `Scope::Any`) can be
/// looked up by exact match and is intact, but **a keystroke that goes through the fallback, such
/// as `Shift+Alt+←`, stops working** (it is a chord that was never assigned, so not working in this
/// band is as promised).
pub fn intercept_exact_in_view(chord: Chord, scope: Scope) -> bool {
    intercept_exact_in_view_of(&table(), chord, scope)
}

/// The body of [`intercept_exact_in_view`]. It takes the binding table to look up explicitly (for
/// the same reason as [`command_for_in`]: so that the merge result can be verified without
/// touching the global [`RUNTIME`]).
fn intercept_exact_in_view_of(table: &[Binding], chord: Chord, scope: Scope) -> bool {
    lookup_exact(table, chord, scope).is_some() || is_prefix_in(table, chord, scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds one version of the effective values (#1409) from `config` (the global [`RUNTIME`] is
    /// not touched — other tests running in parallel read the default table). The same assembly as
    /// [`reload_from_config`].
    fn runtime_from(config: &AppConfig) -> Arc<Runtime> {
        let eff = merge::build_effective(config);
        Arc::new(Runtime {
            table: eff.table,
            user_aliases: eff.user_aliases,
            isearch: IncrementalSearchKeys::from_config(config),
            gestures: eff.gestures,
            gesture_on_items: config.gesture_on_items(),
            double_clicks: eff.double_clicks,
            command_bar: eff.command_bar,
        })
    }

    /// An unset [`Table`] shows the default table, and a configured one shows the table of its
    /// version (#1409).
    ///
    /// Fails when the reader, made swappable, mixes up versions (returning an empty table when
    /// unset, or returning the default table even when configured).
    #[test]
    fn the_table_shows_the_runtime_it_holds() {
        assert_eq!(Table(None).len(), BINDINGS.len());

        let config = AppConfig {
            keybindings: Some(std::collections::BTreeMap::from([(
                "F2".to_string(),
                crate::domain::config::KeybindingEntry::Command("new-folder".into()),
            )])),
            ..Default::default()
        };
        let table = Table(Some(runtime_from(&config)));
        assert_eq!(
            command_for_in(&table, Chord::plain(VK_F2.0), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            command_for_in(&Table(None), Chord::plain(VK_F2.0), Scope::List),
            Some(menu::IDM_EDIT_RENAME_INLINE)
        );
    }
    // `End` lost its default binding in #1525 and `F11` in #1531, so the body does not refer to
    // them. Only the tests that pin that they went to pass-through use them.
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_F11};

    #[test]
    fn plain_command_keys_resolve_in_both_scopes() {
        // Focus-independent keys give the same Command ID in both the list and the tree.
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(KEY_K), scope),
                Some(menu::IDM_DIR_NEW)
            );
            assert_eq!(
                command_for(Chord::plain(KEY_D), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
            assert_eq!(
                command_for(Chord::plain(VK_DELETE.0), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
        }
    }

    /// Permanent deletion (#862). `Shift+Delete` is settled by exact shift match, and `Ctrl+D`
    /// (set aside from `Shift+D` in #2585) is settled on the `Ctrl` tier as permanent deletion,
    /// while the no-modifier `Delete` / `D` still send to the Recycle Bin as before.
    #[test]
    fn shift_delete_maps_to_permanent_delete() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::shift(VK_DELETE.0), scope),
                Some(menu::IDM_EDIT_DELETE_PERMANENT)
            );
            assert_eq!(
                command_for(Chord::ctrl(KEY_D), scope),
                Some(menu::IDM_EDIT_DELETE_PERMANENT)
            );
            assert_eq!(
                command_for(Chord::plain(VK_DELETE.0), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
            assert_eq!(
                command_for(Chord::plain(KEY_D), scope),
                Some(menu::IDM_EDIT_DELETE)
            );
        }
    }

    #[test]
    fn scope_specific_keys_differ_by_focus() {
        // I / A / T are different commands in the list and the tree.
        assert_eq!(
            command_for(Chord::plain(KEY_I), Scope::List),
            Some(menu::IDM_FILE_INFO)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_I), Scope::Tree),
            Some(menu::IDM_TREE_INFO)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_A), Scope::List),
            Some(menu::IDM_FILE_PROPERTIES)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_A), Scope::Tree),
            Some(menu::IDM_TREE_ATTRIBUTES)
        );
    }

    #[test]
    fn list_only_keys_are_unbound_in_tree() {
        // E / P / U / Space / Home are list-only. They are unbound in the tree (= swallowed no-op).
        for key in [KEY_E, KEY_P, KEY_U, VK_SPACE.0, VK_HOME.0] {
            assert!(command_for(Chord::plain(key), Scope::List).is_some());
            assert_eq!(command_for(Chord::plain(key), Scope::Tree), None);
        }
    }

    #[test]
    fn shift_fallback_preserves_ignored_shift() {
        // A key without a Shift-specific binding ignores shift (Shift+K = New Folder).
        assert_eq!(
            command_for(Chord::shift(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
    }

    #[test]
    fn shift_specific_bindings_win_over_fallback() {
        // The bookmark transfer is `Ctrl+K` / `Ctrl+M` (set aside from `Shift+C` / `Shift+M` in
        // #2585). It is list-only, so it does not match in the tree, and `Ctrl`+letter does not
        // fall to the bare letter, so nothing happens (`K` / `M` are not looked up).
        assert_eq!(
            command_for(Chord::ctrl(KEY_K), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_COPY)
        );
        assert_eq!(
            command_for(Chord::ctrl(KEY_M), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_MOVE)
        );
        assert_eq!(command_for(Chord::ctrl(KEY_K), Scope::Tree), None);
        assert_eq!(command_for(Chord::ctrl(KEY_M), Scope::Tree), None);
        // The no-modifier `C` / `M` remain copy / move in the tree.
        assert_eq!(
            command_for(Chord::plain(KEY_C), Scope::Tree),
            Some(menu::IDM_EDIT_COPY)
        );
        assert_eq!(
            command_for(Chord::plain(KEY_M), Scope::Tree),
            Some(menu::IDM_EDIT_MOVE)
        );
        // The case where a `Shift`-specific binding beats the fallback to the plain press is
        // checked with `Shift+Delete`.
        assert_eq!(
            command_for(Chord::shift(VK_DELETE.0), Scope::List),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
    }

    /// Open the terminal here (#1494). `Shift+F4` works in both the list and the tree, and **the
    /// plain `F4` stays free** (keeping what was returned to pass-through in #1576).
    ///
    /// A mutation that gets dragged to the plain press (rewriting `Chord::shift` to `Chord::plain`,
    /// etc.) is caught by the `None` below. The equations on the intercept side are
    /// `test_should_handle_in_list_view_shift_only_bindings` of `key_mapping` and
    /// `free_keys_are_not_intercepted_in_views` of `free_keys`.
    #[test]
    fn shift_f4_opens_the_terminal_and_leaves_plain_f4_free() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::shift(VK_F4.0), scope),
                Some(menu::IDM_TOOLS_OPEN_TERMINAL)
            );
            assert_eq!(command_for(Chord::plain(VK_F4.0), scope), None);
        }
        // `Ctrl+F4` (close the tab) remains a different command in a different lane.
        assert_eq!(
            command_for(Chord::ctrl(VK_F4.0), Scope::Any),
            Some(menu::IDM_TAB_CLOSE)
        );
    }

    /// One-key focus switch to the opposite pane (#1404). `F6` can be looked up regardless of scope
    /// and can be intercepted even while an input field has the focus
    /// (`focus_independent_command_for`). `Shift+F6` resolves to the same command through the
    /// modifier fallback (because this key has no separate `Shift`-specific assignment).
    #[test]
    fn f6_focuses_the_other_pane_from_anywhere() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F6;
        for scope in [Scope::Any, Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F6.0), scope),
                Some(menu::IDM_PANE_FOCUS_OTHER)
            );
        }
        assert_eq!(
            focus_independent_command_for(Chord::plain(VK_F6.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_OTHER)
        );
        assert_eq!(
            command_for(Chord::shift(VK_F6.0), Scope::Any),
            Some(menu::IDM_PANE_FOCUS_OTHER)
        );
    }

    /// The absolute left / right designation (#1404) has no default key, but if the user assigns it
    /// to a function key it gets through even while an input field has the focus, like `F6`. It
    /// fails when a mutation removes left / right from the allow list — without them, the
    /// statement in commands.md that "it can be assigned as the key to return from the address bar
    /// to the list" becomes false.
    #[test]
    fn user_bound_function_keys_reach_the_absolute_pane_focus() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F7, VK_F8};
        // By default they are unbound so they do not get through (no default key is handed out
        // unintentionally).
        for key in [VK_F7.0, VK_F8.0] {
            assert_eq!(
                focus_independent_command_for(Chord::plain(key), Scope::List),
                None
            );
        }
        let bound = [
            b(Chord::plain(VK_F7.0), Scope::Any, menu::IDM_PANE_FOCUS_LEFT),
            b(
                Chord::plain(VK_F8.0),
                Scope::Any,
                menu::IDM_PANE_FOCUS_RIGHT,
            ),
        ];
        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(VK_F7.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_LEFT)
        );
        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(VK_F8.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_RIGHT)
        );
    }

    /// Bulk marking by pattern (#860). `G` / `Shift+Home` are list-only and unbound in the tree.
    #[test]
    fn mark_keys_are_bound_in_the_list_scope_only() {
        for (chord, id) in [
            (Chord::plain(KEY_G), menu::IDM_MARK_PATTERN),
            (Chord::shift(VK_HOME.0), menu::IDM_MARK_INVERT),
        ] {
            assert_eq!(command_for(chord, Scope::List), Some(id));
            assert_eq!(command_for(chord, Scope::Tree), None);
        }
    }

    #[test]
    fn low_frequency_mark_commands_have_no_default_binding() {
        // The toggle of the previous pattern and the folder compare mark gave up their default keys
        // (`End` / `W`) in #1525. They are in the registry, so they can be reassigned from
        // `[keybindings]` (that is guaranteed for every command by
        // `every_registry_command_can_be_bound`). Here, as with
        // `path_copy_commands_have_no_default_binding`, only "they have not come back to the
        // default table" is checked.
        for command in [menu::IDM_MARK_PATTERN_TOGGLE, menu::IDM_COMPARE_MARK] {
            assert!(
                !BINDINGS.iter().any(|b| b.command == command),
                "the default key has come back for command {command}"
            );
        }
        // The original keys are unbound in both scopes. `W` is a letter, so in the list it is only
        // consumed and in the tree it passes through, and nothing happens in either (pinned by the
        // routing table of `handlers/`; #2348).
        for chord in [Chord::plain(VK_END.0), Chord::plain(KEY_W)] {
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(command_for(chord, scope), None);
            }
        }
    }

    /// Focusing the address bar gave up its default key `4` in #1526 and gained `Ctrl+L` in #2587.
    ///
    /// `4` is left free and not brought back (its meaning does not line up with the view modes `1`
    /// to `3`). The entry points of `Tab` cycling (#1532) and the command palette (pinned by
    /// `focus_address_bar_is_in_the_palette`) also remain.
    #[test]
    fn focus_address_bar_is_ctrl_l_not_four() {
        let chords: Vec<Chord> = BINDINGS
            .iter()
            .filter(|b| b.command == menu::IDM_OMNIBAR_EDIT)
            .map(|b| b.chord)
            .collect();
        assert_eq!(
            chords,
            vec![Chord::ctrl(KEY_L)],
            "the only default key of focus-address-bar is Ctrl+L"
        );
        // `4` is unbound in both scopes. The view modes `1` to `3` remain.
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(command_for(Chord::plain(KEY_4), scope), None);
            assert_eq!(
                command_for(Chord::plain(KEY_3), scope),
                Some(menu::IDM_VIEW_TREE)
            );
        }
    }

    /// `Shift+Home` (mark inversion) is an explicit binding. Without it, the shift fallback would
    /// drop to `Home` (toggle all marks), and the inversion would become clearing everything.
    #[test]
    fn shift_home_does_not_fall_back_to_select_all_toggle() {
        assert_eq!(
            command_for(Chord::shift(VK_HOME.0), Scope::List),
            Some(menu::IDM_MARK_INVERT)
        );
        assert_eq!(
            command_for(Chord::plain(VK_HOME.0), Scope::List),
            Some(menu::IDM_SELECT_ALL_TOGGLE)
        );
    }

    /// `End` gave up its binding in #1525, so it is not intercepted = in both the list and the tree
    /// it **returns to the control's default move to the end**. `Home` is still intercepted because
    /// the `select-all-toggle` binding remains, so first / last are asymmetric (#1379 decided to
    /// keep the `Home` side as it is. The work on first / last movement is #1390).
    #[test]
    fn end_falls_through_to_the_control_but_home_does_not() {
        assert!(!intercept_in_view(VK_END.0, Scope::List));
        assert!(intercept_in_view(VK_HOME.0, Scope::List));
    }

    /// History back / forward (#1037). `Alt+←` / `Alt+→` are focus-independent, and the
    /// no-modifier `←` / `→` stay unbound at the control's default (column movement,
    /// expand/collapse).
    #[test]
    fn alt_arrows_are_bound_to_history_navigation() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::alt(VK_LEFT.0), scope),
                Some(menu::IDM_NAV_BACK)
            );
            assert_eq!(
                command_for(Chord::alt(VK_RIGHT.0), scope),
                Some(menu::IDM_NAV_FORWARD)
            );
            assert_eq!(command_for(Chord::plain(VK_LEFT.0), scope), None);
            assert_eq!(command_for(Chord::plain(VK_RIGHT.0), scope), None);
        }
        // They are not put in the interception on the WM_KEYDOWN route (doing so would take the
        // bare ←/→ from the control). Only the Alt-combined (WM_SYSKEYDOWN) side is intercepted.
        assert!(!intercept_in_view(VK_LEFT.0, Scope::List));
        assert!(!intercept_in_view(VK_RIGHT.0, Scope::List));
        assert!(intercept_alt_in_view(VK_LEFT.0, Scope::List));
        assert!(intercept_alt_in_view(VK_RIGHT.0, Scope::List));
        // A command key without an Alt binding is not an interception target of the Alt route.
        assert!(!intercept_alt_in_view(KEY_K, Scope::List));
    }

    /// The modifier fallback **does not drop** `Alt` (#1037). Dropping it would make `Alt`+letter
    /// take the menu bar mnemonics, and `Ctrl+Alt`+letter (AltGr on international layouts) would
    /// turn into bare-letter commands too.
    #[test]
    fn alt_is_never_relaxed_away() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(command_for(Chord::alt(KEY_K), scope), None);
            assert_eq!(command_for(Chord::alt(VK_DELETE.0), scope), None);
            let ctrl_alt_k = Chord {
                key: KEY_K,
                ctrl: true,
                shift: false,
                alt: true,
            };
            assert_eq!(command_for(ctrl_alt_k, scope), None);
        }
    }

    /// Refresh (#1044). `F5` is focus-independent, and through the modifier fallback `Ctrl+F5` /
    /// `Shift+F5` also fall to the same refresh command (the same feel as Explorer). It also checks
    /// that it is an interception target (it is not allowed to pass through to the list's default).
    #[test]
    fn f5_is_bound_to_refresh_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F5.0), scope),
                Some(menu::IDM_VIEW_REFRESH)
            );
            assert_eq!(
                command_for(Chord::ctrl(VK_F5.0), scope),
                Some(menu::IDM_VIEW_REFRESH)
            );
            assert_eq!(
                command_for(Chord::shift(VK_F5.0), scope),
                Some(menu::IDM_VIEW_REFRESH)
            );
        }
        assert!(intercept_in_view(VK_F5.0, Scope::List));
    }

    /// Preview (#795 / #1531). `F3` is the same command regardless of scope, and the target is the
    /// selection of the active pane. It also checks that it is an interception target (it is not
    /// allowed to pass through to the view's default).
    #[test]
    fn f3_is_bound_to_preview_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F3.0), scope),
                Some(menu::IDM_VIEW_PREVIEW)
            );
        }
        assert!(intercept_in_view(VK_F3.0, Scope::List));
    }

    /// As a result of the preview being unified into `F3` in #1531, `F11` is neither reserved nor a
    /// default binding.
    ///
    /// If it stayed reserved it could not be picked up again in `[keybindings]`, and if the binding
    /// were kept one command would keep occupying 2 keys. The reservation check of the old
    /// implementation did not look at modifiers, so `Shift+F11` / `Ctrl+F11` were blocked as
    /// collateral too — this checks that all 3 chords became free.
    #[test]
    fn f11_is_neither_reserved_nor_bound() {
        for chord in [
            Chord::plain(VK_F11.0),
            Chord::shift(VK_F11.0),
            Chord::ctrl(VK_F11.0),
        ] {
            assert!(
                !parse::is_reserved(chord),
                "the F11 family is not reserved: {chord:?}"
            );
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(command_for(chord, scope), None);
            }
        }
        // It is unassigned, so it is on the side that passes through to the view's default (not
        // intercepted).
        assert!(!intercept_in_view(VK_F11.0, Scope::List));
    }

    /// The keyboard shortcut list (#906). `F1` is the help key common to Windows and opens the same
    /// dialog regardless of the focus. It also checks that it is an interception target (it is not
    /// allowed to pass through to the view's default).
    #[test]
    fn f1_is_bound_to_the_shortcut_help_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(VK_F1.0), scope),
                Some(menu::IDM_HELP_SHORTCUTS)
            );
        }
        assert!(intercept_in_view(VK_F1.0, Scope::List));
        // States explicitly that this is a choice that does not conflict with the `Ctrl`+letter
        // (incremental search reservation).
        assert!(!parse::is_reserved(Chord::plain(VK_F1.0)));
    }

    /// Commands that work even during text input (#906 / #1362).
    ///
    /// Only `F1` (help) and `F3` (toggling the preview) get through; other function key bindings do
    /// not. `F3` was added in #1362, because as a result of the preview itself becoming able to
    /// hold the focus, the one-way state "cannot close it while one is there" arose.
    ///
    /// [`GlobalKeyHandler`]: super::handlers::global::GlobalKeyHandler
    /// In the list / tree, the focus-independent commands of the global tier yield to the prefix of
    /// a two-stroke sequence (#1351; a point raised in the review of PR#2345). `"Shift+F1 K"`
    /// removes only the exact-match single stroke, so the default `F1` remains, and unless it
    /// yields, `Shift+F1` would become help through the modifier fallback.
    #[test]
    fn the_global_stage_yields_to_a_prefix_in_views() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "Shift+F1 K".to_string(),
                    KeybindingEntry::Command("new-folder".to_string()),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = merge::build_effective(&config).table;
        let shift_f1 = Chord::shift(VK_F1.0);
        // Precondition: a lookup that does not yield would find help through the modifier fallback.
        assert_eq!(
            focus_independent_command_for_in(&table, shift_f1, Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                focus_independent_command_in_view_of(&table, shift_f1, scope),
                None,
                "{scope:?}"
            );
            // An `F1` that is not a prefix opens in the global tier as before.
            assert_eq!(
                focus_independent_command_in_view_of(&table, Chord::plain(VK_F1.0), scope),
                Some(menu::IDM_HELP_SHORTCUTS)
            );
        }
    }

    /// Even if `F3` is rewritten on the list side only with a per-context section, the `F3`
    /// (toggling the preview) that remains on the tree side can be looked up from an input field
    /// (#1351). The side that was not rewritten is re-pointed to `Tree` rather than `Any`, so
    /// looking up with `Any` alone would make `F3` vanish from the address bar and the preview's
    /// search field, going back to the one-way state of "cannot close the pane one is in" (#1362).
    #[test]
    fn a_section_split_keeps_the_other_half_focus_independent() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        let config = AppConfig {
            keybindings: Some(
                [(
                    "list".to_string(),
                    KeybindingEntry::Section(
                        [("F3".to_string(), "refresh".to_string())]
                            .into_iter()
                            .collect(),
                    ),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = merge::build_effective(&config).table;
        let f3 = Chord::plain(VK_F3.0);
        assert_eq!(
            focus_independent_command_for_in(&table, f3, Scope::Tree),
            Some(menu::IDM_VIEW_PREVIEW),
            "F3 cannot be looked up from an input field that returns to the tree"
        );
        // The list side was rewritten to refresh (which is not focus-independent), so it is not
        // looked up in an input field.
        assert_eq!(
            focus_independent_command_for_in(&table, f3, Scope::List),
            None
        );
    }

    #[test]
    fn only_help_and_preview_are_focus_independent() {
        assert_eq!(
            focus_independent_command_for(Chord::plain(VK_F1.0), Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        assert_eq!(
            focus_independent_command_for(Chord::plain(VK_F3.0), Scope::List),
            Some(menu::IDM_VIEW_PREVIEW)
        );
        // Through the modifier fallback, Ctrl / Shift combinations also fall to the same command.
        assert_eq!(
            focus_independent_command_for(Chord::ctrl(VK_F1.0), Scope::List),
            Some(menu::IDM_HELP_SHORTCUTS)
        );
        // Other function key bindings are not on the allow list, so they do not get through
        // (refresh and edit in place do not run in an input field). **Not adding `F5` (refresh)
        // and `F2` (edit in place) is the point of this table**, and the intent is questioned again
        // here every time the allow list grows.
        for key in [VK_F2.0, VK_F5.0] {
            assert_eq!(
                focus_independent_command_for(Chord::plain(key), Scope::List),
                None
            );
        }
        // A key that produces a character does not get through even if it looks up an allow-list
        // command (the countermeasure against reassignment in #41).
        assert!(!is_function_key(KEY_K));
        assert!(!is_function_key(VK_SPACE.0));
        assert!(is_function_key(VK_F1.0));
    }

    /// The preview advance (#1408) is on the allow list, but **does not get through by default**.
    ///
    /// Following the policy of not handing out keys even when there are free ones (#1379 / #1574),
    /// it has no default binding, so `command_for` cannot look it up and gives `None`. If this
    /// becomes `Some`, a default key was handed out unintentionally.
    #[test]
    fn the_preview_advance_is_not_focus_independent_until_it_is_bound() {
        // `F11` was released from the reservation in #1531 and is still unassigned (the key
        // expected to be assigned the advance).
        for chord in [
            Chord::plain(VK_F11.0),
            Chord::shift(VK_F11.0),
            Chord::ctrl(VK_F11.0),
        ] {
            assert_eq!(focus_independent_command_for(chord, Scope::List), None);
        }
    }

    /// If the user assigns it to a function key, the advance gets through even while an input field
    /// has the focus (#1408).
    ///
    /// **This is the very meaning of "list only the mechanism".** Just adding it to the allow list
    /// does nothing, and only after writing `F11 = "preview-next"` in `[keybindings]` can one
    /// advance from the preview body, the search bar and the address bar. It fails when a mutation
    /// removes it from the allow list.
    #[test]
    fn a_user_bound_function_key_reaches_the_preview_advance() {
        let bound = [
            b(Chord::plain(VK_F11.0), Scope::Any, menu::IDM_PREVIEW_NEXT),
            b(Chord::shift(VK_F11.0), Scope::Any, menu::IDM_PREVIEW_PREV),
        ];

        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(VK_F11.0), Scope::List),
            Some(menu::IDM_PREVIEW_NEXT)
        );
        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::shift(VK_F11.0), Scope::List),
            Some(menu::IDM_PREVIEW_PREV)
        );
    }

    /// For a user who assigned the advance to a **character key**, it does not get through (the
    /// countermeasure against reassignment in #41 applies to the advance too).
    ///
    /// If it got through, `K` could no longer be typed into the preview's search field.
    #[test]
    fn a_user_bound_letter_key_does_not_reach_the_preview_advance() {
        let bound = [b(Chord::plain(KEY_K), Scope::Any, menu::IDM_PREVIEW_NEXT)];

        assert_eq!(
            focus_independent_command_for_in(&bound, Chord::plain(KEY_K), Scope::List),
            None
        );
    }

    /// The allow-list commands exist in the default table (there is no dangling id).
    ///
    /// Those for which **a default binding is intentionally not handed out** (the advance of #1408)
    /// are stated in [`FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING`] and are left out of the count.
    /// Loosening it without making an exclusion would let "the id was written wrong" through, so it
    /// is separately checked that the excluded side also exists in the command table.
    #[test]
    fn focus_independent_commands_are_bound() {
        for &command in FOCUS_INDEPENDENT_COMMANDS {
            if FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING.contains(&command) {
                continue;
            }
            assert!(
                BINDINGS.iter().any(|b| b.command == command),
                "there is no default binding for id={command} of the allow list"
            );
        }
    }

    /// The side that hands out no default binding also **exists as a command** (#1408).
    ///
    /// The exclusion above only permits "there is no binding"; it must not permit "a typo in the
    /// id" as well.
    #[test]
    fn focus_independent_commands_without_a_binding_still_exist() {
        use crate::presentation::command_registry::COMMANDS;
        for &command in FOCUS_INDEPENDENT_WITHOUT_DEFAULT_BINDING {
            assert!(
                FOCUS_INDEPENDENT_COMMANDS.contains(&command),
                "id={command} of the exclusion table is not on the allow list"
            );
            assert!(
                COMMANDS.iter().any(|c| c.id == command),
                "there is no command for id={command} of the exclusion table"
            );
            assert!(
                !BINDINGS.iter().any(|b| b.command == command),
                "id={command} has a default binding, so remove it from the exclusion table"
            );
        }
    }

    /// A regression guard for not having used `Space` as the preview launch key (#40 -> #1531).
    /// `Space` stays the selection toggle of the AFxW / FD family, and `Shift+Space` /
    /// `Ctrl+Space` also fall there through the modifier fallback. Fails if the preview took this
    /// key.
    #[test]
    fn space_still_toggles_selection_after_preview() {
        for chord in [
            Chord::plain(VK_SPACE.0),
            Chord::shift(VK_SPACE.0),
            Chord::ctrl(VK_SPACE.0),
        ] {
            assert_eq!(
                command_for(chord, Scope::List),
                Some(menu::IDM_SELECT_TOGGLE)
            );
        }
    }

    #[test]
    fn ctrl_b_is_registered_dialog_in_both_scopes() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::ctrl(KEY_B), scope),
                Some(menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG)
            );
            assert_eq!(
                command_for(Chord::plain(KEY_L), scope),
                Some(menu::IDM_NAV_GOTO)
            );
        }
    }

    #[test]
    fn tab_ops_need_ctrl() {
        assert_eq!(
            command_for(Chord::ctrl(VK_INSERT.0), Scope::List),
            Some(menu::IDM_TAB_NEW)
        );
        // Tab operation keys without Ctrl are unbound (to the control's default). The modifier
        // fallback only drops modifiers and never adds them, so a bare Insert never mistakenly
        // looks up the Ctrl+Insert binding.
        assert_eq!(command_for(Chord::plain(VK_INSERT.0), Scope::List), None);
        assert_eq!(command_for(Chord::plain(VK_PRIOR.0), Scope::List), None);
    }

    #[test]
    fn ctrl_fallback_preserves_non_alpha_commands() {
        // The old dispatch handled non-letter command keys by vkey alone and ignored Ctrl.
        // Ctrl+Delete = delete / Ctrl+Space = selection toggle / Ctrl+Home = select all /
        // Ctrl+1 = single pane / Ctrl+\ = root are kept.
        let ctrl = |key| Chord {
            key,
            ctrl: true,
            shift: false,
            alt: false,
        };
        assert_eq!(
            command_for(ctrl(VK_DELETE.0), Scope::List),
            Some(menu::IDM_EDIT_DELETE)
        );
        assert_eq!(
            command_for(ctrl(VK_SPACE.0), Scope::List),
            Some(menu::IDM_SELECT_TOGGLE)
        );
        // `Ctrl+Home` became an exact-match binding dedicated to the cursor jump to the first item
        // in #1390, so the assertion of the modifier fallback to `Home` (select-all toggle) was
        // removed here (`edge_jump_bindings_resolve_in_list_and_tree` pins the new resolution).
        assert_eq!(
            command_for(ctrl(KEY_1), Scope::List),
            Some(menu::IDM_VIEW_SINGLE_PANE)
        );
        assert_eq!(
            command_for(ctrl(KEY_BACKSLASH), Scope::List),
            Some(menu::IDM_NAV_ROOT)
        );
        // Ctrl-specific tab operations take exact match first and do not turn into a different
        // command through the fallback.
        assert_eq!(
            command_for(ctrl(VK_INSERT.0), Scope::List),
            Some(menu::IDM_TAB_NEW)
        );
        // Ctrl+Shift also drops modifiers and reaches a binding. `Delete` has a Shift-specific
        // binding (permanent deletion, #862), so `Ctrl+Delete` with Shift dropped has no match, and
        // next `Shift+Delete` with Ctrl dropped = permanent deletion is reached. This agrees with
        // the rule that Shift means permanent deletion (Ctrl+Shift+Delete is intercepted by the OS
        // in the first place, so it is not reached on a real machine).
        let ctrl_shift_delete = Chord {
            key: VK_DELETE.0,
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            command_for(ctrl_shift_delete, Scope::List),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        // `Ctrl+Space` etc., which have no Shift binding, reach the plain command as before.
        let ctrl_shift_space = Chord {
            key: VK_SPACE.0,
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            command_for(ctrl_shift_space, Scope::List),
            Some(menu::IDM_SELECT_TOGGLE)
        );
    }

    /// Cursor jump to the first / last item (#1390). It is assigned with `Scope::Any`, so it is
    /// resolved in both List and Tree — if assigned only to `Scope::List`, the tree's `Ctrl+End`
    /// (the control's default move to the end) would stay intercepted by the Ctrl lane and be
    /// swallowed while unbound. It also checks that `Ctrl+Shift+Home` / `Ctrl+Shift+End` are
    /// resolved by exact match before the modifier fallback (mark inversion / range selection to
    /// the end).
    #[test]
    fn edge_jump_bindings_resolve_in_list_and_tree() {
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::ctrl(VK_HOME.0), scope),
                Some(menu::IDM_CURSOR_FIRST)
            );
            assert_eq!(
                command_for(Chord::ctrl(VK_END.0), scope),
                Some(menu::IDM_CURSOR_LAST)
            );
            assert_eq!(
                command_for(Chord::ctrl_shift(VK_HOME.0), scope),
                Some(menu::IDM_EXTEND_TO_FIRST)
            );
            assert_eq!(
                command_for(Chord::ctrl_shift(VK_END.0), scope),
                Some(menu::IDM_EXTEND_TO_LAST)
            );
        }
    }

    #[test]
    fn intercept_covers_command_keys_but_not_ctrl_tab_ops() {
        // Keys with a non-Ctrl binding are interception targets.
        for key in [
            KEY_K,
            KEY_D,
            KEY_C,
            KEY_A,
            KEY_I,
            KEY_E,
            KEY_Q,
            KEY_CARET,
            KEY_L,
            KEY_BACKSLASH,
            KEY_1,
            VK_SPACE.0,
            VK_HOME.0,
            VK_DELETE.0,
        ] {
            assert!(
                intercept_in_view(key, Scope::List),
                "key {key:#x} should be intercepted"
            );
        }
        // Ctrl-specific tab operation keys (bare press) are not intercepted. `End` / `W`, which
        // gave up their default keys (#1525), are not intercepted either. `End` returns to the
        // control's default (move to the end), and `W` is a letter, so in the list it is only
        // consumed and in the tree it passes through and nothing happens (there is no jump to the
        // first character, #2348). The same goes for `Z` / `Y`, which gave up Undo / Redo (#2586).
        for key in [VK_PRIOR.0, VK_NEXT.0, VK_END.0, KEY_W, KEY_Z, KEY_Y] {
            assert!(
                !intercept_in_view(key, Scope::List),
                "key {key:#x} must pass through"
            );
        }
    }

    /// Undo / Redo do not run on a plain letter (including with `Shift`) (#2586).
    ///
    /// The plain `Z` / `Y` were the source of accidents where Undo ran on a mistyped key, so they
    /// were removed. `Shift` combinations are also checked because through the modifier fallback
    /// `Shift+Z` falls to the binding of the bare `Z` — restoring the binding fails both.
    #[test]
    fn undo_redo_have_no_single_letter_default() {
        for key in [KEY_Z, KEY_Y] {
            for chord in [Chord::plain(key), Chord::shift(key)] {
                for scope in [Scope::List, Scope::Tree] {
                    let command = command_for(chord, scope);
                    assert!(
                        command != Some(menu::IDM_EDIT_UNDO)
                            && command != Some(menu::IDM_EDIT_REDO),
                        "{chord:?} ({scope:?}) resolved to Undo / Redo: {command:?}"
                    );
                }
            }
        }
    }

    /// The intercept lane for `Ctrl` combinations (#1574). It picks up only keys that have a `Ctrl`
    /// binding.
    ///
    /// The caller ([`should_handle_in_list_view`]) consults it only when `Ctrl` is pressed, so even
    /// if this is true a bare press does not lose the control's default — that asymmetry is exactly
    /// the reason it is separate from [`intercept_in_view`], so a single test checks that the two
    /// return opposite answers for the same key.
    ///
    /// [`should_handle_in_list_view`]: super::key_mapping::should_handle_in_list_view
    #[test]
    fn ctrl_lane_intercepts_ctrl_bindings_only() {
        use crate::presentation::keyboard::key_mapping;

        // The default Ctrl-specific bindings (tab operations). The bare-press lane stays false.
        for key in [VK_INSERT.0, VK_F4.0, VK_PRIOR.0, VK_NEXT.0] {
            assert!(
                intercept_ctrl_in_view(key, Scope::List),
                "key {key:#x} should be intercepted by the Ctrl lane"
            );
            assert!(
                !intercept_in_view(key, Scope::List),
                "a bare press of key {key:#x} should pass through to the control's default"
            );
        }
        // `Ctrl`+letter bindings (such as `Ctrl+K` set aside in #2585) are picked up by the Ctrl
        // lane, and a bare `K` has a separate (no-modifier) binding, so the bare-press lane stays
        // true too.
        assert!(intercept_ctrl_in_view(KEY_K, Scope::List));
        assert!(intercept_in_view(KEY_K, Scope::List));
        // A command key with only non-Ctrl bindings is outside the Ctrl lane (`Ctrl+Delete` etc.
        // fall to `Delete` through the modifier fallback, but the interception itself has already
        // been done by the non-Ctrl lane). `Home` is left out of this list because it gained
        // `Ctrl+Home` (cursor jump to the first item) in #1390
        // (`edge_jump_bindings_resolve_in_list_and_tree` looks at the resolution of the Ctrl lane).
        for key in [VK_SPACE.0, VK_DELETE.0, VK_F5.0] {
            assert!(
                !intercept_ctrl_in_view(key, Scope::List),
                "key {key:#x} has no Ctrl binding"
            );
            assert!(intercept_in_view(key, Scope::List));
        }
        // Arrows are in the pass-through set, so **regardless of the answer of the per-vkey lanes**
        // only the exact-match lane takes effect (#1575). Because they have `Ctrl+←/→` (drive
        // cycling, #1491) in addition to `Alt+←/→` (history navigation), the `Ctrl` lane returns
        // true, but the per-control handler routes them earlier with `is_pass_through_key`, so it
        // never gets there (`pass_through_keys_are_stolen_only_on_an_exact_default_binding` of
        // `handlers::{list_view,tree_view}` pins the real behavior side).
        for key in [VK_LEFT.0, VK_RIGHT.0] {
            assert!(
                key_mapping::is_pass_through_key(key),
                "key {key:#x} should be in the pass-through set (the job of the exact-match lane)"
            );
            assert!(
                !intercept_in_view(key, Scope::List),
                "arrows have no no-modifier binding"
            );
            assert!(intercept_alt_in_view(key, Scope::List));
        }
        // An unassigned key is on no lane.
        assert!(!intercept_ctrl_in_view(KEY_J, Scope::List));
        // `End` gained `Ctrl+End` (cursor jump to the last item) in #1390, so the Ctrl lane changed
        // to true. The bare `End` still passes through (the control's default move to the end,
        // #1525).
        assert!(intercept_ctrl_in_view(VK_END.0, Scope::List));
        assert!(!intercept_in_view(VK_END.0, Scope::List));
    }

    /// Drive cycling (#1491) is intercepted **only on an exact match** of `Ctrl+←` / `Ctrl+→`.
    ///
    /// This band is decided by [`intercept_exact_in_view`], so anything other than the chord as
    /// written stays at the control's default — the `←` / `→` of group display (fold / expand,
    /// #1291), the tree's collapse and the range selection of `Shift+←` are examples.
    /// `Ctrl+Shift+←` would fall to the cycling command through the modifier fallback of
    /// [`command_for`], but **it is not intercepted so it never gets there** (an asymmetry that
    /// #1575 intentionally left).
    #[test]
    fn drive_cycling_is_bound_to_ctrl_arrows_only_on_an_exact_match() {
        let ctrl_shift = |key| Chord {
            key,
            ctrl: true,
            shift: true,
            alt: false,
        };
        for scope in [Scope::List, Scope::Tree] {
            for (key, id) in [
                (VK_LEFT.0, menu::IDM_NAV_PREV_DRIVE),
                (VK_RIGHT.0, menu::IDM_NAV_NEXT_DRIVE),
            ] {
                assert_eq!(command_for(Chord::ctrl(key), scope), Some(id));
                assert!(
                    intercept_exact_in_view(Chord::ctrl(key), scope),
                    "the Ctrl tier of key {key:#x} should be intercepted"
                );
                for chord in [Chord::plain(key), Chord::shift(key), ctrl_shift(key)] {
                    assert!(
                        !intercept_exact_in_view(chord, scope),
                        "{chord:?} should pass through to the control's default"
                    );
                }
            }
        }
        // The `Alt` tier of the same keys (history navigation, #1037) has not been replaced.
        assert_eq!(
            command_for(Chord::alt(VK_LEFT.0), Scope::Any),
            Some(menu::IDM_NAV_BACK)
        );
        assert_eq!(
            command_for(Chord::alt(VK_RIGHT.0), Scope::Any),
            Some(menu::IDM_NAV_FORWARD)
        );
    }

    #[test]
    fn viewer_key_resolves_in_both_scopes() {
        // `V` is focus-independent (#855). How the target is chosen is decided by the controller
        // side from the focus.
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(KEY_V), scope),
                Some(menu::IDM_FILE_VIEW)
            );
            // `Shift+V` has no explicit binding, so it falls to `V` through the modifier fallback
            // (the same as `Shift+K` -> New Folder). The name copy of #863 lost its default key, so
            // it never splits into a different command here.
            assert_eq!(
                command_for(Chord::shift(KEY_V), scope),
                Some(menu::IDM_FILE_VIEW)
            );
        }
        // An interception target (it is not let through to the list's type-in input).
        assert!(intercept_in_view(KEY_V, Scope::List));
    }

    #[test]
    fn path_copy_commands_have_no_default_binding() {
        // Copying the path / name / folder path (#863) is for the menu and palette only.
        //
        // `V` / `Shift+V` were handed over to the viewer in #855. There is no default key, but the
        // commands are in the registry, so they can be reassigned to any chord in `[keybindings]`
        // (guaranteed by `every_registry_command_can_be_bound`). `copy-parent-path` was not listed
        // in the catalog until #1530 and could not be assigned. Here only "they have not come back
        // to the default table" is checked.
        for command in [
            menu::IDM_COPY_PATH,
            menu::IDM_COPY_NAME,
            menu::IDM_COPY_PARENT_PATH,
        ] {
            assert!(
                !BINDINGS.iter().any(|b| b.command == command),
                "the default key has come back for command {command}"
            );
        }
    }

    #[test]
    fn pane_sync_keys_resolve_in_both_scopes() {
        // O / Ctrl+O (set aside from Shift+O in #2585) are focus-independent (#869). The sync is
        // based on the active pane, and gives the same command even when the tree has the focus.
        for scope in [Scope::List, Scope::Tree] {
            assert_eq!(
                command_for(Chord::plain(KEY_O), scope),
                Some(menu::IDM_PANE_SYNC_TO_OTHER)
            );
            // The Ctrl-specific binding is settled first by exact match, and Ctrl+letter does not
            // fall to the bare O (the reverse direction).
            assert_eq!(
                command_for(Chord::ctrl(KEY_O), scope),
                Some(menu::IDM_PANE_SYNC_FROM_OTHER)
            );
        }
        // An interception target (it is not let through to the list's type-in input).
        assert!(intercept_in_view(KEY_O, Scope::List));
    }

    /// Looks up **every entry** of the default table again as a table (#895). The tests above check
    /// meaningful representative chords individually, while this guarantees for every entry that
    /// "a binding listed in the table always looks up itself". It detects an addition that layers
    /// the same chord later and shadows the earlier binding.
    #[test]
    fn every_default_binding_resolves_to_itself() {
        for bnd in BINDINGS {
            let scopes: &[Scope] = match bnd.scope {
                // A focus-independent binding gives the same command whichever of the list and the
                // tree has the focus.
                Scope::Any => &[Scope::List, Scope::Tree],
                Scope::List => &[Scope::List],
                Scope::Tree => &[Scope::Tree],
            };
            for scope in scopes {
                assert_eq!(
                    command_for(bnd.chord, *scope),
                    Some(bnd.command),
                    "default binding {:?} (scope={:?}) cannot look up itself with scope={:?}",
                    bnd.chord,
                    bnd.scope,
                    scope
                );
            }
        }
    }

    /// An unassigned chord looks up no Command and is not an interception target either (#895). If
    /// it were intercepted but dispatch had no handling, the key would be swallowed with no
    /// reaction (no-op).
    ///
    /// `F6` became the default key of `focus-other-pane` in #1404, so the representative unbound
    /// key was moved to `F7`.
    #[test]
    fn unbound_chords_fall_through_to_the_control() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DOWN, VK_F7, VK_LEFT, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
        };
        for key in [
            VK_UP.0,
            VK_DOWN.0,
            VK_LEFT.0,
            VK_RIGHT.0,
            VK_RETURN.0,
            VK_TAB.0,
            VK_BACK.0,
            VK_F7.0,
            KEY_F,
        ] {
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(
                    command_for(Chord::plain(key), scope),
                    None,
                    "key {key:#x} should be unassigned"
                );
            }
            assert!(
                !intercept_in_view(key, Scope::List),
                "key {key:#x} should be handed to the control's default without interception"
            );
        }
    }

    /// `Shift`+letter and `Ctrl+Shift`+letter are reserved for the incremental search (a regression
    /// guard for #895 / #2585). It checks for all of A-Z that the default table uses none of this
    /// area and that it cannot be assigned from the config file either. On the other hand,
    /// `Ctrl`+letter is not reserved by default and can be assigned (before #2585 it was the
    /// reverse). With a setting that explicitly has `forward = "Ctrl"`, `Ctrl`+letter is reserved
    /// as before.
    #[test]
    fn shift_alpha_is_reserved_for_incremental_search() {
        for bnd in BINDINGS {
            assert!(
                !(bnd.chord.shift && !bnd.chord.alt && (0x41..=0x5A).contains(&bnd.chord.key)),
                "the default binding {:?} takes Shift+letter / Ctrl+Shift+letter (reserved for the incremental search)",
                bnd.chord
            );
        }
        let legacy_ctrl = IncrementalSearchKeys {
            forward: Some(Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
            }),
            backward: Some(Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
            }),
        };
        for key in 0x41..=0x5Au16 {
            for ctrl in [false, true] {
                let chord = Chord {
                    key,
                    ctrl,
                    shift: true,
                    alt: false,
                };
                assert!(
                    parse::is_reserved(chord),
                    "{chord:?} should be unassignable from the config file as well"
                );
            }
            let ctrl_alpha = Chord::ctrl(key);
            assert!(
                !parse::is_reserved(ctrl_alpha),
                "{ctrl_alpha:?} is not reserved by default"
            );
            assert!(
                parse::is_reserved_with(ctrl_alpha, legacy_ctrl),
                "{ctrl_alpha:?} stays reserved with a setting that explicitly has forward = \"Ctrl\""
            );
        }
    }

    /// The 10 `Ctrl`+letter keys of §4 (#2587) of the new assignment table of #2584 each look up
    /// the command given in the table in the list and in the tree, and are intercepted by the
    /// `Ctrl` lane.
    ///
    /// It fails on any of: a mix-up of commands, a wrong scope (making `Ctrl+A` `Any` selects all
    /// in a list that is not visible when in the tree; making `Ctrl+C` `List` cannot copy tree
    /// nodes), or the deletion of a row.
    #[test]
    fn a4_ctrl_alpha_defaults_follow_the_2584_table() {
        // (key, the command looked up in the list, the command looked up in the tree)
        let cases: &[(u16, usize, Option<usize>)] = &[
            (
                KEY_C,
                menu::IDM_CLIPBOARD_COPY,
                Some(menu::IDM_CLIPBOARD_COPY),
            ),
            (
                KEY_X,
                menu::IDM_CLIPBOARD_CUT,
                Some(menu::IDM_CLIPBOARD_CUT),
            ),
            (
                KEY_V,
                menu::IDM_CLIPBOARD_PASTE,
                Some(menu::IDM_CLIPBOARD_PASTE),
            ),
            (KEY_Z, menu::IDM_EDIT_UNDO, Some(menu::IDM_EDIT_UNDO)),
            (KEY_Y, menu::IDM_EDIT_REDO, Some(menu::IDM_EDIT_REDO)),
            (KEY_A, menu::IDM_EDIT_SELECT_ALL, None),
            (KEY_L, menu::IDM_OMNIBAR_EDIT, Some(menu::IDM_OMNIBAR_EDIT)),
            (KEY_T, menu::IDM_TAB_NEW, Some(menu::IDM_TAB_NEW)),
            (KEY_W, menu::IDM_TAB_CLOSE, Some(menu::IDM_TAB_CLOSE)),
            (
                KEY_F,
                menu::IDM_OMNIBAR_SEARCH,
                Some(menu::IDM_OMNIBAR_SEARCH),
            ),
        ];
        for &(key, list, tree) in cases {
            let chord = Chord::ctrl(key);
            let name = char::from(key as u8);
            assert_eq!(
                command_for_in(BINDINGS, chord, Scope::List),
                Some(list),
                "Ctrl+{name} in the list"
            );
            assert_eq!(
                command_for_in(BINDINGS, chord, Scope::Tree),
                tree,
                "Ctrl+{name} in the tree"
            );
            for scope in [Scope::List, Scope::Tree] {
                assert!(
                    intercept_ctrl_in_view_of(BINDINGS, key, scope),
                    "Ctrl+{name} is not intercepted by the Ctrl lane of {scope:?}"
                );
            }
        }
    }

    /// #1380: the default, invalid-value fallback and collision resolution of
    /// `IncrementalSearchKeys::from_config`, and the decision conditions of `direction` (letters
    /// only, exact modifier match).
    #[test]
    fn isearch_keys_from_config_defaults_and_conflict() {
        fn isearch_cfg(forward: Option<&str>, backward: Option<&str>) -> AppConfig {
            AppConfig {
                incremental_search: Some(crate::domain::config::IncrementalSearchConfig {
                    forward: forward.map(str::to_string),
                    backward: backward.map(str::to_string),
                    match_mode: None,
                }),
                ..Default::default()
            }
        }

        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            alt: false,
        };
        let shift = Modifiers {
            ctrl: false,
            shift: true,
            alt: false,
        };

        // Unset (no section at all) -> the default. The forward direction moved from `Ctrl` to
        // `Shift` in #2585.
        let defaults = IncrementalSearchKeys::from_config(&AppConfig::default());
        assert_eq!(defaults.forward, Some(shift));
        assert_eq!(defaults.backward, Some(ctrl_shift));

        // An old config that wrote only `backward` (before #2585 forward=Ctrl was implicit). If
        // backward equals the new default forward (Shift), the old default Ctrl is applied to
        // forward and the backward direction is kept alive. It fails when the new default is
        // applied and the collision resolution below silently drops backward.
        let backward_only_shift =
            IncrementalSearchKeys::from_config(&isearch_cfg(None, Some("Shift")));
        assert_eq!(backward_only_shift.forward, Some(ctrl));
        assert_eq!(backward_only_shift.backward, Some(shift));
        // With a backward alone that does not collide with the new default, forward moves to the
        // new default.
        let backward_only_alt = IncrementalSearchKeys::from_config(&isearch_cfg(None, Some("Alt")));
        assert_eq!(backward_only_alt.forward, Some(shift));
        // An explicit forward = "none" is not dropped to the old default (it is different from not
        // having written it).
        let none_and_shift =
            IncrementalSearchKeys::from_config(&isearch_cfg(Some("none"), Some("Shift")));
        assert_eq!(none_and_shift.forward, None);
        assert_eq!(none_and_shift.backward, Some(shift));

        // A user who set `forward = "Ctrl"` explicitly is not moved to the new default; that value
        // is respected (#2585).
        let explicit_ctrl = IncrementalSearchKeys::from_config(&isearch_cfg(Some("Ctrl"), None));
        assert_eq!(explicit_ctrl.forward, Some(ctrl));
        assert_eq!(explicit_ctrl.backward, Some(ctrl_shift));

        // forward/backward are None (the section exists but has no values) -> each is the default.
        let both_unset = IncrementalSearchKeys::from_config(&isearch_cfg(None, None));
        assert_eq!(both_unset, defaults);

        // Uninterpretable values -> back to the default.
        let invalid = IncrementalSearchKeys::from_config(&isearch_cfg(Some("Win"), Some("Nope")));
        assert_eq!(invalid, defaults);

        // "none" is an explicit no assignment.
        let none_forward = IncrementalSearchKeys::from_config(&isearch_cfg(Some("none"), None));
        assert_eq!(none_forward.forward, None);
        assert_eq!(none_forward.backward, Some(ctrl_shift));

        // forward == backward -> backward is disabled.
        let conflict = IncrementalSearchKeys::from_config(&isearch_cfg(Some("Alt"), Some("Alt")));
        assert_eq!(
            conflict.forward,
            Some(Modifiers {
                ctrl: false,
                shift: false,
                alt: true
            })
        );
        assert_eq!(conflict.backward, None);

        // Both "none" -> neither has an assignment.
        let both_none = IncrementalSearchKeys::from_config(&isearch_cfg(Some("none"), Some("")));
        assert_eq!(both_none.forward, None);
        assert_eq!(both_none.backward, None);

        // direction: Shift and Ctrl+Shift are not mixed up. Non-letters give None.
        assert_eq!(
            defaults.direction(Chord::shift(KEY_F)),
            Some(SearchDirection::Forward)
        );
        assert_eq!(
            defaults.direction(Chord::ctrl(KEY_F)),
            None,
            "by default Ctrl+letter is not a trigger key (#2585)"
        );
        assert_eq!(
            defaults.direction(Chord {
                key: KEY_F,
                ctrl: true,
                shift: true,
                alt: false
            }),
            Some(SearchDirection::Backward)
        );
        // Ctrl+Alt (the AltGr band) is not an exact match of forward.
        assert_eq!(
            explicit_ctrl.direction(Chord {
                key: KEY_F,
                ctrl: true,
                shift: false,
                alt: true
            }),
            None
        );
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
        assert_eq!(defaults.direction(Chord::shift(VK_F4.0)), None);
        assert_eq!(explicit_ctrl.direction(Chord::ctrl(VK_F4.0)), None);
    }

    /// An unassigned `Ctrl`+letter does not fall to the command of the bare letter (#2585).
    ///
    /// `Ctrl`+letter was reserved for the incremental search, so the step of the modifier fallback
    /// that drops `Ctrl` had never run for letters. Now that the reservation is gone, if this is
    /// loosened `Ctrl+R` would run Rename and `Ctrl+N` would run New File. The second stroke
    /// ([`sequence_command_in`]) goes through the same sequence. As a control, it also checks that
    /// the `Ctrl` fallback for non-letters (`Ctrl+F6` -> `F6`) and the step that drops only `Shift`
    /// (`Ctrl+Shift+K` -> `Ctrl+K`) remain.
    #[test]
    fn ctrl_alpha_does_not_fall_back_to_plain_letter() {
        for (key, plain_command) in [
            (KEY_R, menu::IDM_EDIT_RENAME),
            (KEY_N, menu::IDM_FILE_NEW),
            (KEY_E, menu::IDM_FILE_EDIT),
        ] {
            assert_eq!(
                command_for_in(BINDINGS, Chord::plain(key), Scope::List),
                Some(plain_command),
                "precondition: the bare letter has a default binding"
            );
            for scope in [Scope::List, Scope::Tree] {
                assert_eq!(
                    command_for_in(BINDINGS, Chord::ctrl(key), scope),
                    None,
                    "Ctrl+{} fell to the command of the bare letter ({scope:?})",
                    char::from(key as u8)
                );
            }
        }
        assert_eq!(
            command_for_in(BINDINGS, Chord::ctrl(VK_F6.0), Scope::List),
            Some(menu::IDM_PANE_FOCUS_OTHER),
            "the Ctrl fallback for non-letters stays"
        );
        assert_eq!(
            command_for_in(BINDINGS, Chord::ctrl_shift(KEY_K), Scope::List),
            Some(menu::IDM_TRANSFER_REGISTERED_COPY),
            "the step that drops Shift stays even for Ctrl+letter (Ctrl+Shift+K -> Ctrl+K)"
        );

        // The second stroke follows the same rule. In a table with `"Shift+F1 R" = rename`,
        // `Shift+F1` -> `Ctrl+R` is not looked up.
        let prefix = Chord::shift(VK_F1.0);
        let mut table = BINDINGS.to_vec();
        table.push(Binding {
            then: Some(Chord::plain(KEY_R)),
            ..b(prefix, Scope::Any, menu::IDM_EDIT_RENAME)
        });
        assert_eq!(
            sequence_command_in(&table, prefix, Chord::plain(KEY_R), Scope::List),
            Some(menu::IDM_EDIT_RENAME)
        );
        assert_eq!(
            sequence_command_in(&table, prefix, Chord::ctrl(KEY_R), Scope::List),
            None,
            "the second-stroke Ctrl+R fell to R"
        );
    }

    /// Each binding of the default table agrees with the scope its command declares in the registry
    /// (#1530).
    ///
    /// If they disagree, writing that command name in `[keybindings]` and reassigning it would
    /// **move it to a different scope** (rewriting `I` intending the list version would work only
    /// in the tree, etc.). The successor of the old `catalog_covers_every_default_binding`; the
    /// thing matched against changed from the catalog to the registry.
    #[test]
    fn default_bindings_agree_with_the_declared_scope() {
        for bnd in BINDINGS {
            let Some(command) = command_registry::by_id(bnd.command) else {
                // The band of user-defined commands (#1344) does not appear in the default table.
                panic!(
                    "id={} of a default binding is not in the registry",
                    bnd.command
                );
            };
            assert_eq!(
                command.scope, bnd.scope,
                "'{}': the default binding scope={:?} disagrees with the registry's declared scope={:?}",
                command.name, bnd.scope, command.scope
            );
        }
    }

    /// A key can be assigned to every command of the registry (the core of #1530).
    ///
    /// Formerly only the 55 listed in `COMMAND_CATALOG` could be assigned, and 49 such as
    /// `batch-rename` / `toggle-hidden` / `open-terminal` were rejected with `None` even though
    /// the name exists. This pins that "has no default key" and "cannot be assigned" are different
    /// things.
    #[test]
    fn every_registry_command_can_be_bound() {
        for c in command_registry::COMMANDS {
            let resolved = command_for_name(c.name);
            assert_eq!(
                resolved.map(|r| r.id),
                Some(c.id),
                "'{}' does not look up itself (a key cannot be assigned)",
                c.name
            );
        }
    }

    /// Commands that were formerly not listed in the catalog are in fact assignable targets without
    /// a default key.
    ///
    /// `every_registry_command_can_be_bound` runs over every entry, so even if a representative
    /// example vanished it could not tell whether "it vanished from the registry" or "it stopped
    /// being assignable". The names cited as the source of #1530 are pinned by name.
    ///
    /// `open-terminal` was removed from here because it gained `Shift+F4` in #1494 (the side that
    /// has a default key is looked at by `shift_f4_opens_the_terminal_and_leaves_plain_f4_free`).
    #[test]
    fn commands_without_a_default_key_are_bindable() {
        for name in [
            "batch-rename",
            "toggle-hidden",
            "go-up",
            "copy-parent-path",
            "about",
        ] {
            let command = command_for_name(name).unwrap_or_else(|| panic!("'{name}' not found"));
            assert!(
                !BINDINGS.iter().any(|b| b.command == command.id),
                "'{name}' has gained a default key (the premise of this test changed)"
            );
        }
    }

    /// Every command of the registry points to an existing Command ID.
    ///
    /// `menu::ALL_MENU_IDS` is a superset of the `MENUBAR` listings ∪ the `COMMANDS` registrations
    /// ∪ the `BINDINGS` bindings, so a dangling id fails here.
    #[test]
    fn registry_entries_point_at_real_commands() {
        for c in command_registry::COMMANDS {
            assert!(
                menu::ALL_MENU_IDS.iter().any(|(_, id)| *id == c.id),
                "the Command ID of '{}', {}, is not in menu.rs",
                c.name,
                c.id
            );
        }
    }

    /// The command names written in the `[keybindings]` examples of `config.toml.example` can
    /// actually be resolved (#1530).
    ///
    /// The old `catalog_names_documented_in_example` was a cross-check against the "list of usable
    /// command names" that the example had (a handwritten copy of the catalog). Now that the
    /// assignable commands are the whole registry and the list is unified into
    /// `docs/dev/specs/operations/commands.md`, the direction is reversed, and it verifies that
    /// **the configuration examples of the example have not gone stale** (it fails when a command
    /// is renamed). That every command name is listed in commands.md is checked by
    /// `command_names_are_documented`.
    #[test]
    fn example_keybindings_resolve_to_real_commands() {
        let example = include_str!("../../../config.toml.example");
        let mut checked = 0;
        for line in example.lines() {
            // Pick up only lines of the form `# "Shift+P"     = "split"`.
            let Some((_, value)) = line.trim_start_matches(['#', ' ']).split_once('=') else {
                continue;
            };
            if !line.contains('"') || !line.trim_start().starts_with("# \"") {
                continue;
            }
            // The key side must be readable too (#1351; an example of the two-stroke `"J I"` was
            // added, so that an example with a wrong format cannot pass on the value check alone).
            // Lines of the same format also exist in `[mouse_gestures]` (`"LR"`) and
            // `[navigation.double_click]` (`"Ctrl"`).
            let key = line
                .trim_start_matches(['#', ' '])
                .split_once('=')
                .map(|(k, _)| k.trim().trim_matches('"'))
                .unwrap_or_default();
            assert!(
                parse::parse_key_sequence(key).is_ok()
                    || crate::domain::mouse_gesture::Gesture::parse(key).is_ok()
                    || parse::parse_modifiers(key).is_ok(),
                "the example key '{key}' of config.toml.example cannot be parsed"
            );
            // The value is of the form `"name"`. To extract `""` (the disabling example) correctly
            // as an empty name, cut from **just after** the opening quote to the closing quote
            // (with `trim_matches`, `""` would not become empty and would remain together with the
            // trailing comment).
            let Some(rest) = value.trim().strip_prefix('"') else {
                continue;
            };
            let Some((name, _)) = rest.split_once('"') else {
                continue;
            };
            if name.is_empty() || name == "win-merge" {
                // The disabling example ("") and the user-defined command example do not point to
                // a built-in name.
                continue;
            }
            assert!(
                command_for_name(name).is_some(),
                "the example of config.toml.example points to '{name}', which cannot be resolved (update the example too when renaming)"
            );
            checked += 1;
        }
        assert!(
            checked >= 8,
            "only {checked} configuration examples were picked up from the example (did the line format change?)"
        );
    }

    // ===== Compatibility of old command names (#1355) =====

    /// Config files from before #1355 keep working as they are. A spelling with the separators
    /// retyped is looked up too.
    #[test]
    fn deprecated_names_still_resolve() {
        for &(old, id) in DEPRECATED_COMMAND_NAMES {
            assert_eq!(
                command_for_name(old).map(|c| c.id),
                Some(id),
                "the old command name '{old}' cannot be looked up"
            );
            let hyphenated = old.replace('_', "-");
            assert_eq!(
                command_for_name(&hyphenated).map(|c| c.id),
                Some(id),
                "the old command name '{hyphenated}' cannot be looked up"
            );
        }
    }

    /// Old names must not shadow current command names / aliases.
    ///
    /// Old names are looked at only when the lookup by the current name failed, so they lose in
    /// priority order, but if a spelling collides with the current word space, "the same word in
    /// the config file and the palette points to different commands". **It looks not only at
    /// command names but also at aliases** — because an old name may itself be a current alias
    /// (there is no problem as long as it points to the same command, but since #1528 such a
    /// combination is rejected by `separator_only_renames_need_no_compatibility_entry` as
    /// "removable from the table").
    #[test]
    fn deprecated_names_do_not_shadow_current_names() {
        for &(old, id) in DEPRECATED_COMMAND_NAMES {
            let q = command_registry::normalize_word(old);
            for c in command_registry::COMMANDS {
                let hit = std::iter::once(c.name)
                    .chain(c.aliases.iter().copied())
                    .any(|w| command_registry::normalize_word(w) == q);
                assert!(
                    !hit || c.id == id,
                    "the old name '{old}' collides with the word space of a different command '{}'",
                    c.name
                );
            }
        }
    }

    /// Commands renamed in #1528 kept their old names as aliases, so the settings keep working as
    /// they are.
    ///
    /// However, only `properties` **changes what it points to** — the point of #1528 is to align
    /// the meaning of the spelling with the actual behavior, and it points to the shell properties
    /// of `I`, not the attribute change dialog of `A`.
    #[test]
    fn names_renamed_in_1528_stay_bindable() {
        for (old, id) in [
            ("shell-properties", menu::IDM_FILE_INFO),
            ("folder-info", menu::IDM_TREE_INFO),
            // The old spelling `tree_info` also keeps working (it remains in the compatibility
            // table).
            ("tree_info", menu::IDM_TREE_INFO),
            ("properties", menu::IDM_FILE_INFO),
            ("attributes", menu::IDM_FILE_PROPERTIES),
        ] {
            assert_eq!(
                command_for_name(old).map(|c| c.id),
                Some(id),
                "'{old}' cannot be looked up"
            );
        }
    }

    /// The sort commands (#1480) have no default key and are assigned by name from `[keybindings]`.
    /// It pins that the example `"Ctrl+Shift+Down" = "sort-next-role"` of the user-facing document
    /// (keyboard.md) is intercepted by the exact-match lane and resolved to that command, and does
    /// not catch the default `Ctrl+↓` (the tab list).
    #[test]
    fn sort_commands_are_bindable_by_name() {
        use crate::domain::config::{AppConfig, KeybindingEntry};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;

        for (name, id) in [
            ("sort-by-name", menu::IDM_VIEW_SORT_NAME),
            ("sort-by-size", menu::IDM_VIEW_SORT_SIZE),
            ("sort-by-modified", menu::IDM_VIEW_SORT_MODIFIED),
            ("sort-by-created", menu::IDM_VIEW_SORT_CREATED),
            ("sort-by-type", menu::IDM_VIEW_SORT_TYPE),
            ("sort-by-date-taken", menu::IDM_VIEW_SORT_DATE_TAKEN),
            ("sort-by-dimensions", menu::IDM_VIEW_SORT_DIMENSIONS),
            ("sort-by-title", menu::IDM_VIEW_SORT_TITLE),
            ("sort-by-artist", menu::IDM_VIEW_SORT_ARTIST),
            ("sort-by-album", menu::IDM_VIEW_SORT_ALBUM),
            ("sort-by-pages", menu::IDM_VIEW_SORT_PAGES),
            ("sort-ascending", menu::IDM_VIEW_SORT_ASCENDING),
            ("sort-descending", menu::IDM_VIEW_SORT_DESCENDING),
            ("sort-next-role", menu::IDM_VIEW_SORT_NEXT_ROLE),
            ("sort-prev-role", menu::IDM_VIEW_SORT_PREV_ROLE),
            ("sort-menu", menu::IDM_VIEW_SORT_MENU),
            ("sort-then-by-name", menu::IDM_VIEW_SORT_THEN_NAME),
            ("sort-then-by-size", menu::IDM_VIEW_SORT_THEN_SIZE),
            ("sort-then-by-modified", menu::IDM_VIEW_SORT_THEN_MODIFIED),
            ("sort-then-by-created", menu::IDM_VIEW_SORT_THEN_CREATED),
            ("sort-then-by-type", menu::IDM_VIEW_SORT_THEN_TYPE),
            (
                "sort-then-by-date-taken",
                menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
            ),
            (
                "sort-then-by-dimensions",
                menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
            ),
            ("sort-then-by-title", menu::IDM_VIEW_SORT_THEN_TITLE),
            ("sort-then-by-artist", menu::IDM_VIEW_SORT_THEN_ARTIST),
            ("sort-then-by-album", menu::IDM_VIEW_SORT_THEN_ALBUM),
            ("sort-then-by-pages", menu::IDM_VIEW_SORT_THEN_PAGES),
            ("sort-clear-secondary", menu::IDM_VIEW_SORT_CLEAR_SECONDARY),
        ] {
            assert_eq!(
                command_for_name(name).map(|c| c.id),
                Some(id),
                "'{name}' cannot be looked up"
            );
            assert!(
                BINDINGS.iter().all(|b| b.command != id),
                "no default key is handed out to '{name}' (#1379 principle 1)"
            );
        }

        let config = AppConfig {
            keybindings: Some(
                [(
                    "Ctrl+Shift+Down".to_string(),
                    KeybindingEntry::Command("sort-next-role".to_string()),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        };
        let table = merge::build_effective(&config).table;
        for scope in [Scope::List, Scope::Tree] {
            let chord = Chord::ctrl_shift(VK_DOWN.0);
            assert!(intercept_exact_in_view_of(&table, chord, scope));
            assert_eq!(
                command_for_in(&table, chord, scope),
                Some(menu::IDM_VIEW_SORT_NEXT_ROLE)
            );
            assert_eq!(
                command_for_in(&table, Chord::ctrl(VK_DOWN.0), scope),
                Some(menu::IDM_TAB_LIST),
                "the default Ctrl+↓ remains"
            );
        }
    }

    /// A difference only in separator characters is not put in the compatibility table
    /// ([`command_registry::by_name`] absorbs it).
    ///
    /// An old name with the same spelling as a current alias is not needed either (in #1528
    /// `by_name` came to look at aliases too, and the 2 entries `info` / `quick_look` left the
    /// table).
    #[test]
    fn separator_only_renames_need_no_compatibility_entry() {
        assert_eq!(
            command_for_name("delete_permanent").map(|c| c.id),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        assert_eq!(
            command_for_name("delete-permanent").map(|c| c.id),
            Some(menu::IDM_EDIT_DELETE_PERMANENT)
        );
        for &(old, _) in DEPRECATED_COMMAND_NAMES {
            assert!(
                command_registry::by_name(old).is_none(),
                "'{old}' can be looked up despite the different separators, so it can be removed from the compatibility table"
            );
        }
    }

    /// A command not listed in the palette (menu-only) can also be assigned a key (#1530).
    ///
    /// `in_palette` is "whether it appears as a candidate of the command palette", not whether it
    /// can be assigned. If it were repurposed as a gatekeeper of assignment, a command that can be
    /// called only from the menu, like `apply-view-props`, could never be assigned again (the old
    /// `registry_only_commands_are_not_bindable` rejected `about` on the grounds that it was not
    /// listed in the catalog).
    #[test]
    fn palette_hidden_commands_are_bindable() {
        for name in ["apply-view-props", "about"] {
            let c = command_for_name(name).unwrap_or_else(|| panic!("'{name}' not found"));
            assert!(
                !c.in_palette,
                "'{name}' has become listed in the palette (the premise changed)"
            );
            assert_eq!(c.scope, Scope::Any);
        }
    }

    #[test]
    fn no_default_binding_is_reserved() {
        // The most important invariant (#41): no chord in the default table may be a reserved key.
        // If one is, merge removes that default binding by itself at startup, and the default key
        // loses its function. Collisions from adding a condition to is_reserved or adding a key to
        // the default table are prevented mechanically here.
        for bnd in BINDINGS {
            assert!(
                !parse::is_reserved(bnd.chord),
                "the default binding {:?} is a reserved key",
                bnd.chord
            );
        }
    }

    #[test]
    fn no_key_has_both_scoped_and_any_for_same_chord() {
        // The uniqueness guarantee of command_for: a scope-specific binding and an Any binding do
        // not coexist on the same chord.
        for bs in BINDINGS {
            if bs.scope == Scope::Any {
                continue;
            }
            let clash = BINDINGS
                .iter()
                .any(|o| o.scope == Scope::Any && o.chord == bs.chord);
            assert!(
                !clash,
                "chord {:?}: a scope-specific binding and an Any binding clash",
                bs.chord
            );
        }
    }

    /// The effective table with the sections (`[keybindings.list]` / `[keybindings.tree]`) applied
    /// (#1351).
    fn table_with_sections(list: &[(&str, &str)], tree: &[(&str, &str)]) -> Vec<Binding> {
        use crate::domain::config::KeybindingEntry;
        let section = |pairs: &[(&str, &str)]| {
            KeybindingEntry::Section(
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            )
        };
        let mut map = std::collections::BTreeMap::new();
        if !list.is_empty() {
            map.insert("list".to_string(), section(list));
        }
        if !tree.is_empty() {
            map.insert("tree".to_string(), section(tree));
        }
        merge::build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        })
        .table
    }

    /// A `strict_scope` binding (`[keybindings.list]`) is not intercepted on the opposite side (the
    /// tree). If the lane stops looking at the scope, a chord with no binding in the tree is
    /// intercepted and this fails (dispatch at the forwarding destination looks at the scope and
    /// finds nothing. A letter does nothing anyway, so no difference shows on screen, but for a
    /// non-letter assignment it takes the tree side's control default).
    #[test]
    fn strict_list_binding_is_not_intercepted_in_tree() {
        let t = table_with_sections(&[("F", "toggle-hidden")], &[]);
        assert!(intercept_in_view_of(&t, KEY_F, Scope::List));
        assert!(!intercept_in_view_of(&t, KEY_F, Scope::Tree));
        // Control: F is unbound in the default table.
        assert!(!intercept_in_view_of(BINDINGS, KEY_F, Scope::List));
    }

    /// A non-strict List binding (`Space` of the default table) is intercepted in the tree as
    /// before (pinning the current behavior that swallows `Space` / `Home` in the tree).
    #[test]
    fn non_strict_list_binding_still_swallowed_in_tree() {
        assert!(
            BINDINGS
                .iter()
                .any(|b| b.chord == Chord::plain(VK_SPACE.0) && b.scope == Scope::List)
        );
        assert!(intercept_in_view_of(BINDINGS, VK_SPACE.0, Scope::Tree));
        assert!(intercept_in_view_of(BINDINGS, VK_SPACE.0, Scope::List));
    }

    /// In each of the Shift / Ctrl / Alt lanes too, strict looks at the scope, and non-strict does
    /// not.
    #[test]
    fn strict_scope_applies_to_every_intercept_lane() {
        let one = |chord: Chord, scope: Scope, strict_scope: bool| {
            vec![Binding {
                chord,
                scope,
                command: menu::IDM_DIR_NEW,
                strict_scope,
                then: None,
            }]
        };
        type Lane = fn(&[Binding], u16, Scope) -> bool;
        type MakeChord = fn(u16) -> Chord;
        let lanes: [(Lane, MakeChord); 3] = [
            (intercept_shift_in_view_of, Chord::shift),
            (intercept_ctrl_in_view_of, Chord::ctrl),
            (intercept_alt_in_view_of, Chord::alt),
        ];
        for (lane, chord) in lanes {
            let c = chord(KEY_F);
            let t = one(c, Scope::List, true);
            assert!(lane(&t, KEY_F, Scope::List));
            assert!(!lane(&t, KEY_F, Scope::Tree));
            let t = one(c, Scope::Tree, true);
            assert!(lane(&t, KEY_F, Scope::Tree));
            assert!(!lane(&t, KEY_F, Scope::List));
            // Without strict, the scope is not looked at, as before.
            let t = one(c, Scope::List, false);
            assert!(lane(&t, KEY_F, Scope::Tree));
        }
    }

    /// The effective table with only the flat `[keybindings]` layered (for the two-stroke tests).
    fn table_with_flat(entries: &[(&str, &str)]) -> Vec<Binding> {
        use crate::domain::config::KeybindingEntry;
        let map = entries
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect();
        merge::build_effective(&AppConfig {
            keybindings: Some(map),
            ..Default::default()
        })
        .table
    }

    /// The single-stroke lookup (`command_for` / `lookup_exact`) does not look at two-stroke
    /// bindings. If it did, merely assigning `X K` would make the single stroke `X` run the command
    /// of `K`.
    #[test]
    fn command_for_ignores_sequences() {
        let t = vec![Binding {
            chord: Chord::plain(KEY_X),
            scope: Scope::Any,
            command: menu::IDM_DIR_NEW,
            strict_scope: false,
            then: Some(Chord::plain(KEY_K)),
        }];
        assert_eq!(command_for_in(&t, Chord::plain(KEY_X), Scope::List), None);
        assert_eq!(lookup_exact(&t, Chord::plain(KEY_X), Scope::List), None);
        assert!(is_prefix_in(&t, Chord::plain(KEY_X), Scope::List));
        assert!(is_prefix_in(&t, Chord::plain(KEY_X), Scope::Tree));
        assert!(!is_prefix_in(&t, Chord::shift(KEY_X), Scope::List));
        assert_eq!(
            sequence_command_in(&t, Chord::plain(KEY_X), Chord::plain(KEY_K), Scope::Tree),
            Some(menu::IDM_DIR_NEW)
        );
    }

    /// A two-stroke binding does not appear in focus_independent (the route that works in input
    /// fields) either.
    #[test]
    fn focus_independent_ignores_sequences() {
        let t = vec![Binding {
            chord: Chord::plain(VK_F1.0),
            scope: Scope::Any,
            command: menu::IDM_HELP_SHORTCUTS,
            strict_scope: false,
            then: Some(Chord::plain(KEY_K)),
        }];
        assert_eq!(
            focus_independent_command_for_in(&t, Chord::plain(VK_F1.0), Scope::List),
            None
        );
    }

    /// A prefix is intercepted by the modifier lane of the chord of the first stroke (the
    /// plain-press lane does not take it).
    #[test]
    fn prefix_is_intercepted_on_its_modifier_lane() {
        // `Shift`+letter is reserved for the incremental search, so a prefix in the `Shift` lane is
        // checked with `F8`, which is not a letter.
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_F8;
        let t = table_with_flat(&[("Shift+F8 D", "delete")]);
        assert!(intercept_shift_in_view_of(&t, VK_F8.0, Scope::List));
        assert!(!intercept_in_view_of(&t, VK_F8.0, Scope::List));
    }

    /// Even when a pass-through set key is a prefix it is intercepted by exact match, and
    /// `Shift+↑` and the like are not caught.
    #[test]
    fn pass_through_prefix_is_intercepted_exactly() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_UP;
        let t = table_with_flat(&[("Up K", "new-folder")]);
        assert!(intercept_exact_in_view_of(
            &t,
            Chord::plain(VK_UP.0),
            Scope::List
        ));
        assert!(!intercept_exact_in_view_of(
            &t,
            Chord::shift(VK_UP.0),
            Scope::List
        ));
    }

    /// The second stroke is resolved with the same modifier fallback as a single stroke (dropping
    /// Shift etc.), and only `Alt` is not dropped.
    #[test]
    fn sequence_command_resolves_with_modifier_fallback_but_keeps_alt() {
        let t = table_with_flat(&[("X K", "new-folder")]);
        let x = Chord::plain(KEY_X);
        assert_eq!(
            sequence_command_in(&t, x, Chord::plain(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            sequence_command_in(&t, x, Chord::shift(KEY_K), Scope::List),
            Some(menu::IDM_DIR_NEW)
        );
        assert_eq!(
            sequence_command_in(&t, x, Chord::alt(KEY_K), Scope::List),
            None
        );
        // It cannot be looked up with a different prefix.
        assert_eq!(
            sequence_command_in(&t, Chord::plain(KEY_N), Chord::plain(KEY_K), Scope::List),
            None
        );
    }

    /// Documenting the free keys (#1381).
    ///
    /// The "Keys that are free by default" section of `docs/dev/specs/operations/keyboard.md` is
    /// the kind of list that goes stale every time the default table changes, so **the contents of
    /// the tables are matched against sets derived from the implementation**. It fails when the
    /// handwritten list drifts from the implementation.
    mod free_keys {
        use super::*;
        use crate::presentation::keyboard::key_mapping;
        use std::collections::BTreeSet;
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_TAB, VK_UP,
        };

        const DOC: &str = include_str!("../../../docs/dev/specs/operations/keyboard.md");

        /// The bands of chords to be documented (**no modifier**, **with `Shift`**,
        /// **`Ctrl`+letter**).
        ///
        /// `Ctrl`+letter (#2585) left the incremental search reservation by default
        /// (`Shift`+letter and `Ctrl+Shift`+letter became reserved) and became a band in which all
        /// 26 letters can be assigned, so it is put in the domain. `Shift`+letter is all
        /// classified as [`Class::Reserved`], but it is left in the domain to keep that fact in
        /// the table.
        ///
        /// The other `Ctrl` and `Alt` tiers have circumstances that differ band by band, and
        /// enumerating "free" per chord would not help the reader, so they are taken out of the
        /// domain and explained in prose (the "`Ctrl` tier and `Alt` tier" section of
        /// keyboard.md) — an assignment dedicated to `Ctrl` works in the lane of
        /// [`intercept_ctrl_in_view`],
        /// `Ctrl`+arrows work in the exact-match lane ([`intercept_exact_in_view`], #1575),
        /// `Alt`+letter takes the menu bar mnemonics, and so on.
        fn domain() -> Vec<Chord> {
            let keys = (0x41..=0x5Au16) // A-Z
                .chain(0x30..=0x39u16) // 0-9
                // F1-F12 (parse accepts up to F24, but this uses the range of real keys)
                .chain(VK_F1.0..=VK_F1.0 + 11)
                .chain([
                    VK_SPACE.0,
                    VK_DELETE.0,
                    VK_INSERT.0,
                    VK_HOME.0,
                    VK_END.0,
                    VK_PRIOR.0,
                    VK_NEXT.0,
                    VK_LEFT.0,
                    VK_RIGHT.0,
                    VK_UP.0,
                    VK_DOWN.0,
                    VK_TAB.0,
                    VK_RETURN.0,
                    VK_ESCAPE.0,
                    VK_BACK.0,
                ])
                // These 5 are the only symbols that can be written in a chord (`parse::key_to_vk`).
                // `=` was added in #1529 to write the default pin key of the US layout.
                .chain([KEY_BACKSLASH, KEY_COLON, KEY_CARET, KEY_SLASH, KEY_EQUAL]);
            keys.flat_map(|k| [Chord::plain(k), Chord::shift(k)])
                .chain((0x41..=0x5Au16).map(Chord::ctrl))
                .collect()
        }

        /// A chord of the domain falls into exactly one of these 4 ([`classify`] is surjective).
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Class {
            /// The default table uses it.
            Bound,
            /// [`parse::is_reserved`] rejects it (writing it in the settings gives a warning at
            /// startup).
            Reserved,
            /// There is no exact-match binding, but it falls to a different command through the
            /// modifier fallback.
            Fallback,
            /// Completely free.
            Free,
        }

        /// The decision of the pass-through set has the body ([`key_mapping::is_pass_through_key`])
        /// as its single source.
        ///
        /// `F10` is delivered by Windows as `WM_SYSKEYDOWN` as the menu bar activation key, so its
        /// route is different, and **`Shift+F10` also arrives as `WM_SYSKEYDOWN`** (`KF_ALTDOWN` is
        /// not set). In contrast to `F9` / `Shift+F9` being `WM_KEYDOWN` — confirmed by
        /// measurement.
        ///
        /// Before #1575, these were the band of "not on the reserved list, yet assigning them has
        /// no effect" (only `PageUp` / `PageDown` were reserved). Now that the exact-match lane
        /// ([`intercept_exact_in_view`]) goes through, they **can be assigned normally as free
        /// keys** = they fall into [`Class::Free`].
        use key_mapping::is_pass_through_key;

        fn classify(chord: Chord) -> Class {
            if BINDINGS.iter().any(|b| b.chord == chord) {
                Class::Bound
            } else if parse::is_reserved(chord) {
                Class::Reserved
            } else if command_for(chord, Scope::List).is_some()
                || command_for(chord, Scope::Tree).is_some()
            {
                Class::Fallback
            } else {
                Class::Free
            }
        }

        fn classified(class: Class) -> BTreeSet<String> {
            domain()
                .into_iter()
                .filter(|&c| classify(c) == class)
                .map(parse::format_chord)
                .collect()
        }

        /// Picks up, from the marker section of keyboard.md, the chords listed in the **2nd
        /// column** of the table.
        ///
        /// The column is narrowed because chords in backticks (`Alt+←` etc.) also appear in the
        /// band name of the 1st column and the description of the 3rd column. It also checks that
        /// the number picked up equals the number of elements of the set — writing the same chord
        /// on 2 rows would make it disappear on the set side and loosen the cross-check.
        fn documented(section: &str) -> BTreeSet<String> {
            let begin = format!("<!-- free-keys:{section} -->");
            let end = format!("<!-- /free-keys:{section} -->");
            let body = DOC
                .split_once(&begin)
                .unwrap_or_else(|| panic!("keyboard.md has no {begin}"))
                .1
                .split_once(&end)
                .unwrap_or_else(|| panic!("keyboard.md has no {end}"))
                .0;
            let mut set = BTreeSet::new();
            let mut listed = 0;
            for line in body.lines().filter(|l| l.trim_start().starts_with('|')) {
                let Some(cell) = line.split('|').nth(2) else {
                    continue;
                };
                // "`F` / `H`" -> ["F", "H"] (the odd-numbered segments are the contents of the
                // backticks).
                for token in cell.split('`').skip(1).step_by(2) {
                    let chord = parse::parse_chord(token).unwrap_or_else(|e| {
                        panic!("'{token}' of keyboard.md({section}) cannot be parsed: {e}")
                    });
                    set.insert(parse::format_chord(chord));
                    listed += 1;
                }
            }
            assert!(
                !set.is_empty(),
                "no chord could be picked up from the table of keyboard.md({section}) (did the table format change?)"
            );
            assert_eq!(
                set.len(),
                listed,
                "the same chord is written twice in the table of keyboard.md({section})"
            );
            set
        }

        fn assert_documented(section: &str, class: Class) {
            let documented = documented(section);
            let derived = classified(class);
            let missing: Vec<_> = derived.difference(&documented).collect();
            let extra: Vec<_> = documented.difference(&derived).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "the \"{section}\" table of keyboard.md disagrees with the reality of {class:?}\n\
                 missing from the table: {missing:?}\nonly in the table: {extra:?}"
            );
        }

        /// Every chord of the domain falls into exactly one classification (the lesson of #1544: a
        /// cross-check with an exclusion rule breaks in the form "the discarded rows silently
        /// vanish", so it is guarded by an equation in which every entry falls into a
        /// classification).
        ///
        /// [`classify`] is a chain of `else if`, so the classification itself is unique. What is
        /// checked here is **that the total of the classifications equals the domain** — writing a
        /// duplicate into `domain`, or adding a classification and forgetting to add the call of
        /// [`assert_documented`], fails here.
        #[test]
        fn every_chord_in_the_domain_is_classified() {
            let domain = domain();
            let total: usize = [Class::Bound, Class::Reserved, Class::Fallback, Class::Free]
                .into_iter()
                .map(|c| classified(c).len())
                .sum();
            let unique: BTreeSet<String> =
                domain.iter().copied().map(parse::format_chord).collect();
            assert_eq!(domain.len(), unique.len(), "domain() has a duplicate chord");
            assert_eq!(
                total,
                domain.len(),
                "the total of the classifications does not equal the domain (some chord is missing from the classifications)"
            );
        }

        /// Table 1, "Keys that are completely free".
        #[test]
        fn free_keys_are_documented() {
            assert_documented("free", Class::Free);
        }

        /// Table 2, "Keys that can be assigned but currently run a different command".
        #[test]
        fn fallback_keys_are_documented() {
            assert_documented("fallback", Class::Fallback);
        }

        /// Pass-through set keys **all appear in the document as free keys** (#1575).
        ///
        /// The equation version of the disappearance of the band "not on the reserved list, yet has
        /// no effect" (the former table 3). If even one goes back to [`Class::Reserved`] — or a
        /// default binding is added — this fails, preventing it from silently vanishing from table
        /// 1 of keyboard.md. `Ctrl` combinations are outside the domain, so only the 2 tiers, no
        /// modifier and `Shift`, are looked at.
        #[test]
        fn pass_through_keys_are_all_free() {
            let free = classified(Class::Free);
            for chord in domain().into_iter().filter(|c| is_pass_through_key(c.key)) {
                // `Tab` / `Enter` / `Backspace` are in `is_navigation_key` but are reserved by the
                // special tier.
                if parse::is_reserved(chord) {
                    continue;
                }
                assert!(
                    free.contains(&parse::format_chord(chord)),
                    "{chord:?} is not classified as a free key"
                );
            }
        }

        /// The default table does not grab a pass-through set key.
        ///
        /// If it did, that key would be intercepted only by the exact-match lane (#1575), so an
        /// asymmetry would arise by default in which **only the other modifier tiers, such as the
        /// `Shift` combination, keep the control's default**. There is also the rule of #1379, "do
        /// not hand out keys just because they are free", and every one of them is left unbound by
        /// default. Bindings with `Ctrl` / `Alt` (tab operations, history navigation) are on a
        /// separate lane and so are out of scope.
        #[test]
        fn no_default_binding_lands_on_a_pass_through_key() {
            for bnd in BINDINGS {
                if bnd.chord.ctrl || bnd.chord.alt {
                    continue;
                }
                assert!(
                    !is_pass_through_key(bnd.chord.key),
                    "the default binding {:?} is on a pass-through set key",
                    bnd.chord
                );
            }
        }

        /// A chord listed in table 1 (= completely free) is not caught by the per-control intercept
        /// check either (#1576).
        ///
        /// An equation that structurally forbids the mismatch of being written in the document as a
        /// "free key" while actually being swallowed. [`classify`] looks only at `BINDINGS` /
        /// [`parse::is_reserved`] / the modifier fallback, so if a side entry that is not derived
        /// from the table is added to [`should_handle_in_list_view`], **the classification stays
        /// [`Class::Free`] while only the real behavior changes to "no reaction"** — from #878 to
        /// #1576 `Insert` / `F4` were in that state, compensated by a note in keyboard.md.
        ///
        /// The pressing condition is aligned to "when a free key is pressed normally" (not during a
        /// search; `Shift` / `Ctrl` are pressed as the chord says). A letter during a search is
        /// intercepted by the incremental search whether it is free or bound, so looking at it here
        /// is meaningless. An unassigned `Ctrl`+letter is not intercepted (the no-modifier lane is
        /// not consulted while `Ctrl` is pressed, #2585), which supports the `Ctrl`+letter row of
        /// table 1. Pass-through set keys are branched by the per-control handler to the
        /// exact-match lane before this check (#1575), so they do not actually come here, but
        /// including them without excluding them lets a future side entry added there be caught as
        /// well.
        ///
        /// **The form in which a `Shift`-tier assignment catches the plain press as collateral
        /// (before #1494) also fails here.** If the `Shift` lane is mixed back into
        /// [`intercept_in_view`] with `Shift+F4` in the default table, the plain `F4` is
        /// intercepted while remaining listed in table 1.
        ///
        /// [`should_handle_in_list_view`]: key_mapping::should_handle_in_list_view
        #[test]
        fn free_keys_are_not_intercepted_in_views() {
            for chord in domain().into_iter().filter(|&c| classify(c) == Class::Free) {
                let is_alpha = (0x41..=0x5A).contains(&chord.key);
                for (view, intercepted) in [
                    (
                        "list",
                        key_mapping::should_handle_in_list_view(
                            chord.key,
                            chord.ctrl,
                            chord.shift,
                            false,
                            is_alpha,
                            false,
                            Scope::List,
                        ),
                    ),
                    (
                        "tree",
                        key_mapping::should_handle_in_tree_view(
                            chord.key,
                            chord.ctrl,
                            chord.shift,
                            false,
                            is_alpha,
                            false,
                        ),
                    ),
                ] {
                    assert!(
                        !intercepted,
                        "{} is documented as a free key but is intercepted in the {view}",
                        parse::format_chord(chord)
                    );
                }
            }
        }

        /// Of `Ctrl`+letter, the ones that can be assigned (`Free` or `Fallback`) are 10 (26 − 16
        /// default bindings), and their makeup matches `E G H I J N P Q R S`, which §4 of the new
        /// assignment table of #2584 said "no default key is handed out" for.
        ///
        /// The 16 default bindings are `Ctrl+K`/`M`/`D`/`B`/`O`/`U` that were set aside (#2585) and
        /// `Ctrl+A`/`C`/`F`/`L`/`T`/`V`/`W`/`X`/`Y`/`Z` handed out to high-frequency commands
        /// (#2587). They are listed split between table 1 and table 2, so looking at only one of
        /// them would not notice that the number changed. The body of keyboard.md also states this
        /// number. (The former "`Shift`+letter is 18" lost its premise altogether because
        /// `Shift`+letter all became reserved.)
        #[test]
        fn ten_ctrl_alpha_chords_remain_assignable() {
            let assignable: String = (0x41..=0x5Au16)
                .filter(|&k| matches!(classify(Chord::ctrl(k)), Class::Free | Class::Fallback))
                .map(|k| char::from(k as u8))
                .collect();
            assert_eq!(
                assignable, "EGHIJNPQRS",
                "the free Ctrl+letter keys differ from the new assignment table of #2584"
            );
            // Shift+letter is reserved for all 26 letters.
            assert!(
                (0x41..=0x5Au16)
                    .map(Chord::shift)
                    .all(|c| classify(c) == Class::Reserved),
                "Shift+letter should all be reserved"
            );
        }
    }
}
