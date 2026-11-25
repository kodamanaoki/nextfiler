# User Command Specification

How a **user command** — an entry of `[[user_commands]]` in `config.toml` — is defined, where it
appears, how it is named, what its argument template expands to, and how it is launched (#867 and
the Issues that grew it: #1344 / #1345 / #1358 / #1440 / #1536 / #1537 / #1538 / #1734 / #1735 /
#1736 / #2395 / #2396).

A user command is either an **external program** started with arguments built from the selection
(`program`), or a **sequence of built-in commands** run in order (`steps`). Most of this document is
about the first kind; the second is in §8.

Related documents divide the rest:

| Document | What it covers |
| --- | --- |
| [Settings and Configuration §1.7](configuration.md#17-user-defined-external-commands-user_commands) | The field table of `[[user_commands]]` and the rules of reading it from `config.toml` |
| [Settings and Configuration §1.27](configuration.md#127-settings-for-user-commands-as-a-whole-user_command) | `[user_command]`, the settings that apply to all user commands |
| [Command Specification](commands.md#user-commands) | The `user-commands` command (the launcher) among the other commands |
| [Keyboard Specification](keyboard.md) | `Ctrl+U` and naming a user command from `[keybindings]` |
| [Key Bindings Guide](../../development/keybindings_guide.md#naming-user-defined-commands-1344) | The internals of the alias slot table shared by keys, gestures, double-click and the command bar |
| [Address Bar §10](../ui/address_bar.md#10-immediate-execution-of-a-user-command-on-keystroke-1538) | Launching a user command by typing its alias in the address bar |
| [List View](../ui/listview.md) / [Tree View](../ui/treeview.md) | The right-click menus that list user commands |

---

## 1. Definition

### 1.1 One entry

```toml
[[user_commands]]
name = "Compare with WinMerge"
alias = "win-merge"
program = 'C:\Program Files\WinMerge\WinMergeU.exe'
args = "$D $O"

[[user_commands]]
name = "Open image"
program = 'C:\tools\imageviewer.exe'
args = "$F"
patterns = "*.png;*.jpg"
context_menus = ["item", "tree"]

[[user_commands]]
name = "Select all and copy"
steps = ["select-all", "clipboard-copy"]
```

| Field | Role | Section |
| --- | --- | --- |
| `name` | The display name in the launcher and the right-click menus. Required | — |
| `alias` | An English word that names the entry from the palette, `[keybindings]`, gestures, double-click, the command bar and the address bar | §4 |
| `program` | The executable (a path or a name on `PATH`). Exactly one of this and `steps` | §6 |
| `args` | The argument template | §5 |
| `working_dir` | The template of the working directory | §5 |
| `patterns` | Lists the entry only for targets whose name matches | §3.2 |
| `when` | Lists the entry only for targets that match an item condition | §3.3 |
| `context_menus` | The right-click menus that list the entry: `"item"`, `"background"`, `"tree"`, `"tab"` | §2.2 |
| `per_item` | Launches once per checked item | §6.2 |
| `steps` | Built-in command names run in order instead of `program` | §8 |

The types, defaults and the leniency of reading each field are in
[configuration.md §1.7](configuration.md#17-user-defined-external-commands-user_commands). The one
setting that applies to all entries, `[user_command] confirm_threshold`, is in
[§1.27](configuration.md#127-settings-for-user-commands-as-a-whole-user_command) and is used in §6.3.

### 1.2 Which entries exist

Every route that lists, names or launches entries reads them through `AppConfig::user_commands()`
(only the settings dialog holds the raw array, §9), which keeps only **runnable**
entries (`UserCommandConfig::is_runnable`): a non-blank `name`, and exactly one of `program` and
`steps`. An entry with neither, or with both, is dropped there and appears nowhere. The settings dialog
refuses to save such an entry (§9), but a hand-edited `config.toml` can hold one, and the judgment is
kept in this one place rather than repeated by each consumer.

The **order of the array is the order of the launcher**. The index of an entry in that order is only
its position in the current settings, never its identity; how each entry point copes with that is
§2.3.

---

## 2. Where a user command appears

### 2.1 Entry points

| Entry point | What is listed or named | What it carries to the launch | Narrowed by `patterns` / `when` |
| --- | --- | --- | --- |
| Launcher: `Ctrl+U`, **Tools > User Commands...** in the menu bar, the palette's `user-commands` | Every runnable entry | The listed entry itself (§2.3) | Yes |
| Right-click menu of a list item (`"item"`) | Entries with that scope | The listed entry itself | Yes |
| Right-click menu of the list background (`"background"`) | Entries with that scope | The listed entry itself | Entries with `patterns` / `when` never appear (no target) |
| Right-click menu of the folder tree (`"tree"`, #1735) | Entries with that scope | The listed entry itself, and the clicked node as the target (§5.4) | Yes, as a place |
| Right-click menu of a tab (`"tab"`, #1734) | Entries with that scope | The listed entry itself, and the clicked tab as the target (§5.4) | Yes, as a place |
| Command palette (`:`) | Entries with an adopted alias (§4) | The alias (`PaletteTarget::UserCommand`) | No |
| `[keybindings]`, `[mouse_gestures]`, `[double_click]`, `[command_bar]` | Values that name an alias | The slot of the alias (§4.3) | No |
| Address bar, `Edit` mode, `Enter` (#1538) | The typed word, if it is an adopted alias | The alias | No |

Two places show user commands without launching them: the shortcut list (`cheat_sheet.rs`) has a row
per alias bound to a key, and the command bar draws a user command button with a terminal glyph and
uses the alias as its tooltip, accessible name and row text in the "…" menu
([toolbar.md](../ui/toolbar.md)).

**Individual entries are never placed in the menu bar.** The menu bar is built once at startup
(`menu::create_menu`), so an entry added in the settings dialog would not appear until the next
startup. The launcher and the right-click menus are built every time they open, so they cannot go
stale.

### 2.2 Right-click menus are opt-in

An entry is listed in a right-click menu only when its `context_menus` contains that scope
(`ContextMenuScope`: `item`, `background`, `tree`, `tab`). Unset or empty means the launcher only. The
entries are placed **flat at the end** of the menu, not in a submenu, because one click is the
difference from the launcher. The settings dialog shows one checkbox per scope, in the declaration
order of `ContextMenuScope::ALL`.

### 2.3 Every launch resolves to one entry from one snapshot

Every entry point ends in `UserCommandController::run_entry`, which receives **the entry itself**
and never looks it up again:

```
Launcher (open_launcher) ───────────────────────────────┐
Right-click: list item / background / tree / tab ───────┤  MenuEntries::entry_for_command_id
                                                        ├──→ run_entry(entry, MacroTarget)
[keybindings] / [command_bar] buttons                   │
          → WM_COMMAND (file_ops) ──────────────────────┤
[mouse_gestures] / [double_click] / command bar "…" menu│
          → AppMessage::RunUserCommandAlias ────────────┤  run_by_alias
Palette (omnibar_controller) ───────────────────────────┤    → entry_for_alias (one config read)
Address bar (navigation.rs) ────────────────────────────┘
```

Two forms are used, and both exist to keep one rule: **the external process that starts is the entry
the user saw or named, even if `config.toml` changes in between.** The launched program is arbitrary,
so a mix-up is not a cosmetic bug.

- **Listed menus carry the listed entries.** The launcher and the right-click menus put the entries
  they listed (`MenuEntries`) into `PopupRequest::with_data`, and the chosen id is resolved against that
  list (`entry_for_command_id`). The id in the band `menu::USER_CMD_FIRST` is the position **in the
  displayed list**, not in `config.user_commands()`. Reading the settings again after the choice would
  launch a different entry if the array was reordered with an external editor while the menu was open,
  and no range check can detect that. The id is therefore not sent through `WM_COMMAND`, which can carry
  only the number.
- **Named entry points carry the alias.** The palette candidates are a snapshot from when the palette
  opened, and the binding tables are kept until they are rebuilt (§4.3), so an index would point at
  whatever entry has moved into that position. `run_by_alias` looks the alias up in the settings of that
  moment, and `entry_for_alias` does both alias → index and index → entry from **one** read of the
  settings, so a swap between two reads cannot pick a different entry at the same index.

If an alias no longer resolves (the entry was deleted or its alias rewritten after the binding table
was built), nothing starts and a toast says so (`toast-user-command-unknown-alias`).

### 2.4 The band limit

Each listing holds at most 64 entries (`menu::USER_CMD_CAPACITY`, the band `0x2000`–`0x203F`). **The
limit is applied after narrowing** (§3): an entry that matches but sits beyond the 64th registration is
still listed, and only matching entries count toward the limit. What did not fit is stated at the end
of the launcher as a disabled row (`user-commands-truncated`), so a truncated list is not mistaken for
a complete one. (Applying the limit before narrowing, as before PR #1923, could produce a launcher with
no runnable row and silently drop matching entries from right-click menus.)

---

## 3. Narrowing where an entry is listed

### 3.1 What is narrowed and what is not

`patterns` and `when` narrow **listing** only — the launcher and the right-click menus. A launch that
names the entry (alias, `[keybindings]`, gestures, double-click, command bar, address bar) is never
narrowed: the user named that entry, and doing nothing because of the target's name could not be
explained on the screen.

Listing also **does not check whether the entry can launch**. A non-local location or a missing macro
value is reported by a toast when the entry is chosen (§6.4); removing the entry from the menu instead
would make an entry the user explicitly placed there look as if it was never registered. `patterns` and
`when` are not exceptions to this: they are conditions the user wrote, not facts about the environment.

When both are written, the entry is listed only when both match (**AND**).

### 3.2 `patterns` — the target's name (#1358)

Written with the same `NameMatcher` as the viewer's dispatch rules: `m/.../` is a regular expression,
a part containing `*` / `?` is a whole-name mask, `;` separates alternatives (OR), and anything else
is a partial match.

| Where | The name matched |
| --- | --- |
| Launcher, right-click on a list item | The cursor row (the pressed row). `..` is never a target |
| Right-click on the list background | None — an entry with `patterns` is not listed |
| Right-click on the tree | The name of the clicked node |
| Right-click on a tab | The folder name of the clicked tab |

A pattern that cannot be read (whitespace only) is treated as **no narrowing**, so a typo does not make
the entry vanish from everywhere with no clue left (`matches_target`).

The tree and tab name is the path's file name, so a node without one — a drive root (`C:\`) or a UNC
share root — has no name to match, and an entry with `patterns` is not listed there (unlike `$N`, which
falls back to the prefix, §5.4).

### 3.3 `when` — an item condition (#1736)

Written in the search token grammar of `ItemCondition` (`type:image`, `size:>1MB`, `attr:hidden`,
`after:`, name masks, and so on), parsed with `ItemCondition::parse_for_listing`
(`matches_condition`).

| Where | What must match |
| --- | --- |
| Launcher, right-click on a list item | **Every** item of the same selection set as `$MF` (the checked items, or the cursor row if none). If one does not match, the entry is not listed; neither is it when the set is empty (the cursor on `..` with nothing checked) |
| Right-click on the list background | Nothing — an entry with `when` is not listed |
| Right-click on the tree or a tab | The node or tab as a **place**: a synthetic folder item with only a name. A `when` that needs more than the name and the kind (size, dates, attributes; `reads_only_name_and_kind` is false) is not listed there, nor is a `when` with a name condition on a node that has no file name (a drive or share root). The kind is always a folder, so a tab on the root of `a.zip` does not match `type:archive` (it does match `*.zip`) |

- **Metadata conditions** (`width:`, `taken:`, `artist:`, …, #2578) are kept and evaluated with the
  values the list model has **already scanned** (by a metadata sort or grouping, the instant filter, or
  a tag auto-assignment rule). Opening a menu does not start a scan, so an item not yet scanned — and
  every tree node or tab — does not match, and the entry is not listed.
- `content:`, `empty:`, `tag:`, `in:` and `exclude:` cannot be judged at listing time and are dropped.
  If nothing is left, the condition is treated as **no narrowing**: an entry that always appears is a
  smaller accident than one that never does.
- The settings dialog refuses a `when` containing a token whose value cannot be read (`size:big`,
  `after:tomorrow`; the parser would silently discard it and make the condition broader than written)
  and asks for confirmation before saving one that contains the dropped tokens above (§9).

### 3.4 When nothing is listed

The launcher does not open, and a toast tells which case it is
(`UserCommandController::launcher_action`):

| Case | Toast |
| --- | --- |
| No runnable entry at all | `toast-user-command-not-configured` |
| Runnable entries exist, but none matches `patterns` / `when` | `toast-user-command-none-for-target` |

The two are kept apart because the fix differs (add an entry, or fix the narrowing), and telling a user
who wrote a narrowing that "nothing is registered" would be untrue. A right-click menu with no matching
entry simply has no user command rows.

---

## 4. Aliases (#1344)

### 4.1 The word space

An entry with `alias` joins **the same word space as the built-in commands**: it is a candidate in the
palette and can be named wherever a command name is accepted (§2.1). An entry without an alias stays
in the launcher and the right-click menus only.

Whether an alias is adopted is decided in one place, `command_registry::user_entries::resolve`, which
walks `config.user_commands()` — the same list the launcher uses, so its indexes agree with the
launcher's. The palette, the binding tables, the address bar and the settings dialog's check all go
through it; deciding separately would produce "it is in the palette but the key does nothing".

| Rule | Content | Rejected as (`AliasProblem`) |
| --- | --- | --- |
| Word form | `^[a-z0-9]+(-[a-z0-9]+)*$`. Matching ignores `-` / `_` and letter case, the same as built-in names | `Malformed` |
| A built-in command or built-in alias uses the word | **The built-in wins** | `Builtin` |
| Another user command uses the word | The entry written first wins | `Duplicate` |
| The entry sits beyond the 64th runnable entry | It cannot get an id | `OutOfBand` |

The built-in wins because otherwise `copy` or `delete` could be silently replaced by an external tool,
and a mix-up of destructive operations could not be diagnosed. A rejected alias is dropped with
`log::warn!` (the palette's resolution logs it), and the entry stays usable from the launcher.

### 4.2 In the palette

An exact match on an alias ranks in the same top tier as a built-in command. The row reads
`Compare with WinMerge  —  win-merge`. User commands are not narrowed by the command context
(`CommandContext`); whether one can run depends on the macro values, and a toast gives the reason when
it cannot (§6.4).

### 4.3 Bindings follow reordering

`[keybindings]`, `[mouse_gestures]`, `[double_click]` and `[command_bar]` resolve names with the same
function (`binding::merge::resolve_target`): a built-in name first, then an alias through
`user_entries::find_by_alias`. An alias is given a **slot** in a table of alias strings
(`Effective::user_aliases`) and bound as the id `menu::USER_ALIAS_CMD_FIRST + slot` (band
`0x4000`–`0x403F`, at most 64 distinct aliases, `Scope::Any`). One alias bound to several chords or
buttons shares one slot.

The effective tables are rebuilt by `binding::reload_from_config` at startup and on OK in the settings
dialog, and are kept until then. If they held the order index, reordering the entries in the settings
dialog would make the same key launch a different command. With the slot, a key press resolves slot →
alias → the entry in the settings of that moment, so the target follows the reordering.

The order of slots can change at every rebuild, so the binding table, the gestures, the double-click
table, the command bar and the alias table are swapped together as one version, and band ids are never
carried across versions. Gestures, double-click and the command bar's "…" overflow menu (#2604), which
run later through a posted message or after a modal menu loop in which another window may rebuild the
table, resolve the alias **before posting** — the overflow menu with the table of the moment it opened
(`StatusUiController::show_command_overflow`) — and carry the string
(`AppMessage::RunUserCommandAlias`). Key presses and clicks on the command bar's own buttons arrive as
`WM_COMMAND` and are resolved in `command_handler/file_ops.rs`.

A 65th distinct alias named by these tables gets no slot: it is ignored with `log::warn!`, and that key,
gesture or button does nothing.

The settings dialog's key binding panel lists aliases from the registrations as they were when the
dialog opened; an alias added in the same session of the dialog can be bound after OK and reopening.

### 4.4 In the address bar (#1538)

Typing an adopted alias in the address bar's `Edit` mode and pressing `Enter` launches the entry
(`user_entries::address_input_command`). It requires the word form, an exact match through
`find_by_alias`, and an alias the user registered; the input is not trimmed or normalized before the
check. The conditions and their order relative to path resolution are in
[address_bar.md §10](../ui/address_bar.md#10-immediate-execution-of-a-user-command-on-keystroke-1538).

---

## 5. The argument template

### 5.1 Macros

Macros are written in `args` and `working_dir`. The table is `CommandMacro` in
`domain/user_command.rs`, and the settings dialog's explanation is built from `CommandMacro::ALL`.

| Macro | Value inserted | Ties to the item (`is_per_item`) |
| --- | --- | --- |
| `$F` | The full path of the cursor item | Yes |
| `$N` | The name of the cursor item (with extension) | Yes |
| `$D` | The current folder of the active pane | No |
| `$MF` | All checked items (the cursor item if none is checked). Expands to **one argument per item** | Yes |
| `$O` | The current folder of the opposite pane | No |
| `$OF` | The full path of the cursor item of the opposite pane (#1537) | No |
| `$OC` | The name of the cursor item of the opposite pane (with extension) | No |
| `$OX` | The name of the cursor item of the opposite pane without the extension | No |
| `$MO` | All checked items of the opposite pane (the cursor item if none is checked). One argument per item | No |
| `$I` | A string asked for in an input dialog just before launching (#1537) | No |
| `$~` | The folder of the NextFiler executable (#1537) | No |

- `$$` is a literal `$`. An unknown spelling (`$JAVA_HOME`) is passed through as text. Spellings are
  case-insensitive.
- Matching is longest match, and a macro does not match when the next character continues an
  identifier (an ASCII letter, digit or `_`): `$OF` is `$OF`, `$O F` is `$O` and ` F`. `~` does not
  continue an identifier, so `--config=$~\tools.ini` works.
- `$OX` drops what follows the last `.`; a leading dot only (`.gitignore`) or a trailing dot is not an
  extension (the same rule as Batch Rename's `split_stem_ext`). Folders follow the same rule.
- `..` is never a value of `$F` / `$N` / `$MF` / `$OF` / `$MO`: its path is the parent folder itself,
  and the external tool would act on the parent.
- **Macros work only in `args` and `working_dir`.** `program` expands environment variables only, so
  `$~\tools\x.exe` in `program` is passed as written and the launch fails.

### 5.2 Where the values come from

Only paths of the OS file system can be handed to an external process. On the list side
(`pane_macro_values`), item values (`$F` / `$N` / `$MF`) need `local_physical_source_ok` and the folder
value (`$D`) needs `local_physical_dest_ok`; the opposite pane uses the same split (`$OF` / `$OC` /
`$OX` / `$MO` against `$O`). The opposite-pane macros have a value only in the dual-pane view. In search
results (`search://`) the items are local files while the current folder is not, so `$F` has a value
and `$D` does not.

### 5.3 Environment variables and quoting

- **`%NAME%`** is expanded in the literal parts of `args`, `working_dir` and `program`, never inside a
  value a macro inserted (a file name may contain `%`). The result is not quoted; write `"%NAME%"` if it
  may contain spaces. An undefined variable stays `%NAME%`. `NAME` is non-empty and has no `%`, space or
  `$`; otherwise the `%` is a literal and reading resumes at the next `%`, so `50% %PATH%` expands `PATH`
  and `%$F%` keeps `$F` as a macro. `%%` has no escape meaning.
- **NextFiler does all the quoting** (`infrastructure/user_command_launch.rs`). The executable and every
  inserted path are quoted as one argument each; the literal parts are not, so `--input=$F` stays intact.
  Every value a macro inserts in `args` — paths, names (`$N`, `$OC`, `$OX`) and the `$I` input — is one
  quoted argument, so writing `"$F"` in the template quotes twice. An executable the user already enclosed in `"` is passed
  as it is. The working directory is not a command-line argument and is not quoted. This is the opposite
  of the viewer's `command`, which is one prefix quoted by the user.
- **When the executable is Windows Terminal** — its file name is `wt` or `wt.exe`, in any folder and
  letter case, after `%NAME%` is expanded — every `;` in an inserted value, `$I` included, is passed as
  `\;`, so `wt.exe` reads it as part of the name instead of as the separator of its subcommands (#3243;
  it splits even inside quotes, so a folder named `x;notepad` would start Notepad). A `;` in the literal
  parts or from `%NAME%` still chains subcommands. An indirect launch (`cmd /c wt …`) is not covered.

### 5.4 Launching from the tree or a tab

The target of the macros is chosen by the entry point (`MacroTarget`, which has no default so that a new
entry point must decide):

| `MacroTarget` | Entry points |
| --- | --- |
| `ActivePane` | Launcher, right-click in the list, every named entry point |
| `TreeNode` | Right-click in the tree (#1735). The node is decided by `context_menu_target` (#1742): with the mouse, the node under the pressed point; with the keyboard (`Shift+F10`), the selected node. The blank area below the rows has no node and opens a separate menu without user commands (#1752); the selected node never stands in for the pressed one ([treeview.md](../ui/treeview.md#right-click-menu)) |
| `Tab { pane_index, path }` | Right-click on a tab (#1734). The clicked tab, which need not be the active one |

A tree node or a tab is both an item and a place, so (`place_macro_values`):

| Macro | Value when launched from the tree or a tab |
| --- | --- |
| `$F` | The node / the tab's folder |
| `$N` | Its name. A drive root (`C:\`) or a UNC share root has no file name, so the prefix (`C:` / `\\server\share`) is used |
| `$D` | **The node / folder itself**, not its parent |
| `$MF` | That one node / folder |
| `$O`, `$OF`, `$OC`, `$OX`, `$MO` | The opposite pane, counted from the active pane for the tree and from **the tab's own pane** for a tab |
| `$I`, `$~` | As from the list |

- `$D` is not the parent folder, because then a folder the user did not click would become the target
  (the mix-up of #1103 / #1113).
- A tab's cursor row and checks are **not** used, although the tab's list is alive: the external tool
  would act on a selection the user could not see when right-clicking.
- A node or tab gives values only when it is an absolute `VirtualPath::Physical` path
  (`local_node_path`). Section headings (`pinned://`, `drives://`, `cloud://`), synthetic cloud roots,
  cloud folders, archive contents and the Recycle Bin give none, and an entry using those macros stops
  with the "local only" reason (§6.4). The menu itself still lists it.
- `per_item` launches once, because the target is one node.

---

## 6. Launching an external program

### 6.1 The process

`run_user_command` builds the command line and calls `CreateProcessW` directly
(`infrastructure/process_launch.rs`, shared with the viewer, the editor and Explorer). It returns as
soon as the process has started and never waits for it to end. Executable images (`.exe` / `.com`) are
supported; the settings dialog's **Browse...** filter does not offer `.bat` / `.cmd`.

### 6.2 `per_item` (#1345)

By default an entry launches **once**, with `$MF` handing all items to one process. With
`per_item = true` it launches once per item of the `$MF` set, in mark order (the order of the list); in
each launch `$F` / `$N` / `$MF` point at that one item, and every other macro stays fixed.

- It splits **only when the template uses a macro tied to the item** (`$F`, `$N`, `$MF`). An entry using
  only `$D` would otherwise start N identical processes, an accident that looks like success.
- "Serial" is the order of starting, not waiting for completion; waiting would stall the UI thread for
  the run time of the tool. Waiting for each step is what `steps` does (§8).
- If one launch fails, **the rest still start** (the user asked to run it over that list), and the
  toast reports only the first failure (`first_failure`).
- An empty split never becomes "0 launches, success": it stops as a missing `$MF` value.

### 6.3 Asking before launching: `$I` and the count confirmation

When the entry uses `$I`, or the number of launches is **at least** `[user_command] confirm_threshold`
(default 10, `0` disables), a dialog is needed. The launch is planned while `&mut WindowState` is held,
so `run_entry` posts `ModalDialogKind::UserCommandPrompt` and the dialogs open from the message
(`prompt_and_run`, #1957). The order is:

1. **The input dialog of `$I`.** Its initial value is the name of the cursor item (empty if none, or if
   the name is not valid Unicode). It is asked **once** however many times `$I` appears and even with
   `per_item`; the same value goes to every launch. Cancel launches nothing and shows no toast. OK on an
   empty field stops with a missing `$I` value.
2. **The count confirmation.** What is counted is launches, not items: `$MF` with 1,000 items is one
   process and is not asked about.

### 6.4 When it does not launch

`run_action` decides, before any dialog, from **the macros actually used** in `args` and
`working_dir`; an entry that uses no macro (it only starts an application, or uses a fixed working
directory) runs wherever the user is. Each case is reported by a warning toast
(`UserCommandController::warn`); none is left silent.

| Case | Toast |
| --- | --- |
| A used macro has no value, and the side it takes its value from has no local entity open | `toast-user-command-local-only` |
| A used macro has no value although its side is local (`$O` in the single-pane view, the cursor on `..`, an empty `$I`) | `toast-user-command-missing-value` (names the macro) |
| `$MF` or `$MO` in `working_dir` points at two or more items (#2395) | `toast-user-command-multi-valued-workdir` (names the macro) |
| `CreateProcessW` failed (a typo in `program`) | `toast-user-command-failed` |
| The named alias no longer resolves (§2.3) | `toast-user-command-unknown-alias` |

- **The side is judged per missing macro** (#2396, `is_local_for`). `$F` / `$N` / `$D` / `$MF` look at
  the origin (the active pane, or the clicked node or tab); the `$O` family and `$MO` look at the
  opposite pane. On the list side both the item and the folder tests count, so search results and an
  empty folder count as local. The missing opposite pane of the single-pane view is a layout problem and
  counts as local (the toast names the macro). If any missing macro is on a non-local side, "local only"
  wins, whatever order the macros are written in.
- `$I` has no value until asked, so it is left out of this check; an empty answer is caught when the
  command line is built.
- The working-directory check runs **after** the `per_item` split, so `$MF` in `working_dir` is valid
  when each launch has one item, and it runs before the input and the count confirmation, so the user is
  not asked and then refused. It is not rejected at save time: with at most one check, with `per_item`,
  or from the tree or a tab, `$MF` is a single folder (`$MO` is not split by `per_item` and always points
  at the opposite pane's checks).
- A missing value is never filled with an empty string: the external tool would act on a different
  target (often its own current directory) instead of complaining.

---

## 7. Toasts and messages at a glance

All user command toasts are warnings and carry no "go to Settings > …" pointer: the toast width is fixed
and longer text is cut with an ellipsis (measured in #855). The i18n keys are in
`assets/i18n/*/nextfiler.ftl`: the `toast-user-command-*` family (§3.4, §6.4), `user-commands-truncated`
(§2.4), `user-command-input-title` (§6.3), `confirm-user-command-many-*` (§6.3), the
`toast-command-sequence-*` family of `steps` (§8), `user-command-step-*` (shared by a `steps` launch,
§8, and the settings dialog), and for the settings dialog `user-command-alias-*` and
`user-command-edit-*` (§9).

---

## 8. Sequences of built-in commands (#1536)

With `steps` instead of `program`, the entry runs built-in commands in order
(`window_state/command_sequence_controller.rs`). `run_entry` hands it over before any macro work.

| Rule | Content |
| --- | --- |
| What can be written | Built-in command names listed in the palette, matched like the palette and `[keybindings]` (separators and case ignored, built-in aliases accepted). User command aliases cannot be written — no recursion |
| Relation to `program` | Exactly one of them (`is_runnable`). The settings dialog also refuses `args`, `working_dir` or `per_item` together with `steps` |
| Name resolution | All at once at launch (`user_entries::resolve_steps`). If one name cannot be resolved (`StepProblem::Unknown`) or names a command that cannot run by name (`StepProblem::NotRunnable`), no step starts and a toast names the step (`user-command-step-*`, the same messages the settings dialog uses) |
| Condition to advance | The previous step has settled: (1) no job numbered after the step started is still registered (any kind, `JobManager::has_pending_since`); (2) the outcome of a generic job the step submitted is in (`record_job_submission` / `handle_file_op_complete`); (3) a modal or popup the step posted has been delivered (the `WPARAM_COUNTED_MODAL` mark of `try_post_app_message`, counted per window); (4) each pane's re-listing has been applied (`in_flight_listing`). (1) counts every kind because some commands, like `duplicate`, submit the body only after a dedicated-route job (resolving the duplicate name) |
| Condition to stop | A job fails or is canceled; the step is disabled just before it runs (`Command::enabled`); a modal closes without causing a job or another modal during its delivery — treated as a cancel, with its own toast (`toast-command-sequence-after-dialog`, "Stopped after the { $step } dialog") so it is not read as a canceled job. The modal judgment is made **per delivery** (jobs submitted and posts counted before and after), not over the whole step, so canceling a confirmation that opens after a scan job still stops the sequence. The Recycle Bin operations the shell runs inside the delivery (permanent deletion, restore, emptying; #3047) start no job, so the delivery reports what it did: it moves on when something changed or there was nothing to do (an already empty Recycle Bin), and stops on a cancel of the shell's confirmation, an error, or a step refused because another Recycle Bin operation's dialog was open (#3092). A Recycle Bin operation the user starts by hand from the menu while a step's shell dialog is open is refused as well, and since it is a counted delivery that started nothing, the sequence stops as after a canceled dialog. Handing an item to the shell (`execute`, and `edit` without `[editor] command`; #3073) is delivered the same way, because the security warning of a file with the Mark of the Web is a nested message loop: `execute` stops only on a cancel at the warning (its other failures are not shown, and it moved on past them before), `edit` stops on a cancel or a failure; an `edit` over the count gate goes through `BulkEditConfirm` instead and falls under the known limitation below. The property sheet (`information`; #3170) is delivered the same way, because the shell dispatches posted messages during the call even without a dialog: it moves on once the sheet opened and stops on a failure (after its error notification) |
| Known limitation | A modal that completes synchronously on OK, without causing a job, is also treated as a cancel |
| Concurrency | One sequence per window. Launching another `steps` entry while one runs **stops the running one and starts nothing** (`toast-command-sequence-stopped`) — the way to clear a sequence whose wait never resolves |
| What is not used | Macros, `args`, `working_dir`, `per_item`, and the right-clicked target. Each step acts on the current focus and selection |

---

## 9. Editing in the settings dialog

**External apps > User commands** (`settings_dialog/category/panel_user_commands.rs`) holds the order
and the count: add, edit, delete, and up / down, which reorder the launcher for real. The same panel
holds the field of `[user_command] confirm_threshold`. One entry is edited in
`dialogs/user_command_edit_dialog.rs`. Nothing is written until OK in the settings dialog; the panel
holds the raw array and writes it back on OK as it is, incomplete entries included (the runnable
judgment stays in `AppConfig::user_commands()`), and deleting every entry saves `user_commands = []`,
because removing the key would leave the old value.

The edit dialog's checks (`validate_and_collect`), in order:

1. `name` is required.
2. Exactly one of `program` and `steps`; the step names must resolve (`resolve_steps`).
3. A `steps` entry may not also set `args`, `working_dir` or `per_item`.
4. The alias is checked by `user_entries::validate_in_context`, which inserts the candidate at its
   position in the whole list and runs `resolve` (§4.1). Rebuilding the judgment from the other rows
   would count non-runnable rows, reject the first of two duplicates when it is the one being edited,
   and miss `OutOfBand`.
5. `when`: an unreadable value is refused; dropped tokens are confirmed with Yes / No. This comes last so
   that a Yes is not followed by a refusal for another reason. The text is saved as typed.

`patterns` is not checked: an unreadable pattern means no narrowing (§3.2), and judging it in two places
would split the convention. Empty fields are saved as absent keys, and an unchecked `per_item` is not
written as `false`.

---

## 10. Implementation files

| File | Role |
| --- | --- |
| `src/domain/config.rs` | `UserCommandConfig`, `UserCommandOptionsConfig`, `AppConfig::user_commands()`, `is_runnable` |
| `src/domain/user_command.rs` | `CommandMacro`, the template parser (`parse_template`, `macros_used`), `ContextMenuScope` and `parse_context_menus` |
| `src/infrastructure/user_command_launch.rs` | `MacroValues`, inserting values, `%NAME%`, quoting, `working_dir_conflict`, `run_user_command` |
| `src/infrastructure/process_launch.rs` | `CreateProcessW` and the Win32 quoting rules shared with other launches |
| `src/presentation/command_registry/user_entries.rs` | Adopting aliases (`resolve`, `validate_in_context`, `find_by_alias`, `address_input_command`) and resolving `steps` |
| `src/presentation/windows/window_state/user_command_controller.rs` | The launcher, `MenuEntries`, narrowing, `MacroTarget`, `run_entry` / `run_by_alias`, the launch plan and the toasts |
| `src/presentation/windows/window_state/command_sequence_controller.rs` | Running `steps` |
| `src/presentation/windows/main_window_actions.rs` | The right-click menus of the list, the tree and the tabs |
| `src/presentation/keyboard/binding.rs`, `binding/merge.rs` | The alias slots of `[keybindings]`, gestures, double-click and the command bar |
| `src/presentation/command_handler/file_ops.rs` | `WM_COMMAND` in the alias band → `run_by_alias` |
| `src/presentation/windows/window_state/status_ui_controller.rs` | The command bar's "…" overflow menu (`show_command_overflow`) → `AppMessage::RunUserCommandAlias` |
| `src/presentation/windows/window_state/omnibar_controller.rs` | Palette candidates for aliases |
| `src/presentation/keyboard/navigation.rs` | Launching from the address bar |
| `src/presentation/itemviews/item_list_view/gesture.rs` | Gestures and double-click → `AppMessage::RunUserCommandAlias` |
| `src/presentation/keyboard/cheat_sheet.rs` | Rows for aliases bound to keys |
| `src/presentation/dialogs/settings_dialog/category/panel_user_commands.rs` | The settings panel |
| `src/presentation/dialogs/user_command_edit_dialog.rs` | The edit dialog |
