# Keybinding Extension Guide

This explains the structure under `src/presentation/keyboard/`, how key bindings work, and the steps to add a new command.
Key input is resolved by the **chord → Command ID (`IDM_*`) binding table** (#878), and
that table can be customized with `[keybindings]` in `config.toml` (#41).

---

## Directory structure

```
src/presentation/keyboard/
├── constants.rs       # Virtual key code constants (KEY_K, KEY_C, …)
├── handler.rs         # KeyboardHandler::dispatch (entry point)
├── navigation.rs      # Special stage for Enter / Backspace / Tab / Esc (called from dispatch)
├── search.rs          # Special stage for incremental search (called from dispatch)
├── tab_ops.rs         # Implementation of tab operations
├── cheat_sheet.rs     # Content model of F1's shortcut list (#906)
├── global_hotkey.rs   # Chord interpretation and validation for the bring-to-front global hotkey (RegisterHotKey) (#1441)
├── key_mapping.rs     # Navigation key decision / interception decision (should_handle_in_list_view)
├── binding.rs         # The chord→Command ID binding table (single source) + resolution of the effective table
├── binding/
│   ├── parse.rs       # Mutual conversion between chord strings ("Ctrl+Shift+N") and Chord
│   ├── merge.rs       # Lays config [keybindings] over the default table to build the effective table (#41)
│   └── keymap_draft.rs  # Editing state of the key binding editing panel (independent of Win32, #1409)
├── handlers.rs        # KeyHandler / KeyboardStateProvider trait definitions + submodule declarations
└── handlers/          # KeyHandler implementations (front stage per focus target)
    ├── global.rs
    ├── list_view.rs
    ├── tree_view.rs
    ├── address_bar.rs
    ├── filter_input.rs    # The address bar's Filter / Search / Mark modes
    ├── command_input.rs   # The address bar's Command / Tabs modes
    ├── preview.rs         # Key handling for the preview pane body / search bar (#1362)
    └── test_support.rs    # #[cfg(test)]. The recording provider and Outcome (#895)
```

(Module definitions are carried by `keyboard.rs` / `binding.rs` / `handlers.rs`, following the `module.rs` + `module/` convention.
`mod.rs` is not used.)

### Role of each file

| File | Role |
|---|---|
| `constants.rs` | Consolidates the `u16` virtual key code constants. Add new keys here. |
| `handler.rs` | `KeyboardHandler::dispatch` receives the forwarded key event, passes it in order through the special stages (address bar launch, search, Enter/Esc/Tab/Backspace), then looks up the Command ID in the binding table and calls `CommandHandler::handle` directly (#1896; sending `WM_COMMAND` back would double the exclusive reference to `&mut WindowState`). The substance of the special stages is in `search.rs` / `navigation.rs`. |
| `navigation.rs` | The special stage for `Enter` / `Backspace` / `Tab` / `Esc` (`handle_navigation`). It has the cascade of focus contexts: cooperation with each address bar mode, normalization of address input, SMB connection, canceling drag and drop, focus cycling, and so on. The cycling order of `Tab` (address bar → command bar → tree → pane group → preview; `Shift+Tab` goes the reverse way; #827 / #1532 / #1362) has `TabCycle` as its sole definition. |
| `search.rs` | The special stage for incremental search (`handle_search`), and re-jumping forward / backward. |
| `tab_ops.rs` | The actual processing of adding / closing / switching tabs. The execution target of the `Ctrl`-combined tab operation commands. |
| `binding.rs` | **The single source of key bindings.** The default table `BINDINGS`, the command name lookup `command_for_name`, the chord lookup `command_for` / the interception decisions `intercept_in_view`, `intercept_shift_in_view`, `intercept_ctrl_in_view` and `intercept_alt_in_view`, and the resolution of the effective table `init_from_config` / `table()`. The `scope` / `category` of each command is held by `command_registry` (#1530). |
| `binding/parse.rs` | Mutual conversion between chord strings and `Chord`, and the reserved key decision `is_reserved`. |
| `binding/merge.rs` | Lays `[keybindings]` of `config.toml` over the default table to build the effective binding table (`build_effective`). Validation and warnings. |
| `key_mapping.rs` | The decisions of "keys that pass through to the control default" (`is_navigation_key` / `is_tree_navigation_key`; if there is an exact-match assignment, `intercept_pass_through_key` redirects it to interception, #1575) and "whether to intercept that key as a command" (`should_handle_in_list_view`, derived from the binding table; it looks up three lanes: no modifier, `Shift` and `Ctrl`). |
| `cheat_sheet.rs` | A content model that does not touch Win32, which assembles the "category → rows" of the shortcut list dialog opened with `F1` (`IDM_HELP_SHORTCUTS`) (#906). |
| `global_hotkey.rs` | The interpretation and validation of the chord of the bring-to-front global hotkey (`RegisterHotKey`, #1441), and conversion to Win32's two representations. The set it accepts is the same parser and reserved predicate as `[keybindings]` with the condition "contains `Ctrl` or `Alt`" added. |
| `binding/keymap_draft.rs` | The editing state (`KeymapDraft`) of the key binding editing panel (#1409). It duplicates the binding table currently in effect and applies assign, delete and reset to default, and decides conflict detection and replacement. What is saved is only the difference from the default table. |
| `handlers.rs` | The trait definitions of `KeyHandler` (the common interface for key event handling) and `KeyboardStateProvider` (the injection point for focus / key state; swapped in tests). |
| `handlers/` | The front stages per focus target that implement `KeyHandler`. `KeyEventFilter` chooses one from the focus and calls it. `preview.rs` works only while the preview pane has focus, and does not take the list's keys (#1362). |

---

## Key binding resolution flow

```
WM_KEYDOWN  /  WM_SYSKEYDOWN (Alt-combined keys, #1037)
    ▼
KeyEventFilter::process_keydown   (key_event_filter.rs)  ← interception stage
    │  ⓪ Waiting for the second stroke of a two-stroke sequence (#1351): while UIState.pending_prefix is set, before
    │       the WM_SYSKEYDOWN branch, inline rename, preview search and the global stage,
    │       it looks at pending_key_action. Keystrokes to the list / tree (excluding a modifier key alone and VK_PROCESSKEY)
    │       are forwarded to dispatch, and for anything else (the address bar, etc.) the wait is released and it proceeds to normal processing.
    │  ① GlobalKeyHandler (runs first, independent of focus)
    │       binding::FOCUS_INDEPENDENT_COMMANDS (8 items such as F1; #906 and others) are looked up from the table and sent.
    │       Tab and Ctrl+tab operations are forwarded to the main window. 1-3 (display modes) are also forwarded,
    │       but only when the message comes from the list view. These 1-3 are a fixed condition not
    │       derived from the binding table, so when default keys are added or removed they must be followed by hand (4 was removed in #1526).
    │  ② Determine the focus target (ActiveControl) and delegate to one KeyHandler
    │       ListView / TreeView / AddressBar / FilterInput / CommandInput /
    │       Preview / PreviewFind (the preview body and search bar, #1362)
    │       Each handler sorts into three choices: "pass through / forward / consume only".
    │       The list and tree look at is_(tree_)navigation_key first, and if intercept_exact_in_view
    │       (an exact match of chord + scope, #1575) can look it up they forward, and if not they pass through.
    │       The rest are intercepted by should_handle_in_list_view (derived from the binding table).
    │       Here the lanes split by modifier, and three are looked up: intercept_in_view (no modifier),
    │       intercept_shift_in_view (only when Shift is pressed, #1494) and
    │       intercept_ctrl_in_view (only when Ctrl is pressed, #1574).
    │       The only things listed alongside outside the table are '/' ':' 'S' Esc, which the special stage actually handles, and
    │       the incremental search start keys (letter chords that binding::isearch_direction can look up,
    │       #1380) and letters during a search (the "suppress only" entries for Insert / F4 were removed in #1576).
    │  * WM_SYSKEYDOWN is passed to neither handler and is cut off before. Only the focus decision is
    │     used, and only when the list / tree has focus is it intercepted and forwarded directly
    │     (in the address bar's filter-type modes it only suppresses the Alt+Down/Up history dropdown).
    │     Keys in the pass-through set (arrows/PageUp/PageDown/F10) go to intercept_exact_in_view regardless of whether Alt is pressed,
    │     and the others go to intercept_alt_in_view only when Alt is pressed (#1575),
    │     or are the incremental search start key in a setting whose start modifier includes Alt (#1380).
    │     If it cannot be looked up, it leaves it to the default processing (menu bar activation / WM_CONTEXTMENU / the Alt menu).
    │
    │  Forwarding = send_key_event_via → WM_APP_DISPATCH(AppMessage::KeyEvent)
    ▼
KeyboardHandler::handle_app_key_event   (to handler.rs via app_messages.rs)
    │  Builds a KeyEventContext (vkey / ctrl / shift / alt / is_tree_focused)
    │
    ▼
dispatch()  Stage 00 (waiting for the second stroke) → special stages → binding table, in this order
    │
    ├─ Stage 00: KeyPrefixController::take (window_state/key_prefix_controller.rs) takes out
    │    the pending first stroke, sorts it with pending_outcome into Cancel (Esc) / Run (the second stroke could be looked up) /
    │    Undefined (toast), and ends. It is not passed on to the single-stroke stages.
    │
    ├─ Special stages (those that do not fit a fixed chord→command. Not put in the table)
    │    ├ '/'        Launch the instant filter (#642)
    │    ├ ':'        Launch the command palette (#42)
    │    ├ letters    Incremental search (search.rs)
    │    ├ 'S'        Launch search mode (#649)
    │    └ Enter / Backspace / Tab / Esc (navigation.rs. Mode transitions and text consumption)
    │
    └─ Binding table (#878)
         Builds chord = {vkey, ctrl, shift, alt} and scope = {List, Tree},
         and looks up the Command ID with binding::command_for(chord, scope).
         A key that becomes a first stroke (binding::is_prefix) starts a wait with KeyPrefixController::begin,
         shows it in status bar Part 0, and ends (stage 3).
         If found, it calls CommandHandler::handle directly (#1896),
         and joins the five-stage dispatch of CommandHandler.
         Unbound (E/P/U and the like in the tree) is consumed only with LRESULT(0) = "swallowed".
```

**The order of the special stages matters.** `S` is an address bar launch key, but since it is a letter, unlike `/` and `:`
it is decided **after** incremental search (if placed first, the `s` typed during a search would not reach the matching term, and
search mode would start). None of `/`, `:` and `S` look at `Shift` (because `key_mapping` intercepts them with no
modifier, making them `Shift`-only would make `Shift+S` a dead key). By default `Shift`+letter is
the incremental search start key (#2585), so `Shift+S` is handled as a search start before this special stage.

`command_for` looks up an exact match in the order focus-context (scope)-specific → `Any`, and if there is none it retries, stripping modifiers
step by step (exact match → remove Shift → remove Ctrl → remove both). **It does not strip `Alt`**
(stripping it would let `Alt`+letter steal the menu bar's mnemonics). For details, see the doc comment in `binding.rs`.

### The five interception lanes

The interception decision **splits into lanes by the modifier being pressed** (only the last one splits by the target key).
Every lane is derived from the binding table, so editing `BINDINGS` is followed as is.

| Lane | Decision | Where it is looked up |
| :--- | :--- | :--- |
| No modifier | `binding::intercept_in_view` | `should_handle_in_list_view` |
| With `Shift` | `binding::intercept_shift_in_view` | Same as above (**only when `Shift` is pressed**, #1494) |
| With `Ctrl` | `binding::intercept_ctrl_in_view` | Same as above (**only when `Ctrl` is pressed**) |
| With `Alt` | `binding::intercept_alt_in_view` | `KeyEventFilter` (the `KF_ALTDOWN` side of `WM_SYSKEYDOWN`) |
| Keys in the pass-through set (**regardless of the modifier stage**) | `binding::intercept_exact_in_view` | The per-control handlers (before pass-through) and `KeyEventFilter` (all of `WM_SYSKEYDOWN`) |

Assignments originating from the `[keybindings.list]` / `[keybindings.tree]` sections (`Binding::strict_scope`) are, in the lane decision,
made to hit by `Binding::lane_applies` **only in the view of the context they were written for**. The default table and the flat
`[keybindings]` intercept in both views as before (this asymmetry is intentional, so as not to change the default behavior).
For the first stroke of a two-stroke sequence, the lane is decided by the chord of the first stroke.

The reason for splitting the lanes is **so that a modifier-only assignment does not steal a lone keypress**. If a `Ctrl` binding were mixed into the
no-modifier lane, the mere existence of `Ctrl+PageUp` (tab switching) would make a plain `PageUp`
lose the control's default page movement. Conversely, without lanes, that modifier-only assignment would not reach the key
unless the key had another binding (a hole closed in #1574. `Alt` worked from the start because it had a dedicated lane,
which made it asymmetric). The `Shift` lane was split in #1494 for the same reason — so that the default
`Shift+F4` (open terminal here) does not swallow a plain `F4`, and `F4` had just been
returned to pass-through in #1576.

**The no-modifier lane is also looked up when `Shift` is pressed.** If narrowed down this far, the modifier fallback is cut off before
interception — when only `F2` is assigned and `Shift+F2` is pressed, `command_for` could strip `Shift` and fall to `F2`,
but it passes through before reaching there. Therefore the `Shift` lane actually works
**only for keys whose plain form is free**.

The `Ctrl` lane still **does not look at `Shift` per vkey**. If only `Ctrl+Shift+F6` is assigned,
`Ctrl+F6` also becomes an interception target and is swallowed unbound (the same hole the `Shift` stage had before #1494; the default table has no `Ctrl+Shift` binding,
so it appears only when written in `[keybindings]`).

**Only the fifth is an exact match of chord + scope** (#1575). The targets are keys of the pass-through set
(arrows / `PageUp` / `PageDown` / `F10`). If a fallback were allowed here, the moment `Up` was assigned
the range selection of `Shift+↑` would be lost, and moreover since `Shift+↑` is unbound the command of `Up` would
run by fallback. For keys where the control default is itself the main body, this coarseness cannot be tolerated, so
it takes over **only when there is one entry explicitly written for the modifier being pressed and the focus**. The reserved keys
(`Tab` / `Enter` / `Backspace`) do not get mixed in because `merge` does not put reserved keys into the table.

**This lane does not split by modifier stage.** For keys in the pass-through set, the `Alt`-combined case is also
decided here rather than by the above four. If it were handed to the `Alt` lane, the promise would break only at the `Alt` stage: an assignment of `"Alt+PageUp"` would
also catch `Shift+Alt+PageUp`, and an assignment specific to the list would swallow the same key on the tree side. The default
history navigation (`Alt+←` / `Alt+→` are `Scope::Any`) can be looked up by exact match so it is unharmed, but a keystroke by way of fallback such as `Shift+Alt+←`
stops working. **What `intercept_alt_in_view` actually looks up now is
only the non-pass-through keys to which the user assigned an `Alt` combination.**

### Alt-combined keys (#1037)

`Alt`-combined keys arrive not as `WM_KEYDOWN` but as **`WM_SYSKEYDOWN`**, so they are not put on the
interception decision for `WM_KEYDOWN` (`intercept_in_view` / `intercept_ctrl_in_view` → `should_handle_in_list_view`).
Instead `KeyEventFilter` looks up `binding::intercept_alt_in_view` directly, and
forwards to the main window only when the list / tree has focus.

An intercepted message may be consumed as is (there is no need to pass it to `DefWindowProc`). The concern that "swallowing an `Alt`-combined key
would open the menu bar when `Alt` is released" has been ruled out in the running application:
Windows tracks whether the menu needs to be activated on the input queue side, and it is canceled by the keystroke of another key itself.
It does not go through `TranslateMessage` either, so the `WM_SYSCHAR` warning beep for an unsupported mnemonic does not sound.

---

## Structure of the binding table

There are two canonical sources.

- **`BINDINGS: &[Binding]` in `binding.rs`** — the default key bindings.
  `Binding { chord: Chord{key, ctrl, shift, alt}, scope, command: IDM_* }`.
- **`COMMANDS: &[Command]` in `command_registry.rs`** — the command definitions. Each command has its `scope` and
  `category` (#1530). The command names the user writes in the settings file are `Command::name`
  and `Command::aliases` (#1355 / #1528), and the lookup is done by `binding::command_for_name`
  (ignoring the separators `-` / `_` and case, looking up in the order name → alias, with old names from before #1355 accepted via
  `DEPRECATED_COMMAND_NAMES`).

`scope` is `List` / `Tree` / `Any` (independent of focus). The same key becomes a different command depending on focus only for `I` / `A` / `T` (the list versions `information`/`attributes`/`timestamp` and the tree versions
`folder-information`/`folder-attributes`/`folder-timestamp`). `I` is the shell's properties
sheet and `A` is our own attribute change dialog, and the command names were aligned with this reality in #1528.

**Every command in the registry can be assigned a key** (#1530). Whether there is a default key does not matter, and
a menu / palette-only command such as `batch-rename` can also be assigned from `[keybindings]`.
There used to be a separate table `COMMAND_CATALOG` in `binding.rs`, and only commands listed there could be
assigned (49 of the 104 in the registry could not be assigned).

That the `scope` of `BINDINGS` does not disagree with the registry's declaration is guaranteed by
`default_bindings_agree_with_the_declared_scope`.

---

## Steps to add a new command

As an example, we assign a command that "shows the hash value of the selected items" to the `H` key (`H` is a free key that appears in neither
`BINDINGS` nor `constants.rs`. Choosing an existing key would duplicate `BINDINGS`, so first
confirm that it is free).

> **This is an example for explaining the procedure.** Choosing default key bindings follows the principle of "choose by frequency of use, and do not hand out keys just because they are free"
> (#1379. See the `swap-panes` item of the [command specification](../specs/operations/commands.md#swap-pane-contents), and
> "[Conclusion of the review of reserved keys (#1351)](../specs/operations/keyboard.md#conclusion-of-the-review-of-reserved-keys-1351)" in the keyboard specification).
> Whether to add a default key to a real command is decided by this principle, not by whether a key is free. A command given no default key
> can be assigned by the user from `[keybindings]` just by being registered in the registry (the end of step 3).

### Step 1: Prepare the Command ID

Declare the `IDM_*` inside the `define_menu_ids!` block in `src/presentation/components/menu.rs`
(this is the canonical place for `IDM_*` definitions; writing a `pub const` outside the macro escapes the duplicate check).
If there is something equivalent in the existing menus/commands, reuse it. **Do not write a value** — just add one line such as
`IDM_FILE_HASH;` in a place with a close meaning, and the macro numbers in declaration order (#1158).

The reason we stopped hand-writing "maximum + 1" is that **it breaks with parallel PRs**. Each PR looks at the maximum on its own branch,
so everyone takes the same number, and each stays green on its own branch and conflicts only after merging
(in #1156, three PRs all took the same id, and CI on every branch derived from `origin/main` turned red).
With automatic numbering in declaration order, even when branches that appended in different places are merged, the values are automatically unique.

Inserting in the middle shifts the values of the following ids, but values are persisted nowhere (the `[keybindings]` of settings look up by command
**name**) and all references go through constants, so there is no effect. Writing a raw numeric literal is forbidden by
`registry_ids_are_defined_in_menu` in `command_registry`. Duplication of values itself is failed by
`menu_ids_are_unique`, and a break of the numbering scheme by `menu_ids_are_a_contiguous_block_from_base`
(#1015 / #1158. In #862, a collision with `IDM_EDIT_CUT` showed up in the running application as the malfunction of Shift+Delete).
`ids_are_unique` of `command_registry` looks only at duplicate listing in the registry.

### Step 2: Add a virtual key code constant

Add a constant to [src/presentation/keyboard/constants.rs](../../../src/presentation/keyboard/constants.rs).

```rust
pub const KEY_H: u16 = 0x48;
```

### Step 3: Register it in the binding table

Add one default assignment line to `BINDINGS` in
[src/presentation/keyboard/binding.rs](../../../src/presentation/keyboard/binding.rs).

```rust
b(Chord::plain(KEY_H), Scope::List, menu::IDM_FILE_HASH),
```

`scope` and `category` are held by the registration on the command registry (`command_registry::COMMANDS`) side, so
**registering there is needed first**. `scope` must match the default binding
(`default_bindings_agree_with_the_declared_scope`), and `category` is the heading under which this command is listed in the `F1` shortcut list
(#906). The list is generated automatically from the registry and the effective binding table, so
**assigning a key also lists it automatically** (the order within each category is the registry's declaration order).
For how to name the command, follow
[Command specification § Command Name System (Command Name / Alias / Feature Name)](../specs/operations/commands.md#command-name-system-command-name--alias--feature-name).
`config.toml.example` does not hold a list of names (it refers to `commands.md`), so no
follow-up is needed.
For a keyboard-only command that is not shown in menus or the palette, register it with `in_palette: false` / `menu_key: None`.

> **The key notation of command bar tooltips and the "…" overflow menu is derived automatically from the effective binding table
> (#2372, `command_registry::shortcut_label`).** Even if you move a key, there is no need to maintain the notation,
> and it follows reassignment in `[keybindings]` too (a leftover like when `V` was given up in #855 does not
> occur). Only keys that take effect without going through the binding table (`Backspace` of `IDM_NAV_UP`) are
> listed with a reason in `KEYS_OUTSIDE_TABLE` of `command_registry`.

When giving no default key (making it menu / command-palette only), do not put it in `BINDINGS`.
Just by being registered in the registry, **the user can assign it from `[keybindings]`** (#1530. Examples:
`batch-rename` / `copy-parent-path` / `toggle-hidden`). "Removing the default key" is not
"making it unassignable forever".

This alone is reflected in both the interception decision ([§ The five interception lanes](#the-five-interception-lanes)) and dispatch (`command_for`).
The individual registrations in `is_command_key` / `should_handle_in_list_view` / per-use
`match`es that used to be needed are unnecessary (consolidated into one place, the binding table, in #878).

> **Note: a key in the pass-through set does not take effect normally even if added to the default table (#1044).**
> For the keys listed in `is_navigation_key` / `is_tree_navigation_key` of `key_mapping.rs`,
> `ListViewKeyHandler` / `TreeViewKeyHandler` return `false` **before** the interception decision and
> let them pass through to the control default. A key listed here does not reach the three lanes (`intercept_in_view` /
> `intercept_shift_in_view` (#1494) / `intercept_ctrl_in_view`), so adding it to `BINDINGS` gives no response. In fact `F5` was
> in this state and appeared as the defect "refresh does not work" (resolved in #1044 by removing it from the pass-through set).
> **After adding a binding, also confirm that the key is not listed in the pass-through set**
> (`free_keys::no_default_binding_lands_on_a_pass_through_key` watches the default table for this).
> Conversely, keys for which you want to keep the control default (`↑`/`↓`/`PageUp`/`PageDown`, etc.) are listed here.
>
> **However, it is not "never becomes a command" (#1575).** Before pass-through there is an exact-match lane
> (`intercept_exact_in_view`), which stops passing through **only when the user writes an assignment that matches the modifier being pressed and the scope exactly**.
> `is_(tree_)navigation_key` is, precisely, the set of
> "**keys that yield unless there is an exact-match assignment**". The reason the default table must not list them here is that
> they take effect only by exact match, which creates the asymmetry that the default remains only at the other modifier stages.

### Step 4: Wire up the implementation in `CommandHandler`

Add the destination that receives `WM_COMMAND(IDM_FILE_HASH)` to the relevant submodule of `src/presentation/command_handler/`.
The branch is declared with `dispatch_commands!` (`command_handler.rs`). The actual IO is handled by
the `application/` layer.

```rust
dispatch_commands! {
    FileOpsHandler(window, state, id_val);
    menu::IDM_FILE_HASH => {
        FileOperationController::handle_file_hash(state, window);
    }
}
```

The macro adds the return of `Some(LRESULT(0))`, so do not write it in the arm. From the same input, the macro also generates
the list `HANDLED_IDS` of ids that handler processes, and `every_command_id_reaches_a_handler`
(#1197) watches that "every defined `IDM_*` reaches some handler".
**If you skip this step, `cargo test` fails** — it used to not fail, and appeared only in the running application in the form
where an item shows in the menu but nothing happens when pressed (`IDM_HELP_ABOUT` of #1183).

An id that intentionally does not fire a command (such as one listed only as a disabled item) is listed **with a reason** in
`UNDISPATCHED_ON_PURPOSE` in `command_handler/tests.rs`.

### Step 5: i18n strings / palette listing (optional)

Add strings shown to the user to the Fluent files (`assets/i18n/{en,ja}/nextfiler.ftl`) and
refer to them with `crate::fl!("...")`. Registration in `COMMANDS` of `src/presentation/command_registry.rs` is
**not optional** (in order, it is done before step 3) — because the unique command name
(#1355), the display name in the shortcut list, and the `scope` / `category` (#1530) exist only there,
and `in_palette` decides only whether to list it in the palette.

---

## Customization via the settings file (#41)

The user can override the default assignments with `[keybindings]` in `config.toml`.

```toml
[keybindings]
"F3"      = "rename"     # "chord" = "command name" (the same name as shown alongside in the palette)
"Delete"  = "delete"
"J"       = ""           # An empty string disables it
"Shift+F8" = "win-merge"  # The alias of [[user_commands]] (#1344)
```

- At startup and on OK in the settings dialog (`SettingsChanged`),
  [`binding::reload_from_config`](../../../src/presentation/keyboard/binding.rs) (`init_from_config` is
  its alias) lays config over the default table with `merge::build_effective`, and swaps the effective values (the binding table, the
  named slots of user commands, gestures, double-click, and the incremental search modifiers) as one `Runtime` into
  `RwLock<Option<Arc<Runtime>>>`.
  `command_for` and the five interception lanes look up this effective table (`BINDINGS` when uninitialized).
- For the format of chord strings, see [`config.toml.example`](../../../config.toml.example) and
  [keyboard.md](../specs/operations/keyboard.md#customizing-key-bindings-41) (#41), and for the list of command names that can be written as values, see [commands.md](../specs/operations/commands.md)
  (since #1530, **every command** is a target).
- An invalid command name, an unparsable chord, or an assignment to a reserved key is skipped with a `log::warn!`,
  and falls back to the default (startup is not prevented).
- There is no hot reload by file watching, and what was rewritten by hand is reflected by OK in the settings dialog or by restarting.
- **GUI editor (#1409)**: "Customize › Key bindings" in the settings dialog (`panel_keybindings.rs`, with adding done in
  `keybinding_edit_dialog.rs`) is the editing UI. The editing state is held by the Win32-independent `KeymapDraft`
  (`keyboard/binding/keymap_draft.rs`), and the difference from the default table is written back to `[keybindings]`
  (nothing is written if unchanged; hand-written lines that were not in effect do not remain). For the details of the encoding, see
  [keyboard.md § GUI editor](../specs/operations/keyboard.md#gui-editor-1409) (#1409).
- **Context-specific sections (#1351)**: `keybindings` is a `BTreeMap<String, KeybindingEntry>`
  (`KeybindingEntry::Command(String)` or `Section(BTreeMap<String, String>)`, `#[serde(untagged)]`).
  A flat chord is redefined in all contexts, and `[keybindings.list]` / `[keybindings.tree]` replace only that scope
  (the order of application is flat → list → tree, with the section winning). When replacing a default binding of `Any` with a section,
  it is kept by moving it to the opposite scope, and an empty value disables only that scope. Commands specific to the opposite side and
  section names other than list / tree are warned about and ignored. Section-derived bindings have `strict_scope` and
  intercept only in the view of the context they were written for.
- **Two-stroke sequences (#1351)**: you can write up to two chords separated by a space, as in `"X K"`.
  The first stroke cannot be reserved and is an exact match (no modifier fallback), the second stroke can be anything other than `Esc`,
  and has the same modifier fallback as a single stroke (`Alt` is not stripped). Bindings are handled by `Binding::then` /
  `is_prefix` / `sequence_command`, and `command_for` does not look at two-stroke bindings.
  The state is `UIState.pending_prefix` (`Cell<Option<PendingPrefix>>`), and the only writer is
  `window_state/key_prefix_controller.rs`. The wait has no timeout, and is released by
  `Esc`, a keystroke outside the list / tree, the list / tree / Home gaining focus, and deactivation.
- If a `config.toml` containing a subtable is opened with an older version, loading the whole settings fails, and
  it starts with the defaults (the original is set aside to `config.toml.invalid`).

### Naming user-defined commands (#1344)

A value that could not be looked up by a built-in command name is resolved as the `alias` of `[[user_commands]]` by
`command_registry::user_entries::find_by_alias`.

**You must not bake the registration order index (`USER_CMD_FIRST + index`) into a binding value.**
The effective table is rebuilt every time OK is pressed in the settings dialog, and registrations can be reordered, so the same index
can point to a different registration and a key silently launches a different command. So `merge::build_effective` piles the named
aliases into `Effective::user_aliases` and binds their **slot** as an
id in the `menu::USER_ALIAS_CMD_FIRST` band. The flow at the time of a keypress is as follows.

```
Key press → command_for() → USER_ALIAS_CMD_FIRST + slot
        → binding::user_command_alias(id) → "win-merge"
        → UserCommandController::run_by_alias() → resolves the index from the config at that time
```

The order of slots can change every time the table is rebuilt (`reload_from_config`), so the binding table, gestures,
double-click and the alias table are **swapped as the same version in one go** as a `Runtime` (looking up another version's alias table
would launch a different command). For the same reason, ids in the band are not carried across versions. Mouse gestures and double-click, which defer execution by posting,
resolve to an alias before posting and carry it with `AppMessage::RunUserCommandAlias`
(`gesture::run_command`).
Even if the same alias is assigned to multiple chords, there is only one slot (with separate slots, there would be multiple ids pointing to the same
command, and the return values of `command_for` could not be compared with each other).

### Design notes

- **Reserved keys**: an assignment has no effect, so `parse::is_reserved` warns. Four systems:
  (A) `/`, `:`, `S` (alone) and the incremental search start keys consumed by the special stage
  (an exact match of the modifier + letter for the forward / backward directions of `[incremental_search]`; the defaults are `Shift`+letter and
  `Ctrl+Shift`+letter, #1380 / #2585), and `Enter`/`Esc`/`Tab`/`Backspace`;
  (B) the old category (`Shift+Q`, which `GlobalKeyHandler` sent as a fixed command without going through the table.
  It was removed along with its hard-coded entry in #2585, so no key is listed in this system now); (C) `Alt+F4` and `Alt+Space`, which the OS
  uses for window operations; (D) `Ctrl+Alt`+letter (AltGr; always reserved regardless of settings).
  The substance of the decision is `parse::is_reserved_with`, which takes the start modifier as an argument, and since `merge::build_effective` runs
  before the global is initialized, it calls this directly with a value built from config. **Default** bindings that fall into the reserved band of the start modifier
  (such as `Ctrl+K` when `Ctrl` is chosen) are also removed from the effective table here. `F11` (preview) left (B) in #1531 and is unassigned by default.
  A lone `PageUp`/`PageDown` used to be reserved as the system that "per-control handlers pass through", but with
  the exact-match lane of #1575 they became assignable, and the system itself disappeared.
- **Imprints dependent on the physical layout**: `:` (`VK_OEM_1`) / `^` (`VK_OEM_7`) / `\` (`VK_OEM_5`) are
  key legends that presuppose the JIS layout. What the binding table holds is virtual key codes, so be careful about layout differences when presenting key legends in the UI/settings.
- **Different behavior of the same key by focus**: the default `I`/`A`/`T` (different commands in the list/tree) are examples of
  "the same chord being a different command in the list and tree", and since #1351 this can be reproduced by writing the same chord separately in `[keybindings.list]` and
  `[keybindings.tree]` (a flat `[keybindings]` remains one command
  in all contexts).
- **With a prefix, the default single stroke disappears** (#1351): if you write `"X K"`, the single stroke of the same first stroke
  (the default `X`, etc.) is swept away by `merge`'s `sweep_prefix_conflicts` and no longer works alone.
  We do not adopt coexistence of two-stroke and single-stroke (such as falling to the single stroke on timeout).
- **An undefined second stroke is not re-flowed to a single stroke** (#1351): it shows a toast and ends. If re-flowed,
  a typo would be executed as a different command.

---

## Notes

- **Conflict with search mode**: the meaning of letter keys changes with the state of incremental search.
  - **Not searching**: only letters that have a non-`Ctrl` binding in the binding table are intercepted and become commands
    (`S` is not a binding; the special stage launches the address bar's search mode). The remaining letters are consume-only in the list and
    pass-through in the tree, and nothing happens in either (there is no first-letter jump; #2348).
  - **During a search**: a letter with no modifier is added to the matching term (the start key is next candidate /
    previous candidate. By default `Shift`+letter is the start key, so a `Shift`-only letter is added only with a setting such as
    `forward = "Ctrl"`. A letter that includes `Ctrl` and is not a start key ends the search and is handed to the binding table. An `Alt` combination
    arrives as `WM_SYSKEYDOWN` and is not intercepted unless it is a start key or a key with an `Alt` binding, so
    the search stays on and it flows to the menu mnemonics). Since the search stage of `dispatch` (`handle_search` in `search.rs`)
    returns `Some` and consumes before the special stage of `S`, neither `S` nor a command key such as `K`
    **works as a command during this time** (`s` arrives as one character of the search term).
    When you want to use a command, end the search and then type it.
  - The incremental search start keys (by default `Shift`+letter / `Ctrl+Shift`+letter) are always reserved for search
    (start / next candidate / previous candidate) and cannot be assigned to a command
    (`parse::is_reserved`). The start modifier can be changed in `[incremental_search]`, and the decision is held in one place by
    `binding::isearch_direction` (an exact match of the modifier) (#1380).
- **Build check**: after a change, always confirm there are no errors with `cargo check` and `cargo test`
  (the consistency between the binding table and the registry declaration is verified by tests).
- **Where the tests are**: "chord × focus state → Command ID" is `chord_and_focus_resolve_to_command_id_table` in `handler.rs`,
  the lookup of the whole default table is `every_default_binding_resolves_to_itself` in `binding.rs`, and "which keys are intercepted and sent to the main window" is
  held as tables by the `*_key_routing_table` in `global.rs` / `list_view.rs` / `tree_view.rs` / `filter_input.rs` /
  `command_input.rs` under `handlers/` (#895; only `address_bar.rs` consists mainly of stateful operations such as
  history traversal, so it has individual tests rather than a table). The pass-through set is
  covered by `test_f5_is_not_a_navigation_key` and the like in `key_mapping.rs`. When you add a key, add one line to the relevant
  table.
