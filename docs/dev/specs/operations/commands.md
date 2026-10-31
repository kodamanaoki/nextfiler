# Command Specification

This document specifies the commands available in NextFiler. Click a feature name to jump to its
detailed behavior specification.
Command identifiers (command names) and palette aliases are collected in
[Command name system](#command-name-system-command-name--alias--feature-name).
For the complete list of keyboard shortcuts, see [Keyboard Shortcuts](keyboard.md).

## Command Name System (Command Name / Alias / Feature Name)

Each command is represented by three layers (#1355). The canonical source is `COMMANDS` in
`src/presentation/command_registry.rs`; the tables in this section are copied from it.

| Layer | Definition | Count |
| :--- | :--- | :--- |
| **Command name** | A unique identifier made of English words, or of such words joined together | Exactly 1 |
| **Alias** | A short form of the command name, or a synonym | 0 or more |
| **Feature name** | The natural-language name of the feature (localized; the Fluent `cmd-*` key) | Exactly 1 |

### Naming Rules

1. **Word form** — Lowercase ASCII and digits, with words separated by hyphens
   (`^[a-z0-9]+(-[a-z0-9]+)*$`). Neither names containing spaces (`delete permanently`) nor
   run-together words (`newfolder`) are used.
2. **Word order puts the first typed word first** — The word the user types first comes first.
   For general operations the order is verb → object (`copy-path` / `find-duplicates` /
   `open-terminal`); for things named after a proper noun it is proper noun → action
   (`smb-connect` / `onedrive-login`).
3. **Abbreviations are not command names** — `cp` / `mv` / `dup` / `du` go to aliases.
4. **The word space is unique across the whole set** — No duplicate is allowed among all the words
   of command names and aliases combined. One word always refers to exactly one command. The
   comparison is made on the form with hyphens removed, so `copy-path` and `copypath` count as the
   same word.
5. **Category words are not aliases** — A word that fits several commands, such as `connect` or
   `login`, is not put in the vocabulary of any command. A partial match on command names
   (`smb-connect` / `onedrive-login` …) picks them up, so the way in through typed input is not
   lost.

Rules 4 and 5 prevent a recurrence of #1325 (`duplicate` was used for both "Find duplicate files"
and "Duplicate", so Duplicate could not be run). `command_names_are_well_formed` /
`aliases_are_globally_unique` / `command_names_are_documented` watch for this mechanically, and
adding a command name that is missing from the tables in this section makes the test fail.

### Filtering in the Palette

The command palette (`:`) matches against all three of the feature name, the command name and the
aliases, and orders the candidates by the best score. The priority is as follows:

| Rank | Kind of match | Example (query → command) |
| :---: | :--- | :--- |
| 1 | Exact match on the command name | `duplicate` → Duplicate |
| 2 | Exact match on an alias | `dup` → Duplicate |
| 3 | Prefix match | `dupl` → Duplicate |
| 4 | Partial match | `connect` → SMB Connect / SFTP Connect … |
| 5 | Subsequence match (fuzzy) | `cpp` → Copy Full Path |

Because the word space is unique, an exact match narrows the candidates down to one. Each row of
the dropdown shows the command name after the feature name (`Duplicate  —  duplicate`). A command
that cannot be run in the current context does not appear as a candidate.

### Use in the Configuration File

The command name that the user writes in `[keybindings]` of `config.toml` (#41) is **exactly** the
command name defined here. The lookup is done by `binding::command_for_name`, which ignores the
separators `-` / `_` and letter case (`new-folder` and `new_folder` are the same).

**Aliases can also be written** (#1528). An exact match on the command name is tried first, and if
there is none, an exact match on an alias is used (the word space is unique, so as soon as one
matches, the command is settled). The palette and the acceptance of user-defined commands already
worked on the word space that includes aliases, and if only `[keybindings]` looked at names, a word
that is "reserved by a built-in but cannot be looked up from anywhere" (such as `cp`) would
appear. When a command name is changed, leaving the old name as an alias keeps existing settings
working as they are.

- **A key can be assigned to every command in this section** (#1530). It does not matter whether
  the command has a default key: commands whose only entry point is the menu or the command
  palette, such as `batch-rename` and `toggle-hidden`, can also be written as a value of
  `[keybindings]`. The focus context (`scope`) is declared by each command as `Command::scope`
  and cannot be changed in the settings (only the chord can be replaced).
- Spellings from before #1355 (22 of them, such as `nav_back` / `tab_new` / `view_tree` /
  `tree_info`) are accepted by `DEPRECATED_COMMAND_NAMES`, and existing configuration files keep
  working as they are. When writing a new one, use the names in this section. An old name whose
  spelling is the same as a current alias (`info` / `quick_look`) is not in this table and can be
  looked up as an alias.

### User-Defined Commands (#1344)

When an entry of `[[user_commands]]` (#867) has an `alias`, the entry is placed in **the same word
space as the built-in commands**. It appears as a first-class candidate in the command palette,
and it can be assigned by that name from `[keybindings]` too. An entry without an `alias` remains
exclusive to the `Ctrl+U` launcher as before. Furthermore, simply typing that word in the address
bar (`Edit` of the Omnibar) and pressing `Enter` also launches it (#1538; the equivalent of TC's
Alias. The conditions are in [address_bar.md](../ui/address_bar.md) §10).

```toml
[[user_commands]]
name = "Compare with WinMerge"
alias = "win-merge"
program = 'C:\Program Files\WinMerge\WinMergeU.exe'
args = "$D $O"
```

| Rule | Content |
| :--- | :--- |
| Word form | The same as built-in command names (`^[a-z0-9]+(-[a-z0-9]+)*$`). Matching also ignores `-` / `_` and letter case in the same way |
| Conflict with a built-in | **The built-in wins.** A conflicting alias is not adopted and is dropped with `log::warn!` |
| Conflict between users | The entry written first wins |
| Handling in the palette | An exact match on an alias is in the same top tier as for built-ins. The row reads `Compare with WinMerge  —  win-merge` |
| Whether it can run | It is not narrowed by the context (`CommandContext`). Whether it can run depends on whether the values of the argument macros are available, and if they are not, a toast gives the reason at launch |
| Upper limit | 64 (`USER_CMD_CAPACITY`). An entry beyond that position cannot have an alias |

The built-in wins because, if the user side won, `copy` or `delete` could be silently replaced with
an external tool, and mix-ups of destructive operations could not be diagnosed. The decision on
whether to adopt an alias is made in one place, `command_registry::user_entries::resolve`, and the
palette, the key assignment and the input check of the settings dialog all go through it (if they
decided separately, the discrepancy would show up as "it appears in the palette but does not run
from the key"). The input check of the settings dialog is done by `validate_in_context` passing
"the whole with the candidate inserted back at its original position" to `resolve` — if it
collected the words of the other rows and classified them again by itself, it would count rows that
cannot run, reject the user's own word when the first of the duplicates is edited, or overlook the
upper limit of the band, and so drift from the effective list.

#### The Target Is Always Resolved by Alias

**The index of an entry in the order of registration is only "the position in the current
settings", not the identity of the entry.** Both the palette candidates and the key assignments
look `[[user_commands]]` up again from the **alias**, not from the index, at run time.

| Entry point | What it carries at run time |
| :--- | :--- |
| `Ctrl+U` launcher | **The listed entry itself** (the id in the band starting at `menu::USER_CMD_FIRST` is "the position in the displayed order"). The popup menu (since #853, the own popup of `popup_host`) is synchronous and carries over the order from the moment it was opened as it is, so it does not go stale |
| Command palette (`:`) | The alias (`PaletteTarget::UserCommand`) |
| `[keybindings]` | The slot of the alias (the band starting at `menu::USER_ALIAS_CMD_FIRST`) |
| Run by typing in the address bar (#1538) | The alias (the typed word itself). [address_bar.md](../ui/address_bar.md) §10 |

The palette candidates are **a snapshot from the time it was opened**, and the config can be edited
externally or synchronized before the user chooses. If the index were carried, when "a different
entry has moved into the same position", an arbitrary external process other than the one chosen
on the screen would be launched (the existing guard that rejects only out-of-range values cannot
detect this).

For the same reason, **everything from looking up the alias to settling the launch target is done
with one settings snapshot**. If alias → index and index → entry were done with separate reads, the
config could be swapped in between and a different entry at the same index could be launched
(this is why `UserCommandController::entry_for_alias` reads the settings only once. The launch
decision `run_action` also receives the entry itself as an argument and does not read the settings
again).

#### How Key Assignments Follow Reordering

The effective binding table is kept as it is until `[keybindings]` is read again (it is rebuilt by
`binding::reload_from_config` at startup and on OK in the settings dialog, #1409). If the order
index of the entries were baked into it, the moment entries were swapped in the settings dialog the
same key would launch a different command. So the binding values of `[keybindings]` use a dedicated
id band (`menu::USER_ALIAS_CMD_FIRST`), and **what is carried is the slot of the alias string**. At
key press it is resolved as slot → alias → the `[[user_commands]]` at that moment, so the target
does not change even when entries are reordered. The order of slots can change each time the table
is rebuilt, so ids in the band are not carried across versions — the binding table, the gestures,
the double-click and the alias table are replaced together as the same version, and for gestures
and double-clicks, whose execution is deferred by posting, the alias is resolved before posting and
carried (`AppMessage::RunUserCommandAlias`).

If an alias is rewritten or an entry is deleted, that key launches nothing and a toast tells the user.

#### Sequences of Built-in Commands (#1536)

If `steps` is written instead of `program`, built-in commands are executed in order instead of an external program.

```toml
[[user_commands]]
name = "Select all and copy"
steps = ["select-all", "clipboard-copy"]
```

| Rule | Content |
| --- | --- |
| What can be written | Only built-in commands (those listed in the palette). Aliases of user commands cannot be written (no recursion) |
| Relation to `program` | Exactly one of them. An entry with both, or with neither, makes `is_runnable` false (the settings dialog rejects it too) |
| Name resolution | Resolved all at once at launch, and if even one cannot be looked up, not a single step starts (`user_entries::resolve_steps`, the reason is `StepProblem`) |
| Condition to advance | Waits until the previous step settles. What it waits for is (1) jobs numbered after the step started (of any kind; `JobManager::has_pending_since`), (2) the outcome of the generic job the step submitted (`record_job_submission` / `handle_file_op_complete`), (3) the modal/popup the step posted (the `WPARAM_COUNTED_MODAL` mark of `try_post_app_message` / the exit of `app_messages::handle`; counted per window), (4) the reflection of the re-enumeration of each pane (`in_flight_listing`). (1) is counted regardless of kind because some commands, like `duplicate`, submit the body after a job whose result is carried by a dedicated message (resolving the duplicate name), and bookkeeping on the generic route alone would advance to the next step while that is still being resolved |
| Condition to stop | A job fails or is canceled; the step is disabled just before it is executed (`Command::enabled`); a modal closed without causing a job or another modal during its delivery (regarded as a cancel. The toast says "Stopped after the { $step } dialog" and is distinguished from a cancellation). The decision is made **per delivery of one modal** (the number of jobs submitted and the number of posts counted are compared before and after the delivery), and it does not look at "whether a job occurred even once" over the whole step — so that canceling a confirmation that opens **after** the scan job, as in conditional deletion, also stops it |
| Known limitation | Even after a modal that completes synchronously on OK (without causing a job), it is regarded as a cancel and stops |
| Concurrent execution | Only one per window. If an entry with steps is launched while one is running, **a new sequence is not started and the running one is stopped** (a way to remove a sequence whose wait never resolves) |
| What is not used | Macros, `args`, `working_dir` and `per_item` (the settings dialog does not make the user enter them together with the steps). Each step acts on the current focus and selection, and even when launched from a right-click on the tree or a tab, the right-clicked place does not become the target |

The implementation is `window_state::command_sequence_controller`.

### Command Name List

#### File / Navigation

| Command name | Alias | Feature name | Palette |
| :--- | :--- | :--- | :---: |
| `open` | — | Open | ○ |
| `attributes` | `attr` | Change Attributes | ○ |
| `go-up` | `up` `parent` | Up | ○ |
| `go-back` | `back` | Back | ○ |
| `go-forward` | `forward` | Forward | ○ |
| `history-list` | `history` `dir-history` | History list | ○ |
| `go-to-place` | `places` `jump` | Go to place | ○ |
| `prev-drive` | `drive-prev` `previous-drive` | Previous Drive | ○ |
| `next-drive` | `drive-next` | Next Drive | ○ |
| `recycle-bin` | `bin` `recycle` | Open Recycle Bin | ○ |
| `open-virtual-trash` | `vtrash` `virtual-trash` | Open Virtual Trash | ○ |
| `sync-to-other` | `sync-pane` `sync-other` | Sync Other Pane to This One | ○ |
| `sync-from-other` | `sync-self` `sync-active` | Sync This Pane to the Other One | ○ |
| `swap-panes` | `swap` `exchange` | Swap Pane Contents | ○ |
| `focus-other-pane` | `switch-pane` `other-pane-focus` | Focus Other Pane | ○ |
| `focus-left-pane` | `left-pane` | Focus Left Pane | ○ |
| `focus-right-pane` | `right-pane` | Focus Right Pane | ○ |
| `cursor-first` | `top` | Move cursor to first item (#1390) | ○ |
| `cursor-last` | `bottom` | Move cursor to last item (#1390) | ○ |
| `extend-to-first` | — | Extend selection to first item (#1390) | ○ |
| `extend-to-last` | — | Extend selection to last item (#1390) | ○ |
| `single-pane` | `one-pane` `unsplit` | Single pane view | ○ |
| `dual-pane` | `two-pane` `split-pane` | Dual pane view | ○ |
| `open-in-other-pane` | `other-pane` `open-other` | Open in the Other Pane | ○ |
| `open-in-new-tab` | — | Open in new tab | ○ |
| `duplicate-tab` | — | Duplicate tab | ○ |
| `move-tab-to-other-pane` | — | Move tab to other pane | ○ |
| `copy-tab-to-other-pane` | — | Copy tab to other pane | ○ |
| `toggle-tab-lock` | — | Toggle Tab Lock | ○ |
| `tab-rename` | — | Rename tab | ○ |
| `close-other-tabs` | — | Close other tabs | ○ |
| `close-left-tabs` | — | Close tabs to the left | ○ |
| `close-right-tabs` | — | Close tabs to the right | ○ |
| `reopen-closed-tab` | `undo-close-tab` | Reopen closed tab | ○ |
| `tab-set-save` | — | Save tab set… | ○ |
| `tab-set-open` | — | Open tab set (replace)… | ○ |
| `tab-set-append` | — | Append tab set… | ○ |
| `tab-set-delete` | — | Delete tab set… | ○ |
| `tab-list` | `tabs` `switch-tab` | Tab list | ○ |
| `move-tab-left` | — | Move tab left | ○ |
| `move-tab-right` | — | Move tab right | ○ |
| `focus-address-bar` | `address-bar` `address` | Focus the address bar | ○ |
| `new-window` | — | New window | ○ |
| `exit` | `quit` | Exit | ○ |

#### Edit / File Operations

| Command name | Alias | Feature name | Palette |
| :--- | :--- | :--- | :---: |
| `copy` | `cp` | Copy | ○ |
| `move` | `mv` | Move | ○ |
| `copy-keep-folders` | `copy-keepdir` | Copy Keeping Folders | ○ |
| `move-keep-folders` | `move-keepdir` | Move Keeping Folders | ○ |
| `copy-flatten` | `copy-flat` | Copy Flattening Folders | ○ |
| `move-flatten` | `move-flat` | Move Flattening Folders | ○ |
| `copy-as` | `copy-rename` | Copy As | ○ |
| `move-as` | `move-rename` | Move As | ○ |
| `copy-filtered` | `copy-with-filter` | Copy Filtered | ○ |
| `move-filtered` | `move-with-filter` | Move Filtered | ○ |
| `copy-excluding` | `copy-with-exclude` | Copy excluding patterns | ○ |
| `move-excluding` | `move-with-exclude` | Move excluding patterns | ○ |
| `lift-contents` | `lift` `move-content-up` `unnest` | Lift Folder Contents | ○ |
| `delete` | `del` `rm` `remove` `trash` | Delete | ○ |
| `delete-permanent` | `wipe` `shred` | Delete Permanently | ○ |
| `delete-filtered` | `delete-with-filter` | Delete with Saved Filter | ○ |
| `rename` | `ren` | Rename | ○ |
| `batch-rename` | `bulk-rename` `bulk` | Batch Rename | ○ |
| `clipboard-copy` | `clip-copy` `os-copy` | Copy to Clipboard | ○ |
| `clipboard-cut` | `clip-cut` `os-cut` `cut` | Cut to Clipboard | ○ |
| `bulk-create` | `new-files` `bulk-new` `filenewex` | Create Multiple Files | ○ |
| `create-shortcut` | `shortcut` `link` `lnk` | Create Shortcut | ○ |
| `create-link` | `symlink` `hardlink` `junction` `mklink` | Create Link | ○ |
| `copy-path` | `full-path` `path` | Copy Full Path | ○ |
| `copy-name` | `file-name` | Copy Name | ○ |
| `copy-parent-path` | `copy-folder-path` `folder-path` `dir-path` | Copy Folder Path | ○ |
| `copy-path-quoted` | `quoted-path` `quote` | Copy Quoted Full Path | ○ |
| `copy-path-forward-slash` | `forward-slash` `slash-path` `unix-path` | Copy with Forward Slashes | ○ |
| `copy-path-double-backslash` | `double-backslash` `escaped-path` | Copy with Double Backslashes | ○ |
| `copy-path-extended` | `long-path` `verbatim-path` | Copy Long Path Form | ○ |
| `copy-path-short` | `short-path` `8dot3` | Copy 8.3 Short Form | ○ |
| `copy-dir-tree` | `copy-folder-tree` `dir-tree` | Copy Folder Structure (Relative Paths) | ○ |
| `clipboard-paste` | `clip-paste` `paste` | Paste from Clipboard | ○ |
| `paste-into-folder` | `paste-into` `paste-to-folder` | Paste into Selected Folder | ○ |
| `clipboard-paste-history` | `paste-history` `clipboard-history` | Paste from Clipboard History | ○ |
| `select-all` | `all` | Select All | ○ |
| `mark-pattern` | `mark` `glob` `wildcard` | Mark by pattern | ○ |
| `mark-pattern-preset` | `preset` | Mark by preset | ○ |
| `mark-pattern-toggle` | `remark` | Toggle last pattern mark | ○ |
| `mark-invert` | `invert` | Invert marks | ○ |
| `mark-restore` | `restore-selection` `reselect` | Restore marks (#1394. Returns to the mark state from before the last file operation, only when the same place is shown) | ○ |
| `mark-to-end` | `mark-below` | Mark from cursor to end (#1346. Adds the marks from the cursor row to the end) | ○ |
| `mark-to-start` | `mark-above` | Mark from start to cursor (#1346. Adds the marks from the start to the cursor row) | ○ |
| `mark-range-from-last` | `mark-range` | Mark range from last mark (#1346) | ○ |
| `mark-same-extension` | `similar` `same-ext` | Mark same extension (#1459) | ○ |
| `mark-same-basename` | `similar-base` `same-base` | Mark same base name (#1459) | ○ |
| `mark-copy-to-other` | `sourcetodest` `mark-to-other` | Copy marks to other pane (#1459) | ○ |
| `mark-copy-from-other` | `desttosource` `mark-from-other` | Copy marks from other pane (#1459) | ○ |
| `compare-mark` | `diff` `compare-folders` | Mark by folder comparison | ○ |
| `sync-folders` | `mirror` | Synchronize folders | ○ |
| `find-empty-folders` | `empty` `cleanup` | Find empty folders | ○ |
| `verify-file` | `hash` `checksum` `sha256` `md5` `digest` `signature` | Verify files (hashes and digital signatures) | ○ |
| `create-checksum` | `sfv` `crc-create` | Create a checksum file (.sha256 / .sha1 / .md5 / .sfv) | ○ |
| `verify-checksum` | `sfv-check` `crc-check` | Verify files with a checksum file | ○ |
| `convert-text` | `chgtxt` `encoding` | Batch-convert text file encoding and line endings (with .bak backup, #1369) | ○ |
| `rotate-image-left` | `rotate-file-left` | Rotate image file left (rewrites the actual file, #2016) | ○ |
| `rotate-image-right` | `rotate-file-right` | Rotate image file right (rewrites the actual file, #2016) | ○ |
| `sort-similar` | `similarcopy` `auto-sort` | Sort selected items into similarly named subfolders (copy / move, #1368) | ○ |
| `compare-files` | `external-diff` | Compare with diff tool (passes 2 items to an external tool, #1382) | ○ |
| `folder-size` | `du` `calc-size` | Calculate folder size (sum of contents) | ○ |
| `folder-size-on-disk` | `disk-usage` | Calculate disk usage (allocated size, hard links counted once, #1481) | ○ |
| `file-type-summary` | `types` `extensions` `ext` `breakdown` | File type summary (count and size by extension) | ○ |
| `export-list` | `csv` `tsv` `export` | Export file list (CSV / TSV) | ○ |
| `find-duplicates` | `duplicates` `dupes` `dedupe` `identical` | Find duplicate files (matched by content) | ○ |
| `open-terminal` | `terminal` `console` `shell` `powershell` `wt` `cmd` | Open terminal here | ○ |
| `open-terminal-admin` | `admin-terminal` `elevated` `runas` `sudo` | Open terminal here as administrator | ○ |
| `open-in-explorer` | `explorer` `file-explorer` `reveal` `open-folder` | Open in File Explorer | ○ |
| `eject-drive` | `eject` `safely-remove` | Safely remove current drive (#1495. Enabled only when the current location is on a removable local drive. No default key) | ○ |
| `mount-as-drive` | `subst` `mount` `map-drive-letter` | Mount current folder as a drive letter (#1414. Equivalent to `subst`. The letter to use is chosen in a popup. Enabled only when the current location is a real local folder. No default key) | ○ |
| `unmount-drive` | `unsubst` `unmount` | Unmount current drive (#1414. Enabled only when the current location is on a drive created with `subst`. It can remove a drive no matter who created it. No default key) | ○ |
| `map-network-drive` | `net-use` `map-drive` | Map a network drive (#1378. Equivalent to `net use`. Opens the standard OS assignment dialog. If the current location is a UNC path, that share is used as the initial value. Not the same as the connection management of #1329 (saved connections inside the app). No default key) | ○ |
| `disconnect-network-drive` | `net-use-delete` `disconnect-drive` | Disconnect current network drive (#1378. Enabled only when the current location is on a network drive. If there are open files, asks to confirm a forced disconnect. No default key) | ○ |
| `user-commands` | `launcher` `external` `tools` | User commands | ○ |
| `tag-items` | `quick-tag` | Tag items (pick with number keys) | ○ |
| `clear-tags` | `untag` `remove-tags` | Remove all tags | ○ |
| `new-temporary-tag` | `temp-tag` `work-set` | Group into new temporary tag | ○ |
| `restore` | `undelete` | Restore | ○ |
| `restore-all` | `undelete-all` | Restore All | ○ |
| `empty-recycle-bin` | `empty-trash` `empty-bin` | Empty Recycle Bin | ○ |
| `undo` | — | Undo | ○ |
| `redo` | — | Redo | ○ |
| `undo-history` | `undo-list` | Undo history (choose from a list and Undo) | ○ |
| `new-folder` | `mkdir` `new-dir` | New Folder | ○ |
| `new-folder-with-selection` | `mkdir-move` `new-dir-with-selection` | Move Selection to New Folder | ○ |
| `register-folder` | `bookmark` `favorite` | Toggle Bookmark | ○ |
| `registered-folders` | `bookmarks` `favorites` | Bookmarks | ○ |
| `new-file` | `touch` | New File | ○ |
| `edit` | `editor` | Edit | ○ |
| `information` | `properties` `prop` `property` `shell-properties` `info` `details` | Properties | ○ |
| `duplicate` | `dup` `clone` | Duplicate | ○ |
| `execute` | `run` `exec` `launch` | Execute | ○ |
| `view` | `viewer` | Open in Viewer | ○ |
| `compress` | `zip` `archive` | Compress | ○ |
| `extract` | `unzip` `decompress` `unpack` | Extract | ○ |
| `split` | `divide` | Split File | ○ |
| `join` | `merge` `concat` | Join Files | ○ |
| `timestamp` | `mtime` `date` | Change Timestamp | ○ |
| `unblock` | `zone` `motw` `remove-zone-id` | Unblock | ○ |
| `pin-folder` | `pin` `unpin` | Toggle Pinned Folder | ○ |
| `copy-to-registered` | `transfer-copy` | Copy to Bookmarked Folder | ○ |
| `move-to-registered` | `transfer-move` | Move to Bookmarked Folder | ○ |
| `copy-to-folder-menu` | — | Copy to Folder under a Bookmark (#1359. No default key) | ○ |
| `move-to-folder-menu` | — | Move to Folder under a Bookmark (#1359. No default key) | ○ |

#### Keyboard Only (Not Listed in the Palette)

| Command name | Alias | Feature name | Palette |
| :--- | :--- | :--- | :---: |
| `rename-inline` | — | Rename (edit in place) | — |
| `select-toggle` | — | Toggle selection (move to next item) | — |
| `select-all-toggle` | — | Mark all / clear all | — |
| `goto` | — | Go to location | — |
| `go-root` | — | Go to the drive root | — |
| `new-tab` | — | New tab | — |
| `close-tab` | — | Close tab | — |
| `prev-tab` | — | Previous tab | — |
| `next-tab` | — | Next tab | — |
| `select-tab-1` | — | Select 1st tab | — |
| `select-tab-2` | — | Select 2nd tab | — |
| `select-tab-3` | — | Select 3rd tab | — |
| `select-tab-4` | — | Select 4th tab | — |
| `select-tab-5` | — | Select 5th tab | — |
| `select-tab-6` | — | Select 6th tab | — |
| `select-tab-7` | — | Select 7th tab | — |
| `select-tab-8` | — | Select 8th tab | — |
| `select-last-tab` | — | Select last tab | — |
| `folder-information` | `folder-info` | Folder information | — |
| `folder-attributes` | — | Change folder attributes | — |
| `folder-timestamp` | — | Change folder timestamps | — |

#### View / Settings

| Command name | Alias | Feature name | Palette |
| :--- | :--- | :--- | :---: |
| `refresh` | `reload` | Refresh | ○ |
| `toggle-auto-update` | `auto-update` `pause-watch` | Pause auto update | ○ |
| `toggle-nav-sync` | `nav-sync` `sync-lock` `navigation-lock` | Navigation sync (panes follow each other) | ○ |
| `search` | `find` `grep` | Search | ○ |
| `toggle-tree` | `tree` `tree-view` `tree-pane` | Toggle Tree View | ○ |
| `tree-reveal-current` | `reveal-current` `tree-sync` | Expand Tree to Current Folder | ○ |
| `tree-collapse-all` | `collapse-all` `collapse` | Collapse All Tree Nodes | ○ |
| `tree-collapse-others` | `collapse-others` | Collapse Tree Except Current Folder | ○ |
| `tree-filter` | `filter-tree` | Filter Tree | ○ |
| `toggle-tree-lock` | `tree-lock` `lock-tree` | Lock tree (selecting does not open the folder) (#1898) | ○ |
| `toggle-toolbar` | `toolbar` `command-bar` | Toggle Toolbar | ○ |
| `toggle-folder-bar` | `folder-bar` `bookmark-bar` | Toggle Folder Bar (the permanent bar of bookmarks, #1431) | ○ |
| `toggle-status-bar` | `status-bar` | Toggle Status Bar | ○ |
| `toggle-grid` | `grid` `thumbnails` `gallery` | Toggle Grid/Details View | ○ |
| `icon-size-medium` | `medium-icons` | Medium Icons (96px) | ○ |
| `icon-size-large` | `large-icons` | Large Icons (144px) | ○ |
| `icon-size-extra-large` | `extra-large-icons` `huge-icons` | Extra Large Icons (192px) | ○ |
| `sort-by-name` | — | Sort by Name | ○ |
| `sort-by-size` | — | Sort by Size | ○ |
| `sort-by-modified` | `sort-by-date` | Sort by Date Modified | ○ |
| `sort-by-created` | — | Sort by Date Created | ○ |
| `sort-by-type` | `sort-by-extension` | Sort by Type | ○ |
| `sort-by-date-taken` | — | Sort by Date Taken | ○ |
| `sort-by-dimensions` | — | Sort by Dimensions | ○ |
| `sort-by-title` | — | Sort by Title | ○ |
| `sort-by-artist` | — | Sort by Artist | ○ |
| `sort-by-album` | — | Sort by Album | ○ |
| `sort-by-pages` | — | Sort by Page Count | ○ |
| `sort-ascending` | `ascending` | Sort Ascending | ○ |
| `sort-descending` | `descending` | Sort Descending | ○ |
| `sort-next-role` | `next-sort` | Next Sort Key | ○ |
| `sort-prev-role` | `previous-sort` | Previous Sort Key | ○ |
| `sort-menu` | `sort` | Choose Sort Order (opens a popup to choose the sort key and direction) | ○ |
| `sort-then-by-name` | — | Then Sort by Name (add a secondary key / cycle the direction / clear) | ○ |
| `sort-then-by-size` | — | Then Sort by Size | ○ |
| `sort-then-by-modified` | — | Then Sort by Date Modified | ○ |
| `sort-then-by-created` | — | Then Sort by Date Created | ○ |
| `sort-then-by-type` | — | Then Sort by Type | ○ |
| `sort-then-by-date-taken` | — | Then Sort by Date Taken | ○ |
| `sort-then-by-dimensions` | — | Then Sort by Dimensions | ○ |
| `sort-then-by-title` | — | Then Sort by Title | ○ |
| `sort-then-by-artist` | — | Then Sort by Artist | ○ |
| `sort-then-by-album` | — | Then Sort by Album | ○ |
| `sort-then-by-pages` | — | Then Sort by Page Count | ○ |
| `sort-clear-secondary` | — | Clear Secondary Sort Keys | ○ |
| `group-menu` | `group` | Choose Grouping (opens a popup to choose the grouping key) | ○ |
| `group-none` | `ungroup` `no-group` | No Grouping | ○ |
| `group-by-name` | — | Group by Name | ○ |
| `group-by-type` | `group-by-extension` | Group by Type | ○ |
| `group-by-modified` | `group-by-date` | Group by Date Modified | ○ |
| `group-by-created` | — | Group by Date Created | ○ |
| `group-by-size` | — | Group by Size | ○ |
| `group-by-date-taken` | — | Group by Date Taken | ○ |
| `group-by-dimensions` | — | Group by Dimensions | ○ |
| `group-by-title` | — | Group by Title | ○ |
| `group-by-artist` | — | Group by Artist | ○ |
| `group-by-album` | — | Group by Album | ○ |
| `group-by-pages` | — | Group by Pages | ○ |
| `toggle-hidden` | `hidden` `dotfiles` `show-hidden` | Toggle Hidden Files | ○ |
| `toggle-subfolders` | `flatten` `subfolders` `unfold` `deep` | Include Subfolders | ○ |
| `toggle-global-hide` | `show-everything` `suspend-global-hide` | Suspend always-hidden patterns | ○ |
| `filter-preset` | `quick-filter` `filter-by-preset` | Filter by preset | ○ |
| `search-saved-filter` | `saved-search` `find-preset` | Search with Saved Filter | ○ |
| `toggle-held-filter` | `hold-filter` `pin-filter` `sticky-filter` | Toggle held filter | ○ |
| `toggle-held-filter-scope` | — | Toggle applying the held filter to operations | ○ |
| `toggle-preview` | `preview` `peek` | Toggle Preview Pane | ○ |
| `toggle-info-pane` | `info-pane` `details-pane` | Toggle Details Pane | ○ |
| `toggle-preview-window` | `preview-window` `float-preview` | Toggle Preview in Separate Window (switch with the right dock) | ○ |
| `toggle-preview-window-topmost` | `preview-topmost` | Toggle Preview Window Always on Top | ○ |
| `switch-side-pane-tab` | `switch-pane-tab` | Switch Side Pane Tab (Details / Preview) | ○ |
| `preview-encoding` | `charset` `codepage` | Pick Preview Text Encoding | ○ |
| `preview-load-full` | `load-full-text` `preview-full` | Load the Whole Preview Text | ○ |
| `preview-load-excluded` | `preview-load` `load-preview` | Load the Excluded File into the Preview | ○ |
| `preview-rotate-left` | `rotate-left` `preview-rotate-ccw` | Rotate the Preview Image Left | ○ |
| `preview-rotate-right` | `rotate-right` `preview-rotate-cw` | Rotate the Preview Image Right | ○ |
| `preview-flip-horizontal` | `flip-horizontal` `flip-h` | Flip the Preview Image Horizontally | ○ |
| `preview-flip-vertical` | `flip-vertical` `flip-v` | Flip the Preview Image Vertically | ○ |
| `preview-actual-size` | `actual-size` `zoom-100` | Show the Preview Image at Actual Size | ○ |
| `preview-fit` | `fit-to-window` `zoom-fit` | Fit the Preview Image to the Pane | ○ |
| `preview-copy-image` | `copy-image` | Copy the Preview Image | ○ |
| `preview-copy-text` | `copy-text` `copy-selection` | Copy the Preview Selection | ○ |
| `preview-next` | `next-file` `preview-advance` | Preview the Next File | ○ |
| `preview-prev` | `prev-file` `previous-file` | Preview the Previous File | ○ |
| `preview-slideshow` | `slideshow` `preview-slideshow-toggle` | Start or Stop the Slideshow | ○ |
| `archive-encoding` | `zip-encoding` `archive-charset` | Pick Archive File Name Encoding | ○ |
| `archive-password` | `archive-key` `zip-password` | Enter Archive Password | ○ |
| `apply-view-props` | — | Apply view settings to all subfolders | — |
| `reset-view-props` | `reset-view` `default-view` | Reset View Settings for This Folder | ○ |
| `settings` | `config` `preferences` `options` | Settings | ○ |
| `settings-export` | `export-settings` `backup-settings` | Export Settings (writes the whole set of settings to an archive) | ○ |
| `settings-import` | `import-settings` `restore-settings` | Import Settings (reads the whole set of settings from an archive) | ○ |
| `about` | — | About | — |
| `shortcuts` | `keys` `keyboard` `cheatsheet` `help` | Keyboard shortcuts | ○ |
| `center-window` | `center` `recenter` | Center Window | ○ |
| `notifications` | `notification-history` `toasts` | Notification History (list of toasts that have disappeared) | ○ |
| `jobs` | `job-list` `queue` `tasks` | Job List (shows running and waiting jobs, with individual cancel) | ○ |
| `operation-log` | `file-log` `operation-history` | Operation Log (search and export the record of file operations that persists across restarts) | ○ |

#### Network / Cloud

| Command name | Alias | Feature name | Palette |
| :--- | :--- | :--- | :---: |
| `smb-connect` | — | SMB Connect | ○ |
| `smb-connections` | — | SMB Connections | ○ |
| `sftp-connect` | `ssh` | SFTP Connect | ○ |
| `ftp-connect` | `ftps` | FTP Connect | ○ |
| `webdav-connect` | `davs` `nextcloud` `owncloud` `nas` | WebDAV Connect | ○ |
| `s3-connect` | `aws` `amazon` `minio` `wasabi` `r2` `bucket` | S3 Connect | ○ |
| `seafile-connect` | `seafile` `seahub` | Seafile Connect | ○ |
| `mega-connect` | `mega` | MEGA Connect | ○ |
| `connection-manage` | `connections` `disconnect` | Manage Connections (SFTP / FTP / WebDAV / S3 / Seafile / MEGA) | ○ |
| `m365-login` | `microsoft-login` `office-login` | Sign in to Microsoft 365 | ○ |
| `m365-logout` | `microsoft-logout` `office-logout` | Sign out of Microsoft 365 | ○ |
| `onedrive-login` | — | Sign in to OneDrive | ○ |
| `onedrive-logout` | — | Sign out of OneDrive | ○ |
| `google-drive-login` | `gdrive-login` | Sign in to Google Drive | ○ |
| `google-drive-logout` | `gdrive-logout` | Sign out of Google Drive | ○ |
| `dropbox-login` | — | Sign in to Dropbox | ○ |
| `dropbox-logout` | — | Sign out of Dropbox | ○ |
| `box-login` | — | Sign in to Box | ○ |
| `box-logout` | — | Sign out of Box | ○ |
| `pcloud-login` | — | Sign in to pCloud | ○ |
| `pcloud-logout` | — | Sign out of pCloud | ○ |
| `cloud-manage` | `cloud-connections` `cloud-accounts` | Manage Cloud Connections | ○ |

---

## 1. File Operation Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Copy](#copy) | `C` | Copies the selected files to another location |
| [Move](#move) | `M` | Moves the selected files to another location |
| [Copy Keeping Folders](#copy-keeping-folders--move-keeping-folders) | Palette only | Creates a subfolder for each location shown by the list (the "Location" of a search result) and copies into the destination (#1645) |
| [Move Keeping Folders](#copy-keeping-folders--move-keeping-folders) | Palette only | Moves with the same layout |
| [Copy Flattening Folders](#copy-flattening-folders--move-flattening-folders) | Palette only | Prefixes the file name with its location and copies everything directly under the destination (flatten copy; #1479 / #1984) |
| [Move Flattening Folders](#copy-flattening-folders--move-flattening-folders) | Palette only | Moves with the same layout (flatten move) |
| [Copy As](#copy-as--move-as) | Palette only | Copies one selected item under a new name that the user specifies (#1473) |
| [Move As](#copy-as--move-as) | Palette only | Moves one selected item under a new name that the user specifies |
| [Copy Filtered](#copy-filtered--move-filtered) | Palette only | Copies only the items that match the conditions of a saved filter to the opposite pane (#1451) |
| [Move Filtered](#copy-filtered--move-filtered) | Palette only | Moves only the items that match the same conditions to the opposite pane |
| [Copy excluding patterns](#copy-excluding-patterns--move-excluding-patterns) | Palette only | Copies only the items that do not match the entered exclusion patterns to the opposite pane (#1406) |
| [Move excluding patterns](#copy-excluding-patterns--move-excluding-patterns) | Palette only | Moves only the items that do not match the exclusion patterns to the opposite pane |
| [Lift Folder Contents](#lift-folder-contents) | Palette only | Moves the direct children of the selected folder into the current folder and removes the folder that became empty (#1439) |
| [Duplicate](#duplicate) | `B` | Duplicates the selected files in the same location |
| [Delete](#delete) | `D` / `Delete` | Deletes the selected files (sends them to the Recycle Bin) |
| [Delete Permanently](#delete-permanently) | `Ctrl+D` / `Shift+Delete` | Deletes without going through the Recycle Bin (cannot be undone) |
| [Delete with Saved Filter](#delete-with-saved-filter) | Palette only | Sends only the files that match the conditions of a saved filter to the Recycle Bin (#2240) |
| [Restore](#restore) | Menu only | Returns the selected items in the Recycle Bin to their original locations |
| [Restore All](#restore-all) | Menu only | Returns all items in the Recycle Bin to their original locations |
| [Empty Recycle Bin](#empty-recycle-bin) | Menu only | Permanently deletes all items in the Recycle Bin (cannot be undone) |
| [Rename](#rename) | `R` | Renames the selected files (batch rename when several are selected) |
| [Rename (edit in place)](#rename-edit-in-place) | `F2` | Edits the name directly in the view |
| [Batch Rename](#batch-rename) | Menu only | Renames the selected items together by a rule |
| [New Folder](#new-folder) | `K` | Creates a new folder in the current directory |
| [Move Selection to New Folder](#move-selection-to-new-folder) | Menu only | Creates a new folder and moves the selected items into it together |
| [New File](#new-file) | `N` | Creates a new empty file in the current directory |
| [New from Template](#new-from-template) | Menu only | Creates from a template registered with the shell (ShellNew) |
| [Create Multiple Files](#create-multiple-files) | Menu only | Creates files with sequentially numbered names together from a template |
| [Change Attributes](#change-attributes) | `A` | Changes the attributes of the selected files |
| [Change Timestamp](#change-timestamp) | `T` | Changes the timestamps of the selected files |
| [Unblock](#unblock) | Menu only | Removes the Zone.Identifier (Mark of the Web) of the selected items (local only; for a folder, the items under it too) |
| [Edit](#edit) | `E` | Opens the file on the cursor row in the editor (explicit specification and multiple selection via settings) |
| [Open in Viewer](#open-in-viewer) | `V` | Opens the file on the cursor row in the viewer application registered in the settings |
| [Properties](#properties) | `I` | Shows the properties of the selected files |
| [Compress](#compress) | `P` | Bundles the selected items into a ZIP (local only) |
| [Extract](#extract) | `U` | Extracts the selected archive (local only). If the inside of an archive is open, extracts only the chosen items |
| [Split File](#split-file) | Menu only | Splits the selected file into sequentially numbered parts of a specified size |
| [Join Files](#join-files) | Menu only | Restores sequentially numbered parts into one file |
| [Execute](#execute) | `X` | Executes the file on the cursor row |
| [Open terminal here](#open-terminal-here) | `Shift+F4` | Opens a terminal with the current folder as its working directory (local only) |
| [Open terminal here as administrator](#open-terminal-here-as-administrator) | Menu only | Opens the same location in an elevated terminal (local only) |
| [Open in File Explorer](#open-in-file-explorer) | Menu only | Opens the current folder in Windows File Explorer (local only) |
| [User commands](#user-commands) | `Ctrl+U` | Chooses an external command registered in the settings from the launcher and starts it |
| [Tag items (pick with number keys)](#tag-items-pick-with-number-keys) | Palette only | Lists the registered tags in a popup and toggles them with the number keys |
| [Remove all tags](#remove-all-tags) | Menu only | Removes the tags attached to the selected items all at once |
| [Group into new temporary tag](#group-into-new-temporary-tag) | Menu only | Groups the selected items under a throwaway tag that is not saved |
| [Verify files (hashes and digital signatures)](#verify-files) | Menu only | Calculates the hashes of the selected files and checks them against known values |
| [Create a checksum file (.sha256 / .sha1 / .md5 / .sfv)](#create-checksum-file) | Menu only | Writes `.sha256` / `.sha1` / `.md5` / `.sfv` for the selected files |
| [Verify files with a checksum file](#verify-with-checksum-file) | Menu only | Checks all the files listed in a checksum file at once |
| [Convert encoding and line endings](#convert-text-encoding--line-endings) | Menu only | Rewrites the encoding and line endings of the selected text files together (the originals are set aside as `.bak`) |
| [Compare with diff tool](#compare-with-diff-tool) | Menu only | Passes 2 files (or folders) to an external diff tool |
| [Calculate folder size (sum of contents)](#calculate-folder-size) | Menu only | Counts the total size of the selected items including what is under them |
| [Calculate disk usage (allocated size, hard links counted once)](#calculate-disk-usage) | Menu only | Obtains the total allocated on disk (hard links counted once) in addition to the logical total |
| [File type summary (count and size by extension)](#file-type-summary) | Menu / Palette | Shows the current list (the selected items, if any) by extension with count, total size and percentage |
| [Export file list (CSV / TSV)](#export-file-list) | Menu / Palette | Writes the current list (only the checked items, if any) to CSV / TSV (#1366) |
| [Find duplicate files (matched by content)](#find-duplicate-files) | Menu only | Searches under the folder (multiple origins and narrowing possible) for files whose content matches, or for duplicates of the chosen file, and shows them in groups |
| [Create Shortcut](#create-shortcut) | Menu only | Creates a shortcut (.lnk) to the selected items |
| [Create Link](#create-link) | Menu only | Creates a symbolic link / hard link / junction pointing at the selected items in the opposite pane |
| [Copy to Clipboard](#copy-to-clipboard) | `Ctrl+C` | Copies the selected items to the Windows clipboard |
| [Cut to Clipboard](#cut-to-clipboard) | `Ctrl+X` | Cuts the selected items to the Windows clipboard |
| [Paste from Clipboard](#paste-from-clipboard) | `Ctrl+V` | Pastes the files on the clipboard (if none, text / an image turned into a file) into the current folder |
| [Paste into Selected Folder](#paste-into-selected-folder) | Menu only | Pastes the files on the clipboard (if none, text / an image turned into a file) into the subfolder chosen in the list |
| [Paste from Clipboard History](#paste-from-clipboard-history) | Menu only | Chooses a past generation of the clipboard recorded by NextFiler, puts it back on the clipboard and pastes it into the current folder |
| [Copy Full Path](#copy-full-path) | Menu only | Copies the full path of the selected items as a string |
| [Copy Name](#copy-name) | Menu only | Copies the name of the selected items as a string |
| [Copy Folder Path](#copy-folder-path) | Menu only | Copies the path of the folder that the selected items belong to |
| [Copy Quoted Full Path](#copy-with-a-specified-path-format) | Menu only | Copies the full path enclosed in double quotes |
| [Copy with Forward Slashes](#copy-with-a-specified-path-format) | Menu only | Copies the full path with the separators replaced by forward slashes |
| [Copy with Double Backslashes](#copy-with-a-specified-path-format) | Menu only | Copies the full path with the separators replaced by double backslashes |
| [Copy Long Path Form](#copy-with-a-specified-path-format) | Menu only | Copies the full path in the extended-length form with `\\?\` |
| [Copy 8.3 Short Form](#copy-with-a-specified-path-format) | Menu only | Copies the full path in the 8.3 short form |
| [Copy Folder Structure (Relative Paths)](#copy-folder-structure-relative-paths) | Menu only | Copies only the folders under the selection as multiple lines of relative paths |
| [Copy to Bookmarked Folder](#copy--move-to-bookmarked-folder) | `Ctrl+K` | Chooses the destination from the bookmarks and copies |
| [Move to Bookmarked Folder](#copy--move-to-bookmarked-folder) | `Ctrl+M` | Chooses the destination from the bookmarks and moves |
| [Synchronize folders](#synchronize-folders) | Menu only | Previews the differences against the opposite pane and then transfers |
| [Undo](#undo) | `Ctrl+Z` / menu / palette (`undo`) | Undoes the last file operation |
| [Redo](#redo) | `Ctrl+Y` / menu / palette (`redo`) | Redoes an operation that was undone |
| [Undo history](#undo) | Menu / palette (`undo-history`) | Undoes only the operation chosen from the list of the history (#1463) |

---

## 2. Navigation Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Enter and change directory](#execute-and-go-to-directory) | `Enter` | Moves to the folder or executes the file |
| [Go to parent directory](#go-to-parent-directory) | `BackSpace` | Moves up one level |
| [Back in history](#back--forward-in-history) | `Alt+←` | Goes back one step in the navigation history |
| [Forward in history](#back--forward-in-history) | `Alt+→` | Goes forward one step in the navigation history |
| [History list](#history-list) | `Alt+↓` | Chooses from a list of the navigation history and moves there |
| [Go to place](#go-to-place) | Palette (`go-to-place`). No default key | Lists bookmarks, pinned folders, drives, standard folders and visited history in one list, and narrows it down to move |
| [Go to root directory](#go-to-root-directory) | `\` | Moves to the root of the drive |
| [Go to previous / next drive](#go-to-previous--next-drive) | `Ctrl+←` / `Ctrl+→` | Moves to the root of the adjacent enabled drive |
| Safely remove a drive (`eject-drive`) | Menu / Palette | Safely removes a removable local drive (#1495. For details, see [Feature Specification §8](../features.md#8-automatic-refresh-and-following-devices)) |
| Mount as a drive letter (`mount-as-drive`) | Menu / Palette | Assigns the current folder to a free drive letter (equivalent to `subst`; #1414) |
| Unmount a drive (`unmount-drive`) | Menu / Palette | Releases the assignment of the current `subst` drive (#1414) |
| Map a network drive (`map-network-drive`) | Menu / Palette | Assigns a share to a drive letter in the standard OS dialog (equivalent to `net use`; #1378) |
| Disconnect a network drive (`disconnect-network-drive`) | Menu / Palette | Disconnects the current network drive (#1378) |
| [Open Recycle Bin](#open-recycle-bin) | Menu only | Opens the Recycle Bin in the active pane |
| [Open Virtual Trash](#open-virtual-trash) | Menu only | Opens the restore screen of the Virtual Trash (Undo / Delete Permanently / Empty All) |
| [Direct path entry](#direct-path-entry) | `L` | Moves to the specified path |
| [Cursor movement](#move-cursor) | Arrow keys | Moves the cursor in the list |
| [Move to first / last](#go-to-first--last) | `Ctrl+Home` / `Ctrl+End` (range selection with `Shift`) | Moves the cursor of the list / tree to the first / last item |
| [Switch panes](#switch-pane) | `Tab` / `Shift+Tab` | Switches the focus among the address bar, the command bar, the tree view and the panes |
| [Focus Other Pane](#focus-other-pane) | `F6` | Moves only the focus to the other pane without going through the bars or the tree (absolute left / right specification is in the palette) |
| [Exit the application](#exit-application) | `Escape` | Shows the exit confirmation dialog and exits the application |

---

## 3. Selection Commands

"Selection" and "mark" refer to the same checked state. In what follows, to match the UI wording,
the commands that choose the target of a batch operation are called "mark".

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Select / clear](#toggle-selection) | `Space` | Toggles the selection at the cursor position |
| [Select all / clear all](#mark-all--clear-all) | `Home` | Toggles the selection of all files |
| [Select All](#select-all) | `Ctrl+A` (list only) | Selects all files (does not toggle) |
| [Mark by pattern](#mark-by-pattern) | `G` | Marks the items that match a pattern together (type restriction, clearing, inversion, regular expressions, presets) |
| [Mark by preset](#mark-by-preset) | Menu only | Chooses a registered pattern by name and marks |
| [Toggle last pattern mark](#toggle-last-pattern-mark) | Menu only | Toggles the marks with the pattern confirmed last |
| [Invert marks](#invert-marks) | `Shift+Home` | Inverts the mark of every item except `..` individually |
| [Mark by folder comparison](#mark-by-folder-comparison) | Menu only | Marks the items that fall under the differences against the opposite pane |
| [Restore marks](#restore-marks) | Menu / Palette | Marks again the items that were marked before the last file operation (#1394) |
| [Mark from cursor to end](#mark-from-cursor-to-end) | Menu / Palette | Adds marks from the cursor row to the end (#1346) |
| [Mark from start to cursor](#mark-from-start-to-cursor) | Menu / Palette | Adds marks from the start to the cursor row (#1346) |
| [Mark range from last mark](#mark-range-from-last-mark) | Menu / Palette | Adds marks from the last marked position to the cursor row (#1346) |
| [Mark same extension](#mark-same-extension) | Menu / Palette | Marks the rows with the same type and the same extension as the cursor row (#1459) |
| [Mark same base name](#mark-same-base-name) | Menu / Palette | Marks the rows with the same base name as the cursor row regardless of type (#1459) |
| [Copy marks to other pane](#copy-marks-to-other-pane) | Menu / Palette | Copies the marks of the active pane to the items with the same name in the opposite pane (#1459) |
| [Copy marks from other pane](#copy-marks-from-other-pane) | Menu / Palette | Copies the marks of the opposite pane to the items with the same name in the active pane (#1459) |

---

## 4. View Mode Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Refresh](#refresh) | `F5` | Re-enumerates the active pane |
| [Single pane view](#single-pane-view) | `1` | Switches to single pane mode |
| [Dual pane view](#dual-pane-view) | `2` | Switches to the side-by-side display of two screens |
| [Toggle the folder tree](#toggle-tree-view) | `3` | Toggles the display of the folder tree on and off |
| Expand Tree to Current Folder (`tree-reveal-current`) | Tree margin menu / Palette | Opens the tree down to the current folder (#1752) |
| Collapse All Tree Nodes (`tree-collapse-all`) | Tree margin menu / Palette | Collapses all the nodes of the tree (#1752) |
| Collapse Tree Except Current Folder (`tree-collapse-others`) | Tree margin menu / Palette | Collapses the tree leaving only the branch that leads to the current location (#1468) |
| Lock / unlock the tree selection (`toggle-tree-lock`) | View menu / Tree margin menu / Palette (no default key) | While locked, moving the selection in the tree does not move the pane, and `Enter` moves to the selected node. Lasts for the session only (#1898. For details, see "Selection lock" in treeview.md) |
| Filter Tree (`tree-filter`) | `/` (while the tree has focus) / Tree margin menu / Palette | Narrows the nodes of the tree by the typed word (#1447. For details, see [Instant filter](#instant-filter)) |
| [Toggle the toolbar](#toggle-toolbar) | Menu / Palette | Toggles the display of the toolbar (command bar) on and off |
| [Toggle the status bar](#toggle-status-bar) | Menu / Palette | Toggles the display of the status bar on and off |
| [Focus the address bar](#focus-the-address-bar) | `Ctrl+L` / `Tab` cycle / Palette | Switches the breadcrumbs to an input field to edit the path |
| [Toggle the grid view](#toggle-griddetails-view) | Menu only | Toggles between the details view and the grid (large icon) view |
| [Change the icon size](#change-icon-size) | `Ctrl+Wheel` | Switches the icon size of the grid among medium / large / extra large |
| [Change the sort order](#change-sort-order) | Menu / Palette | Changes the sort key (name / size / date modified / date created / type) and ascending / descending from the keyboard |
| [Multi-level sort](#multi-level-sort) | `Ctrl`+click on the column header / Menu / Palette | Orders the items that tie on the primary key by a second and a third key |
| Choose Grouping (`group-menu`) | Menu / Palette | Opens a popup to choose the grouping key (for details, see [Group display of the ListView](../ui/listview.md#group-display-880)) |
| Grouping keys (`group-none` / `group-by-*`) | Palette only | Groups by name / type / date modified / date created / size and the metadata columns, or does not group (#880 / #1291 / #2570) |
| [Toggle hidden files](#toggle-hidden-files) | Menu only | Toggles the display of hidden files on and off |
| [Include Subfolders](#include-subfolders) | Menu / Palette | Merges all the items underneath into one list / returns to the original folder |
| [Suspend always-hidden patterns](#suspend-always-hidden-patterns) | Menu / Palette | Releases / resumes, for the session only, the always-hidden patterns common to all folders |
| Pause auto update (`toggle-auto-update`) | Menu / Palette | Pauses / resumes the auto update (the state is not saved. For details, see [Feature Specification §8](../features.md#8-automatic-refresh-and-following-devices)) |
| [Filter by preset](#filter-by-preset) | Menu / Palette | Adds a built-in condition such as "Modified today", "Modified this month" or "1 MB or larger" to the instant filter |
| [Toggle held filter](#toggle-held-filter) | Menu / Palette / `Shift+Enter` (while typing a filter) | Moves the matching word of the instant filter to the held state / releases it |
| Toggle applying the held filter to operations (`toggle-held-filter-scope`) | Menu / Palette | Switches whether the matching word of the held filter also applies to copy / move and folder size (#2229. For details, see [Feature Specification §3](../features.md#3-search-and-filtering)) |
| [Switch the displayed columns](#switch-displayed-columns) | Menu only | Toggles the display of each column of the details view on and off |
| [Toggle the preview](#toggle-preview-pane) | `F3` | Toggles the display of the preview pane on and off |
| Toggle Details Pane (`toggle-info-pane`) | Menu / Palette | Toggles the display of the details pane (the *Details* tab of the preview pane) (#1507) |
| Toggle Preview in Separate Window (`toggle-preview-window`) | Menu / Palette | Moves the side pane to a floating separate window / returns it to the right dock. No default key (#1443) |
| Toggle Preview Window Always on Top (`toggle-preview-window-topmost`) | Menu / Palette | Switches whether the separate window is always on top (default ON; #1443) |
| Switch Side Pane Tab (`switch-side-pane-tab`) | Palette only | Switches the *Details* / *Preview* tab of the preview pane (#1507) |
| [Advance the preview through files](#advance-preview-through-files) | Palette / right-click on the preview | Moves what the preview shows to the next / previous file in the same folder (#1408) |
| [Preview slideshow](#preview-slideshow) | Palette / right-click on the preview | Keeps advancing automatically to the next file at a fixed interval (a toggle between start and stop; #2015) |
| Pick Preview Text Encoding (`preview-encoding`) | Menu / Palette | Shows the preview text again in the specified encoding (valid only while that file is shown. For details, see [Feature Specification §4](../features.md#4-display-and-views)) |
| Load the Whole Preview Text (`preview-load-full`) | Menu / Palette | Reads again the text that was cut at the start, up to 8MiB (#2002) |
| Load the Excluded File into the Preview (`preview-load-excluded`) | Menu / Palette | Loads the text of a file that falls under the exclusion patterns of automatic loading (#1471) |
| Rotate the Preview Image Left (`preview-rotate-left`) | Menu / Palette | Rotates only the display 90 degrees to the left (the file is not rewritten; #1488) |
| Rotate the Preview Image Right (`preview-rotate-right`) | Menu / Palette | Rotates only the display 90 degrees to the right (#1488) |
| Flip the Preview Image Horizontally (`preview-flip-horizontal`) | Menu / Palette | Flips only the display horizontally |
| Flip the Preview Image Vertically (`preview-flip-vertical`) | Menu / Palette | Flips only the display vertically |
| Show the Preview Image at Actual Size (`preview-actual-size`) | Menu / Palette | Shows the image at actual size |
| Fit the Preview Image to the Pane (`preview-fit`) | Menu / Palette | Shows the whole image, fitting it into the frame (fit) |
| Copy the Preview Image (`preview-copy-image`) | Menu / Palette | Puts the image in the orientation that is visible on the clipboard as `CF_DIB` |
| Copy the Preview Selection (`preview-copy-text`) | Menu / Palette | Copies the rectangular selection of the preview text (the linear selection if there is none) (#2003) |
| [Pick Archive File Name Encoding](#pick-archive-file-name-encoding) | Menu / Palette | Switches the code page used to read the file names of an archive, for that archive only (`archive-encoding`; #1502) |
| [Enter Archive Password](#enter-archive-password) | Menu / Palette | Explicitly deposits the key of an encrypted archive (`archive-password`; #2177) |
| [Apply view settings to all subfolders](#apply-view-settings-to-all-subfolders) | Menu only | Recursively applies the view settings of the current folder to everything under it |
| [Reset View Settings for This Folder](#reset-view-settings-for-this-folder) | Menu / Palette | Discards the individual view settings of the current folder and returns to the default |
| [Sync panes by path](#sync-panes-by-path) | `O` / `Ctrl+O` | Makes the displayed path match the other one of the 2 screens |
| [Navigation Sync](#navigation-sync) | Menu / Palette | Keeps the opposite pane following later moves (toggle) |
| [Swap Pane Contents](#swap-pane-contents) | Palette | Swaps what the left and right panes show |
| [Open in the Other Pane](#open-in-the-other-pane) | Right-click / Palette | Opens the folder at the cursor position in the other pane while keeping the current location (in single pane, switches to 2 panes and opens; #1496) |
| [Change the theme](#change-theme) | Settings dialog | Switches the color theme |

Among the toggle items, the main ones — folder tree / toolbar / status bar / grid view /
hidden files / preview / details pane / pause of auto update / suspension of always-hidden patterns /
navigation sync / include subfolders / held filter and its scope / 1 screen · 2 screens /
icon size (3 levels) — have their state shown by a check mark at the time the *View* menu is
opened (#1266 / #1375 / #1505 / #1457).
The complete set is defined by the definitions that have `checked: Some(..)` in `command_registry.rs`
(the sort and grouping keys also get a check on the current key by the same mechanism). The state
is re-applied from the current value each time the menu is opened, so it does not drift from the
real state even when the pane, tab or folder is switched
([Layout specification](../ui/layout.md#22-menu-bar)).

---

## 5. Tab Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [New tab](#new-tab) | `Ctrl+Insert` / `Ctrl+T` | Opens a new tab (by default, the current path) |
| [Close tab](#close-tab) | `Ctrl+F4` / `Ctrl+W` / middle click | Closes the currently active tab (the right-click menu acts on the tab that was clicked) |
| [Open in new tab](#open-in-new-tab) | Middle click | Opens the folder at the cursor position in a new background tab |
| [Previous tab](#previous-tab) | `Ctrl+PageUp` | Switches to the previous tab |
| [Next tab](#next-tab) | `Ctrl+PageDown` | Switches to the next tab |
| [Tab list](#tab-list) | `Ctrl+↓` | Narrows down the open tabs and the closed tabs in a list, chooses one and switches to it |
| [Duplicate tab](#duplicate-tab) | — | Opens one more tab with the same location, view state and navigation history as the reference tab |
| [Lock tab](#toggle-tab-lock) | — | Makes the reference tab unclosable and diverts moves made in place to a new tab |
| [Move tab to other pane](#move--copy-tab-to-other-pane) | — | Moves the reference tab to the other pane (right-click on the tab bar and drag also work; #1417) |
| [Copy tab to other pane](#move--copy-tab-to-other-pane) | — | Duplicates the reference tab into the other pane (#1417) |
| [Rename tab / tab color](#rename-tab--tab-color) | — | Gives a custom name and color to the location of the reference tab (from a right-click on the tab bar; #1437) |
| [Reopen closed tab](#reopen-closed-tab) | — | Reopens the tab closed most recently (`reopen-closed-tab`; #1343) |
| [Close other tabs](#close-other-tabs) | — | Closes all tabs other than the reference tab |
| [Close tabs to the left](#close-tabs-to-the-left) | — | Closes the tabs to the left of the reference tab |
| [Close tabs to the right](#close-tabs-to-the-right) | — | Closes the tabs to the right of the reference tab |
| [Move tab left / right](#move-tab-left--right) | — | Reorders the active tab from the keyboard |
| [Select tab by number](#select-tab-by-number) | — | Switches directly to the 1st to 8th / the last tab |
| [Tab sets](#tab-sets) | — | Saves the tab layout of both panes under a name, and opens (replace / append) or deletes it |

---

## 6. Network Connection Commands

The list corresponds to the order of the *Network* menu. For the 5 services that use OAuth
(Microsoft 365 / OneDrive Personal / Google Drive / Dropbox / Box), once authenticated, the menu
item itself is replaced with the sign-out one (decided in `WM_INITMENUPOPUP`). Therefore, on the
menu only one of sign-in and sign-out appears.

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Connect to an SMB share](#smb-connect) | Menu only | Enters the host / share and the credentials and connects |
| [Manage connected SMB shares](#smb-connect) | Menu only | Lists, edits and deletes the saved SMB connections |
| [Connect to an SFTP server](#sftp-connect) | Menu only | Registers and opens an `sftp://` destination |
| [Connect to an FTP server](#ftp--ftps-connect) | Menu only | Registers and opens an `ftp://` / `ftps://` destination |
| [Connect to a WebDAV server](#webdav-connect) | Menu only | Registers and opens a `webdav://` / `davs://` destination |
| [Connect to S3 / S3-compatible storage](#s3--s3-compatible-storage-connect) | Menu only | Registers and opens an `s3://` / `s3http://` destination |
| [Connect to a Seafile server](#seafile-connect) | Menu only | Registers and opens a `seafile://` / `seafilehttp://` destination |
| [Manage Connections](#manage-connections) | Menu only | Lists, creates, edits, disconnects and deletes the saved connections of SFTP / FTP / WebDAV / S3 / Seafile |
| [Sign in to Microsoft 365](#sign-in-to-microsoft-365) | Menu only | Connects to SharePoint / OneDrive Business |
| [Sign out of Microsoft 365](#sign-out-of-microsoft-365) | Menu only | Disconnects the Microsoft 365 connection |
| [Sign in to OneDrive Personal](#sign-in-to-onedrive-personal) | Menu only | Connects to OneDrive Personal |
| [Sign out of OneDrive Personal](#sign-out-of-onedrive-personal) | Menu only | Disconnects the OneDrive Personal connection |
| [Sign in to / out of Google Drive](#sign-in-to--out-of-google-drive) | Menu only | Connects to / disconnects from Google Drive |
| [Sign in to / out of Dropbox](#sign-in-to--out-of-dropbox) | Menu only | Connects to / disconnects from Dropbox |
| [Sign in to / out of Box](#sign-in-to--out-of-box) | Menu only | Connects to / disconnects from Box |
| [Manage Cloud Connections](#manage-cloud-connections) | None | Manages enabling / disabling and the credentials of the cloud connections |

---

## 7. Search / Omnibar Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Incremental search](#incremental-search) | `Shift+[A-Z]` | Jumps to the item that starts with the typed characters (the modifier key can be changed with `[incremental_search]`) |
| [Instant filter](#instant-filter) | `/` | Narrows the displayed list by the typed word |
| [Search mode](#search-mode) | `S` / `Ctrl+F` | Enters a search word and opens the result as `search://` |
| [Find empty folders](#find-empty-folders) | Menu only | Opens the empty folders under the current folder as a search result |
| [Search with Saved Filter](#search-with-saved-filter) | Palette only | Chooses a saved filter and opens the result of searching with its conditions |
| [Command palette](#command-palette) | `:` | Enters a command name and runs the command |

---

## 8. Bookmark / Pinned Folder Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Toggle Bookmark](#toggle-bookmark) | `Q` | Adds / removes the current folder to / from the bookmarks |
| [Bookmarks](#bookmarks) | `Ctrl+B` | Opens the dialog that lists the bookmarks |
| Copy to Folder under a Bookmark (`copy-to-folder-menu`) | Palette only | Chooses the destination from the hierarchical menu of the bookmarks and copies (#1359) |
| Move to Folder under a Bookmark (`move-to-folder-menu`) | Palette only | Chooses the destination from the hierarchical menu of the bookmarks and moves (#1359) |
| [Toggle Pinned Folder](#toggle-pinned-folder) | `^` | Adds / removes the current folder to / from "Pinned" in the tree |

---

## 9. Settings / Help Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Open settings](#open-settings) | Menu only | Opens the settings dialog |
| [Keyboard shortcuts](#keyboard-shortcuts) | `F1` | Shows the list of keyboard shortcuts |
| [About](#about) | Menu only | Shows the version information dialog |
| Notification History (`notifications`) | Menu / Palette | Looks back, in a list, at the toasts that disappeared automatically (#1411) |
| Job List (`jobs`) | Menu / Palette | Lists the running and waiting jobs and cancels them individually. The results of finished jobs can also be reviewed (#2019 / #2020) |
| Operation Log (`operation-log`) | Menu / Palette | Lets the record of file operations that went through `JobManager` (including Undo and Redo, and permanent deletion, compression, extraction and sync, which are outside the scope of Undo) be searched and exported even after a restart. The record is `operation_log.jsonl` next to the exe (#1449) |
| Export Settings (`settings-export`) | Menu / Palette | Writes `config.toml` and the tags together into one zip (for details, see [Configuration 3.4](configuration.md#34-exporting-and-importing-settings)) |
| Import Settings (`settings-import`) | Menu / Palette | Reads the settings from an exported zip (for details, see [Configuration 3.4](configuration.md#34-exporting-and-importing-settings)) |

---

## 10. Window Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [New window](#new-window) | Menu only | Opens a new window with the current location as its first tab |
| Center Window (`center-window`) | Palette only | Moves the window to the center of the primary monitor (a manual way to bring it back when it has gone off screen; #1419) |
| [Exit](#exit-application) | Menu only | Closes all windows and exits the application (exits without hiding even while stored in the tray) |

---

## Detailed Command Specification

### File Operations

#### Operation Target

The target of [Delete](#delete) / [Delete Permanently](#delete-permanently) / [Rename](#rename) /
[Batch Rename](#batch-rename) / [Copy](#copy) / [Move](#move) is decided by **the side that last
had focus**. In the file list it is the selected items (the cursor row if nothing is selected); in
the tree it is the selected tree node.

The target's file system is decided **together with** the target, as one pair. For a tree target the
file system is resolved from the node's path; for a file list target the active pane's current file
system is used. The tree can point to a different location than the active pane (deleting a cloud
node while a local folder is open, renaming a local node while a cloud folder is open, and so on),
so taking only the target from the tree and the file system from the active pane would submit an
operation with a path and a file system that do not match.

The form of the path handed to the file system is also decided by where the target came from, and is
always **that file system's boundary form** (an absolute path for local, an in-archive path for an
archive, an absolute path on the server for SFTP / FTP / WebDAV / S3, an item ID for Google Drive /
Box). It is a different thing from the canonical URL shown on screen and put on the clipboard
(`sftp://user@host/…`); handing that to an operation would be interpreted as a different path on the
server.

When the target's file system cannot be resolved (signed out, connection lost, etc.), the operation
is not performed — the active pane's file system is not used as a substitute. Whichever of
[Copy](#copy) / [Move](#move), [Create Link](#create-link),
[Copy / Move to Bookmarked Folder](#copy--move-to-bookmarked-folder), [Delete](#delete),
[Compress](#compress) and [Rename](#rename) it comes from, the user is told with the **same single
message** (#2115; if each entry point had its own wording, a silent no-op would return whenever an
entry point is added). In a cross-aggregated list (`pinned://` / `tag://{id}`) the file system is
resolved per row, so the message adds **the number of rows that could not be resolved and the name of
the first one** — the rule "if even one cannot be resolved, the whole selection is refused" stays as
it is, and only which row caused it is returned to the user. Drag & drop is out of scope: whether it
is allowed is shown by the cursor during the drag (prohibited), and nothing is shown at drop time.

#### Read-Only Locations

In file systems that do not support writing (inside a nested archive or inside an archive other than
ZIP, pseudo roots such as `drives://`, the Recycle Bin list), commands that write are rejected
**before execution**. The decision is made only by whether the file system has write capability
(`as_writable()`), never by a kind such as "is it an archive".

**A ZIP in a physical archive is writable** (#1477). Nested archives (a temporary copy that was
opened), and 7z / RAR / tar family / single-file compression / CAB / ISO / LZH are read-only as
before. The following can be done inside a ZIP.

- Adding by copy, paste, or drag & drop (a same-name item asks for overwrite confirmation), new
  folder, new file, rename, duplicate, move (into an archive, out of an archive, within an archive),
  and changing the modified time (there are no created or accessed times).
- Delete **does not go through the Recycle Bin and cannot be restored** (treated the same as
  permanent deletion). A delete inside an archive is not covered by [Undo](#undo), and a copy
  into an archive cannot be undone either. A move from local into an archive can be undone (it reads
  back from the archive and deletes the archive side).
- Changing attributes, Unblock, and creating links are not supported. Renaming an in-archive node on
  the tree is not possible either.
- The following archives are rejected with an error **at the start of the operation**: those that
  contain encrypted entries, ZIP64 (over 4 GiB or 65535 or more entries), and archives with leading
  data such as self-extracting ones, and split archives.
- Transfers by copy / move and bulk timestamp changes are combined into one rewrite. Rename
  (including batch rename), duplicate, delete and create rewrite the archive once per operation (once
  per item for batch rename and duplicate), so it takes time for a big archive. A rewrite writes the
  whole archive to a temporary file in the same folder and replaces the original atomically. Entries
  that are not touched are copied in their original byte ranges, so existing names (including their
  character encoding) and compressed data do not change. If another program has the archive open, the
  replacement fails and the archive is unchanged.

**The creating commands that write into the current folder** ([New Folder](#new-folder),
[New File](#new-file)) additionally reject **synthetic views that have no entity**, such as
search results and tag lists (including the case where the current `as_writable()` can return true,
because the base file system delegated to is writable) (#2256). The decision checks whether it is a
synthetic view first and then looks at `as_writable()` — search results delegate to the base and
return true, so `as_writable()` alone cannot tell them apart, and tag aggregation returns `None`, so
checking it later would produce the "read-only" message (so that both synthetic views show the same
message).

**[Duplicate](#duplicate) is an exception** (#2261). In search results the destination is the original
parent folder of each item rather than the current folder, so a synthetic view is not rejected across
the board — only the tag list (where the source file system differs per item) is still rejected.

The target commands are the following.

- Those that write into the current folder: [New Folder](#new-folder),
  [Move Selection to New Folder](#move-selection-to-new-folder), [New File](#new-file),
  [Paste from Clipboard](#paste-from-clipboard)
- Those that write into a chosen **subfolder**: [Paste into Selected Folder](#paste-into-selected-folder)
  (the decision is made not on the current folder but on the file system resolved from the chosen row)
- Those that delete or rewrite the target itself: [Delete](#delete), [Delete Permanently](#delete-permanently),
  [Rename](#rename) (including [edit in place](#rename-edit-in-place)), [Batch Rename](#batch-rename),
  [Duplicate](#duplicate), [Change Timestamp](#change-timestamp), [Move](#move),
  [Move Keeping Folders](#copy-keeping-folders--move-keeping-folders),
  [Move Flattening Folders](#copy-flattening-folders--move-flattening-folders)

**Only in the Recycle Bin list, the delete commands are outside this restriction.** Items in the
Recycle Bin do not pass through the write capability, but they can be permanently deleted with the
shell's `delete` verb (the verbs of a Recycle Bin item that can be confirmed on a real machine are
the four `undelete` / `cut` / `delete` / `properties`). [Delete](#delete) and
[Delete Permanently](#delete-permanently) are enabled in the Recycle Bin, and both are in fact permanent
deletion through the shell. **[Rename](#rename) and [Batch Rename](#batch-rename) stay grayed
out** — there is no `rename` verb, so enabling them would only make them pressable and nothing would
happen. Move, Duplicate and Change Timestamp stay grayed out for the same reason.

There are two stages of rejection.

1. In the menu bar, command bar, command palette and context menu, the item is **grayed out**.
2. At run time the same decision is made, and if it cannot be executed, a warning toast "This
   location is read-only" is returned **before any confirmation dialog or input dialog is shown**.
   Keys assigned in `[keybindings]` of `config.toml` do not go through the menu's grayed-out display,
   so this is the final safeguard.

The file system used for the decision is **decided together by the side that decided the target**.
When the tree has focus, the target is the tree's selected node, so the file system is also resolved
from that node's path. The active pane's current file system is not used — the tree can point to a
different location than the active pane (deleting a local folder on the tree while an archive is
open, etc.), so using the pane side would block a legitimate operation and would also submit an
operation with a path and a file system that do not match.

So the second stage (at run time) is always decided regardless of where the focus is. The same goes
for routes that call with the target's file system stated explicitly, such as deleting from the
results of [Find Duplicate Files](#find-duplicate-files).

Only the first stage (grayed-out display) is an exception: **it does not decide when the target is a
tree node**. Resolving the node's file system requires going through the router, and for an archive
that would mean opening the entity. This decision runs every time the menu opens and every time the
selection changes, so it cannot be put there. The result is that the item is not grayed out and the
command runs and returns with a warning toast.

[Copy](#copy) and [Copy to Clipboard](#copy-to-clipboard) are not subject to the restriction.
They **take things out of** a read-only location and no writing occurs.

#### Confirmation Policy

"Where to stop and ask" can be chosen with the setting `[confirmations]`
([configuration.md](configuration.md#119-confirmation-policy-confirmations)) (#1484).
**Every default is the current behavior**, so if you have not touched the setting, the description of
each command below applies as is.

- **Confirmation before an operation** (`before_copy` / `before_move` / `before_delete` /
  `before_permanent_delete`). The two for delete are on by default, so for them this is a toggle on
  the side that **reduces** confirmations. Copy / move are off by default, and when turned on, the
  user is asked just before the transfer, e.g. `Copy { $count } item(s) to "{ $dest }"?`. Because
  this confirmation sits at the merge point of transfers, it appears not only for keys and menus but
  also for **drag & drop, paste, transfer to a bookmarked folder, and
  [Move Selection to New Folder](#move-selection-to-new-folder)**. It does not appear for the
  restoring transfer of [Undo](#undo). The confirmation for deleting an item in the Recycle Bin
  and the one for [Empty Recycle Bin](#empty-recycle-bin) are shown by Windows, so this setting cannot
  turn them off. [Compress](#compress) and [Extract](#extract) have no dedicated toggle — a destination input
  dialog is always shown before either runs, so layering one on top would ask the same question twice
  (the route that takes items out of an archive goes through a transfer, so the copy toggle applies).
  It also does not appear for [Synchronize folders](#synchronize-folders) (that is a separate mechanism
  that shows the differences as a list and gets approval before running; **decided to be a permanent
  exception**, #1916). [Duplicate](#duplicate) does not go through the merge point of transfers, but
  **`before_copy` does apply** — for one item the name input dialog doubles as the approval, so it is
  not layered, and only for several items the user is asked `Duplicate { $count } item(s)?` (#1924;
  duplicate is also listed on the unattended-mode side, but that is a separate matter).
  **Only [Move Selection to New Folder](#move-selection-to-new-folder) asks after the folder is
  created** — because it submits the transfer after receiving the completion notification of the
  creation. If the user declines, an empty folder is left.
- **Default behavior when nothing is marked** (`unmarked_action`). The default `"operate"` is exactly
  what each command describes as "if not even one item is selected, the item at the cursor position is
  the target". `"mark"` only marks the cursor position and does not start the operation (pressing
  again executes it), and `"nothing"` does nothing. It applies only to **file operations that consume
  the mark set as their target**; commands that look only at the one item at the cursor position, such
  as [Execute](#execute), [Edit](#edit) and [Show Properties](#properties), do not change.
  **Even when the folder tree has focus, only the commands whose target is a tree node pass through**;
  [Duplicate](#duplicate), [Split File](#split-file), [Join Files](#join-files),
  [Change Attributes](#change-attributes) and [Change Timestamp](#change-timestamp) have the file list fixed as
  their target, so they apply regardless of focus. [Extract](#extract) is fixed to the file list **only
  while inside an archive** (taking items out of an archive targets only the selection in the list).
  When the cursor is on `..`, nothing is marked either (`..` is not a target of operations).
- **Confirmation of the destination** (`ask_transfer_destination`; #1403). Off by default. When on,
  the destination input dialog is also shown for two-pane [Copy](#copy) / [Move](#move) (including
  the keeping-folders / flattening variants). The initial value is the opposite pane. **It applies
  only to this entry point** — drag & drop, paste,
  [Copy / Move to Bookmarked Folder](#copy--move-to-bookmarked-folder) and
  [Move Selection to New Folder](#move-selection-to-new-folder) do not show it, because the
  destination is decided by the operation itself. It applies independently of the confirmation before
  an operation. **The use of stopping an accidental drop (the Tablacus `confirmdrop` equivalent that a
  follow-up comment on #1403 named) is covered not by this setting but by `before_copy` /
  `before_move` above** — those also appear for drag & drop and state the count and the destination.
  This destination input dialog also has a "Conflict" combo (#2017), where the policy for same-name
  conflicts for that one transfer only can be chosen. The initial value is
  `[file_operations] unattended`. A single pane shows this dialog from the start, so it can be chosen regardless of this
  setting.

Note that this setting is not reflected in the grayed-out display of commands. "It could run but
cannot be pressed" does more harm, which is the same judgment as the first stage of
[Read-Only Locations](#read-only-locations).

#### Copy

- **Behavior**: Copies one or more selected items to another folder.
- **Details**:
  - If one or more items are selected, the selected items are copied.
  - If not even one item is selected, the item at the cursor position is copied.
  - In single-pane view, a destination folder path input dialog is shown.
  - In two-pane view, the folder path of the opposite pane becomes the destination folder path.
  - If the setting `[confirmations] ask_transfer_destination`
    ([configuration.md](configuration.md#119-confirmation-policy-confirmations)) is enabled, the
    destination input dialog is shown even in two-pane view (#1403). The initial value is the folder
    path of the opposite pane, so pressing Enter as is gives the same result as above, and rewriting
    it lets you copy to any location. The dialog is the same as the one in single-pane view. It is
    independent of the `before_copy` confirmation; if both are enabled, the confirmation is also shown
    after the destination is entered.
  - The destination input dialog (in single-pane view, or when the setting above is enabled) has a
    **"Conflict" combo** (#2017). From "Ask / Overwrite / Skip / Keep both / Keep the newer one" you can
    choose the policy for same-name conflicts **for that one transfer only**. The initial value is the
    current value of `[file_operations] unattended`, so pressing Enter as is follows the setting. The
    choice is not written back to the setting, and the next transfer or redo returns to the value of
    the setting. It is translated into shell flags for local-to-local and into `ConflictResolver` for
    everything else, so it takes effect on all the same routes as unattended mode (#1448). Drag & drop,
    paste and transfer to a bookmarked folder have no place to choose it, so they stay with the
    unattended mode of the setting.
  - When the dialog is opened from [Copy As](#copy-as--move-as), a "Name" row is also added to
    this dialog (#1473). It is not shown with a plain `C` / `M`.
  - The copy destination input dialog also has a **"Verify after copying" check** (#1387; in the move
    dialog it becomes "Verify before deleting the source", whose initial value is
    `verify_after_move`, #2621). When checked, after the copy the source and destination of the
    carried files are read again and compared by SHA-256, and those that did not match and those that
    could not be compared because they could not be read are shown in the list at completion. The
    initial value is `[file_operations] verify_after_copy` (off by default), and the choice is not
    written back to the setting. A transfer that does not go through the dialog stays with the value
    of the setting. For details, see [configuration.md](configuration.md#verify_after_copy-1387).
  - **Move verification** (#2621; [configuration.md](configuration.md#verify_after_move-2621)):
    (a) A streaming move (across cloud, SFTP, etc.) copies, then verifies, group by group, and deletes
    the source only for the top-level items that matched. (b) A top-level item to which even one
    problem row belongs keeps its source as a whole folder. (c) A local move across volumes (C: to D:,
    local to NAS) is not handed to the shell's move; it is split into the shell's copy, verification and
    deletion (the source is deleted through the Recycle Bin). A same-volume move (re-linking) and a
    move that completes inside a server of the same account are not verified. (d) If any item kept its
    source, no Undo record is taken (an intermediate state where the source also remains, the same as
    #544). (e) If the verification is canceled, sources that were not verified are not deleted. (f) The
    restoring transfer of Undo is not verified.
  - While copying, a progress dialog is shown and canceling is possible.
  - If the destination folder does not exist, the folder is created automatically.
  - If a file with the same name exists in the destination folder, an overwrite confirmation dialog is
    shown. The dialog lists the size and modified time of the source and the destination, and marks
    the newer one and the larger one. **The "newer" mark is put only on a difference that exceeds the
    modified-time tolerance** (`[file_operations]` `timestamp_tolerance_secs`; default 2 seconds;
    #1485) — the same rule as Mark by folder comparison and folder synchronization. Only the mark
    changes; which one is overwritten does not. The choices are "Overwrite", "Skip", "Keep both" and
    "Cancel", and "Keep both" copies under another name such as `foo~1.txt` while keeping the existing
    one. When several items are being operated on, "Apply to all remaining files" can be checked, and
    it applies to every choice.
  - When the transfer completes within the OS shell transfer, such as within the same local drive, the
    standard Windows conflict dialog is shown instead.
  - With the setting `[file_operations] unattended`
    ([configuration.md](configuration.md#118-copy--move-behavior-file_operations)), **deciding the
    default behavior for same-name conflicts beforehand lets the transfer run without showing the
    confirmation dialog** (unattended mode, #1448). The choices are "Overwrite", "Skip", "Keep both"
    and "Keep the newer one", and the default `"off"` is the behavior of asking every time described
    above. The rules of application are as follows:
    - **It applies only to copy and move and to their [redo](#redo)**. The restoring transfer of
      [Undo](#undo) asks for confirmation regardless of the setting (silently handling an existing
      item at the restore destination would make Undo a second destruction). It does not apply to
      [Duplicate](#duplicate), [Synchronize folders](#synchronize-folders) or [Extract](#extract).
    - **With "Keep the newer one", an item whose modified time cannot be obtained on even one side is
      skipped** (so is an item with the same time). **The tolerance does not apply to this decision**
      (#1485) — local-to-local is left to `FOFX_KEEPNEWERFILE` and it is Windows that compares the
      times, and loosening only one side would make the same setting and the same operation a different
      thing depending on the kind of destination. Since it cannot ask, it has to lean to one side, and
      the side that does not destroy the existing item is chosen.
    - **The naming of "Keep both" differs by route, and the local spelling is not specified**. It is
      left to the shell, so the OS and the locale decide (in measurement it even differed from the
      spelling stated by the OS confirmation dialog in the same environment). Cloud / connection file
      system / cross-file-system uses `foo~1.txt` (#801).
    - **Every policy merges into an existing folder and works per "conflicting file"**. A folder is not
      skipped as a whole or renamed just because the destination has a folder of the same name.
    - **"Skip" and "Keep both" open the conflicting folder and then queue**. For the former there is no
      corresponding `FOF_*`, and the latter's `FOF_RENAMEONCOLLISION` does not merge the folder but
      renames it as a whole (both by measurement). If both sides are folders, it descends into them and
      queues only the leaves it reached — skip drops the leaf, and keep both hands over the leaf so that
      it is renamed file by file. Items excluded according to the policy are not reported as "could not
      be transferred" (they were not transferred exactly as the user chose, so it is not a miss). Only a
      folder that could not be enumerated when trying to descend is reported as a miss.
    - **Skip does not suppress the overwrite confirmation**. Conflicting items are not handed over, so
      it normally does not appear, and when it does, it is only a race where another process created the
      same name between the decision and the execution. Suppressing it there would overwrite the existing
      item without confirmation (stopping is better than destroying).
    - **In a move, the opened source folder is deleted when it becomes empty**. Only the children that
      were descended into are moved, and the folder itself is not. A folder with a skipped child left in
      it stays.
    - **Only in unattended mode, the OS error UI is also suppressed** (`FOF_NOERRORUI`; #1904). Without
      it, a single failed item would bring up a shell modal and the unattended run would stop there
      (measurement: copying while the destination was held open exclusively showed "Folder In Use").
      With the default (`"off"`), the OS error UI appears as before — on a route where the user is
      assumed to be sitting at the screen, being able to choose retry on the spot is faster.
  - **Items that were not carried are shown in a list at completion** (#1904). If there is even one
    skip or failure, a dialog is shown, and with 0 it is not. The list has "Name / Location / Reason",
    and the items checked can be retried as they are. The rules are as follows:
    - **What is listed is not necessarily a top-level item**. If only one item inside a folder failed,
      that leaf is listed. The parent folder is shown in "Location" because several leaves with the same
      name can line up.
    - **Skips and failures are not folded into the same reason**. The former is a result exactly as the
      user chose, and the latter is a problem to fix, so the meaning of a retry differs. An item for
      which it is not known whether it was carried stays as "Unknown" and is not leaned to the "carried"
      side.
    - **An item that failed because it was in use gets its holder added to the reason** (#1348). When it
      failed with a sharing violation or access denied code, Restart Manager is queried for "app name
      (PID n)" and the reason becomes the form `{reason} (open in: {apps})`, where the reason is the
      OS message. The shell reports only the source, so for a destination-side code
      (`COPYENGINE_E_*_DEST`) the path that should have been created at the destination is built and
      queried. If it cannot be looked up, only the OS message is shown.
    - **A retry is submitted with unattended mode removed**. Submitting an item that was skipped by the
      policy with the same policy would only skip it again for the same reason, and the point of a retry
      is "this time I want to decide individually".
    - **Leaves underneath are restored with their hierarchy**. If `box` was carried and
      `box\inner\b.txt` failed, the landing of the retry is `<destination>\box\inner\b.txt`.
    - **A retry carries again per row's source file system** (#2648). When items with different sources
      are carried together, as in a tag or pinned list, the same path of different SFTP connections
      (both `/home/u/a.txt`) can line up in the same list. Each row is carried again from its own
      connection, and another row with the same path is not dragged in.
    - **An empty list is not a guarantee that "everything was carried"**. A file system that does not
      return an outcome per item (a cloud with server-side transfer) always gives an empty list. What
      tells you what happened is the error at completion, and the list does not take that over.
    - **A cross-file-system (streaming) transfer stops the whole job at the first failure**. Therefore
      at most 1 "failure" is listed, and the items after it were not attempted. Skips are listed in
      multiple rows. **A folder underneath that could not be enumerated** (access denied, communication
      error, etc.) also becomes this "failure" (a folder with missing contents is not left as a
      success; #2625). What is listed in the row is **the failed leaf** — a folder that could not be
      enumerated, a file that could not be read or written, a folder that could not be created at the
      destination — and only when the top level itself failed does it become a row for the top level
      (#2632). A retry puts that leaf back into its original hierarchy (for a folder, it is carried
      together with everything under it). Siblings that were carried before the failure remain at the
      destination. **Items in the same top level that had not been tried yet are listed as "Not
      attempted"** — if only the row of the failed leaf were retried, only that leaf would be carried
      and the tree would have a gap. Selecting the failure row and the not-attempted rows together
      completes the tree without sending the carried siblings again. **Top-level items after the failure
      are also listed as "Not attempted"** (#2638) — if they were not listed, when 10 items were
      selected and it stopped at the 3rd, you could not tell that the remaining 7 had not been carried
      without comparing against the destination, and a retry could not pick them up either.
    - **Subsequent groups of sources are listed as "Not attempted" whatever the route** (#2638). A
      transfer proceeds in order, one group per source file system and destination hierarchy, and when
      it fails somewhere it does not start the groups after that — not only cross-file-system, but also
      a failure of the native transfer and when an intermediate folder at the destination could not be
      created (in which case the group itself also becomes not attempted). When the group that failed
      belongs to a file system that does not return an outcome per item, or when creating an
      intermediate folder failed, **only "Not attempted" rows may line up without a "Failed" row** (what
      happened is told by the error at completion). The placement and the destination name on retry
      (the name folded by a flatten copy) are inherited from that item at submission. Even in a move,
      the source of a not-attempted item is not deleted.
    - **No not-attempted rows are shown for a transfer that the user stopped (canceled)** — there is no
      point in listing again what the user stopped.
  - **A reparse point (junction / symbolic link) is not copied as a link; the entity at the link target
    is duplicated** (the copy becomes an ordinary folder / file, not a link). This is the same behavior
    as Explorer, and the entity at the link target remains as it was. There is no means to copy as a
    link.
  - **When copying to a destination that does not go through the OS shell transfer, such as
    cloud / SFTP / FTP / WebDAV, it does not descend into reparse points underneath** (a link is not
    transferred and does not appear at the destination). This is because following a junction that
    points to its own ancestor (for example `C:\Users\<user>\Application Data`) makes the scan
    unboundedly deep, and even when it can be followed all the way, the entity at the link target would
    be transferred twice. However, **only the origin that the user explicitly chose is descended into
    once even if it is itself a reparse point** (the same rule as
    [Calculate folder size](#calculate-folder-size); creating only an empty folder for "I want to copy
    this junction" is not an answer).
  - **However, a reparse point whose contents can be read transparently is not skipped but carried as
    an entity** (#2402). The target is Windows Server deduplication (tag `0x80000013`) files; OneDrive
    and other cloud placeholders and WOF-compressed files do not appear to be reparse points in the
    first place in this application's default placeholder compatibility mode. Other reparse points
    that are not name surrogates (DFS link, HSM, AppExecLink, AF_UNIX socket, etc.) are skipped like
    links. In an environment without the filter responsible for deduplication (for example a
    deduplicated volume was re-attached), that file cannot be read and stops as a failure — a visible
    failure is chosen over silently skipping. The same rule also applies to [Move](#move),
    [Copy / Move Flattening Folders](#copy-flattening-folders--move-flattening-folders),
    [Synchronize folders](#synchronize-folders), [Find Duplicate Files](#find-duplicate-files) and sending
    out to the outside by drag & drop.
  - **In a local-to-local copy, the ACL of the copy is only what is inherited from the destination
    folder**. Neither the explicit (non-inherited) ACEs the source had nor the inherited ACEs it had
    received from the source folder are carried over to the destination. This is because a copy is an
    operation that creates a new object at the destination.
  - **Copying a folder with inheritance blocked (one set to "disconnect permissions for this folder
    only") loses the blocking itself**. At the destination the inheritance of the destination folder
    applies in full, so the moment a private folder is copied into a shared folder, its contents become
    readable with the permissions of the shared side.
  - Choosing the setting `[file_operations] copy_acl = "preserve"`
    ([configuration.md](configuration.md#118-copy--move-behavior-file_operations)) **brings the
    source's explicit ACEs and the inheritance blocking to the destination**. The default is
    `"inherit"`, the Windows handling described above. The scope of application is below, and items
    outside the conditions are carried with the default:
    - **Only the top-level items that were transferred**. It does not descend underneath (the OS
      propagates inherited ACEs to child objects, so if the blocking and the explicit ACEs are put back
      on the top level, the effective permissions underneath follow them too).
    - **Only items that were not overwritten**. An overwritten destination is an object that was there
      from the start, so the permissions on it are not rewritten.
    - **Only when the source and destination are on the same local volume and that volume preserves
      access rights**. The decision is made by a match of the volume GUID
      (`GetVolumeNameForVolumeMountPointW`) — drive letters and mount points can be attached in
      multiples to the same volume, so they cannot be compared by the spelling of the root. Cloud /
      SFTP / FTP / WebDAV are of course excluded, and **an SMB share backed by NTFS is also excluded**
      (it has no volume GUID). Between different volumes is also excluded, and that is the range that
      #1589 leaves unverified.
  - If only the access rights could not be adjusted after the transfer itself finished, **the transfer
    is treated as a success** and the items that could not be adjusted are listed and reported. This is
    so as not to make the user carry again what was carried, and the place to fix it is Windows
    Properties.
  - **NextFiler does not change the owner**. A copy / duplicate creates a new object at the
    destination, so the owner becomes the user who operated, and a [Move](#move) re-links the same
    object, so the owner stays as it is. How it behaves when transferring an item owned by another user
    has not been verified (setting the owner to another user itself requires administrator rights, so
    material cannot be created).
  - The ACL is specified only for the case of **local NTFS to local NTFS on the same volume**. A
    transfer across volumes is left to the OS shell transfer and is not specified at present
    (unverified; #1589). For a destination without ACLs (cloud / SFTP / FTP / WebDAV, and an SMB share
    that does not preserve ACLs), access rights are not transferred in the first place.
  - **In local-to-local, a file's modified time is preserved, but the modified time of a created
    folder becomes "the time the contents were written"** (the same with the OS shell transfer; measured).
    The created time becomes the transfer time for both files and folders.
  - **Also on the streaming route (cross file system), the modified time of a file is aligned to the
    source's value** (#1827). No setting is provided because the local native transfer
    (`IFileOperation`) already preserves it without a setting, and splitting it by a setting would make
    the result of the same copy operation differ by route. It is written back file by file after
    carrying, and the condition is one, the same as for the folder side — **only when the destination's
    `timestamp_change_support()` is other than `None`**; for a destination that does not accept it (the
    declarations are in [the table of §4.3](../ui/dialogs/properties.md#43-filesystem-support-capability-query)),
    it stays at the transfer time. If the source does not return a modified time, nothing is done
    either (it is not filled with the current time, etc.). **Even if it cannot be written back, the
    transfer is treated as a success**.
    - **It is written back after the write handle is closed**. It is not guaranteed that the entity at
      the destination is settled by the time `flush()` returns (Dropbox settles the upload session in
      `Drop`).
    - The destination written back to is **the destination actually written**. For an overwrite it is
      the existing entity, and for a renamed save (`~1`) it is the one newly created, not a synthetic
      path reassembled from the source's name.
  - **A transfer that completes within the same cloud / the same connection target (server-side
    `copy_items` / `move_items`)** does not go through streaming, so the write-back above does not run.
    **A copy puts the source's modified time on the destination** (#1835). A server-side copy creates a
    new object, so unless it is put on, the time becomes the copy time. The condition is one, the same
    as the streaming route — **only when the destination's `timestamp_change_support()` is other than
    `None`** — and the one that puts the value on is Google Drive (`modifiedTime` of `files.copy`).
    **Box accepts it but does not put it on** — the server inherits `content_modified_at` by the copy,
    so there is no need to put it on, and the result is likewise the source's time (#1847;
    `server_side_ops_preserve_modified_time()`. For details, see
    [cloud_storage_providers.md](../../development/cloud_storage_providers.md)). For a destination that
    does not accept it (the declarations are in
    [the table of §4.3](../ui/dialogs/properties.md#43-filesystem-support-capability-query)), it stays
    at the copy time. **Duplicate (`B`) is handled the same way**, matching the fact that a local
    duplicate keeps the time.
    - **Even if it cannot be written back, the transfer is treated as a success**. If the source does
      not return a modified time, nothing is done either (it is not filled with the current time, etc.).
    - **A move also preserves the source's modified time**. The move itself only re-links the parent of
      an existing object and does not move the time, but **a move that changes the name is also a
      rename** — the alias of "Keep both" and the temporary name used by an overwrite count — and Google
      Drive advances the modified time to the current time with an update that carries `name`
      (measurement). Only when the name changes, the source's time is carried in the same request (round
      trips do not increase).
    - **An overwrite moves the time once more in the final rename** (the 3 steps of "transfer under a
      temporary name, delete the existing one, rename to the target name"). It is restored to **the
      source value taken before the transfer**, so for both copy and move **the result does not change
      depending on whether the destination has the same name**.
    - **The modified time of folders is the job of the setting `preserve_dir_timestamps`** (below).
      Unlike files, it is restored only when the setting is chosen.
  - Choosing the setting `[file_operations] preserve_dir_timestamps = true`
    ([configuration.md](configuration.md#118-copy--move-behavior-file_operations)) **restores the
    modified time of the carried folders to the same time as the source** (nested folders are also
    covered). It is disabled by default and stays as above. The rules of application are as follows:
    - **Only the modified time is restored**. The created time and the accessed time are not touched
      (aligned with the handling of files).
    - **It is written back after everything underneath has been written**. The modified time of a
      folder advances at the point a child is written.
    - **Even for a transfer that failed midway, it is written back to the folders created so far** (both
      the native route and the cross-file-system streaming, #2633). **When the user interrupted, it is
      not written back** (a cross-file-system transfer. Nothing is added to the destination after an
      operation that was stopped).
    - **When merged into an existing folder, the modified time of that destination folder itself also
      becomes the source's value**.
    - **It is written back only when the destination accepts a time change**
      (`timestamp_change_support()` is other than `None`. The declarations are in
      [the table of §4.3](../ui/dialogs/properties.md#43-filesystem-support-capability-query)).
      **Cloud / connection types are best effort**, and in particular FTP `MFMT` is a server-optional
      extension and some servers reject folders, so in many environments it stays at the transfer time.
      **Even if it cannot be written back, the transfer is treated as a success**.
    - **A transfer that completes within the same cloud (server-side `copy_items` / `move_items`)**.
      Pointing to a child folder at the destination needs a real address, and in the flat-ID systems
      (Box / Google Drive) only `create_dir` returns a real ID, and a server-side transfer does not have
      that return value. Therefore **it cannot be restored from the relative segment list taken before
      the transfer** (this route does not scan at all). However:
        - **A Google Drive copy is restored** (#1854). Drive does not accept a server-side copy of a
          folder, so it reproduces the hierarchy by **creating a container and copying what is under
          it**, and the one that created the container is the file system itself = it has the real ID.
          If the setting is enabled, after everything underneath has been written, it writes back from
          the deepest.
        - **A move does not move the time in the first place** (it only re-links the parent of an
          existing folder, and no container is newly created). The point that a move that changes the
          name advances the time as a rename is handled the same as for files (above).
        - **Box is outside this route**. It accepts a folder copy server-side, so it does not recreate a
          container, and there is no "folder that this transfer created" to restore
          (that `content_modified_at` is inherited by the copy was measured for files in #1847).
        - Other transfers within the same cloud (OneDrive / SharePoint / Dropbox) are out of scope
          because the destination does not accept a time change in the first place
          (`timestamp_change_support()` is `None`).
    - **What is under a reparse point is out of scope** (the scan of the source does not descend into
      links, so it stays at the transfer time).
    - It does not apply to [Duplicate](#duplicate). [Synchronize folders](#synchronize-folders) is out of scope
      for folders, but **the modified time of files is preserved in sync as well** (because it goes
      through the same streaming route. If it were not preserved, a file copied by sync would keep
      showing up in the next comparison as a difference where "the source is older").
  - If the destination folder is the same as the current folder, nothing is done.

#### Move

- **Behavior**: Moves one or more selected items to another folder.
- **Details**:
  - If one or more items are selected, the selected items are moved.
  - If not even one item is selected, the item at the cursor position is moved.
  - In single-pane view, a destination folder path input dialog is shown.
  - In two-pane view, the folder path of the opposite pane becomes the destination folder path.
  - The destination input dialog when the setting `[confirmations] ask_transfer_destination` is enabled
    is the same as [Copy](#copy) (including the "Conflict" combo, #2017). The "Name" row (#1473) when
    opened from [Move As](#copy-as--move-as) is also the same as [Copy](#copy).
  - While moving, a progress dialog is shown and canceling is possible.
  - If the destination folder does not exist, the folder is created automatically.
  - If a file with the same name exists in the destination folder, the same overwrite confirmation
    dialog as [Copy](#copy) is shown. The handling of unattended mode (`[file_operations]
    unattended`) is also the same as [Copy](#copy).
  - **In a move within the same volume, a reparse point is carried as a link** (the destination also
    stays a junction / symbolic link, and the entity at the link target remains in its original
    place). The handling of a move across volumes is left to the OS shell transfer and is not
    specified.
  - **When moving to a destination that does not go through the OS shell transfer, such as
    cloud / SFTP / FTP / WebDAV, reparse points underneath are skipped, the same as
    [Copy](#copy). If even one link was skipped, the source of that top-level item is left
    undeleted.** This is because if the source were deleted without carrying the link, the junction
    itself would silently disappear even though the entity at the link target is unharmed (handled the
    same as when files that were "skipped" in the overwrite confirmation remain underneath). An item
    whose underlying folder could not be enumerated also keeps its source (as with copy, the job stops
    as a failure; #2625).
  - **In a move within the same volume, the times of a folder are carried as they are as well** (the OS
    re-links the same object; measured). In a move across volumes / file systems, as with
    [Copy](#copy), the modified time of a folder becomes the transfer time, and it is covered by the
    setting `[file_operations] preserve_dir_timestamps` (the rules are the same as
    [Copy](#copy)).
  - **In a move within the same volume, explicit (non-inherited) ACEs are carried to the destination as
    they are.** Only inherited ACEs are re-applied from the destination folder (the inherited ACEs
    received from the source do not remain). This is because a same-volume move is a re-linking of the
    same object and no new object is created. Even if an item with an overly loose explicit ACE is
    moved to a more restrictive place, that ACE stays attached.
  - **Moving a folder with inheritance blocked carries the blocking along, and no permissions of the
    destination folder are applied at all.** Even if a private folder is moved into a shared folder,
    the permissions of the shared side do not come with it.
  - Choosing the setting `[file_operations] move_acl = "reinherit"`
    ([configuration.md](configuration.md#118-copy--move-behavior-file_operations)) **releases the
    blocking, drops the explicit ACEs, and aligns to the inheritance of the destination folder** (the
    same state as turning inheritance back on in Windows Properties). The default is `"keep"`, which is
    as described above. The scope of application and the handling when it could not be applied are the
    same as [Copy](#copy).
  - **A move whose permissions were adjusted with this setting also gets its permissions restored by
    [Undo](#undo)**. A move is a re-linking of the same object, so restoring only the position and
    leaving the permissions would leave "the blocking of the private folder released even though it was
    undone". What is written back is the explicit ACEs and the blocking of the adjusted item, and the
    values recorded at transfer time are used (even if the setting is changed later, that move is
    restored as recorded). [Copy](#copy) sends the destination to the Recycle Bin on Undo, so the
    adjustment disappears with it.
  - The handling of the owner and the scope for which the ACL is specified (limited to local NTFS to
    local NTFS on the same volume) are the same as [Copy](#copy).
  - If the destination folder is the same as the current folder, nothing is done.
  - It cannot be executed when the source is a [read-only location](#read-only-locations) (because a
    move involves deleting the source). [Copy](#copy) can still be done in the same situation.

#### Copy Keeping Folders / Move Keeping Folders

- **Behavior**: Carries to the same target and the same destination as [Copy](#copy) /
  [Move](#move), but instead of lining them up directly under the destination, it **creates a
  subfolder for each location that the list shows** and places the items there.
- **Details**:
  - The location is **the folder of that file as seen from the origin of the search**, shown in the
    "Location" column of [Search](#search-mode) results. If you select `src\a\x.rs` and `src\b\x.rs` from
    the results of a search originating at `C:\proj` and copy them keeping folders to `D:\out`, they
    become `D:\out\src\a\x.rs` and `D:\out\src\b\x.rs`. A plain [Copy](#copy) would give
    `D:\out\x.rs` as the destination for both, so the one carried later would go through the
    overwrite confirmation.
  - **The list side decides the location** (it uses the same value as the "Location" column of
    [Search](#search-mode) results). The approach of working out a common parent folder from the paths of
    the selected items is not taken — in Google Drive / Box the path of an item is an ID and the parent
    cannot be followed, and if drives or file systems are mixed, the common parent itself does not
    exist.
  - Therefore **a list that has no location gives the same result as a plain [Copy](#copy) /
    [Move](#move)**. An ordinary folder list and a `pinned://` list fall under this (each item of
    `pinned://` is its own origin, so there is no subfolder to create under the destination).
  - **The cross-aggregated tag list (`tag://{id}`) also falls back to a plain [Copy](#copy) /
    [Move](#move).** What the "Location" column shows here is not relative to an origin but **an
    absolute location** (`C:\work\docs` or `sftp://alice@host:22/home/alice`), and reproducing it under
    the destination has no meaning.
  - Intermediate folders are created **only as many as there are distinct locations**. However many
    items have the same location, the creation is done once, and if a folder with the same name
    already exists, it is used.
  - **An item whose location cannot be a folder name at the destination is placed directly under the
    destination.** A location that came from a file system that allows `/` or `:` in names, like Google
    Drive, falls under this (a single folder name `2024/Q1` cannot be created as a one-level folder at
    the destination). Splitting the levels to create it would place it **in a different place from the
    original hierarchy**, so it falls back to the conventional placement there and leaves same-name
    conflicts to the overwrite confirmation.
  - If the destination is the same as the current folder and reproducing the location would **return to
    the original place**, nothing is done. This is the case when the origin of the search itself is
    chosen as the destination (copying `C:\src\a\x.txt` in the search results of `C:\src` keeping
    folders to `C:\src` gives `C:\src\a\x.txt` = the original place).
  - The overwrite confirmation, progress, canceling and the handling of reparse points at the
    destination are the same as [Copy](#copy) / [Move](#move). Only the place where things are created
    differs; the way of carrying does not change.
  - What [Undo](#undo) restores is **only the carried items**. The intermediate folders created along
    the way remain (they remain as folders with empty contents, and deleting them is left to the
    user's operation). [Redo](#redo) carries again **with the same placement** (it does not line
    them up directly under the destination again).
  - It appears in the command palette under the same condition as [Copy](#copy) / [Move](#move) (when
    there is a target). It also appears when the tree has focus, but a tree selection has no location,
    so the result is the same as a plain [Copy](#copy) / [Move](#move).
  - It has no default key assignment. To use it, call it from the command palette or `[keybindings]`.
    When assigned in `[keybindings]`, the assignment works only when the file list has focus.

#### Copy Flattening Folders / Move Flattening Folders

- **Behavior**: Carries to **the same target and the same destination** as
  [Copy Keeping Folders / Move Keeping Folders](#copy-keeping-folders--move-keeping-folders), but instead of
  creating subfolders, it **joins the location with a separator and puts it at the head of the file
  name**, and lines the files up directly under the destination. It gathers scattered files in one
  place while keeping the hierarchy they came from as a name.
- **Details**:
  - The definition of the location is the same as [Copy Keeping Folders](#copy-keeping-folders--move-keeping-folders).
    If you select `src\a\x.rs` and `src\b\x.rs` from the results of a search originating at `C:\proj`
    and copy them flattening folders to `D:\out`, they become `D:\out\src_a_x.rs` and
    `D:\out\src_b_x.rs`. A plain [Copy](#copy) would give `D:\out\x.rs` as the destination for both,
    so the one carried later would go through the overwrite confirmation.
  - **The separator can be set** (`file_operations.flatten_separator`, `_` by default). It must be a
    single character that can be used in a file name, and any other spelling returns to the default.
  - **In a list that has no location, the selected files give the same result as a plain
    [Copy](#copy) / [Move](#move)**. An ordinary folder list, a `pinned://` list and a tree selection
    fall under this, because there is no hierarchy to flatten. **However, when a folder is selected, it
    descends underneath** (see "When a folder is selected" below) — having no location is a matter of
    the list side, and the hierarchy inside the folder exists separately from it.
  - **The cross-aggregated tag list (`tag://{id}`) also falls back to a plain [Copy](#copy) /
    [Move](#move)**. The reason is the same as [Copy Keeping Folders](#copy-keeping-folders--move-keeping-folders):
    the location here is an absolute place, and putting it at the head of a name has no meaning.
  - **An item whose flattened result would not be a file name is placed under the source's name as it
    is.** A location that came from a file system that allows `/` `:` `*` `?` and so on in names, like
    Google Drive, falls under this (the same when the flattened result exceeds 255 characters). Rather
    than half-formatting it and placing it under a different name, it falls back to the conventional
    name and leaves same-name conflicts to the overwrite confirmation. The decision is fixed by Windows
    rules and **does not look at whether the destination accepts that spelling** — if it did, the same
    operation would give a different name depending on the kind of destination.
  - **When a folder is selected, files at every level underneath it are gathered** (#1984). No
    container is created, and the files are lined up directly under the destination, one file one item.
    The name keeps **the name of the marked folder at its head** and then folds in the location
    underneath it — if you open `C:\proj`, mark the folder `img` (which has `a\x.png` and `y.png`
    underneath), and carry it to `D:\out`, you get `D:\out\img_a_x.png` and `D:\out\img_y.png`. If the
    list carries a location (search results), that location is put at the head as well (for an `img`
    located in `src`, `src_img_a_x.png`). The folder name is kept so that files with the same name at
    the same relative position in different folders (`img\a\x.png` and `doc\a\x.png`) do not collide
    even when gathered at the same time.
  - **Empty folders underneath do not appear at the destination**, because what is gathered is files.
    It does not descend into reparse points (junctions / symbolic links) below the origin, and the
    files beyond them are not carried either (those whose contents can be read transparently, such as
    deduplicated files, are carried; the same rule as [Copy](#copy)). To lift **only one level, without
    changing the name**, rather than all levels underneath, use
    [Lift Folder Contents](#lift-folder-contents).
  - **When moving flattening folders, source folders that became empty are deleted** (#2029). Files
    underneath are moved one by one, so after carrying, the marked folder and the subfolders
    underneath are cleaned up in **deepest-first order with a "delete only when empty" deletion**.
    A folder that is not empty (a child that the enumeration did not return, a skipped child, or a
    child that could not be carried remains) stays — it rides on a deletion that always fails unless
    empty, so it never drags in the children that remain. Subfolders whose contents were empty are also
    deleted (the operation gathers the files underneath, so the container disappearing as well is the
    expected result). On file systems that do not have this deletion (Google Drive / Dropbox / OneDrive
    / SharePoint / WebDAV / Seafile / MEGA, which only have an API that deletes everything underneath),
    the container remains, and the user [deletes](#delete) the no-longer-needed container. It is also left
    when the origin is a junction / symbolic link (a link would disappear even if the link target is not
    empty). It is not deleted for a move that was undone or interrupted.
  - When flattened results end up with the same name (`a\b_c.txt` and `a_b\c.txt`), they go through the
    ordinary overwrite confirmation.
  - The overwrite confirmation, progress, canceling and the handling of reparse points at the
    destination are the same as [Copy](#copy) / [Move](#move). Only the name placed differs; the way
    of carrying does not change.
  - [Undo](#undo) restores the carried items, and [Redo](#redo) carries again **under the same
    name** (it does not return to the source's name).
  - When gathering by selecting a folder, the tags attached to the files underneath follow to the
    destination under the flattened name (#1319). At submission only the folder is known, so the
    following is done by rebuilding the source key from the placement the job recorded at expansion
    time (from the real name of the folder, the real-name sequence of the location and the real name).
    Under a folder for which the list carried a location (search results), the original hierarchy
    cannot be built, so it does not follow.
  - **[Move Flattening Folders](#copy-flattening-folders--move-flattening-folders) with a folder selected can also be
    undone** (#2030 / #2033). Undo restores each file **to its original name in its original
    hierarchy**, and a container that had disappeared is recreated when restoring (#2029). However,
    an empty subfolder that had no file underneath is not restored, and if [Redo](#redo) is done
    after the Undo, the recreated container remains (Redo only carries the files again and does not
    clean up containers). When the list carries a location (search results / tag aggregation), and when
    the original name contains a spelling that cannot be interpreted as a one-level child, the original
    hierarchy cannot be built, so it cannot be undone (the record remains but has no reverse
    operation). **[Copy Flattening Folders](#copy-flattening-folders--move-flattening-folders) can always be
    undone** — its Undo only sends what was created at the destination to the Recycle Bin, so it can be
    undone correctly even after gathering what is underneath.
  - It appears in the command palette under the same condition as [Copy](#copy) / [Move](#move) (when
    there is a target). **When the tree has focus, it descends under the selected folder** (a tree
    selection has no location, so there is no location to put at the head of the name, and the
    flattening starts from the folder's own name).
  - It has no default key assignment. When assigned in `[keybindings]`, the assignment works only when
    the file list has focus.

#### Copy As / Move As

- **Behavior**: Copies / moves one selected item **by specifying a new name** in the destination input
  dialog (#1473; equivalent to Directory Opus's Copy As).
- **Details**:
  - Running it with 2 or more selected shows "Copy As / Move As work on exactly one selected item"
    and refuses (bulk conversion of several items by wildcard is stage 2 and not implemented).
  - Regardless of the number of panes or `[confirmations] ask_transfer_destination`, the destination
    input dialog is always shown. The rows from the top are "Destination (initial value is the opposite
    pane; the current folder for a single pane)", "Name (initial value is the name of the selected
    item; **the focus at the time of opening is here**)" and "Conflict (#2017)".
  - Confirming with the name left empty or left as the original name gives the same result as a plain
    [Copy](#copy) / [Move](#move) (a use that changes only the destination). A spelling that cannot be
    a name in Windows (`* ? " < > |`, reserved device names, a trailing dot or space) is refused with
    "Invalid file name: {$name}" without being submitted.
  - If only the name is changed with the destination being the current folder, the result is the same as
    [Duplicate](#duplicate) (placing it under another name in the same place).
  - The change of name is carried by `TransferSource::dest_name` of the job layer (the same entry as the
    flatten copy of #1479), so the confirmation of same-name conflicts, [Undo](#undo) /
    [Redo](#redo), tag following (#1319) and retry from the completion list (#1904) are the same as
    a plain copy / move.
  - It is not put in the menu bar. It is called from `copy-as` / `move-as` (aliases `copy-rename` /
    `move-rename`) in the command palette and from `[keybindings]`. There is no default key assignment.

#### Copy Filtered / Move Filtered

- **Behavior**: Chooses a condition registered in `[[saved_filters]]` ([saved filter](configuration.md#133-saved-filter-presets-saved_filters))
  from the list of "name — condition", and copies / moves **only the selected items that match the
  condition** to the opposite pane (#1451; equivalent to Directory Opus's filtered operation).
- **Details**:
  - A selected **folder** carries only the files underneath that match the condition, **keeping the
    hierarchy** (the expansion of the contents uses the same mechanism as when the
    [held filter](#toggle-held-filter) is also applied to operations, #2229). **Files selected
    directly** in the list are carried only if they match the condition — selecting everything and
    choosing "Images" carries only the images. The same condition also works on a folder selected in
    the tree.
  - It is independent of the held filter setting and does not stack. Only the condition chosen applies.
  - A transfer that includes a folder always includes a confirmation regardless of the confirmation
    setting, and shows the condition in the body (the same as a transfer with the mask of the held
    filter). When the condition contains a metadata condition, a transfer of only files also includes a
    confirmation (because the condition is also attached to the directly selected files and handed to the
    job).
  - When none of the directly selected files match and there is no folder, it refuses with "No selected
    item matches the saved filter".
  - Metadata conditions (`width:` / `height:` / `pages:` / `taken:` / `title:` / `artist:` / `album:`)
    can also be used (#2577). The value is not read at the entry; the job reads the files underneath
    and the directly selected files one by one to decide (the cheap conditions such as the name are
    applied first, and only files that passed are read). Therefore the entry's decision and the count
    in the confirmation are the number excluding metadata conditions, and when none matched after
    carrying, a toast "No files matched the condition" is shown (the same when a transfer with the mask
    of the held filter matched 0 files). While the investigation takes time (once it exceeds 0.5
    seconds), the progress dialog shows `Collecting items... ({ $found } found)` with the count, and
    it can be interrupted from there. In a place with no local entity (cloud, SFTP/FTP, archive), the
    items matching a metadata condition are 0.
  - A registration containing `content:` / `empty:` / `tag:` is refused even if mixed with other
    conditions (these drop out of the matching just like the instant filter of the list, so silently
    carrying `*.log content:ERROR` as `*.log` would "carry extra while believing it was narrowed"). It
    also refuses a registration with an empty condition, a regular expression whose name part cannot be
    read (an unclosed `m/…`, etc.), and a token that has a known key but whose value cannot be read
    (`after:tomorrow` / `size:big`, etc.; the instant filter silently treats it as no condition as
    being in the middle of typing, but permitting that at the entry for carrying would carry even what
    was meant to be excluded by date or size). When nothing is selected, it returns silently without
    checking the condition.
  - How the destination is decided (the opposite pane for two panes, the destination input dialog for a
    single pane or `ask_transfer_destination`), the refusal of a root and the refusal of a move from a
    read-only location are the same as [Copy](#copy) / [Move](#move).
  - Deletion is handled separately by [Delete with Saved Filter](#delete-with-saved-filter) (the way the confirmation
    is shown differs).
  - When there are 0 registrations, one disabled line ("No saved filters (add one in Settings > Filter >
    Presets)") is shown in the popup.
  - It is not put in the menu bar. It is called from `copy-filtered` / `move-filtered` (aliases
    `copy-with-filter` / `move-with-filter`) in the command palette and from `[keybindings]`. There is
    no default key assignment.

#### Copy excluding patterns / Move excluding patterns

- **Behavior**: Copies / moves from the selection to the opposite pane only the items that do not match
  the exclude pattern typed into the dialog on the spot (#1406; the exclusion version of Directory
  Opus's filtered operation).
- **Details**:
  - The format is multiple patterns separated by `;`. Each element is one level of name (wildcards
    allowed), and the hierarchy of a path cannot be written. Putting one `/` or `\` at the end
    **matches only folders** (`node_modules/` does not exclude a file with the same name, but `*.tmp`
    matches both files and folders). It is case-insensitive (example: `*.tmp;node_modules/`).
  - It also works on **directly selected items** in the list and tree — if the selection itself
    matches, it is not carried. For a selected **folder**, a folder that contains nothing to exclude is
    carried as is, and if there are items underneath that match the exclusion, only those are removed
    and the rest is carried with its hierarchy. Even when everything underneath is excluded, the folder
    itself is created empty.
  - For Undo, a copy sends the carried items to the Recycle Bin, and a move returns the carried items to
    their original place. However, a folder created at the destination (including one created empty
    because all its contents were excluded) is not removed by Undo — the same known limit as the held
    filter (#2229) and hierarchy reproduction (#1645).
  - In a move, excluded items remain at the source as they are (only what was carried disappears from the
    source).
  - The edit part of the dialog is an editable combo box, and lists the past input history (up to 20
    entries, `[history] exclude_patterns`) from the top. The initial value is the head of the history
    (empty if none).
  - Confirming with an empty field is the same as canceling (nothing is transferred; to carry with no
    exclusion, use the ordinary copy / move). If there is a separator in the middle of a pattern (a `/`
    or `\` somewhere other than the end, like `a/b`), it refuses with "This pattern cannot include a path
    separator (use a name only): { $pattern }".
  - When all the selected items match the exclude patterns and nothing is left to carry, it refuses with
    "All selected items match the exclude pattern, so nothing was transferred". When nothing is selected,
    it returns silently without opening the dialog.
  - It is independent of the held filter and of the mask of Copy Filtered / Move Filtered, and does not
    stack. How the destination is decided, the refusal of a root and the refusal of a move from a
    read-only location are the same as [Copy](#copy) / [Move](#move). In addition, a transfer whose
    destination is the selected folder itself or something underneath it is refused before the
    confirmation (a folder with exclusions is decomposed and carried file by file, so the shell's
    refusal to "copy into itself" does not work).
  - Whether a confirmation dialog is needed follows the setting for ordinary copy / move (the exclusion
    is a condition typed in the dialog just before, so unlike the held filter it does not force a
    confirmation).
  - It is not put in the menu bar. It is called from `copy-excluding` / `move-excluding` (aliases
    `copy-with-exclude` / `move-with-exclude`) in the command palette and from `[keybindings]`. There is
    no default key assignment.

#### Lift Folder Contents

- **Behavior**: Moves **only the direct children** of the selected folders (several allowed) as they are
  into the current folder, and deletes the folders that became empty (#1439; equivalent to Tablacus
  Explorer's `movecontentup` / Files's Flatten). Unlike
  [Move Flattening Folders](#copy-flattening-folders--move-flattening-folders), it does not descend through every
  level underneath, and it does not change names.
- **Details**:
  - The target is **only the selection in the file list**. A folder selected in the tree is not a
    target. The destination is always the current folder of the active pane.
  - When a **synthetic view** such as search results or tag aggregation, or a **cross-aggregated list**
    such as `pinned://`, is current, it refuses with "Cannot copy or move items into search results or
    tag views". This is because a folder with an entity is needed as the destination.
  - It refuses if a root (directly under a drive, etc.) is mixed into the selection. If **even one
    non-folder is mixed into the selection**, it refuses with "Lift Folder Contents works only on
    folders". It also refuses, for the same reason as a move, when the destination is a
    [read-only location](#read-only-locations) (a nested archive, inside an archive other than ZIP,
    etc.).
  - **The confirmation is always shown regardless of the `[confirmations]` setting.** It is treated as
    a destructive operation that involves deleting empty folders, and even if `before_move` is enabled,
    it asks only once with its dedicated wording. For one item it is `Move the contents of "{ $name }"
    into "{ $dest }" and delete the emptied folder?`, and for several it is the same wording bundled by
    count (`Move the contents of { $count } folders into "{ $dest }" and delete the emptied folders?`).
  - Direct children are carried **as one item each, whether a file or a subfolder** (a subfolder is
    carried with its hierarchy and is not expanded further). Same-name conflicts go through the same
    overwrite confirmation as an ordinary move / the per-transfer conflict policy (#2017). **A child with
    the same name as the container being lifted** (case sensitivity follows the rules of that file
    system) would collide with the container itself at the destination, so it is not carried and remains
    in the completion list as "Skipped".
  - When enumerating the container failed, the contents of that container are not carried, it remains as
    "Failed" in the completion list, and the container is not deleted either. An item that was a folder
    when selected but had become something else by the time of execution (deleted, replaced with a file,
    etc.) remains as "Skipped".
  - After all direct children have been carried, the container is cleaned up with a **"delete only when
    empty" deletion** (#2029). If a child that could not be carried or a skipped child remains, the
    container stays. On file systems that do not have this deletion (Google Drive, Dropbox, OneDrive,
    SharePoint, WebDAV, Seafile, MEGA), the container remains, and the user
    [deletes](#delete) the no-longer-needed container. When the container is a junction / symbolic link,
    it is not deleted. The container is not deleted even for an interrupted lift. [Copy](#copy) has no
    lift (it is a move-only operation).
  - [Undo](#undo) returns each carried child into the original container. A container that had
    disappeared is recreated when restoring, by the same route (#2030 / #2033) as
    [Move Flattening Folders](#copy-flattening-folders--move-flattening-folders). However, [Redo](#redo) only
    carries the children again, and does not remove the container that Undo recreated (the same
    constraint as #2029).
  - A retry from the completion list (#1904) resubmits a row for which the container itself could not be
    read as a "lift", and for a row for which a child under the container could not be read
    individually, resubmits only that child as a plain [Move](#move).
  - The tags attached to the lifted children (together with everything underneath, for a subfolder)
    follow to the new place (#1319). At submission only the container is known, so the following is done
    by rebuilding the source key of the child from the placement the job recorded at expansion time (the
    real name of the container and the real name of the child).
  - In the context menu, only **when the right-clicked row is a folder and the current folder is
    writable**, "Lift Folder Contents" appears under "Paste into Selected Folder" in the item menu (if
    the condition is not met, the item does not appear at all).
  - It is not put in the menu bar. It is called from `lift-contents` (aliases `lift` /
    `move-content-up` / `unnest`) in the command palette and from `[keybindings]`. There is no default
    key assignment.

#### Duplicate

- **Behavior**: Duplicates the selected items under a changed name in the same folder.
- **Details**:
  - If one or more items are selected, the selected items are duplicated. If not even one item is
    selected, the item at the cursor position is duplicated (the same target rule as
    [Delete](#delete)). `..` is not a target.
  - The initial value of the new file name is the name with `~1` inserted before the extension
    (`report.txt` → `report~1.txt`).
  - If the initial value already exists, the numeric part is incremented to make a file name that does
    not collide. If the original name already ends in `~N`, it starts from `N+1`. **Names do not collide
    even among items duplicated at the same time** — if `foo.txt` and `foo~1.txt` are selected together,
    the numbering becomes `foo~2.txt` and `foo~3.txt`.
  - **The dialog that asks for the name is shown only when the target is one item.** With several, no
    dialog is shown and the items are duplicated as they are under the names decided by the rule above
    (the question is not repeated for each item, and a single name is not asked for all of them either;
    just as [Rename](#rename) switches to [Batch Rename](#batch-rename) with a multiple selection, the
    number of targets decides the mode).
  - **When `[confirmations] before_copy` is enabled, duplicating several items asks for confirmation
    before starting** (#1924). For one item, the dialog that asks for the name doubles as the approval,
    so it is not layered ([Confirmation Policy](#confirmation-policy)). With the default (disabled), nothing
    is added as before.
  - While duplicating, a progress dialog is shown and canceling is possible.
  - **When the target is one item, the number of copies (default 1, 1 to 999) can be specified together
    with the name** (#2677). If 2 or more is specified, the first one keeps the name confirmed in the
    dialog, and from the second on, the next free number is taken from that name by the `~N` rule above
    (for 3 copies of `report~1.txt`: `report~1.txt`, `report~2.txt` and `report~3.txt`, skipping numbers
    that already exist. For 3 copies after typing `notes.txt`: `notes.txt`, `notes~1.txt` and
    `notes~2.txt`).
    - The dialog that asked for the name and the number of copies doubles as the approval, so the
      `before_copy` confirmation is not layered regardless of the number of copies. With a multiple
      selection no dialog is shown, so the number of copies cannot be specified either (1 each).
    - If the value cannot be read as an integer from 1 to 999 (0, empty, over the upper limit), a warning
      toast is shown and nothing is done.
    - The names of the second and later are decided in the background after the dialog closes (on the
      cloud, checking for free names needs communication). Even if the user moves to another tab or
      folder or starts duplicating another item in the meantime, the approved duplication is not
      withdrawn and is created in the original place.
    - The N copies can be [undone](#undo) and redone as one operation.
    - **When one of the serial numbers could not be created, the rest for the same duplication source
      are not created** (the cause should be common to the source and the destination, so the same
      failure is not repeated). What could be created remains, and what could not be created is reported
      by listing the names that were to be generated.
  - If the destination file name is the same as the source, nothing is done (this happens only when the
    dialog was shown with one target).
  - **One failure does not stop the rest.** A duplication of a multiple selection is N independent
    generations, so even if one name that the shell cannot address (a trailing period, etc.) is mixed
    in, the others are duplicated. Items that could not be created are reported by name, and those that
    could be created can be [undone](#undo) as one operation. When not even one could be created, the
    cause is reported as it is, without rounding it off.
  - **The modified time of a file becomes the source's value** (#1835). Locally, the OS shell transfer
    preserves it, and a duplicate within the same cloud puts the source's time on it as with
    [Copy](#copy) (only when the destination's `timestamp_change_support()` is other than `None`; the
    one that puts the value on is Google Drive, and Box does not because the server inherits it — in both
    cases the result is the source's time). The modified time of a folder is not affected by a duplicate
    even if the setting `preserve_dir_timestamps` is enabled.
  - The handling of the ACL is the same as [Copy](#copy). The duplicate is a new object in the same
    folder, so it has only the inheritance from that folder, and the source's explicit ACEs are not
    carried over. **The `copy_acl` setting applies likewise** — the destination is the same parent
    folder, so what it inherits does not change, but duplicating a folder with inheritance blocked
    releases the blocking and makes the contents readable with the parent's permissions, the same as a
    copy.
  - In an ordinary view the destination is the same folder as the target, so it cannot be executed in a
    [read-only location](#read-only-locations). It returns with a warning toast before the dialog asking
    for the name is shown.
  - **In a place only administrators can write to, UAC appears twice after the shell's elevation
    prompt** (the copy and the finishing rename; #1450). For details, see
    [UAC elevation](elevation.md#3-duplicate).
  - **In search results, each item is duplicated into that item's original parent folder** (#2261).
    The location is obtained from the row side rather than from the current location (a synthetic
    location that points nowhere), so the destination can differ per item. If even one item has a parent
    folder that cannot be decided (such as some cloud searches that cannot carry the corresponding
    location information), nothing is duplicated and it returns with a warning toast. Search results
    based on the Recycle Bin have no destination, so they cannot be executed. However, only an item in a
    Box server search whose response lacked the parent folder column (`path_collection`) cannot be
    distinguished from an item directly under the base, so it is duplicated into the base folder (an
    unexpected Box response, which does not normally happen).
  - The tag list (`tag://{id}`) is a synthetic view with no entity, the source file system differs per
    item, and there is no precedent for building the destination, so it still cannot be executed
    (#2256).

#### Delete

- **Behavior**: Deletes the selected items.
- **Details**:
  - If one or more items are selected, the selected items are deleted.
  - If not even one item is selected, the item at the cursor position is deleted.
  - When the target to delete is a folder, the folder and its contents are deleted recursively.
  - **A reparse point (junction / symbolic link) deletes only the link itself and does not touch the
    entity at the link target.** Following it would delete the real data at the link target, a data
    loss accident. This is the same for any of a directory junction, a directory symbolic link and a
    file symbolic link, and also for [Delete Permanently](#delete-permanently). The same goes for the recursive
    deletion of a folder: if there is a reparse point underneath, only the link is removed and it does
    not descend to the link target.
  - A delete confirmation dialog is shown.
  - While deleting, a progress dialog is shown and interrupting (canceling) is possible.
  - **For items that require administrator permission, the shell's elevation prompt (UAC) is shown
    after the rest has been deleted** (#1450). Items for which the user did not continue are reported as
    "administrator permission is required to delete". The same applies to
    [Delete Permanently](#delete-permanently). For details, see [UAC elevation](elevation.md#4-delete).
  - **Items that could not be deleted because another app is using them are skipped, the rest is
    deleted, and then they are reported** (#1348). A local deletion does not show the OS error UI
    (`FOF_NOERRORUI`), so items in use are skipped automatically. After completion a modal "These items
    were not deleted" is shown, and when Restart Manager could look up the holder, "file name: app name
    (PID n)" is added (if it could not, the conventional wording "may be in use"). The ones that
    disappeared go into the Recycle Bin as usual.
    - Only local files are queried, and network paths are not (RM answers only for processes on this
      machine, and it can stall waiting to reach the share). RM answers only per file, so whether the
      holder can be named depends on in what unit the shell returns the failure (measurement):
      [Delete Permanently](#delete-permanently) deletes what is underneath one by one, so the **file underneath**
      that failed can be queried. Sending to the Recycle Bin fails without doing anything to the whole
      folder if even one file underneath is in use, so the failure is the folder itself and cannot be
      named (the conventional wording results). At most 10 paths are queried per operation. A folder
      with a name the shell cannot address (a trailing period, etc.) does not go through this route, so
      what is underneath is not queried and not named.
  - **What [Undo](#undo) can restore is items that went into the shell's Recycle Bin and items that
    were set aside in the Virtual Trash.** The shell's Recycle Bin can restore only when the "path inside
    the Recycle Bin" could be captured at deletion (`WritableFileSystem::delete_items` returns empty
    restore information when it cannot be captured, and the caller treats that deletion as irreversible
    = it is not put in the history). Only the local Recycle Bin can be captured, so locations without a
    Recycle Bin are covered by the following **Virtual Trash** (#1434).
    - **Targets of the Virtual Trash** (items for which `WritableFileSystem::supports_virtual_trash(path)`
      is true): SFTP / FTP, WebDAV (except Nextcloud / ownCloud) and S3, and local UNC paths
      (`\\server\share`), network drives and removable drives (decided by `GetDriveTypeW`). A normal
      deletion of these does not delete but **moves** to `virtual-trash\` next to the exe, and Undo can
      return it to the original place. What is set aside is only a deletion the user chose (this command
      and [Delete with Saved Filter](#delete-with-saved-filter)); it is not set aside when Undo removes products (the
      Undo of a copy, etc.) or when the source of a move to the outside is deleted.
    - **Mechanism**: `virtual-trash\<YYYYMMDD-HHMMSS-xxxxxxxx>\` (UTC set-aside date-time plus random
      digits) is the container for one deletion, and inside it `manifest.toml` (deletion date-time,
      original place, original path of each item) and `<n>\<name>` numbered per original parent folder
      are placed. A move internally uses a move job (when crossing file systems, it copies and then
      deletes the source only for what was carried; verification follows `verify_after_move`). An item
      whose source could not be deleted is not treated as set aside, and the copy at the set-aside
      destination is deleted. However, when the deletion of a **folder** stopped midway (only some
      children disappeared in a recursive deletion on SFTP / FTP), that copy is the only copy of the
      children that disappeared, so the copy and the container are kept and it is not put in the Undo
      record (to restore by hand, go through [Open Virtual Trash](#open-virtual-trash)). If not even one
      item could be set aside, the container is deleted as well.
    - **Limit**: Before setting aside, the total size is measured (per source file system), and if it
      exceeds `virtual_trash_max_mb` (default 1024 MiB, clamped to 1 to 1048576), **nothing is deleted**
      and a modal points to [Delete Permanently](#delete-permanently) (`Shift+Delete`). The same when the size
      could not be measured.
    - **Retention**: `virtual_trash_days` (default 7, maximum 3650). Each time something is set aside,
      only the containers whose name is in the container form and whose period has passed are permanently
      deleted. Names that cannot be read (things the user placed) are not deleted. **`0` disables the
      Virtual Trash**, and then deletion is permanent as before. The setting is in
      [configuration.md](configuration.md#118-copy--move-behavior-file_operations).
    - **Undo**: It **copies** from the set-aside destination back to the original parent folder, and
      permanently deletes the set-aside destination of what could be restored (a move would pile up
      copies in the shell's Recycle Bin). When it returned under another name by "Keep both", the target
      of Redo is also that other name (the existing same-name item that the user kept is not deleted). If
      there is a same name, a confirmation dialog is shown, and unattended mode is not applied. Items
      that were skipped with "Skip" remain on the Undo side. Redo sets aside again (it sets aside even if the
      Virtual Trash was disabled in the meantime; it does not turn into a permanent deletion). The record
      of a container that was cleaned up after expiring is found to be absent in the pre-submission
      check of Undo and is discarded. Even after disabling it in the settings, what has already been set
      aside can be restored.
    - Restarting the app clears the Undo history, but `virtual-trash\` remains. To restore by hand, go
      through [Open Virtual Trash](#open-virtual-trash).
    - **Google Drive sends to the Drive trash rather than the Virtual Trash** (#2712). A normal deletion
      is `PATCH /files/{id}` `{"trashed": true}` (the ID does not change), Undo returns to the original
      place with `{"trashed": false}`, and Redo sends to the trash again. Permanent deletion
      (`Shift+Delete`) is `DELETE /files/{id}` as before, does not go through the trash and cannot be
      undone. An item that was completely removed from the Drive trash before the Undo (emptied on the
      web, etc.) cannot be restored, and an error to that effect is shown. That item is removed from the
      record (items that could be restored can be redone), and the next Undo moves on to the previous
      operation. The trash on the Drive side is emptied automatically after 30 days.
    - **Files and folders of OneDrive personal, Box and Dropbox are likewise sent to the service's trash
      and can be restored by Undo** (#2713).
      - OneDrive personal: before deleting, the item id is noted with `GET ?$select=id`, and it is
        restored with `POST /me/drive/items/{id}/restore` (the id does not change; to the path at
        deletion time; a folder with its contents).
        - While the original parent is still in the trash, it is not restored and stays in the record
          (restoring the parent first lets the next Undo restore it).
        - If the original parent (or a folder above it) was moved or renamed after the deletion, it is
          not restored and stays in the record (restoring it to the original place lets the next Undo
          restore it). restore returns to the path at deletion time, so after the parent has moved it
          either fails or returns into another folder of the same name that was created at the old path
          (#2775).
      - Box: restored with `POST /{files|folders|web_links}/{id}` (the id does not change; a folder with
        its contents).
      - Dropbox file: the file id is noted and `files/restore` is done with the latest rev of
        `files/list_revisions`.
      - Dropbox folder (#2751): `files/restore` requires a rev, which a folder does not have, and the
        contents of a deleted folder cannot be enumerated either, so **before deleting**, the files
        underneath (relative path, id, rev) and empty folders (leaves) are noted with
        `files/list_folder {recursive}`, that note is made the key for restoring (`dbxtree:{JSON}`), and
        then `files/delete_v2` is done. Even deleting one file adds one enumeration round trip (the kind
        is decided by 409 `not_folder`). Items added between the enumeration and the deletion are not in
        the note (they remain in the Dropbox trash).
        - A folder whose number of round trips (files plus empty folders) exceeds 100, and a folder whose
          enumeration failed, are not noted, and as before that whole deletion becomes a record that
          cannot be undone.
        - Undo looks at the contents if a living folder exists at the original place, and **if there is
          even one file with an id not in the note, or a file with an id in the note at a relative path
          different from the note, it does nothing with `AlreadyExists`**. If there are only files with
          ids in the note (or no files), it merges, runs `files/restore` with the noted rev only for the
          missing files (the id stays the original), and then recreates the empty folders with
          `create_folder_v2`.
        - On 409 `in_progress` it does not call again (calling again would create a duplicate such as
          `f (1).txt`), and waits up to 60 seconds until it is alive with the same id. If the wait runs
          out, it stops with an error and keeps the record.
        - If none of the files can be restored anymore, it is removed from the record as "can no longer
          be restored". Even if some files cannot be restored, the rest is restored and treated as a
          success (what was lost is warned in the log).
        - It takes about 3.5 seconds per item, so for 100 items about 6 minutes at worst. Undo can be
          interrupted between round trips.
      - Redo sends to the trash again.
      - **When an item with the same name exists at the original place, it stops without restoring**
        ("Already exists"). The restore of OneDrive personal renames the existing one to `a(1).txt`, and
        the restore of Dropbox silently overwrites the existing file, so the original path is checked
        before restoring, and if another item is there, restore is not called (if it is the same item, it
        is already restored and is treated as a success). Box stops with 409 `item_name_in_use`. The
        stopped item stays in the record and can be undone again after renaming. A race in which another
        item is created between the check and the restore remains in Dropbox and OneDrive (the API has no
        conditional specification).
      - An item that has also disappeared from the service's trash (OneDrive 404, the whole Box family
        404, Dropbox with no rev / path) is removed from the record as "can no longer be restored", and
        what could be restored can be redone.
    - **MEGA likewise sends to the Rubbish Bin with `m` and can be restored by Undo** (#2756).
      - The canonical chain at deletion is noted, and it is returned to the original parent with `m` (the
        handle does not change; a folder with its contents). Redo sends to the trash again.
      - Before restoring it catches up with the server's latest state (receiving the changes; if that
        fails, it fetches the whole list again), and **if there is an item with the same name in the
        original parent, it stops without restoring** ("Already exists"; because MEGA does not reject
        same names but lines them up). The stopped item stays in the record. A race in which another
        client creates the same name between the check and `m` remains.
      - While the original parent is still in the trash, it is not restored and stays in the record
        (restoring the parent first lets the next Undo restore it).
      - If the original parent (or a folder above it) was moved to another place after the deletion, it is
        not restored and stays in the record (restoring it to the original place lets the next Undo
        restore it). Restoring to the move destination would drift from the original path the history
        holds and the Redo that follows would fail.
      - A node that has also disappeared from the trash, whose original parent disappeared (or was moved
        to a Vault or other place that is not the trash), or that was moved to another place outside the
        trash is removed from the record as "can no longer be restored".
    - **OneDrive for Business / SharePoint can also be restored by Undo from the site's recycleBin (Graph
      beta)** (#2750; `items/{id}/restore` of v1.0 gives 400 `notSupported`).
      - Before deleting, `sharepointIds` (site) and `webUrl` are noted; the recycleBin items of the same
        name are listed with beta (before), `DELETE` of v1.0 is done, and the list is taken again (if no
        new row, 4 times in total at 300 ms intervals), and the id of the one item that increased is added
        as the key. If there are 2 or more, they are narrowed by the location of the original parent
        (`deletedFromLocation`). Round trips for 2 listings increase per item.
      - When the site cannot be built, the beta listing fails, or it does not settle to one item, there is
        no key = **that deletion becomes a record that cannot be undone** (the deletion itself succeeds).
        beta can change without notice, but even if it changes, the deletion succeeds and Undo just
        becomes unavailable.
      - Checked before restoring: if there is another item at the original place, it is not called and
        "Already exists" is returned (calling would rename the existing one). If it is the same id, it is
        already restored. If it is not in the trash, it is removed from the record as "can no longer be
        restored". When the original parent is not at the path of the original parent (the parent is in
        the trash, moved / renamed, or another folder of the same name at the old path), it stays in the
        record with an error (calling would restore into another folder).
      - What restores is `POST beta/sites/{site}/recycleBin/items/restore` (one at a time; a per-item
        error in a 207 is an error). The id of the recycleBin is new on every deletion, so when Redo
        deletes again the key changes and `trash_paths` of the history is updated.
    - **Out of scope** (cannot be restored by Undo as before; restore from each service's web UI, etc.):
      - Dropbox folders whose number of round trips exceeds 100, and folders whose enumeration of what is
        underneath failed. **A Dropbox deletion that includes even one of these becomes, as a whole, a
        record that cannot be undone** (recording only part would silently drop the folders that cannot
        be restored from the history).
      - Nextcloud / ownCloud, Seafile and pCloud.
      - Items inside an archive (ZIP, etc.).
    - Deleting an item under the set-aside folder deletes it as before, without setting aside (so as not
      to set aside nested into itself).
    - For the nature of deletion per file system, also see the table in
      [Key Bindings](keyboard.md#file-operations).
  - To explicitly delete without going through the Recycle Bin, use [Delete Permanently](#delete-permanently).
  - **When the Recycle Bin is open, it is executed as [Delete Permanently](#delete-permanently).** An item that is
    already in the Recycle Bin cannot be sent to the Recycle Bin, so it has no meaning as a normal
    deletion (Explorer is the same).
  - It cannot be executed in a [read-only location](#read-only-locations). It returns with a warning
    toast **before the delete confirmation dialog is shown**. The Recycle Bin list is an exception, where
    only the delete commands are enabled.

#### Delete Permanently

- **Behavior**: Deletes the selected items without going through the Recycle Bin.
- **Trigger**: `Ctrl+D` / `Shift+Delete`, *Edit > Delete Permanently* in the menu bar, the command
  palette.
- **Details**:
  - The way the target is chosen is the same as [Delete](#delete) (the checked ones if any, otherwise the
    cursor position). However, `..` (the parent directory) is excluded from the target at the entry
    point. Because it cannot be taken back, this closes the route by which merely having the cursor on
    `..` could delete the current folder's parent.
  - Because it cannot be undone, a **confirmation dialog with different wording** from a normal delete
    is shown.
  - **It does not go through the Virtual Trash (#1434).** Even in a location without a Recycle Bin, it
    deletes permanently without setting aside (see "Undo" in [Delete](#delete)).
  - **Only a record is put** in the [Undo](#undo) history (it cannot be undone). If
    [Undo](#undo) is run right afterwards, it says "The last operation cannot be undone" and **does
    not go back to the operation before it**.
  - The handling of reparse points is the same as [Delete](#delete): **only the link itself is deleted**.
  - On file systems that cannot guarantee permanent deletion it is **executed as a normal delete** (the
    confirmation dialog also uses the wording of a normal delete). This is so that it does not say
    "This cannot be undone" for OneDrive / SharePoint / Box / Dropbox, whose deletion goes to the
    server-side trash and can be restored. For the correspondence table, see
    [Key Bindings](keyboard.md#file-operations).
  - In a [read-only location](#read-only-locations), as with [Delete](#delete), it returns with a warning
    toast before the confirmation dialog is shown.
  - **For items in the Recycle Bin, it deletes with the shell's `delete` verb.** The same route is also
    entered when run with [Delete](#delete) (`D` / `Delete`). Only in this case does the behavior change as
    follows.
    - The substance is the shell's `delete` verb, which can run only on items in the Recycle Bin
      namespace. The entity path of an item (`C:\$Recycle.Bin\…\$R…`) must not be deleted as a file — the
      paired `$I…` (metadata of the original path and deletion date-time) would be left behind. As with
      [Restore](#restore), the Recycle Bin is enumerated, the entity paths are matched, and it runs on the
      namespace item that was found.
    - **The app does not show a confirmation dialog.** This is because the shell shows this verb's own
      confirmation (`完全に削除しますか?`, with the count for a multiple selection), the same handling as
      [Empty Recycle Bin](#empty-recycle-bin). This confirmation cannot be suppressed (it appears even
      with `CMIC_MASK_FLAG_NO_UI` set).
    - **Even with a multiple selection, it is combined into one call.** Running per item would show the
      confirmation as many times as there are selected items.
    - Choosing "No" in the shell's confirmation still returns success. What is notified as an error is
      only when running the verb itself failed and when the selected item was not found in the Recycle
      Bin (when another app deleted it first).
    - In the [Undo](#undo) history, **a record is put only when it was actually deleted** (it cannot be
      undone). This route calls the shell API directly, so it has no completion notification, and the
      record is also put here. Whether to put it is decided not by the return value but by **checking
      whether the target's entity (`$R…`) disappeared** — canceling the shell's confirmation also returns
      success, so deciding by the return value would block Undo with an operation that did nothing. The
      decision is an existence check for the selected count and does not re-enumerate the Recycle Bin
      (it can be thousands of items).
    - **The same applies to the result list of a [Search](#search-mode) based on the Recycle Bin** (it
      rides on the same decision as [Restore](#restore)).
    - It does not enter this route when the folder tree has focus. The target then is the tree's selected
      node (the Recycle Bin itself), not an item inside the Recycle Bin.
    - The file list context menu shows **"Delete Permanently"** instead of "Delete" in the Recycle Bin
      (so that it does not look like a reversible operation).

#### Delete with Saved Filter

- **Behavior**: Chooses a condition registered in `[[saved_filters]]` from the list of "name —
  condition", and sends **only the selected files that match the condition** to the Recycle Bin
  (#2240). The folder itself is not deleted.
- **Details**:
  - The way the target is narrowed is the same as [Copy Filtered / Move Filtered](#copy-filtered--move-filtered).
    For a selected **folder**, only the matching files underneath are the target, and for **files
    selected directly** in the list, only the matching ones are the target. The same condition also
    works on a folder selected in the tree.
  - Before the confirmation, what is underneath is examined (a progress dialog appears and can be
    interrupted) and **the number of files to actually delete** is fixed. The confirmation dialog lists
    the name, condition and file count of the saved filter, and the target files in the form
    "folder\subfolder\name", up to 500 lines. If there are folders that could not be read and links that
    were not descended into, their number is added to the body (matching files located there are not
    included in the target).
  - **It does not descend into a reparse point (junction / symbolic link).** This is the same even when
    the selected folder itself is a link, and the real files at the link target are not deleted (aligned
    with [Delete](#delete) deleting only the link itself. Copy Filtered / Move Filtered descend once into a
    selected link, so this is where they differ).
  - The confirmation is **always shown regardless of the delete confirmation setting
    (`[confirmations]`)**. The harm of leaving behind or over-deleting while believing it was narrowed
    is greater than that of a transfer.
  - When there is not even one matching file, the user is told by a toast without showing the
    confirmation.
  - Metadata conditions (`width:`, etc.) can also be used (#2577). The scan before the confirmation
    reads the files one by one to decide, so the count in the confirmation matches the number actually
    deleted.
  - **Only sending to the Recycle Bin**; there is no permanent-deletion version. Files with a name that
    cannot be sent to the Recycle Bin are, as with a normal [Delete](#delete), removed from the target
    before the confirmation and the user is told by a toast.
  - Folders that became empty are also left. To delete a branch from which the files are gone, [delete](#delete)
    the folder separately.
  - One [Undo](#undo) returns all the files deleted by this operation to their original places (the
    conditions under which they can be restored are the same as [Delete](#delete)).
  - The conditions for refusing are shared with [Copy Filtered / Move Filtered](#copy-filtered--move-filtered)
    (a registration containing `content:` / `empty:` / `tag:`, an empty registration, an unreadable
    regular expression, a token whose value cannot be read). In addition, a selection that includes a
    root, the Recycle Bin list, the pinned list, and a [read-only location](#read-only-locations) are
    refused before examining. When nothing is selected, it returns silently.
  - Even if files change between the examination and the deletion, what is deleted is only the files
    fixed at the time of the examination (a file that disappeared in the meantime is notified as a
    deletion failure).
  - It is not put in the menu bar. It is called from `delete-filtered` (alias `delete-with-filter`) in
    the command palette and from `[keybindings]`. There is no default key assignment.

#### Restore

- **Behavior**: When the Recycle Bin is open, returns the selected items to their original places.
- **Trigger**: The file list context menu while the Recycle Bin is open, *Edit > Restore* in the menu
  bar, the command palette.
- **Details**: It is left to the shell's restore function (`ShellActionFileSystem::restore_items`), so
  the handling when the original place has been lost is the same as Explorer. After restoring, the
  current folder is enumerated again.
  - **It is disabled when the Recycle Bin is not open** (grayed out in the menu, not offered as a
    candidate in the palette). The shell's `undelete` verb, which is the substance of restore, exists
    only for items in the Recycle Bin namespace, and there is no room for it to run in an ordinary
    folder.
  - **It is also enabled in the result list of a [Search](#search-mode) based on the Recycle Bin**
    (#1586). The current location of search results is `search://`, but the decision looks as far as the
    base — the entity path of an item (`C:\$Recycle.Bin\…`) is a local physical path, so it cannot be
    told from the item side to be the Recycle Bin. "Restore All" and "Empty Recycle Bin" also appear in
    the blank-area context menu under the same condition.
  - To permanently delete the selected items individually, use [Delete Permanently](#delete-permanently) (in the
    Recycle Bin, [Delete](#delete) gives the same result).
  - In the [Undo](#undo) history, **a record is put only when it was actually restored** (it cannot
    be undone). This route calls the shell API directly, so it has no completion notification, and the
    record is also put here. Whether to put it is decided not by the return value but by **checking
    whether the target's entity (`$R…`) disappeared from the Recycle Bin** — `undelete` also returns
    success when the conflict dialog is canceled, so deciding by the return value would block Undo with
    an operation that did nothing. Conversely, if it is not put, an Undo right after a restore would undo
    **the previous, unrelated operation**.
  - It cannot be undone because there is no place to return to (the original place). The restore itself
    can be reverted by deleting again.

#### Restore All

- **Behavior**: Returns all items in the Recycle Bin to their original places.
- **Trigger**: *Edit > Restore All* in the menu bar while the Recycle Bin is open, the blank-area (no
  selection) context menu of the file list, the command palette.
- **Details**:
  - The target is **the shell's enumeration result**, not the items visible in the list view. If the
    target were the list reduced by a display filter (not showing hidden files, etc.), the items that
    are not visible would be left.
  - An item whose original place has been lost cannot be restored. It **does not abort at one failure**;
    it continues restoring the remaining items and then notifies the number of failures.
  - The enumeration and restoration run as a job (in the background). The number of items in the Recycle
    Bin can be thousands.
  - **It can be executed even with an empty Recycle Bin** (to avoid becoming unpressable while the list
    enumeration is partway in asynchronously, the count is not looked at). Therefore in the
    [Undo](#undo) history, as with [Restore](#restore), **a record is put only when something was
    actually restored** (it cannot be undone). Putting one for a round with none, or with everything
    canceled, would block Undo with an operation that did nothing.

#### Empty Recycle Bin

- **Behavior**: Permanently deletes all items in the Recycle Bin.
- **Trigger**: *Edit > Empty Recycle Bin* in the menu bar, the blank-area (no selection) context menu of
  the file list while the Recycle Bin is open, the command palette.
- **Details**:
  - The confirmation dialog, progress display and completion sound are left to the shell
    (`SHEmptyRecycleBin`). Layering a confirmation on the app side would show the same question twice,
    together with the shell's dialog that includes the count.
  - The target is the Recycle Bin of all drives, and there is no UI to empty per drive (the same as
    Explorer).
  - In the [Undo](#undo) history, **a record is put only when it was actually emptied** (it cannot be
    undone). It is not put when the shell's confirmation was canceled. **The decision is made by the
    entity, not the return value** — `SHEmptyRecycleBin` returns success even on cancel, so the first
    item of the Recycle Bin is noted before executing, and it is decided by whether that has disappeared
    after executing. It is not put either when the Recycle Bin was empty from the start.
  - It can be executed even when the Recycle Bin is not open (because the target is the Recycle Bin
    itself, not the current folder).

#### Rename

- **Behavior**: Changes the name of the selected item in a dialog.
- **Details**:
  - If one item is selected, the selected item is renamed.
  - If not even one item is selected, the item at the cursor position is renamed.
  - **If two or more items are selected, it branches to the [Batch Rename](#batch-rename) dialog.**
  - A name input dialog is shown. It is shown with the current name prefilled.
  - **The name input dialog comes with assist** (#2676; only at this entry point, and it does not
    appear in input dialogs such as the duplicate name, tab name or destination). The menu of the
    "Assist" button at the left end of the button strip, and the `Alt` keys in the input field:
    - Insertion of a date (`%Y-%m-%d`) / date-time (the default format of the date-time token of batch
      rename, `%Y%m%d_%H%M%S`).
    - Pasting the name at the time of opening: whole `Alt+F` / except the extension `Alt+W` / extension
      only (without `.`) `Alt+E` (the same assignment as the extension rename of AFxW. They work only
      inside the input field and are unrelated to the main window's key bindings).
    - Removal of a "copy" suffix (` - コピー` / ` - Copy` / ` (N)` / `~N`. N is 1 to 3 digits, and
      overlapping ones are removed completely).
    - Removal of the leading / trailing digits (including full-width ones), together with the adjacent
      separator (space, `_`, `-`, `.`).
    - Insertion and pasting are at the caret position (replacing the selection if there is one).
      **However, the select-all state before any edit since opening (the state right after opening) is not
      replaced; the text is inserted at the end of the stem** (only pasting the whole name always
      replaces). Removal works only on the stem, and does nothing if the result would be empty. The way
      the extension is split is the same rule as batch rename, and folders are not distinguished either
      — however, if the "extension" contains a space, it is not regarded as an extension (so that the
      suffix of `v1.0 - コピー` can be removed). All of them can be reverted with `Ctrl+Z`.
  - If the destination file name is the same as the source, nothing is done.
  - When the tree has focus, the target is the tree's selected node, and pseudo nodes (section headings,
    drives, cloud roots, pinned items) cannot be renamed, so it does nothing. A pinned item has the path
    of a real folder, so if it were not rejected here, the referenced target itself could be renamed.
  - It cannot be executed in a [read-only location](#read-only-locations). It returns with a warning
    toast before the name input dialog is shown.
  - **A row of a cross-aggregated list (`tag://{id}`) renames the entity the row points to, on its real
    file system** (#2114). The rows are entities in different places, so looking at feasibility on the
    pane's current file system (the read-only section pseudo file system) would always refuse. Even when
    renamed, [the tag follows the entity](../ui/tags.md#following-moves--renames-1319). When the row's
    file system cannot be resolved, it refuses with the same single message as
    [Operation Target](#operation-target).
    - **A row of `pinned://` cannot be renamed.** The row is a registration record called a pin, and the
      meaning differs from the operation of renaming the referenced entity (the same handling as the
      tree's pinned node). It returns with a toast "Pinned items cannot be renamed".
    - [Batch Rename](#batch-rename) of a multiple selection is opened **only when all rows are on the
      same file system (connection target)**. Being in different folders or on different drives (the
      same local file system) is fine (the new name is attached under each row's parent), but if file
      systems are mixed it refuses with "Items on different services or connections cannot be renamed
      together" — because the batch rename job and [Undo](#undo) assume "one batch = one file
      system".

#### Rename (edit in place)

- **Behavior**: Edits a row's label directly in the view to change the name (inline rename).
- **Trigger**: `F2`. The standard Windows rename key, which coexists with the dialog route of
  [Rename](#rename).
- **Details**:
  - The target is a single selection in the list view / grid display (the cursor row if nothing is
    checked), or a real directory node of the folder tree.
  - `..` and pseudo nodes of the tree **do nothing** (they do not fall through to the dialog either).
  - When edit in place cannot be started (multiple selection, no view), it falls back to the same dialog
    behavior as [Rename](#rename). Therefore `F2` with a multiple selection becomes the
    [Batch Rename](#batch-rename) dialog.
  - After confirming, submitting the rename job and registering with [Undo](#undo) merge into the
    same processing as the dialog route.
  - **The keys during editing are only the following 4**, and no other key assignment works at all
    (including the `F1` help; the reason is in [keyboard.md](../operations/keyboard.md)). Each is
    received directly by the overlaid `EDIT` and cannot be changed in `[keybindings]`.
    - `Enter`: Confirms. If the name is empty / the same as the original apart from leading and trailing
      whitespace, no rename is submitted (the same as canceling).
    - `Esc`: **Cancels, keeping the original name.** The typed content is discarded and no rename is
      submitted.
    - `F2`: Cycles the selection range through **stem → extension → whole → stem**. The range is decided
      from the **current input** after typing, so pressing it after retyping also selects the correct
      position. The extension stage does not include the separating dot (including it would make the
      separator itself disappear when retyped). **A name without an extension — a directory, a name with
      no dot, only a leading dot like `.gitignore` — is always the whole**, and pressing it changes
      nothing.
    - `Tab` / `Shift+Tab`: Confirms and **continues to the edit in place of the next / previous item**.
      Details below.
  - Continuous editing with `Tab` / `Shift+Tab` is only in the list / grid. The destination is **the
    adjacent item in display order**, and in the grid it is the adjacent cell in the same row (at the end
    of a row, the head of the next row).
    - At the end it **does not wrap around** and ends the editing. This is so that it does not go around
      once and come back to an already retyped item, making the same item be edited twice. It does not
      move to `..` either (it is a row where editing cannot be started, so moving there would be a no-op).
    - When `Tab` is pressed without changing the name, no rename is submitted, so the list does not move
      and the edit of the next row starts **immediately**. When the name was changed, it starts after the
      submitted rename has completed and the list has settled — the landing of the rename rebuilds the
      list's model, and an edit opened earlier would be folded away. The way of waiting uses the same
      mechanism as [New from Template](#new-from-template).
    - **In the tree, `Tab` is the same confirming end as `Enter`**, and does not move to the adjacent node.
      The visible order of the tree is mixed with pseudo nodes that cannot be renamed, such as section
      headings, drives, cloud roots and pinned items, but the view has no way to decide which they are
      (the view knows neither the file system nor the section structure).
  - In [New from Template](#new-from-template), this edit in place starts automatically at the
    point the created item appears in the list.
  - It cannot be executed in a [read-only location](#read-only-locations). It returns with a warning
    toast **before starting** the edit (it does not report a failure after the user has retyped).
  - In a cross-aggregated list (`tag://{id}`), both the writability and the submission destination after
    confirming are decided by **the file system of the entity the cursor row points to** (#2114, the same
    rule as [Rename](#rename)). A row of `pinned://` does not start editing ("Pinned items cannot be
    renamed").

#### Batch Rename

- **Behavior**: Changes the names of the selected items all at once according to rules.
- **Trigger**: *Edit > Batch Rename...* in the menu bar, the command palette, and a multiple selection
  with [Rename](#rename) (`R` / `F2`). It has no default key assignment. When called from the menu /
  palette, the batch rename dialog opens even if only one item is selected.
- **Details**:
  - In the upper part of the dialog the parameters of each stage are edited, and the list in the lower
    part previews "Current Name / New Name / Status" in real time.
  - **All stages take effect at the same time** (#1386; until then it was exclusive, choosing one of 4
    kinds of operation). They apply in the following order, and a later stage sees the result of the
    earlier stage (the same order as Total Commander's Multi-Rename Tool and Directory Opus's Advanced
    Rename). No stage does anything by default, so only the stages that were touched take effect.
    1. **Name**: the name template. The default is `{name}` (the original name as it is). The name is
       rebuilt by combining tokens (table below) and characters. Emptying the field is also treated the
       same as `{name}` (so that all items do not become invalid names while typing).
    2. **Replace**: replaces the search string. If the search field is empty, nothing is done. There are
       3 search modes: plain text / wildcard (`*` `?` `[...]`, a whole match of the target range) /
       regular expression (`regex` crate syntax; `$1` / `${name}` can be used on the replacement side),
       and "Ignore case" can also be chosen.
    3. **Pad**: only when "Pad numbers" is checked, the numbers in the name are zero-padded so that the
       digit counts match. "Auto" matches the longest digit count of **the names entering this stage**
       (after they have gone through the name template and replace).
    4. **Case**: Unchanged (default) / UPPERCASE / lowercase / Title Case (Unicode-aware).
  - The start value, step and zero-padding digit count of the "Counter" row are the default values of the
    `{counter}` token (the counter is not an operation but a token. It can be written in the name
    template and also in the replacement string).
  - Whether to include the extension in the target is switched by a checkbox common to all stages. When
    it is not included, all stages are applied to the part without the extension and the original
    extension is attached again, and when it is included, they are applied to the whole name including
    the extension (to keep the extension, write `{ext}` in the name template). When included and the name
    template does not refer to the original name (`{name}` / `{ext}`), the extension is rebuilt along
    with it, so the wording of the check changes to "Replace file extension too" (the same caution as the
    counter of #937. The name is valid as a name, so it does not become a conflict, and execution is not
    stopped).
  - Example: "modified date + counter + extension in lowercase" needs only one pass, including the
    extension, with the name `{modified:%Y%m%d}_{counter}{ext}` and the case "lowercase". Inserting after
    the 3rd character from the left is `{name:..3}insert{name:4..}`, and deleting 2 characters is
    `{name:..3}{name:6..}` (insertion and deletion at a position are written as a combination of
    substrings).
  - **Tokens** (#2573 / #1370 / #1386): In the name template and the replacement string you can insert
    part of the original name, a counter, per-item metadata (the same Windows property system values as
    the [metadata columns](../ui/listview.md#sorting-the-metadata-columns-1385)), the file's date-times,
    and the folder names of its location. Choosing from the "Macros..." button to the right of each field
    inserts into **that row's field** at the cursor position.

    | Token | Value |
    |---|---|
    | `{name}` | The original name (the part without the extension if the extension is not included in the target). Inside the replacement string it also refers to the original name |
    | `{name:<range>}` | Part of the original name. Positions are in characters, **1-based and inclusive at both ends**, and a negative value counts from the end. `{name:2..5}` (2nd to 5th characters) / `{name:3..}` (3rd character onward) / `{name:..5}` (first 5 characters) / `{name:-3..}` (last 3 characters) / `{name:4}` (4th character). A range outside is clipped to the ends of the name, and if the start passes the end it is empty |
    | `{ext}` | The original extension (with `.`; empty if none). **For when the extension is included in the target** — when it is not included, the extension is attached again automatically, so writing `{ext}` doubles it (`a.txt` → `a.txt.txt`). `{name}` when included contains the extension, so to rebuild the name while keeping the extension, do not use `{name}` and write something like `{counter}{ext}` |
    | `{counter}` | A counter. Follows the start value, step and digit count of the "Counter" row, and is numbered in the order of the list |
    | `{counter:<start>+<step>:<digits><base>}` | A counter specification (equivalent to TC's `[C10+5:3]`). Any part can be omitted, and an omitted value follows the "Counter" row. `{counter:10+5:3}` gives 010, 015, 020… A trailing `x` / `X` gives hexadecimal (lowercase / uppercase): `{counter::4X}` gives 0001…000A… |
    | `{taken}` / `{taken:<format>}` | The date taken (local time). The format is strftime (example `{taken:%Y-%m-%d_%H%M}`), `%Y%m%d_%H%M%S` if omitted |
    | `{created}` / `{created:<format>}` | The date created (local time. The format is the same as `{taken}`). The same file system value as the "Date created" column of the list |
    | `{modified}` / `{modified:<format>}` | The date modified (same as above). The same file system value as the "Date modified" column of the list |
    | `{parent}` | The name of the folder containing the item (`Trip` for `C:\Photos\Trip\a.jpg`) |
    | `{grandparent}` | The name of the folder one level above that (`Photos` in the same example) |
    | `{width}` / `{height}` | The width and height of an image (pixels) |
    | `{title}` | The title |
    | `{artist}` | The artist (several are joined with `; `) |
    | `{album}` | The album |
    | `{pages}` | The page count |

    - An unknown `{foo}` and an unclosed `{` remain as characters (there is no escape notation). A
      `{name}` / `{ext}` / `{counter}` that had been written as characters in the replacement string
      before #1386 is expanded as a token after #1386 (the same for the replacement strings of saved
      presets). However, when the specification of `{name:…}` / `{counter:…}` cannot be read
      (`{counter:+}` / `{name:0}`, etc.), the reason is shown in the summary and execution is suppressed,
      the same as an invalid regular expression (to prevent a typo from going into the name as
      characters).
    - `{name}` / `{ext}` / `{counter}` are built from the item itself, so they do not wait for loading
      and never become valueless. A part of the original name is a valid string as a name, so the
      replacement below and the removal of leading and trailing whitespace are not applied (a substring
      that starts with whitespace goes in as it is).
    - **In regular expression mode, a `{...}` immediately preceded by `$`, such as `${title}`, is a
      capture reference** and does not become a token (so as not to change the meaning of a replacement
      that referred to a named group with `${title}`). Even when a token is written immediately after a
      reference, as in `$1{title}`, the reference stays `$1`. An invalid `{taken:…}` / `{created:…}` /
      `{modified:…}` shows the reason in the summary and suppresses execution, the same as an invalid
      regular expression.
    - Characters in a value that cannot be used in a file name (`\ / : * ? " < > |` and control
      characters) are replaced with `_`, and leading and trailing whitespace is dropped. Also in
      regular-expression and wildcard replacement, `$` `*` `?` in a value are not interpreted as
      references (they go in as characters).
    - **An item with no value is skipped for that item only** (the status "No value (skipped)", gray).
      It is not a conflict, so execution is not stopped, and the skipped count is shown in the summary. A
      skipped item stays at the position of its original name, so another item that is renamed to it
      becomes a duplicate within the batch. An item that does not match the search keeps "No change"
      without its value being fetched.
    - Metadata and date-times are read in the background **only once, when those tokens start to be
      used** (no I/O unless they are used). Until reading finishes, the corresponding rows are "Loading..."
      and the execute button is disabled. Metadata does not exist for virtual paths (inside cloud /
      connection / archive) and folders. **Date-times exist for folders too, and for cloud / connection
      types the value the file system returns is used** (in a place where the file system has no created
      date, `{created}` becomes valueless). Closing the dialog cancels the reading.
    - `{parent}` / `{grandparent}` are **built from the path, so they do not wait for loading** (with only
      these tokens it does not become "Loading..."). The root of a drive or share (`C:\` /
      `\\server\share`) has no name, so an item directly under it has no value. **Only an item with a
      Windows path (drive, UNC) has a value**, and an item of a cloud / connection type that points to
      items in URL form (SFTP / FTP / WebDAV / S3, etc.) has no value — there are places like Google
      Drive where the parent of a path does not represent a folder, and this is so that names are not
      mistaken.
    - **Date-times are read only when a date-time token is used.** On cloud / connection types it queries
      the server per item, so they are not read by the rule that applies to metadata tokens alone. If a
      date-time token is added after the metadata has been read, it is read again once, this time with the
      date-times (during that time it is "Loading...").
  - **A whole set of settings can be saved under a name and called up just by choosing the name**
    (presets). The "Preset" row at the top of the dialog is the entry point, and it has only 3 things: the
    name field, "Save" and "Delete".
    - The name field is **both the field to choose from and the field to give a name** (an editable
      dropdown). Choosing from the candidates calls it up on the spot, and typing makes a new name. No
      separate input dialog is layered.
    - "Save" registers the whole current input under the typed name. It cannot be pressed while the name
      is empty. **`Enter` pressed in the name field is "Save"** and does not execute the rename. When a
      registration of the same name exists, an overwrite confirmation is shown — a preset takes effort to
      repack by hand, and it would be bad for it to be silently erased just because a name happened to
      collide.
    - "Delete" can be pressed **only when a registration of that name actually exists**. If it could be
      pressed with a half-typed name, it would not be known before pressing what would be deleted. Even
      after deleting, the characters in the name field are kept (so that you do not have to retype them
      when re-saving under the same name).
    - Calling one up replaces **the whole input of all stages** (the values of stages that were not in
      effect are also restored). **The exception is the value of "Nth" in Pad**: when the target is not
      "Nth", n is not saved and goes back to 1 — the form it can be saved in (`NumberTarget`) holds n
      only inside "Nth", which is the same handling as the side where the dialog reads that field (it
      takes effect only when the target is "Nth").
    - **Choosing again from the candidates can call up the same name again.** The flow of "I touched the
      field by hand after calling it up and now want to go back" goes through as it is (looking only at
      when the selection "changed" would miss this). When the dropdown is merely closed with Esc, nothing
      happens.
    - **Saving and deleting presets remain even if this dialog is canceled.** Saving and then giving up
      the rename itself is a normal flow, and the registration disappearing there would make the saving
      pointless. Conversely, if nothing is saved or deleted, the configuration file is not touched at
      all.
    - The storage is the setting
      [`batch_rename_presets`](configuration.md#122-batch-rename-presets-batch_rename_presets). It is not
      shown in the settings dialog.
    - **Presets saved before #1386 (when it was an exclusive operation) can also be called up.** Only the
      stage of the operation chosen at that time takes effect, and values left over for the other
      operations do not. What was a counter is read as the name template `prefix{counter}suffix`. When
      saved again, it is written in the new form.
  - Rows with a conflict (duplicate within the batch, duplicate with an existing file, invalid name) are
    drawn in red, and while there is a conflict, or while the number of items to change is 0, the execute
    button is disabled. An invalid regular expression and an invalid token format likewise suppress
    execution.
  - `..` (the parent directory) is excluded from the target at the entry point.
  - When the tree has focus, the target is the one selected tree node, and pseudo nodes (section
    headings, drives, cloud roots, pinned items) do nothing with the same gatekeeper as
    [Rename](#rename) (#2129). A pinned item has the path of a real folder, so if it were not rejected
    here, the referenced target of the pin itself could be renamed from the menu bar /
    `[keybindings]`.
  - Locally, all items are renamed in **one shell operation** (#2346). When an item partway cannot be
    renamed (in use, a place that needs administrator permission, etc.), the shell shows a confirmation,
    and choosing "Skip" continues with the rest. The confirmation has "Do this for all current items",
    and even in a place that needs administrator permission the confirmation and UAC are needed only once
    ([Elevation §2](elevation.md#2-one-prompt-per-operation)). A skipped item is not renamed, and the
    completion is treated as a partial completion (cancel). Servers of cloud and connection types rename
    per item and stop at the first failure.
  - [Undo](#undo) treats **1 batch = 1 operation**. Even for a cancel partway or a partial failure,
    only the items that could actually be renamed are put in the history, so it can be undone as it is
    from a state where only half was renamed. The same applies when Undo / Redo fails for only some of the
    items: only the items that could be undone (redone) move to the opposite history, and the failed
    items remain on the original side. Undoing again tries only the rest, and redoing renames again only
    the items that could be undone. The re-pointing of tags also follows per item (#2358). If trying the
    rest again does not bring back (redo) even one item, and the failure is a name validation error (for
    example, restoring to the abnormal name `dot.`), it is regarded as an item that fails every time,
    removed from the history, and notified by a warning toast. Operations before it can still be undone.
    When it did not come back because of cancel, the shell's "Skip", a file in use, etc., it is not
    deleted and the rest remains in the history (it can be undone after closing the file).
  - It cannot be executed in a [read-only location](#read-only-locations). It returns with a warning toast
    before the dialog is opened.
  - The rows of a cross-aggregated list (`tag://{id}`) are renamed on each row's real file system
    (#2114). The dialog is opened **only when all rows are on the same file system**, and if they are
    mixed it returns with "Items on different services or connections cannot be renamed together". Rows
    in different folders can be renamed together. A row of `pinned://` is not a target. For details, see
    [Rename](#rename).

#### New Folder

- **Behavior**: Creates a new folder in the current folder.
- **Details**:
  - A dialog for entering the folder name is shown.
  - If the folder name is empty, nothing is done.
  - If the folder name already exists, an error message is shown.
  - **Multiple folders can be created at once** (#1365). For details, see [Bulk Creation](#bulk-creation).
  - In a place that requires administrator permission, the folder can be created by elevating with UAC
    after Windows' "Access to the destination folder was denied [Continue]" (#2344). For details, see
    [UAC elevation](elevation.md#7-new-folder--new-file).
  - **When the list has a selection**, one row with the checkbox "Move the selected items into it"
    appears. For details, see [Move Selection to New Folder](#move-selection-to-new-folder).
  - One row with the checkbox "Open the new folder after creating it" appears **always**. For details,
    see [Enter the Created Folder](#enter-the-created-folder).
  - It cannot be executed in a [read-only location](#read-only-locations). The menu item is grayed out,
    and when it is called from a key assignment, it returns with a warning toast before the input
    dialog is shown. It likewise cannot be executed in a synthetic view that has no entity of its
    own, such as search results or a tag list (#2256).

#### Bulk Creation

- **Behavior**: When the input field contains separators, multiple folders or hierarchies are created
  together (#1365).
- **Notation**:
  - `|` and a line break separate **items**, and `\` and `/` separate **levels**. `2024|2025\Q1\a`
    creates `2024`, `2025`, `2025\Q1` and `2025\Q1\a`.
  - The input field is a single line, so **when text containing line breaks is pasted, it is folded
    into a single line delimited by ` | `** (whitespace around each line and empty lines are dropped).
    Pasting text without line breaks works as usual.
  - Whitespace around an item or a level, empty items, and duplicates that differ only in case are
    dropped.
  - An input that contains an absolute path starting with a separator, a drive specification, `.` /
    `..`, or a name that cannot be created is reported with a warning toast, **without creating
    anything**.
  - **An input that contains no separator at all behaves as before**: it is passed to the file system
    as it is, as a single folder name (whether the name can be created is left to the file system, so
    that symbols usable on the cloud are not newly rejected).
  - The names in an input that contains separators are limited to **names that can be created on
    Windows**, regardless of the file system of the destination (a name containing `?` `:` etc. can be
    created on the cloud or SFTP but is not accepted by bulk creation).
- **How it creates**:
  - It checks level by level whether the folder already exists, and creates only the levels that do
    not exist. **An existing folder is skipped** and the process goes into it. An item for which a
    file of the same name exists, and an item whose creation fails, fail only that item and the rest
    continue (what could be created is not rolled back).
  - On completion, a toast reports the created count, the skipped count (if any), the failed count and
    the reason for the first failure.
  - It is created by a background job (the UI is not blocked even on the cloud). The parent of the
    next level is the real path that the creation returned (so hierarchies can be created even on
    id-based clouds).
- **Undo**: One bulk creation is one operation. Undo sends only **the topmost folders newly created by
  this operation** to the Recycle Bin and does not touch folders that already existed. Redo creates
  again with the same input (existing ones are skipped). The levels newly created by Redo may differ
  from the previous time, so the target of the next Undo is decided anew from the result of Redo. Only
  local creation can be undone (the same as [New Folder](#new-folder)).
- **Combination with the other checkboxes**:
  - If there is one item (including a hierarchy such as `a\b\c`), "Move" and "Open" take effect, and
    the destination is the **leaf** folder (it may already exist). The way of creating is the same as
    above, level by level, and Undo covers only the newly created levels.
  - If there are two or more items, "Open the new folder after creating it" is ignored (where to enter
    is not determined). If "Move the selected items" is checked, the destination is not determined, so
    a warning toast reports it **without creating anything**.
- **Duplicating a structure**: When the text copied by
  [Copy Folder Structure (Relative Paths)](#copy-folder-structure-relative-paths) is pasted into this input field at
  another location, the same folder structure is created.

#### Enter the Created Folder

- **Behavior**: Right after a folder is created by [New Folder](#new-folder), opens that
  folder. The flow of creating and starting work inside it right away becomes one step shorter.
- **Entry point**: Only the checkbox "Open the new folder after creating it" in the dialog of
  [New Folder](#new-folder). It has no dedicated command and no key assignment.
- **Details**:
  - The checkbox **always appears, regardless of whether there is a selection**. Whether you want to
    start working inside has nothing to do with what is selected at the moment (this is where it
    differs from the move checkbox).
  - The state of the check is remembered in the setting
    [`last_create_dir_enter_created`](configuration.md) and becomes the initial value the next time
    a folder is created. The default is "do not open" (the previous behavior). **It is not made a
    one-time choice because having to check it again every time would not reduce the number of
    steps.**
  - The place to open is **the place that was actually created** (the return value of
    `WritableFileSystem::create_dir`). The composed `{parent}/{name}` is not used — the reason is the
    same as in [Move Selection to New Folder](#move-selection-to-new-folder).
  - When the creation fails (a folder of the same name already exists, etc.), it does not enter.
  - **It opens only when the active tab of the pane that submitted the creation is still at the
    destination of the creation.** The creation is a job, so on the cloud it takes time to complete.
    For a user who has moved to another folder or switched tabs in the meantime, having that tab jump
    afterwards is an accident. The check is "is that pane currently opening the destination of the
    creation", so if the user has switched to another tab that opens the same place, that one opens.
    Nothing is reported when it did not enter — it is conveyed by the screen staying as it is.
  - It is **independent** of [Move Selection to New Folder](#move-selection-to-new-folder), and if
    both are chosen, both happen (the move is submitted and then the folder is entered, so the
    completion of the move is seen inside).

#### Move Selection to New Folder

- **Behavior**: Creates a new folder and moves the items that were selected at the moment the command
  was invoked into it together. The operation of gathering scattered files into one folder finishes
  in one step.
- **Entry points**: There are three, and all lead to the same dialog and the same result.
  - Press **`Shift+Enter`** in the dialog of [New Folder](#new-folder) (`K`). The checkbox is
    checked and then the dialog is confirmed.
  - Check the checkbox in the same dialog and press `Enter` / OK.
  - The "Directory" menu, or `new-folder-with-selection` in the command palette. The checkbox is
    already checked when the dialog opens.
- **Details**:
  - The checkbox appears only **when the list has focus and there is a selection**. The selection in
    the tree is "that place itself", and it could end up putting the folder itself or its ancestor
    into a folder created directly under the current one, so it is out of scope.
  - The move is done by the same job as the ordinary [Move](#move), so it can be [undone](#undo).
    The creation and the move are put in the history as **two separate operations** (executing Undo
    twice returns the move and then removes the folder).
  - The destination uses **the place that was actually created** (the return value of
    `WritableFileSystem::create_dir`). The composed `{parent}/{name}` is not used — because locally it
    would be the path before normalization, and on id-based clouds (Google Drive / Box) it would be an
    ID that does not exist.
  - When the creation fails (a folder of the same name already exists, etc.), the move is not done.
  - For a selection for which the move itself does not hold (it contains a root, the source is
    read-only, or the destination would be itself or a descendant), **only the folder is created** and
    a warning toast reports that the move could not be done. The judgment goes through the same rule
    as drag & drop (`evaluate_drop`).
  - The checkbox is the only place where `Shift+Enter` has a meaning. **"Open the new folder after
    creating it" in the same dialog** ([Enter the Created Folder](#enter-the-created-folder), #1483),
    the extraction destination dialog ("Skip the top folder if the archive contains only one" of
    [Extract](#extract), #1364) and the compression dialog ("Create a separate archive for each selected
    item" of [Compress](#compress), #1478) also have checkboxes, but the meaning of `Shift+Enter` exists
    **only for this checkbox**, so `Shift+Enter` there is the same as a plain `Enter`. The side that
    looks up the modifier looks at the kind of row by name (`move_selection_row`), so even if the
    number of rows having a checkbox increases, the meaning does not move. Rename and Split have no
    checkbox at all.

#### New File

- **Behavior**: Creates a new empty file in the current folder.
- **Details**:
  - **No dialog is shown.** The name is fixed to `New File`, and if it already exists, a
    non-duplicate name such as `New File (2)`, `New File (3)` … is decided automatically.
  - The name is decided before the creation, so [Undo](#undo) can identify the created item and
    delete it.
  - In a place that requires administrator permission, it can be created after the confirmation and
    UAC, the same as [New Folder](#new-folder) (#2344).
  - To create one with a name of your choice, use [New from Template](#new-from-template)
    (it enters [in-place editing](#rename-edit-in-place) right after the creation).
  - It cannot be executed in a [read-only location](#read-only-locations) (the same treatment as
    [New Folder](#new-folder)). It likewise cannot be executed in a synthetic view that has no
    entity of its own, such as search results or a tag list (#2256).
- **Future implementation candidate**:
  - Show a file name input dialog. The initial value of the file name would be the same as for the
    Duplicate command.

#### New from Template

- **Behavior**: Creates a file in the current folder from the per-extension templates (ShellNew)
  registered with the shell.
- **Entry point**: **Right-click on the margin of the file list (a place with no row)** → the "New"
  submenu. The same submenu also lists "Folder" (`K`) and "Empty File" (`N`), and at the end lists
  [Create Multiple Files](#create-multiple-files) (#2678). A right-click on a row is the item-oriented menu
  as before, and on a column header it is the "Visible Columns" menu.
- **Details**:
  - The list is built from the registry `HKCR\<extension>\ShellNew` and
    `HKCR\<extension>\<ProgID>\ShellNew` (Office products register only in the latter). By the type
    of the value, `NullFile` = an empty file, `FileName` = a copy of the template file, and `Data` =
    writing out the byte sequence.
  - The two types `Command` (launching an application) and `Handler` (a COM handler) are **out of
    scope**. They leave the generation to an external party and the product cannot be decided on our
    side, so they are not shown in the menu either. `.lnk` / `.library-ms` fall under this.
  - The display name is, in order, `MenuText`, the type name of the ProgID that registered the
    template, and the type name of the default ProgID of the extension. The file name is `ItemName` if
    present, otherwise "New &lt;display name&gt;". If it collides with an existing one, a sequence
    number is put before the extension, as in "... (2)".
  - After the creation, when that item appears in the list, it enters **in-place editing** (the inline
    rename the same as `F2`).
  - It is available **only in a local physical folder**. While a cloud, an archive or a pseudo root
    (`drives://`, etc.) is open, templates are not listed (the same judgment as Create Shortcut #882
    is shared).
  - The created file can be deleted by Undo.

#### Change Attributes

- **Behavior**: Changes the attributes of the selected items.
- **Details**:
  - If one or more items are selected, the attributes of the selected items are changed.
  - If no item is selected, the attributes of the item at the cursor position are changed.
  - The Change Attributes dialog is shown.
  - The attributes that can be changed differ by file system.
    - For the local file system, they are read-only, hidden, system, archive, not content indexed,
      compressed and encrypted (the last 3 are #1464. Compression and encryption are mutually
      exclusive, and encryption on an unsupported volume or on Windows Home is notified as a failure).
  - In a place that has no attribute bits (cloud, inside an archive, Recycle Bin), a warning toast
    "Attribute change is not supported in this location" returns before the dialog.
  - `A` while the folder tree has focus works as a separate command (`folder-attributes`) that targets
    **the one node selected in the tree**. The target and the file system are decided from the node
    itself, so it is not mixed up even if the active pane is opening a different place. Section
    headings ("Drives", "Cloud Drives", "Pinned"), the pseudo roots of the cloud, and **the root of a
    drive (such as `C:\`)** are not targets, and return with the same warning toast as above.
    The old attributes used for [Undo](#undo) are re-read from the file system, so if they cannot
    be obtained, it notifies and does not open the dialog (undoing without the old attributes would
    drop all attributes).

#### Change Timestamp

- **Behavior**: Changes the created date, the modified date and so on of the selected items.
- **Details**:
  - If one or more items are selected, the timestamps of the selected items are changed.
  - If no item is selected, the timestamps of the item at the cursor position are changed.
  - The date-time specification dialog is shown.
  - There are two ways to decide the date-time, **absolute specification** (the default) and
    **relative shift**, chosen with the radio at the top of the dialog. The relative shift is a
    specification that shifts from the original date-time (`[±]years:months:days [±]hours:minutes:seconds`,
    or `[±]hours:minutes:seconds` for time only), and moves them together **while keeping the
    intervals between the date-times of the files**, like correcting a clock drift of a digital
    camera. The amount to shift is one common to the 3 kinds, and which date-time is shifted is
    decided by the checkboxes. An item whose original date-time cannot be obtained is excluded from
    the target on a per-item basis, and a toast reports the count.
  - The timestamps that can be changed differ by file system.
    - For the local file system, they are the created date-time, the modified date-time and the
      accessed date-time.
  - **A reparse point (junction / symbolic link) has the date-time of the link itself changed, and the
    entity of the link target is not changed.** This is because following it would unintentionally
    rewrite the date-times of the file/folder of the link target. The initial values of the dialog and
    the old values for [Undo](#undo) are likewise read from the link itself. The modified date-time
    shown in the list is also that of the link itself, so the targets of display, change and Undo line
    up.
  - It cannot be executed in a [read-only location](#read-only-locations). As before, it returns with
    the warning toast "Timestamp change is not supported in this location" before the dialog, and in
    addition the menu and palette items are grayed out.
  - `T` while the folder tree has focus works as a separate command (`folder-timestamp`) that targets
    **the one node selected in the tree**. The target and the file system are decided from the node
    itself, so it is not mixed up even if the active pane is opening a different place. Section
    headings ("Drives", "Cloud Drives", "Pinned") and the pseudo roots of the cloud have no entity, so
    they are not targets, and return with the same warning toast as above. The Recycle Bin, archives
    that cannot be written (archives other than ZIP and nested archives; inside a ZIP of a physical
    archive only the modified date-time can be changed. #1477), and clouds that do not support
    timestamp change also stop with the same toast. The judgment is made by `as_writable()` and
    `timestamp_change_support()` of the file system, and the support per file system is canonically
    given by the table in
    [properties.md §4.3](../ui/dialogs/properties.md#43-filesystem-support-capability-query).

#### Unblock

- **Behavior**: Deletes the `Zone.Identifier` (Mark of the Web) streams of the selected items in bulk.
  This is the bulk version of "Unblock", which Explorer's Properties does one item at a time.
- **Details**:
  - If one or more items are selected, the selected items are the target.
  - If no item is selected, the item at the cursor position is the target (`..` is excluded).
  - Only the local file system and search results based on a local file system are supported
    (`WritableFileSystem::supports_zone_identifier_removal`). In an unsupported place, a warning toast
    "Unblock is not supported in this location" returns.
  - **A folder is always traversed recursively** (the folder's own stream is also removed). It does
    not descend into a folder that is a reparse point (junction / symbolic link).
  - A confirmation dialog is shown only when the selection contains a folder — because a folder
    touches more items than the number selected. For a selection of files only, it is executed
    without confirmation as a harmless operation, the same as Explorer's "Unblock".
  - If a target is read-only, the attribute is temporarily removed for the deletion and restored
    regardless of success or failure.
  - It is out of scope for [Undo](#undo). The inverse operation of recreating a stream has no
    meaning.
  - On completion, a toast reports the number of streams actually removed. **When it ends in failure
    or cancel, no count is shown** (a failure produces an error notification. What was removed partway
    can be seen by re-enumerating the "Zone" column). If there is a folder that cannot be read, neither
    at the origin nor underneath, the processing of the other branches continues and the result is
    made a failure (the fact that the `Zone.Identifier` of the unreadable branch remains is not hidden
    by a success toast). The "Zone" column of the details view ([listview.md](../ui/listview.md))
    looks at the same stream, so after completion, the value of the target items becomes empty on
    re-enumeration.
  - **Triggers**: the "Tools" menu bar, the right-click menu of the selected items (only for local
    items that are not in the Recycle Bin), and the command palette (`unblock`). It has no default key
    assignment. There is no tree version of the command.

#### Edit

- **Behavior**: Opens the one item under the cursor in the active pane in an editor. The application
  to open is the one specified by `[editor] command` if there is one, and otherwise the one decided by
  the file association (the `edit` verb).
- **Trigger**: `E` and the command palette. It is not placed in the menu bar. **`E` works only when the
  list has focus** (`Scope::List`. While the tree has focus, the key is unbound and nothing happens
  even if it is forwarded). This is where it differs from [Execute](#execute) (`X`) and
  [Open in Viewer](#open-in-viewer) (`V`), which do not depend on focus.
- **Details**:
  - **The application to open** is decided by the setting `[editor] command` (#1490). The value is
    exactly the same **command-line prefix** as for [Open in Viewer](#open-in-viewer) (`V`): arguments can be
    written, and the path of the file to open is appended at the end with quotation marks. It is shared
    with `V` including the convention that quoting on the prefix side is the user's responsibility
    (the implementation is also in a single place, `external_app_launch`), so that "a notation that
    works with `V` but does not work with `E`" is not created. It can also be registered from "External
    apps > Editor" in the settings dialog.
  - **If nothing is specified**, as before it opens with the **`edit` verb** (`ShellExecuteW`) of
    Windows. The application to open is decided by the association for each extension.
  - By default the target is only **the one item under the cursor in the active pane**, and a checked
    multiple selection is not a target. Only a user who has set `[editor] multiple` reaches a multiple
    selection.

    | Value | Behavior |
    | --- | --- |
    | `"focused"` (default) | Opens only the one item at the cursor row |
    | `"together"` | Opens everything checked in **one launch** |
    | `"separate"` | Opens everything checked **one by one**, separately |

    The default is `"focused"` because `E` consistently handled one item until #1886 — the behavior of
    an environment whose settings were not touched is not changed silently. `"together"` holds only
    when `command` is specified, and if it is not, it behaves the same as `"separate"` (the `edit` verb
    accepts only one file at a time). **The value in config is kept as it is without being folded**, so
    if the editor is specified again, `"together"` takes effect as it is.
  - If the target is `[editor] confirm_threshold` items **or more**, a confirmation dialog is shown
    before launching (the default is 10 items, `0` means no confirmation, #1371). What is counted is
    **the number of files**, not the number of processes to start — even one process of `"together"` is
    an accident if it is handed 500 items.
  - [Open in Viewer](#open-in-viewer) (`V`) is left **not supporting multiple selection**. A viewer is a tool for
    looking at one file, and there is no point in handing it several together. `E` was made to support
    it because an editor is a tool that handles several files in one window (opening them in tabs), and
    since the default is `"focused"`, **only users who set it reach it**. Whether to add the same
    setting to `V` is within the domain of #1384 (routing the viewer to external apps).
  - The execution target is decided by **the file system of the active pane** (#1886). It also goes
    through the merge point to which [Execute](#execute) moved in #857, so in a cross-aggregated
    list (`pinned://` / `tag://{id}`) the file system of the source is looked up again for each row.
  - In the following cases it does not launch and reports the reason with a toast (it is not left
    unresponsive). The order of judgment is also this order, and for a folder row in the Recycle Bin it
    returns "only files" — because that is more directly tied to the next action that can be taken. For
    a multiple selection, **if even one row that cannot be opened is mixed in, none is launched**. If
    some were opened, there would be no means to return which ones were not opened (one toast cannot
    carry the reasons for N items), so everything is stopped and the reason is fixed as one.
    - The target is a folder (including `..`). An archive (`Archive`) is not included and, as before,
      is a target to open (entering it is the job of the activation side). However, **in a multiple
      selection only the folders are dropped and the rest are opened** — selecting the whole view and
      then pressing the key is an ordinary use, and the mix itself is not the user's mistake. If the
      result of dropping is 0 items, it has the same wording as for 1 item.
    - The target is an item inside the Recycle Bin (#1672). The path of the row is a real local path
      such as `C:\$Recycle.Bin\{SID}\$R…`, so letting it pass through would **open a deleted file in
      the editor**. The wording and the route are shared with [Execute](#execute).
    - The file system of the location cannot hand the target to the outside. **The judgment changes
      with the way of opening** — the `edit` verb is executed by the file system itself, so "can the
      path be handed to the OS shell" is enough, but an explicitly specified editor hands the OS path
      directly to an external process, so it also checks "is it a local-entity file system". What
      remains here is only the namespace of the OS shell that is not a local entity, and cloud /
      connection / S3 / archive go to [Editing Remote Files](#editing-remote-files) below. The hit
      rows of search results (`search://`) are decided by the base (if the base is local, it **is
      launched**, and if non-local, it is a remote edit).
    - A **multiple selection** that contains a remote item (#1458). Remote editing monitors and
      confirms one item at a time, so starting them together would make it mix up which confirmation
      belongs to which file.
    - A remote **location that cannot be written back to** (an archive, etc., #1458). Even if edited,
      there is no destination to save to.
    - The file system of the source cannot be resolved from a row of a cross-aggregated list (signed
      out / unsupported scheme). The wording is made different from "only local files" — because the
      cause is different.
    - The **command line to hand to the explicitly specified editor is too long** (the limit of
      `CreateProcessW` is 32,767 characters including the terminating NUL). It is reached when many long
      paths are selected with `"together"`. It is refused **before trying to launch** — if it were
      handed over beyond the limit, the process creation itself would fail, no item would be opened, and
      the guidance would be "Could not open with an external app (&lt;the registered prefix&gt;…", a
      **guidance with a different cause** (it would read as if the registered editor were at fault). The
      judgment is **per launch**, so with `"separate"` the same selection can be opened.
    - This condition does not exist on the `edit` verb route (because `ShellExecuteW` is handed one
      item at a time).
  - **A launch failure is also returned with a toast.** In particular, when no application that
    responds to the `edit` verb is associated, there is a dedicated wording (`SE_ERR_NOASSOC` of
    `ShellExecuteW`; the extensions that have `edit` are far fewer than those that have `open`, so this
    is the most frequent failure). Even if it fails partway through opening several, **the rest are
    opened** and the notification is shown only for the first one — the decision to give up is not the
    application's, and stacking N toasts would make the first reason unreadable.

##### Editing Remote Files

When `E` is pressed on one item of a file system that is neither a local entity nor the shell
namespace (SFTP / FTP / WebDAV / S3 / Seafile / cloud, and search results based on them), a temporary
copy is edited and written back (#1458).

1. **Fetch** — The target is fetched to `%TEMP%\nextfiler-edit\<session>\<name>` (the progress is the
   same as other jobs. If it is canceled or fails, the temporary folder is deleted and it ends).
   Along with the fetch, the SHA-256 of the content is taken, and this becomes the initial value of
   "the content already written back".
2. **Launch** — The application to open is the same as above (`[editor] command`, otherwise the `edit`
   verb). The handle of the launched process is obtained and its termination is waited for.
3. **Detecting a save** — The temporary folder is monitored, and the hash of the content is taken at
   every change. If it is the same as the content already written back, declined, being confirmed or
   being written back, nothing is done (**a save with no change does not ask**). If it has changed, it
   asks "Upload changes" (it is shown on top because the editor is in front), and on [Yes] it
   overwrites **the edited item itself** — the path used for the fetch, or for a file system of the ID
   method (Google Drive / Box), the entity of that ID. It does not go through the copy (transfer): if
   the destination were looked up again by name, it would break a different entity on Google Drive,
   where files of the same name can be placed in the same folder. It also does not go through the
   confirmation before the operation (`before_copy`) (the confirmation of the write-back doubles as
   it). What is sent is a copy of the temporary copy made after the confirmation, and it is sent
   **only when that content matches the confirmed content**. If a save has started after the
   confirmation and it does not match, it is not sent; if a new save has already been observed, it
   asks again with that content, and if not yet, it waits for the notification of that save and asks
   again (even if two reads of the copy match, it cannot be said that the save is not in the middle —
   for example, empty right after truncation).
   The content for which [No] was chosen is not asked about again until the content changes. The content
   whose write-back failed is not asked about again automatically, and is asked about if saved again.
   What was saved while being confirmed or written back is asked about anew after those finish. The
   location shown in the confirmation is the folder being displayed (for search results, the location
   of the row), and for a row where it is not known, the location is omitted when asking.
4. **End** — When the editor's process ends, a final confirmation is made with the content at that
   time, and then the session is closed. However, when it **ended within 5 seconds of launch without
   changing the content**, it is regarded as having been handed over to an existing window by a
   single-instance editor (VS Code, Notepad++, Notepad of Windows 11, etc.), and **monitoring continues
   until the window is closed**. The same applies to a launch for which no handle is returned (DDE,
   etc.). This is why it does not rely only on the termination of the process: comparing only at
   termination would pick up no edit at all in these editors.
5. **Cleanup** — When closing, if there are no changes that have not been written back, the temporary
   folder is deleted. If there are any remaining, it is **not deleted** and a toast reports the
   location (the user's edits exist only there). What was left is deleted at the next startup if it is
   older than 7 days. When the window is closed, it is cleaned up by the same rule.

Whether the remote side was changed by someone else during editing is not checked (the write-back
always overwrites).

#### Properties

- **Behavior**: Shows the property information of the selected items.
- **Details**: The standard Windows Properties dialog is shown.
  - The file system that opens the sheet is decided by **the location of the target** (for the list,
    that pane; for the tree, that node; for IPC, the path that was passed). In a place that cannot be
    handed to the OS shell (cloud / connection types / inside an archive), the sheet cannot be opened,
    so a toast reports that. For details:
    [Properties dialog](../ui/dialogs/properties.md#22-which-fs-is-used-per-entry-point)

#### Compress

- **Behavior**: Packs the selected items into an archive. The format can be chosen at creation (#866).
  **The items can also be split into separate archives, one per item** (#1478).
- **Details**:
  - A dialog is shown that has an archive name field, a **format selection dropdown**, a
    **compression level dropdown**, a **password field** and a **checkbox for individual
    compression**. The destination is the currently open folder if the target is the selection of the
    list, and the parent folder of that node if the target is a tree node (because the archive is
    created on the same file system as the target). The target and the file system are, as with
    [Delete](#delete) and others, **decided together by the side that decided the target** (#1545 /
    #2086). A node that has no parent folder, such as the root of a drive or a cloud service, cannot be
    a target and returns with a warning toast.
  - **The formats that can be created** are the following 7 kinds. `ArchiveFormat`
    (`src/domain/archive_format.rs`) is the single source of definition for the list, the extensions
    and the display labels, and adding one row there makes the UI choices follow.

    | Format | Extension | Crate used |
    | --- | --- | --- |
    | ZIP (default) | `.zip` | `zip` (Deflate) |
    | 7z | `.7z` | `sevenz-rust2` |
    | TAR | `.tar` | `tar` |
    | TAR + gzip | `.tar.gz` | `tar` + `flate2` |
    | TAR + bzip2 | `.tar.bz2` | `tar` + `bzip2` |
    | TAR + xz | `.tar.xz` | `tar` + `xz2` |
    | TAR + zstd | `.tar.zst` | `tar` + `zstd` |

  - **The compression level can be chosen** (#1454). There are 6 stages, common across formats, and from
    the weakest they are "Store (no compression) / Fastest / Fast / Normal / Good / Best". The default
    is **Normal**.
    - **The stages offered change with the format.** The single source of definition is
      `ArchiveFormat::compression_levels()`.

      | Format | Stages offered | Reason |
      | --- | --- | --- |
      | ZIP / 7z | All 6 stages | "No compression" can truly be expressed as "store" (`Stored` for ZIP, `COPY` for 7z) |
      | TAR + gzip / bzip2 / xz / zstd | 5 stages excluding no compression | "No compression" here would mean putting the tar as it is, and that is obtained by **choosing the TAR format** |
      | TAR | None (the field is grayed out) | It is only a container and has no compression |

      When the format is changed, the contents of the dropdown are swapped, and **the stage that was
      selected is kept as far as possible** (`ArchiveFormat::nearest_level()`). The only case where it
      cannot be kept is when moving from ZIP with no compression to a tar type, and then it moves to
      the fastest. While TAR is selected the field is empty, and when the format is returned, the
      original selection comes back.
    - **The value each stage actually passes** is read differently for each format
      (`infrastructure::local_filesystem::archive`). Priority is given to the names of the stages
      reading with the same meaning across formats, and they are not matched to the crates' defaults.

      | Stage | ZIP (Deflate) | 7z (LZMA2) | gzip | bzip2 | xz | zstd |
      | --- | --- | --- | --- | --- | --- | --- |
      | Store (no compression) | `Stored` | `COPY` | (1) | (1) | (0) | (1) |
      | Fastest | 1 | 1 | 1 | 1 | 0 | 1 |
      | Fast | 3 | 3 | 3 | 3 | 2 | 3 |
      | Normal | 6 | 6 | 6 | 6 | 6 | 6 |
      | Good | 8 | 8 | 8 | 8 | 8 | 12 |
      | Best | 9 | 9 | 9 | 9 | 9 | 19 |

      Those in parentheses are combinations that **are not shown as choices but can arrive** (see
      below). The Best of zstd is 19 and not 22 because 20 and above is the "ultra" territory that also
      demands a large amount of memory on the extraction side.
    - **When a stage that the format does not offer arrives, it is written after moving to the nearest
      stage.** An extension typed into the name field takes priority over the format selection (see
      below), so a route remains where "no compression" is chosen on ZIP and then `backup.tar.bz2` is
      typed. Unlike the password, there is no real harm (it is only compressed more strongly than the
      user expects), so it is not rejected and is created as it is. The reading covers **all formats ×
      all stages** and does not rely on "it should not happen" — bzip2 panics at level 0.
    - **The stage chosen last time is remembered** (the setting `last_compress_level`). However, this
      is **only when that format actually let the user choose**, and confirming with TAR does not move
      the memory (the field is disabled, so it is not the user's choice).
  - **A password can be set** (#1650). The dialog has a password field under the format, and when
    something is entered, an archive encrypted with that key is created. If it is empty, it is not
    encrypted.
    - **Only ZIP (AES-256) and 7z (AES-256) are supported.** The tar types have no encryption in the
      format itself, so while one of them is selected the password field is disabled (grayed out) and
      the key already entered is erased at that point (a disabled field cannot be retyped on the spot,
      so leaving it would make it impossible to get out of the refusal below). The single source of
      definition of whether it is supported is `ArchiveFormat::supports_password()`, and adding a format
      makes the exhaustive `match` force a decision on it.
    - **When a tar-type extension is typed directly into the name field, it ends with a toast without
      compressing.** An extension typed by hand takes priority over the format selection (see below),
      so a route remains where `backup.tar` is typed while the password field is still enabled. If this
      were let through, it would produce a plaintext archive that the user thought was encrypted, so
      the job is not submitted, and the user is urged to clear the password or choose a supported
      format.
    - **The file names of a 7z are not encrypted** (equivalent to `-mhe=off` of 7-Zip). Even without a
      key the list is shown, and only the extraction of the contents fails. As a consequence, **when a
      7z that was created is extracted with a wrong key, it is treated as corrupted and not as
      "Incorrect password"** — the archive has no material to authenticate the key, so a wrong key and
      corruption cannot in principle be distinguished (see the judgment convention of
      [Extract](#extract)). ZIP has a password verification value, so a wrong key is clearly recognized.
    - **The key that was entered is not kept anywhere.** It is not written to the settings file or the
      history, and is only carried as the specification for one job (only the format and the level
      remain). When the created archive is later browsed or extracted, the password is asked for again,
      the same as in [Extract](#extract).
  - **A separate archive can be created for each selected item** (#1478). When "Create a separate
    archive for each selected item (named after each item)" is checked, the selection is not gathered,
    and compression jobs are submitted for the number of items, as **1 item = 1 archive**. If a folder
    is selected, its whole contents become one archive. It is a feature intended for backing up
    multiple folders individually.
    - **The output name is built from each item name** (`separate_archive_names`). The way of taking the
      base is the same rule as the default name (drop one extension), and `report.txt` → `report.zip`,
      and the folder `sub` → `sub.zip`. The format, the compression level and the password are common
      to all jobs.
    - **The name part of the name field is not used, but an extension typed there continues to work as
      a specification of the format.** If the convention were made different only for individual
      compression, there would be two rules for "an extension typed by hand takes priority", so the
      arbitration below goes through the same single path regardless of the mode. Only for individual
      compression, **it can be executed even when the name field is empty** — since the name part is
      not used, the operation of "emptying the field" is natural, and rejecting it would make nothing
      silently happen.
    - **The output names collide neither with the selected items nor with each other.** If the former
      were not avoided, selecting `backup.zip` would make the destination the input itself (and the
      contents would be erased for the reason below), and if the latter were not avoided, selecting
      `backup.zip` and `backup.txt` at the same time would make both `backup~1.zip`, and the later job
      would destroy the archive made earlier. The way of avoiding is the same `~N` as the default name
      (`backup~1.zip`, `backup~2.zip`), and the judgment follows the name rule of the file system
      (`NameEquivalence`).
    - **The state of the check is not remembered** (a difference from the format and the compression
      level). The default is always off — if it were remembered, a user who next wants to create "one
      together" would receive as many archives as there are items, with the name typed in the name field
      unused.
    - Jobs are independent per item, so both the progress and the unit put in the history are per item
      (the compression itself is only recorded and cannot be [undone](#undo). This is the same as the
      single mode).
  - **The format chosen last time is remembered** (the setting `last_compress_format`). The default name
    is `<name>.<extension of the previous format>`, which is the first selected item with its extension
    removed. An unset or unknown value falls back to ZIP.
  - **The destination cannot be the compression target itself.** If `backup.7z` is selected and packed
    in the 7z format, the destination name can become that `backup.7z` itself, but the writing
    truncates the destination before the scan, so letting it through would erase the contents of the
    input archive. The default name avoids a collision with a selected item by inserting `~1`
    (`backup~1.7z`), and when the same name is specified by hand, the job is not submitted and it ends
    with the toast "Cannot use the name of an item being compressed". The judgment of whether the names
    are the same follows the name rule of the file system (`NameEquivalence`), so on Windows local,
    `BACKUP.ZIP` and `backup.zip` are also treated as the same name.
  - When the format is changed with the dropdown, the extension in the name field follows (the name part
    is kept). Conversely, **an extension typed directly into the name field takes priority over the
    dropdown selection** — if `backup.7z` is typed, it is created as 7z even if the dropdown is still
    ZIP. Only when the name does not declare a format (`backup.old` or no extension) is the dropdown
    selection used.
  - It is **limited to the local file system**. Only the local one implements the compression
    capability (`CompressibleFileSystem`), and while a cloud, the inside of an archive, search results
    or a pseudo folder is open, it ends with the toast "Compression is not supported in this location"
    before the name input dialog is shown.
  - There are many archive formats that can be browsed other than the 7 kinds above, but **being able to
    read and being able to create and extract are different**. For the list of supported formats, see
    [archive_providers.md](../../development/archive_providers.md). Note that the extensions recognized in
    the name field also include aliases of the main extensions (`.tgz` / `.tbz2` / `.txz`). If
    `backup.tgz` is typed, it is created as TAR + gzip (the name after creation is `backup.tgz` as
    typed).

#### Extract

- **Behavior**: Extracts (decompresses) the selected archive file. **When the inside of an archive is
  open, only the selected items are taken out** (#1364).
- **Details**:
  - The extraction destination specification dialog is shown. The initial value is the currently open
    folder. Even if a synthetic view that has no entity of its own, such as search results or a tag list,
    is entered as the extraction destination, it cannot be executed (#2256).
  - The target is **only for a single selection**. If 2 or more are selected, nothing is done (when
    taking out from inside an archive, multiple selection is possible. See "[Taking Out from Inside an
    Archive](#taking-out-from-inside-an-archive)" below).
  - **If the contents of the archive are only a single folder, it can be extracted without creating that
    hierarchy** (#1364). There is a checkbox in the extraction destination dialog, and when it is
    checked, the output is `dest\file.txt` instead of `dest\src\file.txt`.
    - **Whether it can be peeled is decided by the archive.** Even if the checkbox is checked, an
      archive that meets any of the following is extracted as before.
      - There are 2 or more top-level entries (i.e. it is not "a single folder").
      - There is a file at the top level (not just one folder).
      - There is not a single entry under that folder (an empty folder was merely packed. If peeled,
        nothing would remain as the extraction result).
      - The first segment is not a plain name (`..` or a drive letter). **If peeled, it would slip
        through [the check of entries pointing outside the extraction destination](#extract)**, so it is
        not peeled here.
    - The judgment of whether to peel is made with **the same name that is used for writing**. The entry
      names of a ZIP look at the spelling after decoding with
      [`zip_filename_encoding`](configuration.md#13-initial-determination-of-zip_filename_encoding) (and
      [the per-archive override](#pick-archive-file-name-encoding)), so a Japanese folder name is peeled in the
      same way.
    - Even when peeled, **the denominator of the progress remains the total number of entries in the
      archive**, and the count also advances for the entry of the root that is not written.
    - The state of the check is remembered in the setting
      [`last_extract_skip_single_root`](configuration.md) and becomes the initial value the next time
      an extraction is done. The default is "create" (the previous behavior).
    - **The check of entries pointing outside the extraction destination works on the name after
      peeling.** An entry such as `root/../../x.txt` is rejected at the point where it becomes
      `../../x.txt` after peeling.
  - **What can be extracted are the same 7 formats as can be created by [Compress](#compress)** (#1275). The
    format is decided from the file name of the archive — unlike the compression side, the extraction
    side has nothing other than the name to tell "what this archive is". For the judgment, in addition to
    the main extension, the same **alias extensions** as on the browsing side are used (`.tgz` / `.tbz2`
    / `.txz`).
  - **The entry names of a ZIP go through the same decoding as on the browsing side** (#1283). The names
    of a ZIP without the UTF-8 flag are decoded with the code page of the setting
    [`zip_filename_encoding`](configuration.md#13-initial-determination-of-zip_filename_encoding), so
    even an archive whose names are written in Shift-JIS is written to disk with the same names as shown
    in the list. The judgment of whether it is a directory and the check outside the extraction
    destination are also made on the decoded names. If a per-archive override is set in
    [Pick Archive File Name Encoding](#pick-archive-file-name-encoding), the extraction also uses that
    value (the list and the extraction never end up with different names).
  - **ZIP / 7z with a password can be extracted** (#1397). For an archive that needs a key, a password
    input dialog appears at the start of the extraction, and when the correct key is entered, the
    extraction proceeds. If it is wrong, it goes back to input again with "Incorrect password" attached,
    and if canceled, it ends without extracting anything.
    - **Both whether a key is needed and whether it is correct are decided before writing.** Even if a
      wrong password is entered, **not a single byte is written** to the extraction destination (the same
      for a mixed ZIP with plaintext entries first). The judgment differs by format.
      - ZIP: Whether it is needed is judged by the encryption flag of the central directory, and
        whether it is correct is confirmed by **reading and discarding to the end** the encrypted
        entries (for AES the authentication code, and for ZipCrypto the CRC, is verified). Whether a
        decryption reader can be built is not enough — what is looked at on construction is only the
        password verification value, 2 bytes for AES and 1 byte for ZipCrypto, and a wrong key would be
        accepted with probability 1/65536 and 1/256 respectively.
      - 7z: Whether it is needed is judged by the coder chain of the block, and whether it is correct is
        confirmed by **decrypting the contents to the end and verifying up to the CRC**. A 7z whose header
        is plaintext can open the archive even with a wrong key, and with storage that involves no
        decompression (`Copy`), the decoder does not fail even when reading the random sequence of a wrong
        key, so cutting off partway would misjudge a wrong key as a success. The cost is one pass of
        decrypting the encrypted 7z again. Note that **a 7z without a CRC cannot detect a wrong key**
        (there is nothing to verify against).
      - In both formats, the verification **checks for cancellation at every read**, so as not to create a
        state where the cancellation does not take effect until one huge entry (a huge block if solid)
        has been decrypted.
      - **A failure after the key has already been authenticated is not blamed on the password.** A
        failure of the verification of the contents after passing the password verification value of ZIP,
        or after opening a header-encrypted 7z, is a case where the archive is corrupted with the correct
        key. If "Incorrect password" were shown here, **the user would keep being urged to re-enter as long
        as the same correct key is entered**, so it ends as "The archive contents could not be restored; it
        may be damaged".
      - **A 7z whose header is plaintext cannot distinguish a key from corruption, so re-entry is
        allowed only once.** This format has no material to authenticate the key, and both a wrong password
        and the correct password plus corruption result in the same "the decryption result does not pass
        verification". The first time it is taken as a typo and goes back to input, but **if the re-entered
        password gives the same result**, it is judged not to be a password problem and ends as corruption.
      - **An I/O failure before decryption (a device was removed, permission was lost, etc.) is shown with
        that cause as it is.** It is unrelated to the password, so it is not made a target of re-entry. The
        judgment is made by the **origin, not the kind** of the failure (#2074) — the entry that reads the
        archive records its own failures, and when a read fails, if that record exists it is regarded as
        the environment side, and if not, as a failure of the decoder (i.e. the contents of the archive). In
        the form that identified the environment side with an allowlist of kinds, a kind with no
        classification, such as the "unexpected network error" (os error 59) returned by a read over a NAS
        (SMB), was missed and misdiagnosed as "The archive contents could not be restored".
    - **An archive that is not encrypted is never asked.** The extraction always tries "without a key" and
      asks only after it is known that a key is needed.
    - **The key that was entered is remembered for that archive during that session.** It is not asked
      again when the same archive is extracted in succession, nor when it is opened as `archive://` to look
      inside. It is not written to the settings file, so it is forgotten when the app is closed. A wrong
      key is not remembered.
    - What is supported is ZIP (ZipCrypto / AES) and 7z. The tar types have no encryption as a format.
  - **For an archive over a network, even if a read fails with a transient network error, it is reopened
    and read on from where it left off** (#2074). The targets are Win32 errors equivalent to a momentary
    disconnection, such as `ERROR_UNEXP_NET_ERR` / `ERROR_NETNAME_DELETED` / `ERROR_BAD_NETPATH`, up to 3
    times per read (1-second intervals). If it has been canceled, it fails without waiting, and that
    failure is **treated as a cancel** (it does not become an I/O error dialog, and the job history also
    becomes "Canceled". #2126). If it does not recover even after resuming, that I/O error is shown as it
    is. Browsing that opens the same read entry as `archive://` (the list, the preview, and entering an
    archive inside an archive) and the reading of the source files of compression also use it (#2082 /
    #2088 / #2089). **Only the browsing of RAR is an exception**: the library opens it directly from the
    path, so it is not resumed, and the I/O error of the momentary disconnection is shown as it is (LZH
    got onto the same read entry in #2149). For the rule on the implementation side, see
    ["Reading archive files" of archive_providers.md](../../development/archive_providers.md#reading-archive-files-archivesource).
  - **When the extraction destination is over a network, a transient network error on the writing side is
    also handled by reopening and writing on from where it left off** (#2081). When the extraction
    destination is a network path (UNC or a network drive), the output file is opened with **uncached
    (`FILE_FLAG_NO_BUFFERING`) synchronous writes**. With the default cached writes, the success of
    `write` only means that the data entered the cache on the client side, and after a momentary
    disconnection there is no means to know "how far it reached the other side" (a section that did not
    arrive could be left as a hole and make a "complete" file). With uncached synchronous writes, what
    succeeded has been received by the other side, so on failure it reopens, **returns to the position
    that has succeeded**, and writes again from there. The targeted errors, the count, the interval and the
    handling on cancel are the same as on the reading side, and the same rule is applied to the creation
    of the output file, the creation of directories and the truncation at the end. If the reopened one is
    shorter than the length that had succeeded (data that the other side should have received has been
    lost), it is not resumed and fails. **For a local extraction destination, it is cached writes as
    before, and it does not resume** (a local disk does not return this kind of error, and there is no
    reason to pay the cost of uncached writes — aligned writes larger than 64 KiB are required, and by
    measurement it runs at 0.6 to 0.9 times the speed of cached writes). `FILE_FLAG_WRITE_THROUGH` is not
    used because it dropped to 0.5 to 3 MiB/s on the NAS of the development machine and failed every
    time.
  - **When it fails or is canceled partway, the partially written output file is deleted** (#2074). A cut
    file cannot be distinguished by appearance from a complete file. Files that have been completely
    written up to then remain as they are (the same convention as [Split File](#split-file)). The
    cancel takes effect even in the middle of writing (every 64 KiB). When the deletion itself fails with
    a transient network error, it is retried with the same rule as reading (up to 3 times, 1-second
    intervals) — if the extraction destination is a NAS, the momentary disconnection that dropped the
    writing also affects the deletion right after. If it still cannot be deleted, it is left in the
    warning log and the original failure is shown as it is.
  - **There are formats that can be browsed but not extracted.** `.rar` / `.iso` / `.lzh` / `.cab` /
    single-file compression (`.gz` / `.bz2` / `.xz` / `.zst` / `.lz4`) have no means of creation, and the
    extract command does not handle them either. When executed, it becomes the error "Extraction does not
    support this archive format". For these, the archive is opened as `archive://` and the contents are
    copied out.
  - **Entries pointing outside the extraction destination are skipped without being written.** The check
    has 2 stages, and all formats go through the same route.
    - **Lexical check of names**: Rejects entry names that contain `../`, an absolute path or a drive
      letter (zip-slip).
    - **Check of the real path**: Just before writing, resolves the deepest parent that already exists to
      the real path, and confirms that it stays under the extraction destination (also resolved to the
      real path). This prevents writing outside by following a junction or symbolic link that already
      exists in the extraction destination (for example, `dest\link` pointing to `C:\outside`). If the
      name is `link/victim.txt`, the lexical check passes, so the lexical check alone is not enough.
      **A link whose target does not exist yet (dangling) is not followed either** — an existence check
      that follows the link would see "nothing there", and the write would create the entity at the link
      target, so the judgment is made by whether the link itself exists. Even if the extraction
      destination itself is a junction, it is extracted as usual if it is under that entity.

    Whichever rejects it, the extraction itself does not become an error, and the remaining entries are
    extracted as usual.
  - It is **limited to the local file system**. In an unsupported place, it ends with the toast
    "Extraction is not supported in this location".

##### Taking Out from Inside an Archive

When extraction is executed while an archive is open as a virtual folder (`archive://`), **only the
selected items are taken out** (#1364). It is a route separate from extracting the whole archive, and
differs in the following points.

- **Multiple selection is possible.** If a folder is selected, it is taken out together with everything
  under it.
- The extraction destination specification dialog is shown **always** (even with 2 panes, it is not
  silently carried to the opposite pane). The initial value is **the folder where the archive file is
  placed** — the current folder is inside the archive, which is read-only for archives other than ZIP and
  for nested archives, so it would not be a value that can be confirmed as it is. For a nested archive, it
  goes back to the location of the outermost archive that has an entity.
- The substance is the same job as the ordinary [Copy](#copy), so the progress, the overwrite
  confirmation, [Undo](#undo) and the following of tags all work by the same rules as Copy.
- The "Skip the top folder if the archive contains only one" checkbox **does not appear**. Since the user
  names the items, silently peeling the selected folder goes against the intent. If there is a hierarchy
  to remove, enter it and select again.
- **It can also be used for `.rar` / `.iso` / `.lzh` / `.cab` / single-file compression.** While
  extracting a whole archive is limited to the 7 supported formats, this passes for every format that
  can be browsed (the provider on the browsing side is used as it is).
- **Entry points**: the context menu "Extract..." of the list (it appears only inside an archive), `U`,
  and the command palette (`extract`). All are the same command (`IDM_FILE_EXTRACT`), and the behavior
  splits according to where the target is.

#### Split File

- **Behavior**: Splits the selected file into numbered files of the specified size (#868).
- **Trigger**: "Tools > Split File..." in the menu bar, and the command palette (`split` / `divide`).
  **It has no default key assignment** (it can be assigned as `split` in `[keybindings]`).
- **Details**:
  - A dialog is shown that has an input field for the base name of the parts and a **dropdown for the
    split size**. The destination is the currently open folder, and **the original file remains as it
    is** (it is not a move).
  - The part name is **the original name + `.001`** (`report.pdf` → `report.pdf.001`,
    `report.pdf.002`, …). The extension is not dropped, so [Join Files](#join-files) can restore the
    original name and extension merely by stripping `.NNN`. The sequence number is zero-padded to 3
    digits, and beyond 999 the digits grow, as in `.1000`.
  - **The split size can be chosen from the dropdown or written by hand** (an editable combo). The
    presets are 1440 KB (floppy) / 10 MB (email attachment) / 100 MB / 700 MB (CD-R) / 2 GB / 4095 MB
    (FAT32 limit). Manual input accepts `10M` / `10MB` / `1.5G` / `1048576` (no unit means bytes), and
    **the prefixes are base 1024** (the same scale as the size display of the list). The parenthesized
    note of a preset is skipped when reading, so the selected string can be edited and used as it is.
  - If a spelling that cannot be read is specified, no job is created and it ends with the toast
    "Cannot read the part size".
  - **A specification that would produce too many parts is rejected.** The upper limit is 99,999, a
    brake so that a mix-up of units, such as typing `10` when `10 MB` was meant, does not become an
    accident.
  - **If parts of the same names already exist, it aborts without writing a single byte.** Overwriting
    would produce a sequence in which the remains of the previous split and the parts of this one are
    mixed, and the joined result would be silently broken.
  - **When it fails or is canceled partway, the parts under construction are deleted.** A sequence left
    half-done could become the input of the join side. The original file is not touched, so nothing is
    lost.
  - An empty file also yields one part of 0 bytes (joining it returns it as empty).
  - The target is **only for a single file**. For a multiple selection or a folder selection, it ends
    with the toast "Select a single file to split".
  - **Any file system will do as long as it is a writable place** (local, cloud, connection type). What
    is used for reading and writing is only a generic stream, and it does not need a file-system-specific
    capability like compression. In a place that cannot be written to, such as inside an archive, it ends
    with the toast "Splitting is not supported in this location".

#### Join Files

- **Behavior**: Restores the numbered parts made by [Split File](#split-file) into a single file
  (#868).
- **Trigger**: "Tools > Join Files..." in the menu bar, and the command palette (`join` / `merge` /
  `concat`). **It has no default key assignment** (it can be assigned as `join` in `[keybindings]`).
- **Details**:
  - An input dialog for the output file name is shown. The initial value is the name obtained by
    stripping `.NNN` from the selected part, and the destination is the currently open folder.
  - Any part of the sequence may be selected. **The join always starts from `.001`** (even if `.002` is
    selected, a half-finished file that joins only from there on is not created).
  - **If the parts are not all present from `.001` to the maximum number, not a single byte is
    written.** If it stopped at the gap, a file whose contents end partway would be produced without
    even an error. When parts are missing, it reports "A part of the sequence is missing" and shows the
    name of the first missing part. A folder with the same name as a part is also treated as a missing
    number, because it is an entity that cannot be read.
  - **If the output name is already in use, it aborts** (an existing file is not crushed by the joined
    result). If the original file that was split remains in the same folder, move it away first or
    specify another name.
  - When it fails or is canceled partway, the partially written output file is deleted.
  - If a name that is not numbered is selected, it ends with the toast "Not a numbered part (.001, .002,
    ...)" without opening the dialog.
  - The conditions for the target file system are the same as [Split File](#split-file).

#### Execute

- **Behavior**: Executes the one item under the cursor in the active pane.
- **Trigger**: `X` (the same even when the tree has focus) and the command palette. It is not placed in
  the menu bar.
- **Details**:
  - In a context similar to Windows' "Run", it launches with arguments specified as needed.
  - The target is **only the one item under the cursor in the active pane**. A checked multiple
    selection is not a target (for the same reason as [Open in Viewer](#open-in-viewer)). Even when the tree has
    focus, the target is the cursor row of the active pane, not the selected node of the tree (which is
    always a folder).
  - When the cursor row is a folder, it moves into it at the same merge point as
    [Execute and Go to Directory](#execute-and-go-to-directory) (`..` is "up", and an archive remains an
    association execution — entering an archive is the job of the activation side).
  - **The application to open can be overridden by file name** (#1358). `[[open_rules]]` is looked at
    **from the top in order**, it launches with the prefix of the first row that matches, and if none
    matches it falls back to the Windows association as before. **The association itself is not
    rewritten** — this table is merely laid over it. The way of writing the pattern is the same as
    [Instant Filter](#instant-filter) and [Open in Viewer](#open-in-viewer), and multiple `;`-separated masks are
    ORed (a spelling that contains no `*` / `?` is a substring match, and if written as `m/…/` it is a
    regular expression). For details, see
    [section 1.23 of the configuration specification](configuration.md#123-dispatching-the-apps-to-open-with-open_rules).
    - **If 2 or more applications are written on a matching row, a menu for choosing which to open with
      appears** (#1919). The order is exactly the order written, and the first 9 items are assigned
      number keys. If it is closed with `Esc`, nothing is launched. The menu appears at the upper left of
      the list of the active pane (it is also opened from the keyboard, so it is not shown at the cursor
      position).
    - The routing takes effect **only for items whose OS path can be handed to an external process**. For
      the cloud, inside an archive, pseudo file systems, the Recycle Bin and the shell namespace, it falls
      back to the previous route without consulting the table. It is the same even with 2 or more
      candidates, and no menu appears for an item that cannot be handed over.
    - **A local `.lnk` is matched by the name of the `.lnk` itself.** If the link target is a folder, it
      navigates within the pane (#1054 / #1055), but a local shortcut that points to a file is designed to
      hand the `.lnk` itself to the shell (#1062), because extracting the reference target and launching it
      ourselves would lose the **arguments and working directory** that the `.lnk` holds. Therefore, even
      if a `*.md` row is written, a shortcut to `report.md` opens by the association (if a `*.lnk` row is
      written, the shortcut itself can be routed). Only **a `.lnk` on a remote file system** cannot be
      handed to the shell and executes the reference target directly, so in that case it is matched by
      **the name of the reference target**.
    - When the assembled command line exceeds the limit (32,767 characters), a toast reports the reason
      **without falling back to the association**. Falling back would become "I wrote a routing but it
      opened with the default application", which cannot be distinguished from the setting not taking
      effect (the same convention as [Open in Viewer](#open-in-viewer) and [Edit](#edit)). On a row with 2 or more
      candidates, this judgment is made for each candidate **after choosing** — dropping them before
      listing would make them vanish in a way whose cause cannot be read: "the application I registered
      does not appear in the menu".
    - This routing is placed at **the same single place** (`open_directly`) as Enter / double-click / the
      right-click "Open". Writing it per entry point would make the omissions recur as many times as the
      number of entry points added. The function that consults the table (`launch_by_open_rule`) is called
      only from here and from **the branch that directly executes the reference target of a `.lnk` on a
      remote file system** (above) — two places — and the judgment itself (`open_rule_action`) is one.

#### Open terminal here

- **Behavior**: Opens a terminal with the current folder of the active pane as the working directory.
- **Trigger**: `Shift+F4` (#1494. An assignment modeled on Dolphin's "Tools > Open Terminal"; the
  behavior is the same even when the tree has focus), "Tools > Open Terminal Here" in the menu bar, the
  right-click menu on the margin of the list, and the command palette.
- **Details**:
  - The target is not the selected items but **the current folder**. The place to open does not change
    even if nothing is selected or the cursor is on `..`.
  - The launch target is tried in the order Windows Terminal (`wt.exe -d <folder>`) → PowerShell 7
    (`pwsh`) → Windows PowerShell (`powershell`), and the first one that could be launched is used (the
    condition for skipping the first is in the next item). The folder is passed as an argument only to
    Windows Terminal because it is not the terminal itself but a launcher, and it does not inherit the
    working directory and opens at the start directory of the default profile.
  - **It follows the Windows "Default terminal application"** (#1503). When the user has
    **explicitly chosen** something other than Windows Terminal ("Windows Console Host", or a third-party
    terminal that supports the handover), the leading `wt.exe` is skipped and `pwsh` / `powershell` is
    started in a new console. Which terminal takes charge of the started console is decided by the OS's
    **console handover**, so the terminal as configured opens.
  - The judgment is made by reading `DelegationTerminal` of `HKCU\Console\%%Startup`. The values measured
    while switching the settings UI are "Let Windows decide" = `{00000000-…}` / "Windows Console Host" =
    `{B23D10C0-E52E-411E-9D5B-C09FDF709C7D}` / "Windows Terminal" =
    `{E12CFF52-A866-4C77-9A90-F570A7AA2C6B}`. **"Let Windows decide" and no value** (such as Windows 10,
    which has no handover mechanism) are states in which no terminal has been chosen, so it tries from
    `wt.exe` as before — delegating this far to the OS would change even the behavior of an environment
    whose settings were never touched.
  - If none could be launched, an error toast reports it (it is not left unresponsive). The product names
    inserted are **only the candidates actually tried** (when `wt.exe` is skipped, it does not make the
    user look for Windows Terminal).
  - It can be executed **only locally** (including UNC shares). While a cloud / archive / pseudo file
    system is open, it is grayed out in the menu, and the item itself does not appear in the right-click
    menu. What can be passed to a terminal is only an OS file system path, and these have no corresponding
    entity.

#### Open terminal here as administrator

- **Behavior**: Opens the same place as [Open terminal here](#open-terminal-here) in a terminal
  elevated **as administrator** (#1360).
- **Trigger**: "Tools > Open Terminal Here as Administrator" in the menu bar and the command palette. It
  has no default key assignment.
- **Details**:
  - How the target is decided, the order of candidates and following the "Default terminal application"
    are **the same** as the normal version (the implementation also shares the candidate table and the
    judgment). The only difference is that it is started with the `runas` verb.
  - Elevation cannot be done with `CreateProcessW` (the AppInfo service mediates), so only this route
    uses `ShellExecuteExW`. The UAC consent dialog is shown by the OS.
  - **When the user does not consent, nothing is done** (no notification is shown either). It is an
    operation the user declined on their own, and Explorer likewise ends silently.
  - **When the user does not consent, it does not proceed to the next candidate.** If this were passed
    through, the consent dialog of the next candidate would appear every time "No" is pressed. The
    fallback may continue only when the reason for the failure is "that candidate does not exist"
    (`ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND` / `ERROR_NO_ASSOCIATION`), and **an unrecognized
    failure is resolved toward aborting**. The measured values are `2` (`ERROR_FILE_NOT_FOUND`. **The
    consent dialog does not appear**) for an executable that does not exist, and `1223`
    (`ERROR_CANCELLED`) for "No" on UAC.
  - **The executable to launch is resolved to an absolute path without looking at the current directory
    before being passed.** A bare executable name is resolved in a search order that includes the current
    directory, so if an exe of the same name is placed there, **the user gives UAC consent to a different
    binary while believing it is the intended terminal**. What is searched is the system directory → the
    Windows directory → **only the absolute-path entries** of `PATH`, and relative entries (`.` / `bin` /
    `\tools`) are dropped. The [terminal](#open-terminal-here) and
    [File Explorer](#open-in-file-explorer) of the normal version also go through the same resolution
    (because `CreateProcessW` likewise searches the current directory).
    - As far as was measured on this development machine by placing an exe of the same name in both the
      current directory and `lpDirectory`, **the genuine one was launched for all 3 candidates** (`pwsh` /
      `powershell` because the `App Paths` registration takes effect first, and `wt.exe` because it is an
      app execution alias). However, **that protection is a mechanism that differs per name and per
      environment, and we cannot control it** — a `pwsh.exe` in a layout without `App Paths` falls
      through to the file system search. For a launch accompanied by elevation, we do not rely on
      unguaranteed behavior.
  - **Resolving alone is not enough. Before using it for elevation, it is confirmed with the DACL that
    a non-administrator cannot replace that entity** (if it can be replaced, it is sent to the next
    candidate). **An absolute path does not become a trust boundary** — `PATH` ordinarily contains
    directories that the user can rewrite. Measurement:
    - `wt.exe` is **only in the user PATH**, and its entity is under
      `%LOCALAPPDATA%\Microsoft\WindowsApps` = a place where **the user has FullControl**. Therefore on
      this development machine **the administrator terminal does not use `wt.exe` and becomes `pwsh`**
      (the normal version uses `wt.exe` as before).
    - "It is safe if it is the machine PATH (`HKLM`)" does not hold either — the machine PATH of this
      machine contained `C:\home\bin\nodejs` and `C:\Users\<user>\AppData\Local\nvm`. **It cannot be
      decided by which registry it came from.**
    - The judgment looks at the target file and all the parents up to the root. The principals trusted are
      only Administrators / LocalSystem / TrustedInstaller. **The permissions to look at are separated
      between the intermediate directories and the file at the end** — the default ACL of `C:\` gives
      `Authenticated Users` "create folders", and counting this as dangerous would make **every path under
      it untrustworthy** (in fact, the first implementation rejected even System32). What is looked at for
      a directory is "can that element be deleted" and "can its children be deleted"
      (`FILE_DELETE_CHILD`).
    - **Not only the DACL but also the owner is looked at.** The owner has an implicit `WRITE_DAC`
      regardless of what is written in the DACL, so looking only at the DACL can be bypassed by the
      following move — if the DACL of a directory and an exe that one owns is rewritten so that it looks
      like "Administrators only", the check can be passed, and just before the launch the DACL can be
      restored with owner rights and the contents replaced. If the owner is not a trusted principal, it is
      not trusted however clean the DACL is.
    - As a limit, **TOCTOU remains** (replacement between the judgment and the launch). However, the
      attacker must already have that user's privileges at that point, and by "not using a writable place
      from the start" the place where the trap could be planted is itself eliminated.
    - **It is not applied to the non-elevated route.** Something running with the same user privileges
      merely gets replaced, which is not an elevation of privilege.
    - When all candidates are exhausted without being trusted, it reports with a **dedicated wording**
      instead of "check that it is installed" (the entity existed but was not used, so the user must not
      be sent off to investigate a missing installation).
  - `wt.exe` is an app execution alias, but it is also resolved with `runas`, and the working directory
    also arrives (measurement).
  - **If an already elevated Windows Terminal is running, from the second time on it rides on it without
    asking for consent** (because `wt.exe` hands over to the existing elevated instance). It is a
    behavior of Windows Terminal unrelated to this app's branches, but when verifying cancellation, unless
    it is first confirmed that no elevated WT is present, it becomes **a green that was not measured**.
  - When the elevation itself fails (prohibited by group policy, etc.), a dedicated error toast with the
    reason attached reports it. The "check that it is installed" of the normal version is not used — if
    this wording were shown for a failure that is not a missing installation, it would send the user off
    to investigate a cause that does not exist. Only when all candidates are exhausted with "not found"
    does it merge into the same wording as the normal version.
  - The enabling condition is the same as the normal version (local only). Whether "elevation is
    possible" is not known until it is tried (the availability of UAC also changes with policy), so it is
    not read ahead and grayed out.
  - **It is not shown in the right-click menu on the margin of the list.** It is not in Explorer's margin
    menu either, and making an operation accompanied by UAC a permanent item directly under the
    right-click would make the cost of a mis-operation large.

#### Open in File Explorer

- **Behavior**: Opens the current folder of the active pane in Windows' File Explorer (#1360).
- **Trigger**: "Tools > Open in File Explorer" in the menu bar, the right-click menu on the margin of
  the list, and the command palette. It has no default key assignment.
- **Details**:
  - The target is not the selected items but **the current folder** (the same as the terminal).
  - It merely starts `explorer.exe <folder>` and does not elevate.
  - The folder is always passed enclosed in quotation marks. `explorer.exe` parses the received string by
    the rules of `CommandLineToArgvW` and also uses a comma as an argument separator
    (`/select,<path>`), so if passed bare, a folder name containing `,` is cut off partway and a different
    place opens. In **measurement**, when both `a,b` and `a` were created and passed in the same form, the
    quoted one opened `a,b` and the unquoted one opened `a`. The launch itself succeeds, so **an
    implementation that does not quote seems to work at a glance**.
  - **"Open File Explorer as administrator" is not provided.** Passing `explorer.exe` to `ShellExecuteExW`
    with `runas` **returns success**, but the owner of the window that opened was a non-elevated
    `explorer.exe` (measurement. It could be reached with `OpenProcess` from a non-elevated process). This
    is because the shell hands over to the resident process, and an elevated window cannot be obtained. It
    would be a command that "can be pressed but has no effect", so it is not offered.
  - The working directory (`lpCurrentDirectory`) is not passed. If it is passed, the launched process
    holds that folder, and deletion and renaming are rejected.
  - `explorer.exe` exits immediately after launching, and the display is taken over by the resident shell
    process. Therefore what can be detected is only up to "could `explorer.exe` be started", and whether
    the window appeared cannot be tracked.
  - It can be executed **only locally** (including UNC shares). The conditions and behavior are the same
    as [Open terminal here](#open-terminal-here).

#### User commands

- **Behavior**: Lists the external commands registered in the settings in a popup (a launcher), and
  launches the chosen one with arguments built from the selection state.
- **Trigger**: `Ctrl+U`, "Tools > User Commands..." in the menu bar, and the command palette. Each
  individual registration can also be launched directly from the command palette, `[keybindings]` and
  the address bar if an `alias` is written (#1344 / #1538), and if `context_menus` is written, it also
  appears in the right-click menus of the list (#1440), the folder tree (#1735) and the tabs (#1734).
- **Details**:
  - Registration is done in "External apps > User commands" of the settings dialog, or in
    `[[user_commands]]` of `config.toml`
    ([configuration spec 1.7](configuration.md#17-user-defined-external-commands-user_commands)). One entry
    has a display name, an alias, an executable, an argument template, a working directory, a file name
    pattern that narrows where it is listed, and the scope of the right-click menu.
  - **Individual registrations are not placed in the menu bar.** The menu bar is built only once at
    startup, so a command added in the settings would not appear until the next startup. The popup and
    the right-click menu are built every time they are opened, so this staleness cannot structurally
    occur.
  - **Listing in a right-click menu is opt-in** (#1440 / #1735 / #1734). Only registrations whose
    `context_menus` contains `"item"` (on an item of the list) / `"background"` (the margin of the list) /
    `"tree"` (the folder tree) / `"tab"` (a tab) are listed flat at the end of that menu. They are not
    folded into a submenu because being reachable in one click is the difference from the launcher
    (`Ctrl+U`). The item ids use the same dynamic band as the launcher.
  - **The band id is "the position in the displayed order" and not the position in
    `config.user_commands()`** (#1440 / #1358 / PR #1923). It used to be the latter, but when narrowing by
    `patterns` was introduced the two diverged — moreover, **the judgment of the limit (64 entries) took
    effect before the narrowing**, so if a registration that matched the condition was located beyond the
    limit, `Ctrl+U` became "a popup with not a single executable item", and the right-click menu silently
    dropped the same registration. **The limit is applied after narrowing**, and the id is the position in
    the remaining order (the same practice as the tag band #1317).
  - **The launch target is decided from "the order itself in which the menu was laid out".** If
    `config.toml` were re-read after the selection, then when the registrations are reordered with an
    external editor while the menu is open, **an external process different from the name the user saw
    and clicked would be launched** (this cannot be prevented even by a range check as long as the id
    stays within the valid range). Therefore this band is not sent to `WM_COMMAND` — `WM_COMMAND` can carry
    only an id, and the receiving side would have to re-read the settings. The popup returns the chosen id
    synchronously, so `MenuEntries` (the laid-out registrations themselves) is placed in
    `PopupRequest::with_data` of `popup_host::with_state` (the slot for "a value carried over until after
    closing" that came in with #1725), and it is resolved as `entry_for_command_id` → `run_entry`. **The
    caller's promise "pass the same snapshot" is held by the type**, so there is no way to pass the wrong
    one. The naming in `[keybindings]` ([User-Defined Commands](#user-defined-commands-1344)) can go through
    `WM_COMMAND` because what is carried is not an index but **the slot of the alias**, which points to the
    same registration even after reordering.
  - **Where the candidates are listed can be narrowed with `patterns`** (#1358). A registration that has
    it is listed in the launcher and the right-click menu only when it matches the name of the target, and
    a registration without it is always listed as before. The target is the cursor row / the pressed row
    for `Ctrl+U` and the right-click of the list, the pressed node for the right-click of the tree, and the
    folder name of the pressed tab for the right-click of a tab.
    **In a place where the target is not determined (the margin of the list), a registration that has
    `patterns` does not appear.**
    - **This is not an exception to "listing does not check whether it can be launched" above.** That is
      a matter on the **environment side**, such as non-local or a missing value, whereas this is a
      condition the user explicitly wrote as "show it only for this name".
    - **Launching by name from an alias, `[keybindings]` or the address bar is not narrowed.** Since the
      user names that registration, silently making it unresponsive because of the name of the target
      would be unexplainable.
    - **The item id is assigned in the display order after narrowing (slot), and the resolution also
      returns to the same order** (see the item on the band above). If the limit were applied before
      narrowing, a registration that matches the condition but lies beyond the limit would become
      unreachable.
  - **Where the candidates are listed can also be narrowed with `when`** (#1736). A registration that has
    it is listed in the launcher and the right-click menu only when the target matches the condition (the
    search token grammar of `ItemCondition`: `type:image` / `size:>1MB` / `attr:hidden` / `after:` / a name
    mask, etc.). It is a separate field from `patterns` (the file name of the target), and a registration
    with both is **AND** (listed only when both match).
    - The right-click of the list and the launcher (`Ctrl+U`) show it **only when all the items** of the
      **same selection set as `$MF`** (the checked items, or the cursor row if none is checked) match. If
      even one does not match, it does not appear.
    - The right-click of the tree and tabs matches the folder of the pressed node / tab **as a name and a
      folder**. A `when` that contains a condition that needs additional access to the file system to read,
      such as size / date / attribute, is not shown in the tree or tabs (kept within the range of narrowing
      decided by the name alone, the same as `patterns`). The kind is always seen as **a folder**, so even a
      tab that opens the root of an archive (the name is `a.zip`) does not match `type:archive` (it does
      match the name mask `*.zip`).
    - In a place where the target is not determined (the margin of the list), a registration that has
      `when` does not appear (the same as `patterns`).
    - The settings dialog rejects a `when` that contains a token whose value cannot be read (`size:big` /
      `after:tomorrow`, etc. — the parser of the search tokens silently discards them, so saving would
      make the condition broader than intended), and saves a `when` that contains the tokens to be dropped
      below after confirmation.
    - Metadata conditions (`width:` / `taken:` / `artist:`, etc., #2578) are not dropped
      (`ItemCondition::parse_for_listing`) and are evaluated with **the values the list model has already
      scanned** (`SortKey.metadata`; those scanned by sorting or grouping by metadata, the instant filter,
      or the tag auto-assignment rules with metadata conditions). All items are not read every time the
      menu is opened, so no scan is triggered from here. An item that is not scanned or has no value
      cannot be confirmed to satisfy the condition and is a mismatch — that registration does not appear
      (the "location" of the tree and tabs is a folder, so it is always a mismatch).
    - `content:` / `empty:` / `tag:` / `in:` / `exclude:` cannot be read by
      `ItemCondition::parse_for_listing` and are dropped (`dropped`). When only these tokens are written
      (the result of dropping is empty), it is treated as no narrowing — an accident where an unintended
      condition does not take effect and it always appears is less harmful than an accident where it was
      written but nothing appears.
    - **Launching by name from an alias, `[keybindings]` or the address bar is not narrowed** (for the same
      reason as `patterns`).
  - At the time of listing, **whether it can be launched is not checked.** For non-local and for a missing
    macro value, the toast at execution time states the reason (the judgment remains in the one place,
    "Conditions under which it does not launch", below). If a registration that the user explicitly wrote
    to appear in that menu were silently removed, it would become "I set it but it does not appear".
  - The following macros can be written in the argument template. `$$` is `$` itself, and an unknown
    spelling (such as `$JAVA_HOME`) is passed to the external tool as a literal. The spelling is
    case-insensitive.

    | Macro | Value inserted |
    | --- | --- |
    | `$F` | The full path of the cursor item |
    | `$N` | The name of the cursor item (with extension) |
    | `$D` | The current folder of the active pane |
    | `$MF` | All checked items (the cursor item if none is checked). Expands to **as many arguments as there are items** |
    | `$O` | The current folder of the opposite pane |
    | `$OF` | The full path of the cursor item of the opposite pane (#1537) |
    | `$OC` | The name of the cursor item of the opposite pane (with extension) |
    | `$OX` | The name of the cursor item of the opposite pane without the extension. The extension is what follows the last `.`, and a leading dot only (`.gitignore`) or a trailing dot is not treated as an extension (the same rule as `split_stem_ext` of Batch Rename). The same rule is applied to folders |
    | `$MO` | All checked items of the opposite pane (the cursor item if none is checked). The opposite-pane version of `$MF` |
    | `$I` | The string asked for in an input dialog just before launching (quoted as 1 argument) |
    | `$~` | The folder where the NextFiler executable is located |

    - Matching of the spelling is longest match, and does not match if what follows is a continuation of an
      identifier (an ASCII alphanumeric or `_`). `$O` and `$OF` have overlapping prefixes, but `$OF` is read
      as `$OF`, and `$O F` is read as `$O` + ` F`.
    - The opposite-pane items (`$OF` / `$OC` / `$OX` / `$MO`) have a value only in the 2-pane display and
      only when the opposite pane is opening a local entity. `$O` is for whether it is possible as a folder
      (`local_physical_dest_ok`) and these are for whether it is possible as an item
      (`local_physical_source_ok`), the same as the distinction between `$D` and `$F` on the active side.
      `..` is not a target.
    - **`$I` does not take its value from the selection state**, so it is excluded from the missing-value
      judgment of "Conditions under which it does not launch" below (otherwise a registration with `$I`
      would always be stopped). The input dialog is shown after the launch has been decided, and the
      initial value is the name of the cursor item (empty if none). No matter how many times it is written
      in the template, and even with `per_item`, **it is asked only once** and the same value is handed to
      all launches. On cancel, nothing is launched and no toast is shown. If OK is pressed while empty, it
      is stopped as a missing value (passing an empty argument would make the external tool act on a
      different target). For a registration that needs the count confirmation (`confirm_threshold` below),
      **the input is asked first** — there is no point in asking the count of a user who canceled the input.
    - The spelling `$~` as `$` + a symbol is modeled on Dyna. `~` is not a
      continuation of an identifier, so it can be followed directly, as in `--config=$~\tools.ini`.
    - **Macros take effect only in the argument template and the working directory**, and the executable
      field expands only environment variables (below). Even if `$~\tools\x.exe` is written in the
      executable, it is passed as it is and the launch fails.
  - **`%NAME%` expands to an environment variable** (#1537). What is expanded is the **literal part** of the
    argument template, the working directory and the executable, and it is not applied to values (paths)
    inserted by macros — so as not to break a path whose file name contains `%`. The expanded result is not
    quoted (if it may contain whitespace, the user encloses it as `"%NAME%"`).
    - An undefined variable is passed as `%NAME%` as it is (the same as cmd).
    - `NAME` is a non-empty string not containing `%`, and **one that contains whitespace or `$` is not
      regarded as an environment variable**. That `%` is passed through as a 1-character literal and reading
      resumes from the next `%` — so that `50% %PATH%` picks up PATH, and the `$F` of `%$F%` stays alive as
      a macro. An unpaired `%` (`100%`) is also a literal, and `%%` has no escape meaning.

  - **A registration with `per_item` is launched once for each checked item** (#1345). In each round,
    `$F` / `$N` / `$MF` point to that one item only, and `$D` / `$O` stay fixed (the opposite-pane items
    `$OF` / `$OC` / `$OX` / `$MO`, `$I` and `$~` also stay fixed and are not counted in the judgment of
    iteration). It is for handing over to external tools that assume 1 file = 1 process (conversion and
    upload types), and differs in the way of handing over from `$MF`'s "all items to 1 process". The
    default is the unwritten state = **once only** — if it iterated by default, an existing registration
    that has `$MF` would silently start N processes in an environment whose settings were not touched.
    - **Only a registration that uses item-bound macros (`$F` / `$N` / `$MF`) is iterated.** Even if a
      registration that uses only `$D` is started N times, every launch is unrelated to that item, and just
      N processes with the same arguments line up (the external tool succeeds, so it becomes an accident
      that does not look like an accident). The basis of the judgment is not the number of checks but **what
      the template points to**, which is the same rule as "Conditions under which it does not launch" below
      looking only at "the macros actually used".
    - The target is the same set as `$MF` (derived from `Pane::get_selected_file_items`), so if nothing is
      checked it falls to the one cursor row, and `..` is removed. **When the target is empty, it does not
      "launch 0 times and succeed"** — having no value is a missing value in "Conditions under which it
      does not launch" below, not a state of quietly doing nothing.
    - The launch order is the **mark order** (= the order of the list). **Only the launch order is "serial",
      and it does not wait for the previous process to finish.** Waiting would stop the UI thread for the
      execution time of the external tool (`CreateProcessW` returns once it has launched). The form of
      waiting for completion and then launching the next is within the domain of #1536 (sequences of
      built-in commands), and will be decided after the job completion event can be used to drive the
      sequence.
    - Even if one item partway cannot be launched, **the rest continue**. What the user asked for is "to
      run this against this sequence", and the decision to give up is not ours (the same as the multiple
      launch of [Edit](#edit)). The toast reports **only the first failure** — only one is shown, so
      stacking N of them would fill the screen and make the first reason unreadable.
    - **When launched from the right-click of the tree, the target is the one node**, so the launch is also
      once. If the check set of the list were consulted here, it would launch N times against the contents of
      a folder that was not pressed (the same type as #1103 / #1113).
    - If the number of launches is `[user_command] confirm_threshold` (default 10 times, `0` disables)
      **or more**, a confirmation dialog is shown before launching (#1345 / #1371). What is counted is
      **the number of launches**, not the number of target items — `$MF` is one process however much the
      item count grows, so it does not ask (judged in #1371 as "a different purpose, so a separate Issue").
      The confirmation cannot be opened while holding `&mut WindowState`, so it asks after posting an
      `AppMessage` (`ModalDialogKind::UserCommandPrompt`) (#1957). The input dialog of `$I` also rides on
      the same post, and it asks in the order input → count confirmation (#1537).

  - **Only when launched from the right-click of the tree, the target is a node of the tree and not the
    list** (#1735). "The cursor item" and "the current of the active pane" in the table both point to that
    node.

    | Macro | Value when launched from the tree |
    | --- | --- |
    | `$F` | The full path of the right-clicked node |
    | `$N` | The name of that node. A drive root (`C:\`) or the root of a UNC share has no `file_name()`, so the **prefix** (`C:` / `\\server\share`) is used |
    | `$D` | **That node itself** (not the parent folder) |
    | `$MF` | That one node |
    | `$O` | The current folder of the opposite pane (the same as when started from the list) |
    | `$OF` / `$OC` / `$OX` / `$MO` | The items of the list of the opposite pane (the same as when started from the list. #1537) |

    A node is both an "item" and a "place", and there is no separate container peeking at its contents, so
    `$F` and `$D` coincide. If `$D` were the parent folder, **a folder the user did not press** would become
    the target, which is the same shape as the mix-up (#1103 / #1113) that [Operation Target](#operation-target)
    avoids. Reducing `$MF` to the one node is the application of the same rule as the list side's "if
    nothing is checked, the one cursor row" (making it valueless would mean only registrations that have
    `$MF` silently do not work in the tree). Which node it is is decided by **the selected node of the
    tree** (the same rule as [Operation Target](#operation-target)). On a right-click on a row, `WM_RBUTTONDOWN`
    has already selected that row alone, so it coincides with the pressed row, but a right-click on the
    margin does not move the selection, so in that case the selected node is the target (the same as "Open
    in new tab" #1418).
  - Among the tree nodes, for a **section heading** (`pinned://` / `drives://` / `cloud://`), the synthetic
    root of a cloud, a folder on a cloud, the inside of an archive and the Recycle Bin, no value is supplied
    to `$F` / `$N` / `$D` / `$MF` (because there is no OS path that can be handed to an external process). A
    registration that uses a macro is stopped by **local only** in "Conditions under which it does not
    launch" below. The listing itself is not stopped.
  - **Quoting is done by NextFiler.** Both the executable and the inserted paths are enclosed as 1
    argument, so there is no need to write `"` in the template (writing it would double-quote). The literal
    part is not enclosed, so a spelling such as `--input=$F` is not broken. The working directory is not a
    place interpreted as 1 argument, so it is not enclosed.
  - When the cursor is on `..`, it is not made a target of `$F` / `$N` / `$MF`. The path held by the `..`
    item is the parent folder itself, and letting it through would make the external tool act on the
    parent folder (the same treatment as [Duplicate](#duplicate) / [Properties](#properties)).
  - It launches by calling `CreateProcessW` directly (for the same reason as [Open in Viewer](#open-in-viewer)). What
    is supported is an executable image (`.exe` / `.com`), and `.bat` / `.cmd` are not put in the filter of
    "Browse..." either.
  - In the following cases it does not launch and reports the reason with a toast (it is not left
    unresponsive).
    - There is no registration at all (the popup is not shown either)
    - There are registrations, but none match `patterns` / `when` (#1358 / #1736). It uses **a wording
      different from "no registration"** — showing "No external command is registered" to a user who wrote
      a narrowing is contrary to the facts, and where to go to fix it (add a registration, or fix
      `patterns` / `when`) also changes
    - For a **registration that uses a macro**, the target is not a local entity (cloud / archive / pseudo
      file system / Recycle Bin). A registration that does not use a macro (it merely launches an
      application) can be executed wherever is open
    - The value of a macro in use cannot be obtained from the current state (`$O` is used in the 1-pane
      display, etc.). If it were launched filled with an empty string, the external tool would act on a
      **different target** rather than complain of missing arguments
    - Which of the above 2 applies is decided **for each side from which the missing macro takes its
      value** (#2396). `$F` / `$N` / `$D` / `$MF` look at the origin (the active pane, the pressed node or
      tab), and `$O`-family and `$MO` look at the opposite pane; if that side is not opening a local
      entity, it is the former (it is solved by moving the place), and if it is open, it is the latter (it
      shows which macro was not filled). The absence of the opposite pane in the 1-pane display is a
      problem of the pane configuration, so it is the latter. When the sides of the missing macros are
      mixed, the former is prioritized regardless of the order of the place written (arguments / working
      directory)
    - `$MF` / `$MO` in the working directory **actually point to 2 or more items** (#2395). The working
      directory can accept only one path, and concatenation would produce a path that does not exist. It is
      not rejected at save time — `$MF` falls to one item when there is at most one check, in each round of
      `per_item`, and when launched from the tree or a tab, and `$MO` when the opposite pane has at most
      one check, so they can be legitimately used as a registration that "launches in the checked folder"
      (`$MO` is not split by `per_item`, and even when launched from the tree or a tab, it points to all
      the checks of the opposite pane). The judgment is made in each round **after** splitting by
      `per_item`, and stops before the input (`$I`) and the count confirmation
    - The executable could not be launched (a typo in the registration)
  - **Registrations to be listed** beyond the band limit (64 entries) are not put in the popup, and the
    number not put in is shown on the spot. What is counted is only the registrations that passed the
    narrowing, and registrations that did not match are not counted as "did not fit" (because it would read
    as if something that should appear were hidden).

#### Tag items (pick with number keys)

- **Behavior**: Lists the registered file tags ([tags.md](../ui/tags.md)) in a popup and toggles the
  chosen tag on the selected items. **The first 9 items are assigned the number keys 1 to 9**, and
  pressing one confirms and closes at that moment.
- **Trigger**: The command palette (`tag-items`) and `[keybindings]`. **It has no default key**
  (principle 1 of [Keyboard § Before assigning](keyboard.md#before-assigning)). The permanent entry
  point is right-clicking an item → the "Tags" submenu, which has the same numbers.
- **Details**:
  - The target, the meaning of the toggle and the way checks are set are exactly the same as the
    right-click "Tags" submenu ("if it is attached to all of the selection, remove it; otherwise attach it
    to all", [tags.md § Assigning / removing](../ui/tags.md#assigning--removing)). The popup **only builds
    the same tag band ids**, and the decision remains in the one place `TagController::handle_toggle_tag`.
  - The difference from user commands (#1440) is that **a band carrying the order index may be sent to
    `WM_COMMAND`**. What the receiving side looks up again is the in-memory tag list
    (`TagController::tags`), and the forwarding is the **synchronous send** of
    `popup_host::forward_as_command` — no message gets in between closing and being handled, so it is the
    same list as when it was laid out. User commands could not be sent because the receiving side had no
    choice but to **re-read** `config.toml` (that side became a form that carries `MenuEntries` around in
    #1358 / PR #1923, and the basis of the id was also aligned to the slot of the display order).
  - The position to show is the upper left of the list of the active pane (the same
    `popup_host::active_list_anchor` as the launcher of user commands). It is opened from the key and the
    palette, so showing it at the mouse cursor position could open it on another monitor.
  - Numbers are assigned to **the first 9 items only**. For `10`, the first keystroke cannot be told apart
    from `1`, and it would compete with the first item. The accelerators of the 10th item and later are the
    first character of the tag name, as before.
  - A `&` in a tag name is escaped to `&&`. If it were not escaped, a part of the name would disappear from
    the screen, and the vanished character would steal the accelerator.
  - It opens even when there are 0 defined tags ("Manage Tags..." is in the same popup, so one can be
    created from there).
  - In the following cases it does not open and reports the reason with a toast. The right-click submenu
    does **not appear** unless the conditions are met, so it needs no reason, but the key and the palette
    can be invoked at any time, and if nothing silently happens it looks like "a key that does not work".
    - `[tags] enabled = false` (the user's own opt-out)
    - Inside the Recycle Bin (even if attached to the current path, it would not remain after restoration)
    - There is no selection, or only items in a place where an identity key cannot be built are selected

#### Remove all tags

- **Behavior**: Removes the tags attached to the selected items in bulk. If none is attached, nothing
  happens.
- **Trigger**: Right-click → "Tags" → "Remove All Tags", the popup above, and the command palette
  (`clear-tags`). **It has no default key.**
- **Details**:
  - The target is the same "selection of the active pane" as the toggle of the tag band, and the
    [conditions under which it does not launch](#tag-items-pick-with-number-keys) are also the same.
  - **No confirmation is inserted, and it is not put in the Undo history either.** Like attaching and
    detaching, it is an edit of the tag assignment itself, and not a kind of change to be mixed into the
    strict reverse order of file operations
    ([tags.md § Assigning / removing](../ui/tags.md#assigning--removing)). Repeating the same operation can
    attach them again. The cleanup of assignments whose entity cannot be found
    ([tags.md § Following moves / renames](../ui/tags.md#following-moves--renames-1319)) inserts a
    confirmation because what gets dropped is not visible on the screen, whereas here the selection itself is
    the target.
  - Whether the menu item is enabled or disabled is decided by "does any one of the selection have a tag
    attached". The judgment goes through **the same function** in the popup and the right-click submenu (so
    that a state where only one of them can be pressed is not created).

#### Group into new temporary tag

- **Behavior**: Attaches the selected items to a new **temporary tag** (a disposable work set), and
  reports the name and the count with a toast. A temporary tag is not saved to `tags.toml` and disappears
  when the app exits ([tags.md § Temporary tags](../ui/tags.md#temporary-tags-1769)).
- **Trigger**: Right-click → "Tags" → "Group into New Temporary Tag", the
  [quick assignment popup](#tag-items-pick-with-number-keys), and the command palette (`new-temporary-tag`). **It has no
  default key.**
- **Details**:
  - The name is auto-numbered (`Work set 1` …), and the color is gray. Renaming, changing the color and
    promoting to a normal tag are done in "Manage Tags..." (uncheck "Temporary (discarded on exit)" and
    press "Update").
  - The target and the [conditions under which it does not launch](#tag-items-pick-with-number-keys) are the same as the
    toggle of the tag band.
  - In the "Tags" section of the tree and in menus, " (temporary)" is appended to the name.

#### Verify Files

- **Behavior**: Verifies the MD5 / SHA-1 / SHA-256 and the digital signature (Authenticode) of the
  selected files and shows them in a list, and judges a match by pasting the hash published by the
  distributor.
- **Trigger**: "Tools > Verify Files..." in the menu bar and the command palette. It has no default key
  assignment.
- **Details**:
  - The target is the selected **files**. Folders and `..` are dropped (letting a folder through would
    become a different feature, a recursive hash of what is under it). If no file is selected, a toast
    reports it and the computation is not started.
  - The computation runs in the Concurrent lane of `JobManager` and can be canceled in the progress
    dialog. The transfer speed and the remaining time are also shown (because the sizes of all targets can
    be totaled first).
  - **It is not limited to local.** Every file system that can open a read stream (local / inside an
    archive / cloud / SFTP / FTP / WebDAV) is a target, so a file on the cloud can be verified without
    downloading it, and the hash of a file inside a ZIP can be taken without extracting it.
  - The 3 kinds are **computed simultaneously by reading the stream only once**. Reading it again 3 times
    would triple the transfer volume on a file system over a network.
  - Even if one item cannot be read (permission, lock, network loss), the computation of the other files
    continues, and the row that could not be read remains in the list with the reason.
  - The algorithm used to check the expected value is decided by the **number of digits** of the pasted
    value (MD5 = 32 / SHA-1 = 40 / SHA-256 = 64), so the user does not need to choose. The output of
    `sha256sum` (`<hex>  <file name>`), the group notation of `certutil -hashfile`, and colon-separated
    values can also be pasted as they are.
  - An input whose number of digits does not fit is displayed as "Not a recognizable hash value" and not as
    "Does not match". "Does not match" is an assertion that makes one suspect tampering, and if it were
    shown for a mispaste, the two could no longer be distinguished.
  - When multiple files are selected, the matched file name is shown (for the purpose of tracking down
    "which file is the one for this value").
  - **The digital signature (Authenticode) targets only local files** (#1240). `WinVerifyTrust` requires a
    real file path, so it is not verified on the cloud, inside an archive, on connection file systems or
    in search results. When it was not verified, a note to that effect is added below the list (because the
    reason for the absence of a signature row cannot be read from the result).
  - The signature goes as far as the **conclusion of the trust judgment**. The "Digital Signatures" tab of
    the OS property sheet only shows the certificate and does not say whether it is valid, and that is where
    our own display has value. The judgment is not folded into the two of "valid / invalid", and
    distinguishes "Not signed", "The file was modified after it was signed", "The root certificate is not
    trusted", "Could not determine whether the certificate was revoked", etc. (because the action to take
    differs for each). When no judgment could be reached, the HRESULT is attached.
  - **The revocation check is done against the whole chain and also goes out to the network.** If it were
    limited to the cache only, it would fall to either displaying a distributable signed with a revoked
    certificate as "valid" or always being "could not determine", and the purpose of giving a conclusion
    would be lost. For this reason the signature verification runs in the same job as the computation (the
    Concurrent lane) and is not called from the UI thread. `WinVerifyTrust` itself cannot be interrupted, so
    cancellation takes effect per file.
  - "Not signed" is displayed only for formats that normally carry an Authenticode signature (`.exe` /
    `.dll` / `.sys` / `.msi` / `.cab` / `.ps1` / `.msix`, etc.). If it were shown even for images and text,
    the fact that should really be seen — that an executable format is unsigned — would be buried among
    them. If a signature is actually attached, the extension does not matter.
  - **Catalog signatures are also verified.** Many Windows system files and drivers have no signature
    embedded in the file and are signed **only by a catalog** (`.cat`). When no embedded signature is
    found, the catalog it belongs to is looked up from the hash of the file and verified, and if found, a
    row "Signature type: Catalog signature (not embedded in the file itself)" is added. If it were asserted
    "Not signed" by looking only at the embedded signature, the opposite conclusion would be displayed for
    common Windows binaries (the OS property sheet shows no tab for them, but that does not mean it says
    "there is none"). A catalog signature **does not travel with the file**, so the same file copied to
    another machine becomes unsigned — it cannot be treated the same as an embedded signature when
    verifying a distributable.
  - **It is confirmed that the hash and the signature are of the same entity.** The two open the file
    separately, so if it is replaced in between, "the hash of the old contents" and "the signature of the
    new contents is valid" can line up in the same row (this happens with the completion of a download or
    an update by another process). The **volume serial number, file ID, size, modified date-time and change
    time** before and after reading are compared, and if they have changed, neither result is shown and "The
    file changed while it was being checked, so the result is inconclusive" is displayed. Size and modified
    date-time alone are not enough — if it is replaced with a file of the same length and the date-time is
    written back, they match (this also happens with a copy that preserves times); the replacement is caught
    by the file ID, and an overwrite accompanied by writing back the date-time is caught by the change
    time. When the marker itself could not be obtained, it cannot be said that "it has not changed" either,
    so the reason is distinguished and the result is likewise not shown.

#### Create Checksum File

- **Behavior**: Computes the hashes of the selected files and writes them to the current folder as a
  checksum file (`.sha256` / `.sha1` / `.md5` / `.sfv`) (#1391). It is intended for creating the
  checksums to accompany a distributable.
- **Trigger**: "Tools > Create Checksum File..." in the menu bar and the command palette
  (`create-checksum`, aliases `sfv` `crc-create`). It has no default key assignment.
- **Details**:
  - The target is the selected **files**, and folders and `..` are dropped (the same as
    [Verify Files](#verify-files)). If there is no file, a toast reports it and the dialog is not shown.
  - When the selection contains a **file link** (a symbolic link, an SFTP / FTP link, or a reparse point
    whose contents cannot be read transparently), it is refused before the dialog is shown with "Links
    can't be included: <name>" (#2634). [Verify with Checksum File](#verify-with-checksum-file) does not
    follow links, so a row that hashed the link target could not be verified by itself. If only the link
    were silently dropped, it would become a product that "I thought I checked everything but looked at
    only a part", so the whole selection is refused.
  - **What can be created is only a place where the output can be created without changing an existing
    file** — local, SFTP, WebDAV, S3, OneDrive / SharePoint, Box, Dropbox, Google Drive and Seafile. For FTP
    (which has no exclusive creation as standard) and inside an archive, search results and a tag list, a
    toast reports it before the dialog is shown (the same from a key assigned in `[keybindings]`). File
    creation on other file systems can empty an existing file and return success, so if a file of the same
    name appears during the computation, it could break it and delete it in the cleanup. Each file system
    refuses the creation if there is one of the same name (only Google Drive creates a separate file of the
    same name and does not touch the existing one. In verification, it does not match when the same names
    line up. Seafile deletes the entity that the server auto-renamed and then refuses — if it cannot be
    deleted, `name (1)` remains, and the error tells that name). For WebDAV / S3 / SFTP, it is assumed that
    the server handles the conditional request (`If-None-Match` / `O_EXCL`) correctly, and on a server that
    ignores the condition an existing file can be overwritten (what was confirmed is wsgidav / Nextcloud /
    MinIO / OpenSSH). Verification can be done on any file system.
  - What is chosen in the options dialog: the format (SHA-256 / SHA-1 / MD5 / SFV (CRC32). The default is
    SHA-256), the way of creating (**put into one file** / **create per file**), and the file name when
    putting into one. The chosen settings are not saved, and it starts from the defaults every time.
    - The default name when putting into one is `<that name>.<extension>` if there is 1 target, and the
      folder name if there are several (`dist.sha256`). In a place where the folder name cannot be obtained
      (directly under a drive, the root of a cloud or a server, directly under a Seafile library), it is
      `checksums.<extension>`. Even with 1 item, if its name contains `/`, `\` or `:` (`x:y.txt` of SFTP, `a\b.txt`
      of Google Drive), it is the folder name or `checksums` as with several items (#2664. A name containing
      `/` is refused at the entry point of the creation in the first place). The output name does not
      contain `/` `\` `:` regardless of the file system — even if the file system allows it, NextFiler
      splits a path at `\` and reads `x:` as a drive specification.
      When the format is switched, the extension is replaced only if the name ends with the extension of the
      previous format (a name the user gave is not rewritten). When the name given for putting into one
      contains `/` `\` `:` or is `.` or `..`, a toast refuses it without starting the creation.
    - When creating per file, one line is written next to each file as `<file name>.<extension>`
      (`setup.exe.sha256`). If a target has a name containing `:` or `\`, the checksum file name for that
      name cannot be made, so a toast refuses it without starting the creation (#2664). It does not create
      it under a changed name (the correspondence `<file name>.<extension>` next to it would break). If put
      into one file, both creation and verification are possible.
  - **Format**: SHA-256 / SHA-1 / MD5 are in the GNU coreutils form `<lowercase hex> *<file name>`, and SFV
    is `<file name> <uppercase hex of CRC32>` (with a `;` comment line at the top). The character encoding
    is UTF-8 (no BOM) and the line break is LF. This is so that it can be verified as it is with
    `sha256sum -c` on Linux / macOS. When a name contains `\`, a line break or CR, it is escaped by putting
    `\` at the start of the line according to the GNU rule (CR is written as `\r`, the same as coreutils 9.x.
    If written raw, the CR at the end of the name would be trimmed as the CR at the end of the line during
    verification. #2645). However, `\r` can be read only from coreutils 9.x, and `sha256sum -c` of 8.x does
    not read a line whose name contains CR, treating it as "improperly formatted" (measured on 8.32). A line
    whose name has no CR can be verified as it is even on 8.x. SFV skips lines starting with `;` as comments,
    so if one tries to write a file whose name starts with `;` in SFV, it is refused when the dialog is
    closed with the toast "SFV cannot store names starting with ";"" and nothing is computed (because that
    line would silently drop out in verification. SHA-256 and the like can write it). SFV has no escape
    rule, so a file whose name contains `\` or a line break (which can be given on Google Drive / SFTP /
    WebDAV, etc.) is refused in the same way with "SFV cannot store names containing "\" or line breaks", and
    a file whose end is whitespace (including full-width whitespace) with "SFV cannot store names ending
    with a space" (in verification, `\` is read as a separator and a line break as the break of a line, and
    trailing whitespace is trimmed, which would make a file the user created "not found". SHA-256 and the
    like can write it with the GNU escape). A file whose name contains `/` (which can be given on Google
    Drive) is read with `/` as a separator in any format and does not come back, so it is refused when the
    dialog is closed with the toast "Checksum files cannot store names containing "/"".
  - **If it fails partway, nothing is left.** If even one name to be written already exists, it makes it an
    error **without computing or writing** (it does not overwrite — so as not to silently replace a file of
    the same name made by another tool). If there is even one file that cannot be read, nothing is written
    (a checksum file lacking some lines would become a product that "I thought I verified everything but
    looked at only a part"). When canceled or failed partway through writing, what was made is deleted. The
    availability of the name is checked before the computation, but just before writing too, the output is
    first secured by a new creation, and if a file of the same name has appeared in between (the creation is
    refused. On Google Drive it becomes a separate file of the same name), it stops without touching it —
    what is deleted in the cleanup is also only what this job made.
  - The computation and the writing are done by a job and can be canceled in the progress dialog. On
    completion, a toast reports the number of files made, and the list is re-read.
  - It is recorded in the operation history, but it is not a target of Undo (there is no inverse operation
    of deleting the file made. The same treatment as [Split File](#split-file)).

#### Verify with Checksum File

- **Behavior**: Reads the selected checksum file (`.sha256` / `.sha1` / `.md5` / `.sfv`, and also a name
  with no extension such as `SHA256SUMS`), computes the hashes of all the files written in it, and checks
  them together (#1391).
- **Trigger**: "Tools > Verify with Checksum File..." in the menu bar and the command palette
  (`verify-checksum`, aliases `sfv-check` `crc-check`). It has no default key assignment. The behavior when
  a checksum file is opened with Enter (opening it with the associated application) is not changed.
- **Details**:
  - Multiple checksum files can be selected (for the purpose of verifying the `*.sha256` files made per
    file all together).
  - **The written paths are resolved relative to the current folder.** A subfolder specification such as
    `sub/file.txt` is also supported, and both `/` and `\` separators are read. The name is searched by
    matching against the folder listing, so it is found even with a difference in case or on a file system
    such as Google Drive where the path and the name are different things. When items differing only in case
    line up, the one exactly the same as the written name is chosen, and when it cannot be narrowed to one,
    such as when there are several items with exactly the same name (Google Drive can list them), it does
    not match and shows "Several items share this name". The `\` of a line escaped in the GNU / BSD form
    (`\` at the start of the line) is treated as a part of the name, and only `/` is the separator (so a line
    of a file the user made whose name contains `\` can be verified as it is). What is regarded as a drive
    specification is only a line that starts with a letter + `:` + a separator, such as `C:\…` and `C:/…`,
    and a name whose second character is `:`, such as `x:y.txt` (which can be given on SFTP, etc.), is
    searched as a name. A line containing an absolute path or `..` could point outside the base folder, so
    it is not read and is shown as "Cannot resolve location". A line whose written path hits a **link**
    partway or at the end (a local junction or symbolic link, an SFTP / FTP link) is likewise not followed
    even if the spelling looks innocent, because the link target could be outside the base, and is shown as
    "Cannot resolve location" (#2634). Other reparse points whose contents cannot be read transparently
    (HSM, a file tiered by Azure File Sync, a DFS link, AppExecLink, etc.) are not followed either, the same
    as the traversal for copy and so on. A reparse point whose contents can be read transparently, such as
    deduplication, is read as an entity as usual. A shortcut to a folder on Google Drive is enumerated as a
    normal folder, so it is outside this judgment (it is followed). The creation also refuses links by the
    same judgment, so a line of a checksum made by this app never gets this treatment.
  - It is refused in a list of search results, tags, a cross-aggregated list (pinned) or section headings
    (because the rows come from separate folders and the base cannot be determined). It can be verified in
    the folder of the inside of an archive, the cloud and a connection file system.
  - **Readable formats**: the GNU coreutils form (`<hex>  <name>` / `<hex> *<name>`, with the `\` escape at
    the start of the line, restoring `\\`, `\n` and `\r`), the BSD form (`SHA256 (<name>) = <hex>`. The
    escape `\SHA256 (a\\b) = <hex>` with `\` at the start of the line, which `sha256sum --tag` writes when
    a name contains `\` or a line break (and CR in 9.x), is also read), and SFV (`<name> <CRC32>`. When the
    extension is `.sfv`. Even with a different extension, if not a single line can be read as GNU / BSD and
    it can be read as SFV, it is regarded as SFV). The separator of SFV is only a half-width space or tab,
    and a line separated by a full-width space and the like is counted as an unreadable line. The algorithm
    is **decided per line from the number of hex digits** (64 digits = SHA-256 / 40 digits = SHA-1 / 32
    digits = MD5), so a file with a wrongly given extension or a file with mixed kinds can also be checked
    correctly. Other digit counts such as SHA-512 are not read. For the character encoding, UTF-8 / UTF-16
    (BOM) is looked at, and if it is neither, it is read with the system's ANSI code page.
  - **Distinction of results**: OK / Mismatch / Missing / Unreadable (with a reason) / Cannot resolve
    location / Several items share this name (in the summary, these last 2 are included in the count of
    "Cannot resolve location"). **A line that cannot be read as a format is not made a "Mismatch", and only
    its count is reported as "unreadable lines"** — a mismatch is an assertion that makes one suspect
    tampering, and if it were shown for a broken line or a line cut off partway, they could no longer be
    distinguished (the same idea as "Not a recognizable hash value" of [Verify Files](#verify-files)). If
    the checksum file itself cannot be read, is too large (over 16 MiB), or has not a single readable line,
    that fact is shown at the top of the list.
  - The list puts **rows with problems first** (Mismatch → Missing → Unreadable → Cannot resolve location →
    OK). Within the same result, it is the order written in the file. A summary of the counts is shown
    below, and [Copy Results] puts the list and the summary on the clipboard as tab-separated text.
  - The columns are "Result / File / Algorithm". **Only when 2 or more checksum files have been verified**,
    a "Checksum file" column showing the origin of the row is added as the 2nd column (#2629. Even if rows of
    the same name are in multiple checksum files, which one mismatches can be told). The count includes the
    checksum files that could not be read or had no lines, and that row shows the name in the "Checksum
    file" column and leaves the "File" column empty. With 1, the origin is self-evident, so it stays at 3
    columns, and a problem row shows the name in the "File" column. The heading and columns of [Copy Results]
    are also the same as the list. The origin is shown by name, so checksum files of exactly the same name
    (Google Drive can list them in the same folder) cannot be distinguished from each other in this column
    either.
  - The computation runs in a job (read-only, the Concurrent lane) and can be canceled in the progress
    dialog. Even if the same file appears in multiple lines (with different algorithms), it is read only
    once. Even if one item cannot be read, the other checks continue.

#### Convert Text Encoding / Line Endings

- **Behavior**: Rewrites the character encoding and the line endings of the selected text files together
  into another form (#1369). It is intended for uses such as unifying Shift_JIS files into UTF-8 and
  unifying sources in which LF and CRLF are mixed.
- **Trigger**: "Tools > Convert Text Encoding / Line Endings..." in the menu bar and the command palette
  (`convert-text`, aliases `chgtxt` `encoding`). It has no default key assignment.
- **Target**: The selected files (folders are not targets). **Only a real folder (a writable place)**; in a
  place that cannot be rewritten, such as the cloud, an archive or search results, it is refused with the
  toast "Cannot convert in this folder". It is also refused with a toast when there is no file.
- **Flow**: The detection job examines the character encoding and the line endings of each file → a list
  (File, Encoding, Line endings, Beginning, Status) is shown in the dialog → the conversion job rewrites. In
  the dialog:
  - The **source** can be chosen again for each row (when the detection was wrong, or when returning an
    undetectable file to the target). The display of the beginning becomes the result of re-reading with the
    re-chosen encoding.
  - The **destination** is UTF-8 / UTF-8 (BOM) / Shift_JIS / UTF-16LE. The **line endings** are Keep as is /
    CRLF / LF.
  - "Keep the original file as .bak" (on by default).
- **Order of detection**: BOM → the escape sequence of ISO-2022-JP → UTF-8 → the system's ANSI code page →
  (if ANSI is Shift_JIS) EUC-JP. **The first one that could be read without gaps** is taken, and if none
  could be read, it is "cannot detect" and is excluded from the target by default.
- **Out of scope**: Those containing NUL (binary. This includes UTF-16 without a BOM), those over 64 MiB, and
  those that could not be read.
- **Lossless**: A file that contains a byte sequence that cannot be read as the source, or a character that
  cannot be represented in the destination, is skipped as a **failure without being replaced** and not
  written (the rest continue, and the failed names are reported with the cause). A file whose converted
  result is the same byte sequence as the original is "Unchanged", and nothing is written, no `.bak` is
  made and the modified date-time is not moved.
- **`.bak`**: The name is `name.bak`. If it already exists, it advances to `name (2).bak`, `name (3).bak`
  …, and **an existing `.bak` is never overwritten**. The original byte sequence is written to the `.bak`
  and then the body is replaced. When the body could not be opened (the original is intact), the `.bak` is
  deleted. **When it fails partway through writing to the body, the original may have been broken, so the
  `.bak` is kept regardless of the "keep .bak" setting** and a toast reports it. The body has only its
  contents replaced while keeping the attributes, ACL and created date-time (hidden files can also be
  converted).
- The computation and the writing are done by a job and can be canceled in the progress dialog. On
  completion, a toast reports the number converted, and the list is re-read.
- It is recorded in the operation history, but it is not a target of Undo. Use the `.bak` to restore.

#### Rotate Image Files

- **Behavior**: Rotates the pixels of the selected image files 90 degrees to the left
  (counterclockwise) or right (clockwise) and writes them back to the file (#2016). Rotation inside the
  preview (`preview-rotate-left` / `preview-rotate-right`, #1488) is a different thing that changes only
  the display.
- **Trigger**: "Tools > Rotate Image File Left / Rotate Image File Right" in the menu bar, the context
  menu of an item (shown only when rotatable images are selected and the current folder is local), and the
  command palette (`rotate-image-left` / `rotate-image-right`, aliases `rotate-file-left` /
  `rotate-file-right`). It has no default key assignment.
- **Target**: Of the selected files, JPEG (`.jpg` `.jpeg` `.jpe` `.jfif`), PNG and BMP. **Only a real
  local folder (SMB included)**; in the cloud, an archive or search results it is refused with a toast. A
  selection that contains a link to a file (a symbolic link, etc.) is refused as a whole (because writing
  back would replace the link itself). Files in an unsupported format such as GIF, TIFF, WebP and HEIC,
  files that have an attached image (a JPEG with an MPF = the gain map of Ultra HDR or an MPO, an
  animated PNG), and a PNG / BMP that cannot be written back in its original pixel format are not
  rotated, and a toast reports the count (because rewriting would lose the attached image or the
  representation of the pixels). For a file with hard links, only the rotated name gets the new contents,
  and the other link names remain with the original contents.
- **JPEG is rotated losslessly**: It is rotated as DCT coefficients, so the image quality does not change.
  However, lossless rotation is possible only when the **height** (for a right rotation) or the **width**
  (for a left rotation) is a multiple of the MCU (16 pixels for 4:2:0, 8 pixels for 4:4:4). A JPEG that
  does not satisfy this is left untouched, and after the rotation completes, the count is shown and
  "Re-encode and rotate them?" is asked. If approved, it is re-encoded at quality 0.95 with the original
  sampling and rotated (the image quality drops slightly).
- **PNG / BMP**: Because the formats are lossless, the pixels are rotated as they are and rewritten in the
  same format (the palette, resolution, color profile and metadata are carried over).
- **EXIF**: The metadata is carried over. The Orientation tag is not rewritten; the pixels are rotated. An
  image whose tag is a mirror image (2/4/5/7) has its pixels rotated in the opposite direction so that the
  picture as seen turns in the requested direction. An embedded thumbnail that would no longer match after
  the rotation is removed, and the EXIF pixel dimensions (`PixelXDimension` / `PixelYDimension`) are
  swapped.
- **Write back**: The new contents are written out to a temporary file in the same folder and then
  replaced with `ReplaceFileW`. Even if it fails partway, the original file does not change, and the
  attributes, ACL and created date-time are preserved. A read-only file is made a failure as a write
  denial. A failed item is skipped and the rest continue, and the failed names are reported with the
  cause.
- **Undo**: What was rotated losslessly can be returned to the original pixels by rotating in the
  opposite direction with Undo, and rotated again with Redo (the inverse of a lossless rotation is also
  lossless). What was rotated by re-encoding does not get its quality back, so it is only recorded in the
  history and is not a target of Undo.
- The rotation is done by a job and can be canceled in the progress dialog. On completion, a toast
  reports the number rotated, and the list is re-read.

#### Sort into Similar Folders

- **Behavior**: Automatically sorts the selected items into subfolders with similar names and copies /
  moves them (#1368). It is intended for putting away files that contain a client name or a work title
  into the folder of the same name.
- **Trigger**: "Tools > Sort into Similar Folders..." in the menu bar and the command palette
  (`sort-similar`, aliases `similarcopy` `auto-sort`). It has no default key assignment.
- **Target**: The selected items on the list side (files and folders). With a synthesized view such as
  search results, and with the focus on the tree side, it is refused with a toast. When the source cannot
  be written to, Move cannot be chosen.
- **Candidates and matching**: The scan targets are "this folder" and "the opposite pane", and the folders
  are taken from what the pane displays. Names are normalized with NFKC, lowercase and hiragana →
  katakana, and digits and symbols are dropped so that only letters remain (for a file, only the stem).
  The score is the proportion of the character bigrams of the folder name that the item name contains,
  and 0.6 or more makes a candidate. On a tie, the one with more matches wins, and if still equal, name
  order. A folder with a 1-character name matches only exactly, and a folder whose name is only digits is
  not a candidate. The selected folder itself is excluded from the candidates.
- **Flow**: The preview dialog shows the sorting destination of each item → each row can be removed →
  when confirmed, it is submitted as one transfer. It is grouped into one Undo record, and the
  confirmation before the operation, unattended mode and tag following are the same as a normal transfer.

#### Compare with Diff Tool

- **Behavior**: Passes 2 files (or 2 folders) to a registered external diff tool (WinMerge, etc.) in the
  order left, right. The comparison itself is done by the external tool.
- **Trigger**: "Tools > Compare with Diff Tool" in the menu bar and the command palette
  (`compare-files`, alias `external-diff`). It has no default key assignment (the policy of #1379; assign
  one freely in `[keybindings]`). `diff` is used by `compare-mark`, `merge` by join (`join`), and
  `winmerge` as an example of a user's user command, so they are not made aliases.
- **Details**:
  - **How the targets are chosen** (modeled on Total Commander's "Compare by content"; held by the pure
    function `select_pair`):
    1. Exactly 2 marks in the active pane → those 2 (in list order).
    2. 3 or more marks in the active pane → refused with a toast.
    3. In single-pane display, if the above does not apply → refused (2 items are not available).
    4. 2 or more marks in the opposite pane → refused, because it cannot be decided which one.
    5. The 1 item of each pane is, if there is exactly 1 mark, that item, and if 0 marks, the cursor item.
       `..` is not a target.
    6. Left is the pane on the left of the screen. If the active pane is the right pane, the item of the
       opposite pane becomes the left.
    7. If the kinds of the 2 items (file / folder) differ, it is refused.
  - **For 2 local items** (including a row of a cross-aggregated list), their paths are passed to the diff
    tool. Folder comparison is only between local ones.
  - The **command** is `[diff] command` (the "Diff tool" setting). If unset, WinMerge (`WinMergeU.exe`
    under Program Files / LOCALAPPDATA) is detected automatically and launched with `/u` added. If neither
    exists, guidance to the settings is shown in a toast before any shortage or excess of targets (the
    same as `V`).
  - If the command line exceeds the limit, no launch is attempted and it is refused with a dedicated
    reason.
  - A **remote file** (the cloud, inside an archive, a connection file system, etc.) is fetched to a
    temporary file and passed (see below). A remote folder is out of scope.
  - **Refused in advance**: an item inside the Recycle Bin (a deleted file is not opened. The same
    notification as `E` / `X`, #1672), a row of a cross-aggregated list whose source file system cannot be
    resolved (the same notification as `E`), and an item of a shell namespace separate from the local
    entity (because it has no `open_read` to use for fetching. A toast).

##### Handling of Remote Files

Because an external diff tool can accept only an OS path, the remote side (one whose row's file system
resolved with `open_target` is not a local entity) is fetched to a temporary file and then passed. The
local side is passed as it is.

- **A file inside an encrypted archive** asks for the key, the same as copy (because the user explicitly
  started the extraction, #2187).
- **The fetch is done by a job** (`DiffFetchJob`, `op_type = FETCH_FOR_DIFF`, the Concurrent lane). This
  is so that network I/O is not done on the UI thread. The progress dialog and cancel ride on the same
  generic route as file verification, and since it changes nothing of the displayed entity, no
  re-enumeration is done (`GenericNoRefresh`).
- The **location** is `%TEMP%\nextfiler-diff\<pid>-<time>-<sequence>\{left,right}\<display name>`. A new
  directory is made for each comparison, and left and right are put in separate subdirectories (so files
  of the same name do not clobber each other when compared). The display name is kept for the heading of
  the diff tool and for syntax highlighting by extension, but since it comes from a virtual file system,
  only the last component is used, and characters that cannot be used, reserved device names and a
  trailing period are neutralized.
- The fetched file is made **read-only**. Because editing and saving the temporary file does not return
  the change to the original file, the diff tool is made to stop at the time of saving (WinMerge asks
  "Do you want to overwrite the read-only file?"). Whether the attribute is shown on screen depends on the
  tool, and WinMerge does not show it.
- The length of the command line is measured at the point the temporary path is decided (refusing after
  fetching would waste the time the user waited).
- When the fetch **succeeds**, the diff tool is launched. If it **fails or is canceled**, or if the
  **launch fails** after fetching (a mistake in `[diff] command`, etc.), the directory of that session is
  deleted (nothing was passed to the diff tool). The notification of the failure is done by the generic
  error display (a launch failure has the same display as external launch).
- **Cleanup**: It cannot be known when the diff tool closed (WinMerge may hand over to an existing process
  and end immediately), so it is not deleted right after the comparison. **Sessions older than 24 hours
  are deleted at startup and every time a remote comparison is started** (a background thread). With
  startup alone, in resident operation (#1441) the "next startup" does not come while the process remains
  even after the window is closed. What could not be deleted (still open, etc.) is returned to read-only
  and tried again at the next opportunity. A session whose window was closed before the fetch completed is
  also deleted by this cleanup.

#### Calculate Folder Size

- **Behavior**: Finds the total size of the selected items. For a folder, the contents are scanned
  recursively, and for a file, the size the list holds is added as it is (it answers "how many bytes do
  the selected things come to together").
- **Trigger**: "Tools > Calculate Folder Size" in the menu bar and the command palette. It has no default
  key assignment.
- **Details**:
  - The result appears in 2 places. The **status bar** shows the total of all targets, and the **Size
    column** shows the value of each target. The value in the column is tied to the row, so it remains
    even when the cursor is moved, and several folders can be measured in turn and compared (the Size
    column of a folder row normally stays ` <dir>`). The value in the column disappears on re-enumeration
    (`F5`, completion of a file operation).
  - The scan runs on the Concurrent lane of `JobManager`. **No progress dialog is shown** — to avoid a
    dialog opening and closing every time this on-demand operation is pressed casually; the intermediate
    progress appears in the status bar as "Folder size calculating... <total so far>".
  - **Navigation and recalculation cause the interruption.** Moving to another place stops the scan and
    also clears the display (if the total of the previous place remained at the destination, it would look
    like a number for the place you are in). Starting the calculation again also discards the previous
    calculation. When interrupted, no total is left — because a number from partway through would remain
    in the guise of the final value.
  - **It is not limited to local.** Every file system that has `list_directory` (local / inside an
    archive / cloud / SFTP / FTP / WebDAV) is a target.
  - **It does not descend into a name-surrogate reparse point (junction / symbolic link).** Following it
    would make the scan never end in a junction cycle (for example `C:\Users\...\Application Data`) and
    would also count the entity of the link target twice. However, **only the origin the user explicitly
    selected is descended into once, even if it is itself a reparse point** (answering 0 to "how many bytes
    are in this junction" is not an answer).
  - **A folder is not descended into by the same criterion as copy, sync and duplicate search (#2402)**
    (#2409). All folders that are reparse points other than tags whose contents can be read transparently
    (deduplication, WOF, Cloud Files) are skipped, and counted as grounds for "partly unreadable". If a
    DFS link (`0x8000000A`) were descended into, the DFS client would enumerate another share, and the
    contents outside the selected tree (another server or volume) would enter the total — as with a
    junction, the scan spreads beyond the link to outside the selected range (if the link target is also
    inside the tree, it is double counted). A folder that is not a name surrogate, such as HSM or ProjFS,
    is also on the side that is skipped (a real DFS and ProjFS are unmeasured; with a folder whose tag was
    synthesized, it was confirmed that descending makes the enumeration fail with 1920).
    - For this reason, **measuring the root of a DFS namespace (all children are DFS links) gives 0 bytes
      plus "partly unreadable"**, and since the result carries a qualification, it is not left in the
      persistent cache either. Measure the size of the share of the link target by selecting that DFS link
      itself (an explicitly selected origin is descended into).
  - **For a file, only a name surrogate (reparse tag `IsReparseTagNameSurrogate`: bit 29) is skipped**
    (#1481). A file is only counted and its contents are not read, so a reparse point that is not a name
    surrogate (AppExecLink, etc.) is counted as a normal item (an AppExecLink whose contents cannot be
    read is also counted as 0 bytes). A reparse point of a file system that has no tag (`0`) is skipped as
    a link, for both folders and files, as before. A cloud placeholder such as OneDrive does not look like
    a reparse point in this app's default placeholder-compatible mode, so it is counted regardless of this
    distinction (#2397. That tag `0x9000601A` is visible with pwsh / `fsutil` is because of the expose
    mode).
  - Even if there is an unreadable branch (permissions, communication loss) underneath, the scan continues
    and returns the total of what could be read. However, "partly unreadable" is attached to that result.
    The same applies when there is a skipped reparse point. This is because showing a small number without
    the qualification would look like a value that counted even the branches that could not be read.
  - Even if not a single target could be read, the results of the other targets are returned, and the
    Size column of the target that could not be read is left empty (writing `0` would look like "an empty
    folder").
  - **The calculated value also affects sorting.** When sorting by the Size column, the list is re-sorted
    on the spot when the calculation finishes, and the measured folder moves to the position of its real
    size. **A folder that has not been measured is still treated as 0 bytes**, and only the calculated rows
    line up by real size. The value is tied to the row, so measuring folders in turn grows the descending
    order. The ordering that puts `..` first and folders before files does not change (the same as
    Explorer; a folder never cuts in among the files).
  - The calculated value has **the same lifetime as the display of the Size column**. It disappears on
    re-enumeration (`F5`, completion of a file operation), and when the watcher reports that the contents
    of that folder changed, only that row's value is dropped (the total went stale the moment the contents
    changed, and this avoids the column being empty while the order alone asserts the old total).
  - The "Size" of group display collects folders into a dedicated group, so calculating does not change
    the group they belong to (the order within the group follows the real size as above).

#### Calculate Disk Usage

- **Behavior**: With the same scan as [Calculate Folder Size](#calculate-folder-size), finds the **total
  of the sizes occupied on disk** in addition to the total of the logical sizes, and shows them side by
  side in the status bar in the form "Folder size <logical> (<occupied> on disk)" (#1481). It corresponds
  to the distinction between `I` (the occupied total) and `Shift+I` (the plain total) of AFxW.
- **Trigger**: "Tools > Calculate Usage on Disk" in the menu bar and the command palette. It has no
  default key assignment.
- **Details**:
  - **It is a separate command because it is heavy.** For the occupied size, a handle is opened for each
    file with attributes only and `GetFileInformationByHandleEx(FileStandardInfo).AllocationSize` is read
    (about 70µs per file on a local SSD, about 3.5 times enumeration alone). The normal folder size
    calculation is still done with enumeration alone, as before.
  - The AllocationSize obtained by enumeration is not used. With WOF compression (CompactOS, etc.) it
    returns 0, and on one side of a hard link it stays at an old value (measurement). The value via the
    handle reflects all of NTFS compression, sparse, WOF compression and a cloud online-only file (0). An
    attributes-only open does not materialize a cloud placeholder.
  - **A hard link is counted only once.** Only for a file with a link count of 2 or more, `FileIdInfo`
    (volume serial + 128-bit FileId) is taken, and the same entity is combined into one across all the
    selected targets. The number removed is added as "excluding N duplicate hard links". The total of the
    logical sizes counts per name (the plain total as before).
  - A file whose occupancy could not be obtained (cannot be opened, disappeared) is substituted with the
    logical size, and "partly unreadable" is attached to the result. This substitution does not affect the
    completeness of the logical size, so recording into the persistent cache (#1415) is done under the same
    condition as the normal calculation.
  - What goes into the Size column and the cache is still the **logical size** (only the total of the
    occupancy is shown in the status bar).
  - **Effective only for local (the current is a physical folder).** In the cloud, inside an archive and
    on a connection file system, there is no entity to ask for the occupancy.
  - It agrees with "Size on disk" of Properties (Explorer) except for the point that a hard link is counted
    only once and the handling of a tiny file that fits in the MFT (Explorer gives 0, this gives a few
    bytes).
  - The rules of interruption, the lifetime of the display, and showing only in the pane / tab it was
    submitted from are the same as the normal calculation.

#### File Type Summary

- **Behavior**: Counts the current list (the selected items, if there is a selection) **by extension**,
  and shows the count, the total size and the proportion of the size in a read-only dialog.
- **Trigger**: "Tools > File Type Summary..." in the menu bar and the command palette. It has no default
  key assignment.
- **Details**:
  - **It only folds the already-enumerated items and does no I/O at all.** The amount scanned is the
    number of displayed items, so it finishes synchronously on the UI thread and needs neither a job nor
    progress. It does not even call `list_directory`, so it appears the same way on any file system that
    can show a list (local / inside an archive / cloud / connection file system / search results).
  - **What is counted is the displayed rows after the filter is applied** (hidden items are not counted
    during the instant filter). This is so as not to disagree with the count in the status bar, and the
    question of this feature is "the breakdown of what is visible now".
  - **`..` is not counted** (it enters neither the count nor the size). It is the same rule as the
    selection summary of the status bar, and `..` is not a content of the place you are in.
  - **Folders are put together in 1 row, and their size is not counted.** The `size` of a folder that the
    list holds is the folder's own value (0 on many file systems), and adding it would make it look like
    "all folders are empty". `—` is shown in the Size and proportion columns, and "contents are not
    counted" is also added to the summary row below. Counting down to the contents is the role of
    [Calculate Folder Size](#calculate-folder-size).
  - **The extension is taken from the real name (`FileItem::name`), and case is folded.** If taken from
    the path, the extension disappears entirely on a flat-ID file system such as Google Drive / Box (the
    same reason as #650 / #865). If `.JPG` and `.jpg` were shown in separate rows, the same kind would be
    split in 2 places and the total could not be read. Things without an extension, such as `README` and
    `.gitignore`, are gathered into 1 row of "No extension" (a leading dot is not a separator).
  - The **Group column** (Executable / Image / Audio / Video / Document / Archive) is looked up from **the
    same table** (`FileTypeGroup`) as the per-extension coloring (#865) and the `type=` of search (#650).
    The cell of an extension not in the table is empty, and it is not written "Other" — that would look as
    if it had been classified, but in fact it is merely not in the table.
  - **The order is fixed**: the folder row first, then size descending → count descending → lexicographic
    order of the extension. The folder goes first to match the order of the list (folders first), and it
    also avoids a row whose size is not counted sinking to the bottom of the size-descending order and
    reading as "the folder is 0 bytes".
  - **The target is switched with the "Selected items only" check.** When there are checked items, the
    summary is made from them, and if there are none, the checkbox is disabled. The selection here is the
    same **check set** as in the other commands (what enters with `Space` / `Ctrl`- and `Shift`-click).
    **The highlight is not counted** — it is effectively a cursor that moves to the first row each time the
    list is replaced and to the cursor row with the arrows, so counting it would make "Selected items only"
    by default a table of only the 1 cursor row, with not a single item chosen with `Space` in it. The
    fallback of `Pane::get_selected_file_items`, "if the check is empty, the 1 focused row", is not
    brought in — it is a rule for deciding one target of an operation, not the target of the aggregation of
    a breakdown (the "N selected" of the status bar shows the number of operation targets, so it counts by
    the same rule including the fallback, #2424).
  - **Both aggregations are fixed before opening.** Switching only swaps the display and does not recount.
    Navigation and auto update are delivered even during a modal, so recounting could count a different
    place. For the same reason, the aggregation itself is also carried in the post
    (`ModalDialogKind::FileTypeSummary`).
  - **If there is nothing at all to count, no dialog is shown**, and a toast is returned (showing an empty
    table would make it an operation that only closes). It is the same judgment as file verification and
    duplicate file search.

#### Export File List

- **Behavior**: Writes the current list (only the checked items, if there are any) out to a CSV / TSV
  file. It is intended for taking a list out to Excel and the like, as in inventory, auditing and delivery
  lists (#1366).
- **Trigger**: "Tools > Export File List..." in the menu bar and the command palette (`export-list`). It
  has no default key assignment.
- **Details**:
  - **The target is the check set, or all displayed rows if there is none** (the visible rows after the
    filter is applied, in display order). The highlight (the cursor row) is not counted — for the same
    reason as [File Type Summary](#file-type-summary): counting it would make a file with only the 1
    cursor row when pressed with nothing chosen. `..` is not written out. If there is not a single target,
    no dialog is shown and a toast is returned. **The target is fixed at the moment of pressing** (even if
    the list is re-enumerated while the dialog is shown, what is written out is the rows at the time of
    pressing).
  - **It can also be called from a list of search results.** The rows come out with the real path of the
    item that hit the search (however, the contents of subfolders cannot be included; see below). It can
    also be written out from a cross-aggregated list (pinned, tags) and from a section list such as
    drives.
  - What is chosen in the options dialog: the format (CSV / TSV), whether to have a UTF-8 BOM (on by
    default, because Excel misreads UTF-8 without a BOM as Shift_JIS), the columns to output (Name / Path /
    Extension / Size / Date modified / Date created / Attributes; the default is Name, Path, Size and Date
    modified), and whether to include the contents of subfolders too. The chosen settings are not saved,
    and each time it starts from the defaults. Then the destination is chosen in the save dialog (the
    default name is `filelist-YYYYMMDD-HHMMSS.csv`; the confirmation to overwrite an existing file is shown
    by the OS).
  - **How values are written**: The size is in bytes (without digit grouping), and blank for a folder (the
    size of a folder that the list holds is the folder's own value, not the total of its contents). The
    date-time is `YYYY-MM-DD HH:MM:SS` in local time, and blank for a file system that does not have it
    (such as the created date-time on S3). The extension is taken from the name, and blank for a folder.
    The attributes are the sequence of `R` (read-only), `H` (hidden), `S` (system) and `A` (archive). The
    path has the same display form as [Copy Full Path](#copy-full-path) (a real path for local, a
    canonical URL for inside an archive and for SFTP / FTP / S3, and a URL openable in a browser for the
    cloud and WebDAV).
  - **File format**: The first row is the column headings (shown in the display language). The line end is
    CRLF. Only a value that contains the delimiter (`,` for CSV, a tab for TSV), `"` or a line break is
    enclosed in `"`, and `"` is doubled to `""` (RFC 4180). A name that starts with `=` and the like is
    **not rewritten** either (because it would change the file name itself).
  - **Including the contents of subfolders** lines up the contents under each folder row right after that
    row, depth first (the same level in name order). The path of a row underneath is also made **from that
    item itself** by the same rule as above (the name is not inherited onto the parent's path — the display
    path of Google Drive / Box is a URL of an ID, and inheriting would make a string that points
    nowhere). It does not descend into junctions or symbolic links. A folder that could not be read is
    skipped and the writing continues, and the completion toast reports the number skipped (its contents
    are not included).
    - A cross-aggregated list and a section list (drives, cloud, WSL, etc.) look up the file system to
      descend into for each item. If even one cannot be looked up, it cannot be chosen, and the reason is
      attached (descending only into those that could be looked up would silently leave out the contents
      of just some folders).
    - **It cannot be chosen in search results.** The rows are originally a collection of what was hit by
      recursively scanning underneath, and the rows hit under a folder also line up, so descending would
      show the same item twice.
    - It cannot be chosen either when there is no folder among the targets.
  - **The writing is done by a job (the Concurrent lane) whether or not it is recursive** (with progress
    and cancel). This is because, if the destination is a NAS, it could stall the UI thread. It writes to
    a temporary file in the same folder and then replaces, so a broken output is not left by cancel or
    failure. On completion, a toast reports the number of items written.

#### Find Duplicate Files

- **Behavior**: Recursively scans underneath the specified folders and lists the files whose **contents
  are identical** as groups. A file chosen from the result can be handed to the normal delete.
- **Trigger**: "Tools > Find Duplicate Files..." in the menu bar and the command palette. It has no
  default key assignment.
- **Details**:
  - Before the scan, an **options dialog** is shown, asking how to search and how to narrow down (#1466).
    If canceled, nothing is scanned. The chosen way of searching and narrowing becomes the initial value
    the next time it is opened (within the session only; not saved to config. The same treatment as the
    conditions of [Mark by folder comparison](#mark-by-folder-comparison)).
  - There are 2 ways of searching:
    - **Find all duplicates**: The origin is **all the selected folders**. "Selected" here is the same as
      in the other commands and refers to the **marked (checked) items**, or if there is no mark, the
      **item at the cursor position** (if the cursor is on a folder, that folder). If there is no selected
      folder, the current folder. `..` is dropped (the item `..` has the folder's parent itself as its
      path, so letting it through would scan outside the current). The location column of the result
      becomes `origin name/relative path` when there are 2 or more origins (to tell which origin it is
      under). When folders of the same name in different places were selected (a list of search results,
      etc.), the colliding origin names are made full paths.
    - **A "duplicate of itself" group is not made, in 3 steps** (the output is deletion, so grouping the
      same entity would make "select all but the first" → delete erase the only entity. Missing one is
      allowed, but a false positive is not produced):
      1. **Deduplicate the candidates by path.** With nested origins (such as when both a parent and a
         child are selected), the same file is found twice, but this makes it 1. A path is unique for each
         file even on an ID-based cloud file system, so this judgment does not depend on the file system.
      2. **When there are 2 or more origins, a folder that is a link (a junction or a directory symbolic
         link) is not made an origin.** If both `A` and a junction `J` pointing to `A` are selected,
         `A\x` and `J\x`, whose paths differ, would be grouped as the same entity. If, as a result of
         removing, there are 0 origins, the current folder is used. The display of the origins in the
         confirmation dialog is the list after removal. When only one is selected, it is followed as
         before.
      3. **At the final stage of a group whose content match is confirmed, members with the same entity ID
         are folded into 1.** It picks up aliases that cannot be told apart by comparing paths — where the
         origin of the opposite pane goes through a junction (`C:\link` → `C:\data`), a drive assignment
         and a UNC path (`Z:\` and `\\nas\share`), and a hard link. The ID is the volume serial number and
         FileId of the local file system (those of the entity at the end of the followed link). After
         folding, the condition for the group to hold (2 or more members; in reference mode, containing
         the reference and also something other than the reference) is judged again, and if it is not
         satisfied the group is discarded. The first one wins, and if it is the same entity as the
         reference, the reference is kept. **For a file system that cannot obtain an ID (the cloud, etc.),
         or when obtaining it failed, no folding is done and it relies only on the path comparison (1).**
         It is looked up only for confirmed groups, so the I/O is small.
    - **Find duplicates of the selected file** (reference file mode): Takes the file selected in the own
      pane as the **reference** and looks for files with the same contents **under the current folder of
      the opposite pane**. The reference and the search destination may be on different file systems
      (each file is read on its own file system). What is reported is only the **groups that contain the
      reference and also something other than the reference**, and groups of sizes unrelated to the
      reference are not read by even 1 byte. A file at the search destination that hits the same path as
      the reference is excluded from the candidates regardless of the file system (to prevent the
      reference from being grouped with itself. It leans toward the safe-side miss). An alias whose entity
      is the same even though the path differs is folded by step 3 above (the entity ID). **A link (a
      symbolic link, a junction, etc.) is not made the reference** (grouping a link with an entity and
      deleting the entity would leave the link dangling. The same rule as the scan not following links
      underneath). It cannot be chosen when no file is selected, when it is not 2 panes, or when either
      pane is a list that is not an entity folder (search results, etc.).
  - The **narrowing** has the same notation as search (`*.jpg;*.png size:>1MB after:2024-01-01
    attr:hidden`, etc. How a name is read is the same as [Instant filter](#instant-filter)), and is applied
    **only to the files found by the scan**. Folders are descended into without narrowing, and it is not
    applied to the reference file. Conditions that read the contents, follow subfolders, refer to tags or
    specify the search range (`content:` / `empty:` / `tag:` / `in:` / `exclude:`), a regular expression
    that cannot be parsed, and **conditions whose value cannot be read** (`size:big` / `after:tomorrow` /
    `type:`, etc. They do not remain as conditions, so they are not even listed among the dropped tokens,
    and without checking they would silently drop out) are rejected at the time of OK and the dialog is not
    closed — silently ignoring them would make the narrowing ineffective, the scan would spread, and the
    deletion candidates would increase.
  - The judgment is a staged comparison of **size → hash of the first 64 KiB → hash of the whole**
    (SHA-256), and only the groups that matched at the previous stage advance to the next. **A file whose
    size is unique is not read by even 1 byte.** If they differ at the first block, the whole is not read.
    The name, extension and modified date-time are not used for the judgment (the modified date-time is
    used only for matching the cache below).
  - If a file is shorter than the first block, its hash is already the whole hash, so the last stage is
    skipped. "A value from reading only the beginning" and "a value from reading to the end" are **treated
    as different things** (treating them as the same would report a match of the beginning as a match of
    the contents).
  - **The contents of a group reported as duplicates are the same** (because the final judgment is the
    whole hash; however, under the premise of the cache in the next item). Conversely, if the size on the
    list is off from the entity (changed after the list was taken, or the cloud returned an estimate), that
    group can be missed. The output of this feature is deletion, so the safe side is the miss.
  - **Hashes are cached within the window** (#2565). When the scan is repeated in the same window, the hash
    computed last time is used without reading again. It is used **only when the file system instance and
    the path are the same and both the size and the modified date-time on the list match last time**, and
    it is not used for a file system that has no modified date-time (inside an archive, each archive is a
    separate file system, so the same relative path of a different archive is not mistaken for it). The
    hash of the first block and the hash of the whole are held as different things (a value of only the
    beginning is not used as the whole). A file that could not be read is not recorded. **It is not used
    for the reference file** (the size and date-time of the reference are the values of the pane's list at
    the time the dialog was opened and have not been re-scanned. If the list is old, then even though the
    date-time has actually changed, it would hit with the old value and show a file with the same contents
    as the old contents of the reference as a duplicate of the reference). The cache disappears when the
    window is closed and is not saved to disk. **Premise: a file whose contents alone changed while
    keeping its size and modified date-time is judged by the previous contents** (the same premise as
    [Synchronize folders](#synchronize-folders) deciding "changed or not" by the modified date-time without
    reading the contents). However, the sync is a comparison of newer/older with a tolerance, whereas this
    is a judgment of sameness by exact match of the date-time. On a file system with coarse date-time
    granularity (the 2-second step of FAT/exFAT, SFTP and S3 in seconds, etc.), the premise also breaks
    for a file rewritten with the same size within the same granularity. When this premise may break, such
    as right after the contents were rewritten with a tool that writes the date-time back, reopen the
    window before scanning.
  - Files of 0 bytes are also reported as duplicates of each other (because the contents are the same; the
    amount read is zero).
  - Symbolic links / junctions are out of scope for both files and folders. For a folder, the scan would
    never end due to a junction cycle, and a file is not an independent duplicate (deleting it frees no
    capacity, and if you take the entity side as the "duplicate" and delete it, the referent breaks). The
    judgment is made by **both the attribute bit and the item kind** — only the local file system sets
    `FILE_ATTRIBUTE_REPARSE_POINT`, and SFTP / FTP represent a link by the kind alone, so looking at the
    attribute alone would line up a link on the server in the same group as the entity. The count is added
    to the result. Of the reparse points that are not name surrogates, a deduplicated file is an entity,
    so it is made a candidate, and a DFS link, an AppExecLink, etc. are likewise out of scope (the same
    rule as [Copy](#copy), #2402).
  - For a format that cannot be read sequentially (RAR), only the beginning of an entry over the limit
    cannot be extracted. In that case, **the first-block comparison is skipped for that size group only,
    and everyone is compared by the whole hash**. Even if only 1 were made a whole hash, its key would
    disagree with the counterpart that has a first-block hash, and they could not meet even with the same
    contents. Because it is distinguished from being unreadable, it is not counted in "could not be read".
  - Even if there are folders / files that could not be read, the scan continues, and the count is added to
    the result. **Even with 0 duplicates, if there was anything that could not be read, it does not say
    "none were found"** (the scan is incomplete by that amount, and it has not been confirmed that they
    are not duplicates).
  - The scan runs on the Concurrent lane of `JobManager` and can be canceled in the progress dialog.
    During enumeration the total is unknown, so "calculating" is shown, and when it enters the hash stage,
    the transfer speed and the remaining time appear. **When canceled, no result is shown** (showing a
    list from partway through would let the user delete while overlooking counterparts in places not yet
    examined).
  - The result dialog lines up "Name / Location / Size" for each group. The **location is the path
    relative to the scan origin** (blank directly under the origin), the same convention as the location
    column of search results (#653). It is not derived from the real path because on an ID-based cloud
    file system (`gdrive://{id}`) all rows would become the same string, and the column's role of telling
    files of the same name apart would be lost. **The selected files are the deletion targets**, and
    "Select all but the first of each group" can mechanically select them together (this operation never
    leads to a selection in which everything is erased). The deletion goes through the normal delete route
    as it is, so the confirmation dialog, the Recycle Bin and Undo work.
  - In the result of reference file mode, the reference is lined up at the head of each group, and a
    "(reference)" mark is attached to the location column. **The reference row cannot be selected and does
    not become a deletion target** (a change of selection is refused, and it is also removed at the stage
    of assembling the deletion targets). The button becomes "Select all but the reference" and selects
    everything other than the reference in each group. The deletion is issued to the file system of the
    search destination (the opposite pane).
  - **It is not limited to local.** Every file system that can enumerate and read is a target.

#### Undo

- **Behavior**: Undoes the file operation (copy / move / delete / rename, etc.) that completed most
  recently and returns to the original state. The default key is `Ctrl+Z` (#2587; the bare `Z` was
  removed in #2586).
- **Details**:
  - The history has multiple levels, and repeating Undo undoes in order from the newest.
  - Not every operation can be undone. For the judgment of reversibility and the conditions under which
    Undo is impossible, see [undo_redo.md](../../architecture/undo_redo.md).
  - Permanent deletion (`Shift+Delete` / `Ctrl+D`; moved from `Shift+D` in #2585) cannot be undone.
    However, **only a record is added to the history**, so an Undo right after says "Cannot be undone",
    and it never undoes the operation before it. [Permanent deletion of an item in the Recycle
    Bin](#delete-permanently) and [Empty Recycle Bin](#empty-recycle-bin) are treated the same way, but there
    **nothing is added only when the shell confirmation was canceled** (because no entity was lost).
  - **Undo only an operation in the middle** (`undo-history`, #1463): The Edit menu "Undo History…" (the
    command palette's `undo-history`; it has no default key assignment) lines up the history from newest
    with "Time / Operation / Target / Location / Status", and undoes only the chosen operation while
    leaving the newer operations (multiple selection is possible). For the handling of a level that
    depends on other operations and the flow of execution, see ["The Undo history and arbitrary selection
    Undo" in undo_redo.md](../../architecture/undo_redo.md#the-undo-history-and-arbitrary-selection-undo-1463).

#### Redo

- **Behavior**: Executes again an operation that was returned by [Undo](#undo). The default key is
  `Ctrl+Y` (#2587).
- **Details**: Redoes in the reverse of the order undone. When a new file operation is performed, the Redo
  history is discarded.

#### Open in Viewer

- **Behavior**: Opens the focused file with the **view-only application (viewer)** registered in the
  settings.
- **Trigger**: `V` and the command palette.
- **Details**:
  - It is a frame independent of both [Execute](#execute) (`X`), which follows the Windows
    association, and [Edit](#edit) (`E`), which uses the edit verb.
  - The registration is "External apps > Viewer" in the settings dialog, or `[viewer]` of `config.toml`.
    The value is the **prefix** of a command line, and the path of the file to open is appended to the end
    in quotes. Arguments can also be written in the prefix (`"C:\Program Files\…\app.exe" -readonly`).
  - **The application to open with is decided by the name of the target** (#1384). `[[viewer.rules]]` is
    looked at **from the top**, the app is launched with the prefix of the first row that matches, and if
    none matches it falls back to `[viewer] command`. The way of writing a pattern is the same as
    [Instant filter](#instant-filter), and multiple `;`-separated masks are looked at as OR (a spelling
    that contains no `*` / `?` is a partial match, and writing `m/…/` makes it a regular expression). For
    details, see [section 1.6 of the configuration spec](configuration.md#16-viewer-viewer).
  - **If 2 or more applications are written in a matching row, a menu to choose which to open with
    appears** (#1919). It has exactly the same meaning as on the [Execute](#execute) (`X`) side, and
    even if the container (`[viewer]` or `[[open_rules]]`) differs, the way of reading a row is one. The
    fallback (`[viewer] command`) can be written as only 1 entry, so when no row matches, the menu does
    not appear.
  - The target is only **the 1 item with the cursor in the active pane**. A checked multiple selection is
    not a target (it is a tool for looking at 1 file, and opening 10 in separate processes at once is
    close to an accident). Even when the tree has focus, the target is the cursor row of the active pane,
    not the selected node of the tree (which is always a folder).
  - Whereas [Edit](#edit) (`E`) became compatible with multiple selection in #1490, **this one is left
    as it is**. An editor is a tool that handles multiple files in 1 window, but a viewer is not. Even
    after the dispatch by extension was introduced in #1384, the target remains 1 item.
  - The launch calls `CreateProcessW` directly (`ShellExecuteW` can return a success value even on
    failure, so a typo in the registration could not be returned to the user).
  - In the following cases, it does not launch and the reason is shown in a toast (it is not left
    unresponsive). **A separate wording is used for each reason** — the place to go to fix it differs, so
    folding them together would give guidance that differs from the facts.
    - No viewer is registered (neither a dispatch rule nor `command` exists)
    - The target is a folder
    - The target is not a local entity file (cloud / archive / pseudo file system / Recycle Bin). This is
      because there is no OS file system path that can be handed to an external process. The judgment is
      a **separate condition** from [Open Terminal Here](#open-terminal-here) / [Create
      Shortcut](#create-shortcut): those look at "whether the current can be a write destination",
      whereas this looks at "whether the item of the list can be handed to the outside as it is"
    - There are dispatch rules but no row matches the name of the target, and `[viewer] command` is also
      not registered (#1384)
    - The assembled command line exceeds the `CreateProcessW` limit of 32,767 characters. The judgment is
      made on **the assembled result**, for each launch, and if it exceeds, no launch is attempted (the
      same convention as #1490. Attempting it would give a different wording that reads as "the registered
      app is bad")
  - The refusal conditions are checked **before the resolution of the dispatch**. Returning "No row
    matches" for a folder or a non-local item would be wrongly read as meaning the pattern is what to fix.
  - A hit row of a search result location (`search://`) **launches**. The current itself has no entity,
    but the item is a real local file. It does not launch in a search whose base is the cloud or a
    connection file system (SFTP / FTP / WebDAV / S3)
  - When the list is empty and there is no focused row, it does nothing without even a warning.

#### Create Multiple Files

- **Behavior**: Creates files with sequentially numbered names together in the current folder, from a
  template (or an empty file). The command name is `bulk-create` (aliases `new-files` / `bulk-new` /
  `filenewex`).
- **Trigger**: "File > Create Multiple Files..." in the menu bar, the end of the "New" submenu of the
  right-click on the list, and the command palette. It has no default key assignment.
- **Details**:
  - The dialog inputs are the type, prefix, suffix, start value, digits, count and extension.
    - The head of the type is "Empty file", followed by the same ShellNew templates as [New from
      Template](#new-from-template) (`Command` / `Handler` types are out of scope).
    - The name is "prefix + zero-padded number + suffix + extension". The digits is the minimum number of
      digits of the zero padding (0 to 32), and an overflowing number is not truncated. The count is 1 to
      1000.
    - The extension is fixed when a template is chosen, and entered for an empty file.
    - The defaults are: prefix = the same default name as New from Template + a space, start value 1,
      digits 2, count 10.
  - The preview lines up each name and its status (Create / Already exists / Invalid name). The check
    against existing items is done against all the items of the list before filtering, case-insensitively,
    and does no I/O. An invalid name is one that cannot become a Windows file name (characters that cannot
    be used, reserved device names, a trailing dot or space, a name that is too long). **OK cannot be
    pressed if even 1 row is anything other than "Create".**
  - The execution is done by a job (`CreateFilesFromTemplateJob`, op `CREATE_FILES_FROM_TEMPLATE`, the
    Exclusive lane). A name of the same name that appeared after the preview (a hidden file not shown on
    the list, etc.) is not overwritten; only that item is made a failure and the rest continue. The
    completion toast reports the number created, and if there was a failure, the first failed name and
    reason are added.
  - The operation that created them can be returned with a single [Undo](#undo) (only what could be
    created is sent to the Recycle Bin). Redo recreates them with the same names and the same contents,
    and a name that is already taken is made a failure for that item only. When Undo / Redo was completed
    only partly, the record is split into the completed part and the rest.
  - **It can be executed only when a local physical folder is open** (the same judgment as New from
    Template). Otherwise the menu is grayed out, and even if called from a key or the command palette, it
    is refused with the toast "Multiple files can only be created in local folders".

#### Create Shortcut

- **Behavior**: Creates a Windows shortcut (`.lnk`) pointing to the selected item in the current
  directory.
- **Trigger**: The "File" menu of the menu bar, the context menu of the list, and the command palette
  (`create-shortcut` / `link`, etc.). It has no default key assignment.
- **Details**:
  - The name created is "`<original name> - Shortcut.lnk`", the same as Explorer, and the original
    extension remains as a part of the name.
  - When a `.lnk` of the same name already exists, and when names of the same name collide in a multiple
    selection, it is avoided with the sequence " (2)", " (3)"….
  - With a multiple selection, as many as selected are created. `..` (the parent directory) is not a
    target.
  - The generation is done with `IShellLinkW` + `IPersistFile`, and the parent folder of the link target
    is set as the working directory.
  - The operation that created them can be [undone](#undo) (the generated `.lnk` is deleted).
  - **It can be executed only when a local folder is open.** In the cloud / archive / pseudo folder (the
    pinned list, etc.) it is grayed out and does not appear in the context menu either. The link target of
    a `.lnk` is limited to a local real path, so items in the cloud or inside an archive are also out of
    scope.
- **Related**: With drag and drop while holding `Ctrl+Shift`, a shortcut can also be created in any folder
  with the same naming rule.

#### Copy to Clipboard

- **Behavior**: Puts the selected items on the Windows clipboard so they can be handed to other
  applications such as Explorer.
- **Trigger**: "Edit > Copy to Clipboard" in the menu bar, the context menu of the file list, and the
  command palette. The default key is `Ctrl+C` (#2587; when the tree has focus, the node chosen in the
  tree is the target). When the address bar, the preview or an input field has focus, the default
  behavior of EDIT (copying text) works and this binding has no effect.
- **Details**:
  - [Copy](#copy) (`C`) is the command that executes a transfer between panes, and this is a separate
    command that **only puts on the clipboard**.
  - A local selection is put on as a shell-made data object (`CF_HDROP` with an entity).
  - A cloud / archive selection is put on as a custom data object with delayed rendering. The contents are
    taken out at the time the paste side requests them, so the copy operation itself finishes immediately.
  - For a selection that contains folders, **the list of items to hand over (the recursive enumeration
    underneath) is also prepared in the background** (#1521). The wait for the enumeration happens when the
    paste side requests the list, and what waits is that application's thread. Therefore it does not
    freeze at the moment of the copy, and only when the enumeration fails does a warning toast appear
    afterwards.
  - For a selection that cannot be made into either format, such as a pseudo folder (the pinned list, the
    drive list, etc.), a warning toast is shown and nothing is done.

#### Cut to Clipboard

- **Behavior**: Puts the selected items on the clipboard and instructs the paste side to "move".
- **Trigger**: The same as [Copy to Clipboard](#copy-to-clipboard). The default key is `Ctrl+X`
  (#2587; the target is the same as `Ctrl+C`).
- **Details**:
  - In addition to the copy, `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` is attached, and the cut items
    are displayed dimmed on the list (the same look as Explorer).
  - It is **limited to the local file system.** A cloud / archive selection shows a warning toast and does
    nothing (with delayed rendering, neither the number of pastes nor the point in time is fixed, and the
    trigger for deleting the source cannot be defined).

#### Paste from Clipboard

- **Behavior**: Pastes the files on the Windows clipboard into the current of the active pane.
- **Trigger**: "Edit > Paste from Clipboard" in the menu bar, the context menu of the **blank area** of
  the file list, and the command palette. The default key is `Ctrl+V` (#2587). The destination is the
  current of the active pane (the same as the menu), whether the tree or the list has focus.
- **Details**:
  - Whether it becomes a copy or a move is decided not by a modifier key but by the
    `CFSTR_PREFERREDDROPEFFECT` specified by the application that did the cut.
  - The paste destination is always the current of the active pane. A cloud is also fine if it is
    writable, and it cannot be executed in a [read-only location](#read-only-locations) or in a search
    result location that has no entity (the menu item is grayed out, and when called from a key
    assignment, a warning toast is returned).
  - It divides into 4 routes according to the contents of the clipboard. Cloud / archive data that this
    app put on is transferred directly without going through delayed rendering, `CF_HDROP` is transferred
    with the local path as the source, and a virtual file of another application (an Outlook attachment,
    etc.) is materialized into a temporary directory and then transferred. The 4th is **Smart Paste**
    (#1367), which is written in the item below.
  - **Smart Paste**: **Only when the clipboard has no file format at all (`CF_HDROP` / own virtual data /
    `FileGroupDescriptor`)**, a new file is created from text or an image (the merge point is `paste_to`).
    If there is even one file format, the conventional 3 routes take priority. Also when `CF_HDROP` is
    present but could not be taken out (another application is holding it, etc.), it does not proceed to
    text and returns with the warning toast "Failed to fetch the data to paste" (to avoid, with an
    application that puts a file and the text of its name side by side, becoming a `.txt` when a file was
    meant to be pasted). When a text format exists but was empty, it also returns with the same toast.
    - The priority is **text, then image**. Text becomes a `.txt` of UTF-8, without a BOM, with line
      breaks left as they are without conversion, and it is not created for an empty string.
    - For an image, if there is the registered format `"PNG"`, its byte sequence (after validating the PNG
      signature and truncating the surplus of the allocation at the end of `IEND`) becomes a `.png` as it
      is. If not, `CF_DIB` (24 / 32bpp `BI_RGB`, and 32bpp `BI_BITFIELDS` with the standard masks) is
      converted to PNG. With 32bpp and all alpha 0, it is treated as opaque (if the header explicitly
      specifies an alpha mask, it is left transparent). Other formats are returned with the warning toast
      "This image format cannot be pasted". The conversion and the PNG encoding are done on the UI thread
      that pasted, so the number of pixels is capped at about 67 million (equivalent to an 8K square), and
      an image exceeding it is also refused with the same toast.
    - The name is decided by `[file_operations] paste_name_format` (strftime format, without extension,
      default `clip_%Y%m%d_%H%M%S`; [Settings](configuration.md#118-copy--move-behavior-file_operations)).
      An invalid format, and a result unusable as a file name (containing `:`, or empty), leave a warning
      log and use the default. If the same name exists, the sequence advances from `name (2).txt`.
    - The destination is **limited to a local physical folder.** When pasting to the current, the menu
      item is grayed out (`needs_paste`).
    - The creation is the same job and record as the Data of [New from
      Template](#new-from-template) (#884) (`CreateKind::FromTemplate`). [Undo](#undo) sends
      to the Recycle Bin, and Redo recreates with the same byte sequence. Therefore **the Undo history
      keeps holding the pasted contents** (pasting a large image many times leaves that much memory in the
      history). That the number of history entries has no upper limit is the same as for the other
      operations.
    - When the current is displayed, the cursor is moved to the created row (it does not enter in-place
      rename).
  - The completion of a move is reported to the application that did the cut after the success of the
    transfer job is confirmed. If reported right after submission, then even if it later fails or is
    canceled, the other party would remain told "move complete".
  - The actual transfer rides on the same job route as [Copy](#copy) / [Move](#move), so the progress
    dialog, the overwrite confirmation and the handling of [Undo](#undo) are also the same.

#### Paste into Selected Folder

- **Behavior**: Pastes the files on the Windows clipboard **into the subfolder** selected in the file
  list. That folder does not need to be opened.
- **Trigger**: "Edit > Paste into Selected Folder" in the menu bar, the context menu of the file list (the
  item appears only when the target is a single folder), and the command palette. **It has no default key
  assignment** (it can be assigned as `paste-into-folder` in `[keybindings]`).
- **Details**:
  - The difference from [Paste from Clipboard](#paste-from-clipboard) is **the destination only**.
    How copy / move is decided (`CFSTR_PREFERREDDROPEFFECT`), the dispatch to the 3 routes, the overwrite
    confirmation, [Undo](#undo) and the report of move completion all go through the same
    implementation.
  - For a clipboard with no file format and only text / an image, it becomes the route of [Smart
    Paste](#paste-from-clipboard). In that case the menu item is enabled only when the current is a
    local physical folder (grayed out in the cloud / archive / search results, etc.), and even so, if the
    destination is not a local physical folder, it returns at execution with the warning toast "Files can
    be created from text or images only in local folders". The cursor is not moved to the created row.
  - The target is only when **the selection of the file list is exactly 1 folder.** If there is no mark at
    all, the cursor row is the target (the same rule as [Delete](#delete) and others), and `..` is not a
    target. With a multiple selection or a file selection, the menu does not even show the item.
  - **It cannot be executed when the tree has focus.** The user's target at that time is a node of the
    tree, and executing it with the selection of the list would paste into a different place. When called
    from a key assignment, a warning toast is returned.
  - The file system of the destination is resolved not from the current but **from the selected row.**
    Therefore, if the hit row of a [search result](#search-mode) is a folder, it can be pasted into
    directly (the `search://` current has no entity, but what the row points to is an entity of the base
    file system). A row of the pinned list or the tag list is likewise pasted into the place of that row
    itself.
  - When the destination is a [read-only location](#read-only-locations), a warning toast is returned. In a
    place where the destination cannot be derived from the row (the Recycle Bin, a section heading such as
    `drives://`), it is reported with a **different wording** from the case where "choosing again would
    work" — guiding with "choose a folder" when a folder is selected would be a warning with a wrong
    reason.

#### Paste from Clipboard History

- **Behavior**: Chooses from a list a past generation that NextFiler's "Copy / Cut to Clipboard" recorded,
  puts that generation back on the clipboard, and then pastes it into the current.
- **Trigger**: "Edit > Paste from Clipboard History" in the menu bar, the context menu of the blank area
  of the file list, and the command palette. **It has no default key assignment** (it can be assigned as
  `clipboard-paste-history` in `[keybindings]`).
- **Details**:
  - What is recorded is only NextFiler's [Copy to Clipboard](#copy-to-clipboard) / [Cut to
    Clipboard](#cut-to-clipboard). Copies of other applications are not recorded.
  - It keeps `[file_operations] clipboard_history_size` generations from the newest (default 15; 0 means
    do not record; upper limit 100). Putting the same set back on moves it to the head, and the kind (copy
    / cut) becomes that of the latest operation.
  - When one is chosen, that generation is put back on the clipboard, and from then on it goes through the
    same route as [Paste from Clipboard](#paste-from-clipboard). The chosen generation remains on
    the clipboard, so it can also be pasted into Explorer.
  - A cut generation disappears from the history when the move is completed by a paste in NextFiler. A
    generation that was pasted into another application such as Explorer and moved remains, and choosing
    it makes the transfer fail with "not found".
  - If the number of generations is reduced in the settings, the old generations are discarded the next
    time a copy / cut is done or the list is opened.
  - In a place where it cannot be written ([read-only location](#read-only-locations), search results,
    etc.) it is grayed out and does not put it back either.
  - The history disappears when the app exits (it is not persisted). It is also grayed out when the
    history is empty.

#### Copy Full Path

- **Behavior**: Copies the full path of the selected items to the clipboard **as a string**.
- **Trigger**: The "Copy Path" submenu of the context menu, the "Edit" menu of the menu bar, and the
  command palette. **It has no default key assignment** (it used to be `V`, but yielded it to [Open in
  Viewer](#open-in-viewer)).
  `copy_path` can be assigned to any key in `[keybindings]` of `config.toml`.
- **Details**:
  - It is separate from [Copy to Clipboard](#copy-to-clipboard), which puts the entity of the file,
    and what it puts is text (`CF_UNICODETEXT`) only. Therefore there is no local-only restriction.
  - With a multiple selection, they are lined up separated by line breaks. A toast reports the number
    copied.
  - The representation of a virtual path such as the cloud / an archive is decided per file system (a URL
    openable in a browser, or a canonical URL that can be pasted back into the address bar).
  - For a connection file system, SFTP / FTP / S3 become a scheme URL such as `sftp://user@host:port/…`,
    and WebDAV becomes an http(s) URL openable in a browser. A row of search results has the same form
    (built from the base of the search).
  - When the tree has focus, the node selected in the tree is the target.

#### Copy Name

- **Behavior**: Copies only the name (extension included) of the selected items to the clipboard as a
  string.
- **Trigger**: The same entry points as [Copy Full Path](#copy-full-path). **It has no default key
  assignment** (it used to be `Shift+V`). It can be assigned with `copy_name` in `[keybindings]`.
- **Details**: The handling of a multiple selection is the same as Copy Full Path (separated by line
  breaks, a count toast).

#### Copy Folder Path

- **Behavior**: Copies the path of the folder the selected items belong to, to the clipboard as a string.
- **Trigger**: The "Copy Path" submenu of the context menu, the "Edit" menu of the menu bar, and the
  command palette. **It has no default key assignment** (it can be assigned as `copy-parent-path` in
  `[keybindings]`. Before #1530, the command name was not listed in the catalog and could not be
  assigned).
- **Details**: When all the targets are roots (with no parent) and not even 1 row can be made, nothing is
  done.

#### Copy with a Specified Path Format

- **Behavior**: With the same targets and the same arrangement as [Copy Full Path](#copy-full-path),
  copies to the clipboard **changing only the spelling.** There are 5 formats.

  | Command | Output |
  | --- | --- |
  | `copy-path-quoted` | `"C:\dir\a.txt"` (enclosed in double quotes) |
  | `copy-path-forward-slash` | `C:/dir/a.txt` |
  | `copy-path-double-backslash` | `C:\\dir\\a.txt` (for embedding in source code / JSON) |
  | `copy-path-extended` | `\\?\C:\dir\a.txt` / `\\?\UNC\server\share\a.txt` |
  | `copy-path-short` | `C:\PROGRA~1\a.txt` (8.3 short form) |

- **Trigger**: The "Copy Path" submenu of the context menu and the command palette. **It is not put in the
  "Edit" menu of the menu bar** (because 5 more items for the format variants would stretch the band
  vertically). It has no default key assignment, and can be assigned to the command names in the table
  above in `[keybindings]`.
- **Details**:
  - **The target is only the full path of the selected items.** Copy Name and Copy Folder Path have no
    format variants (a name is not a path, and there is little use for changing the format of a folder
    path).
  - **The replacement of the separator, `\\?\` and 8.3 apply only to local / UNC paths.** Changing the
    spelling of a cloud Web URL or a canonical URL of an archive would only make it unopenable at the paste
    destination, so the same representation as [Copy Full Path](#copy-full-path) is output as it is.
    **Rows are not dropped** — in a mixed selection, "only the items that cannot be put in that format
    silently disappear" does more harm, and the count toast would also disagree with the selection. The
    quotes alone are an exception: they are also needed for a URL containing spaces, so they are applied to
    every file system.
  - A quoted format does **not escape** an item whose name contains `"` (it cannot be created locally but
    can be in the cloud). The escaping rules for Windows command-line arguments differ by shell, and fixing
    on one would break in another shell.
  - The 8.3 form is looked up with `GetShortPathNameW`. **An item whose short name could not be looked up
    is output as the original path, and the count is reported in a toast.** Silently pasting a different
    format would have the user paste a string meant to be 8.3 into a place that accepts only 8.3. Note that
    on a volume where 8.3 generation is disabled, this API does not fail and returns the parts that need no
    shortening as they are (so it can become the same string as the input).
  - **The enabling condition of the menu is the same as [Copy Full Path](#copy-full-path)** (enabled if
    there is a target), and is not narrowed to "only for a local physical path." There is no ground to
    narrow it — the enabling condition looks at the current of the active pane, not the target (when the
    tree has focus it points elsewhere), and for 8.3 the very judgment of availability involves file I/O,
    and on an unreachable share merely opening the menu would stall the UI thread.

#### Copy Folder Structure (Relative Paths)

- **Behavior**: Copies **only the folders** underneath to the clipboard as multiple lines of relative
  paths (CRLF-separated, no trailing line break) (#1365). It is for pasting into the [Bulk
  Creation](#bulk-creation) field of New Folder to replicate the folder structure in another place.
- **Trigger**: The "Copy Path" submenu of the context menu and the command palette (`copy-dir-tree`). It
  has no default key assignment.
- **Target and base**:
  - If **folders are selected** in the list, they are the targets, and each row starts from the selected
    folder name (`Template`, `Template\sub`, `Template\sub\a` …). Selected files are ignored.
  - If there is no selection (the cursor is on `..` or the list is empty), **the whole underneath the
    current** is the target, and the row of the current itself is not output. For a list that has nothing
    underneath, such as search results, pinned and tags, there is no target.
  - If the selection is files only, a toast reports no target (it does not fall back to the whole
    current).
  - If the tree has focus, the selected node is the target and the rows start from the node name.
- **Details**:
  - The enumeration is done by a background job, depth first, in the order that ignores the case of names.
    A junction / symbolic link folder gets a row but is not descended into.
  - A relative path is made by joining the names followed with `\` (`\` regardless of the file system).
  - If there were folders that could not be read, it becomes a warning toast with that number added (the
    copied structure is incomplete).

#### Copy / Move to Bookmarked Folder

- **Behavior**: Chooses the destination from the [bookmarks](registered_folders.md) and copies / moves the
  selected items.
- **Trigger**: `Ctrl+K` (copy) / `Ctrl+M` (move) and the command palette.
- **Details**:
  - The list dialog of bookmarked folders opens with "Copy" / "Move" buttons, and the path chosen there
    becomes the destination. It does not need to be a 2-pane display.
  - When there is not even 1 bookmarked folder, a warning toast is shown and nothing is done.
  - A synthesized view without an entity, such as a search result or a tag list, cannot be chosen as a
    bookmarked folder (even if chosen it cannot be executed and returns with an error, #2256).
  - When the destination is the same as the current, nothing is done. From then on it is the same job
    route as [Copy](#copy) / [Move](#move), and the progress dialog, the overwrite confirmation and
    [Undo](#undo) also work the same.
  - It is a **command for when the list view has focus.** Pressing `Ctrl+K` / `Ctrl+M` with the tree
    having focus does nothing (`Ctrl`+letter does not fall back to the bare letter, so it does not become
    the normal copy / move of `C` / `M` either; moved from `Shift+C` / `Shift+M` in #2585). Also when
    executed from the command palette, the command runs after the focus returns to the list when the
    palette is closed, so the target is always the selection of the list.
  - The targets and the source file system are decided per item by the same rule as [Copy](#copy) /
    [Move](#move). The rows of a cross-aggregated list (`pinned://` / `tag://{id}`) are submitted with
    each row's real file system, and the current of the active pane (a section pseudo file system) is not
    used (#1545 / #2079).

#### Synchronize Folders

- **Behavior**: Takes the folder of the active pane as the sync source and the opposite pane as the sync
  destination, previews the differences, and then transfers them together.
- **Trigger**: "Edit > Synchronize Folders..." in the menu bar and the command palette. It has no default
  key assignment.
- **Details**:
  - It can be executed **only in 2-pane display.** In single-pane it reports with a toast and does
    nothing.
  - When either the sync source or the sync destination is **a list that is not an entity folder**, it
    does not even start the scan, reports with a toast and does nothing (#2256 / #2289). The targets are a
    synthesized view such as search results or a tag aggregation, a section heading (Home, Pinned, Tags,
    Drives, Cloud, WSL), a synthetic cloud root (the root of OneDrive / SharePoint, a SharePoint site, the
    root of each service), and the Recycle Bin. All of them are lists that line up entities located in
    other places, where nothing can be placed and whose underneath cannot be enumerated as the same place.
    If made the sync source, the copy would always fail while only the deletion of the mirror would take
    effect at the sync destination. The entities underneath them (a drive `C:\`, a WSL distribution, a
    real cloud folder) are out of scope for this and can be synchronized as usual.
  - A Shell namespace (This PC, Control Panel, a `shell:` location) is not scanned on either side, and is
    reported with a toast of different wording (#2297). Even if the list is a real folder (`shell:SendTo`,
    etc.), it can be neither read nor written from a list via the Shell, and if made the sync source the
    copy would always fail while only the deletion of the mirror would take effect. Even as the sync
    destination, it cannot be written to, so neither copy nor delete would hold, and it would only show a
    plan that cannot be executed. The Recycle Bin is handled as the lists in the previous item.
  - A combination where the sync source and the sync destination are the same place, or nested, does not
    even start the scan. This is because the mirror deletes items that exist "only at the sync
    destination", and if the sync destination is the parent of the sync source, it would erase the sync
    source itself.
  - It proceeds in 3 stages: scan → preview → execute. The scan and the execution are submitted as
    background jobs (with progress and cancel), so the UI does not freeze even with a deep folder.
  - The operation list is checked in the preview dialog before executing. There are 2 modes: **Update**
    (sends only what is not at the sync destination and what is newer at the sync source; the default) and
    **Mirror** (makes the sync destination identical to the sync source. It overwrites even if the sync
    destination is newer, and deletes items that exist only at the sync destination).
  - The list lines up **all the rows of differences found by the scan** in scan order, and for each row
    shows the action (→ Copy / → Overwrite / ← Copy / ← Overwrite / Delete / (nothing)) and the reason
    (Left only / Right only / Content differs / Size differs / Left is newer / Right is newer) (#1383).
    Rows not sent in Update mode (the right is newer, only on the right) also line up as "(nothing)". The
    execution order is independent of the list order and is always delete → copy.
  - **Per-row override** (#1383): "→ To right", "← To left", "Exclude" and "Default" can be applied to the
    selected rows (multiple allowed). A row whose action became different from the default gets `*`.
    - "← To left" copies the version of the sync destination to the sync source (if the sync source has
      the same name, it is overwritten). It can also be used for a row that exists only at the sync
      destination, and even in Mirror it brings it to the sync source without deleting it. **It cannot be
      used for a row that exists only at the sync source or a row of a different kind** (the former would
      mean deleting at the sync source, and the latter replacing the kind).
    - "→ To right" becomes a delete for a row that exists only at the sync destination (even in Update
      mode, it deletes if explicitly specified).
    - "Exclude" does nothing to that row.
    - Overrides are remembered by relative path, so they remain even if the mode is switched or the scan
      is redone with "Compare content" below.
    - The summary counts the right → left items separately (so that it can be read that the sync source
      will be rewritten).
  - **Ignore dates** (#1383): A difference of only newer/older is not treated as a difference, and the
    judgment is made by the size alone (and by the contents when the content comparison is enabled). It
    takes effect at the planning stage, so the scan is not redone.
  - **Compare content** (#1383): Compares the contents of a pair of files of the same name and size (the
    same SHA-256 staged comparison as the content comparison of the folder comparison mark). It takes
    effect at the scan stage, so switching it closes the preview and redoes the scan. A pair whose
    contents match is removed from the differences even if the dates differ (not transferred). Even if the
    size and date are the same, if the contents differ it becomes a transfer target as "Content differs".
    In Update mode, a pair whose sync destination is newer is protected (when ignoring dates it is not
    protected). A pair that could not be read is not treated as "different" and remains judged by date,
    and the count is shown in the summary.
  - The choices of Ignore dates and Compare content are remembered within the session like the mode (not
    saved to config) and become the initial values of the next scan and preview.
  - When there is not even 1 difference, **only for a scan that compared down to the contents**, a toast
    reports it and the preview is not opened. When there are zero differences in a scan without the content
    comparison, an empty preview (the run button is disabled) is opened — a file with the same date and
    size and only different contents does not appear as a difference without the content comparison, and
    "Compare content" can be chosen only from the preview (#1383). Also when there is a folder that could
    not be read, a file whose contents could not be read, or a link excluded from the sync targets, the
    preview is opened even if empty, to show the count.
  - A junction / symbolic link (a reparse point whose contents cannot be read transparently) is not
    descended into on either the left or the right side, is excluded from the sync targets, and the count
    is shown in the summary ("N link(s) skipped"). A right-side junction paired with a left real folder is
    the same and is not descended into (#2732; if descended into, the mirror would delete or write files at
    the link target — outside the sync destination). Something whose contents can be read transparently,
    like a deduplicated file, is synchronized as an entity.
  - Whether name matching is case-sensitive is decided from the capabilities of the file systems of both
    panes.
  - **Newer/older of the modified date-time is assigned only for a difference exceeding the tolerance**
    (`[file_operations]` `timestamp_tolerance_secs`; default 2 seconds; #1485). FAT/exFAT and the inside of
    an archive can hold date-times only in 2-second steps, and sub-seconds are also rounded in a round trip
    with the cloud, so with a strict comparison a file with the same contents would keep showing as "newer"
    permanently. The judgment goes through the same index as [Synchronize
    Folders](#synchronize-folders), so the same 2 folders never disagree between the mark and the sync
    preview.
  - Directories are compared by **existence only** (the size is always 0, and the modified date-time moves
    merely with the increase or decrease of the direct entries and does not mean the contents are newer). A
    difference of kind (one is a file, the other a directory) is treated as "not in the opposite pane".

#### Create Link

- **Behavior**: Creates a link (symbolic link / hard link / junction) pointing to the selected item in the
  destination folder entered, **with the same name as the source** (#1342).
- **Trigger**: The "File" menu of the menu bar, the context menu of the list (it appears only when the
  source is a local entity), and the command palette (`create-link` / `symlink` / `hardlink` / `junction`
  / `mklink`). It has no default key assignment (it can be assigned in `[keybindings]`).
- **Details**:
  - **The destination input dialog is always shown.** The initial value is the current folder of the
    opposite pane (the own current folder for 1 pane), and it has the same input field, history and
    bookmarked-folder completion as the destination input of [Copy](#copy). It does not follow
    `[confirmations] ask_transfer_destination` — because there is a row to choose the type.
  - The "Type" of the dialog has 2 choices:
    - **Symbolic link** — Can be created for both files and folders. On Windows, creation requires a
      privilege, and fails unless Developer Mode is enabled or the user is an administrator (the reason is
      explained in a toast).
    - **Hard link / Junction** — A hard link if the target is a file, a junction if a folder. Neither
      needs a privilege. A hard link is limited to the same volume as the source (a different volume is
      explained in a toast with the reason). A junction cannot point to a network path.
  - The "Store the target as a relative path" check works only for symbolic links. It is saved in the form
    relative to the destination folder (`..\src\a.txt`), so the link stays alive even if the common parent
    is moved or renamed as a whole. When it cannot be made relative, such as across different drives, it is
    made with the absolute path as it is.
  - When an item of the same name exists at the destination, the same dialog as the [overwrite
    confirmation](#copy) is shown. "Overwrite" replaces only when the existing one is a file, a link or
    an **empty** folder, and makes a folder with contents fail (a tree is not erased). The replacement is
    done in the order **move the existing one aside to a temporary name → create the link → delete the
    aside**, and even if the creation fails, the existing one returns to its original name (with the order
    of deleting first, when the creation fails due to insufficient privilege or a different volume, only
    the existing one would be gone). When it could not be returned to the original name (the place to
    return to is occupied by the shell of a half-made junction or an item of another process, etc.), the
    existing one is left under the temporary name (`{name}.replaced`), and that name is added to the
    original failure and reported in a modal (#2359). When the aside could not be deleted and the link
    made was also unable to be deleted in the rollback (under an ACL that allows creating but not
    deleting, the aside being open in another process, etc.), the link remains under the original name. Only
    when it can be confirmed that what is there is the link made itself (matches the kind and created
    date-time noted right after creation), this link is put on the history as the result of the failed
    operation and can be deleted by Undo — Undo deletes only the link, and the existing one remains under
    the temporary name (#2362). In this case the error wording also adds that the link made remains under
    the original name and the reason the link could not be deleted, and when it can be deleted by Undo,
    that fact too (#2365. Even if the replacement of another name had succeeded earlier in the same
    operation, the remaining link is put on the history separately from the replaced link, so it is added
    (#2380. When the same name had been overwritten earlier, that name is not undone as a whole, so it is
    not added). A failure of Redo is not put on the history, so it is not added). When the inquiry fails and
    cannot be confirmed, it is put on the history if there is a note right after creation (the wording is
    "may remain"), and it is checked against the note again at the time of Undo before deleting. If there
    is no note either, it is not put on the history, and not added to the wording either (so that Undo does
    not delete an item of another process; #2369). If the existing one is **the link target itself** (the
    selection source when the destination was left at the initial value with 1 pane), the replacement is
    refused — for a hard link it would delete the original and the creation would fail, and for a symbolic
    link the original would become self-referential. "Keep both" numbers as `foo~1.txt`, the same as
    Duplicate. The setting `[file_operations] unattended` works the same as for Copy.
  - With a multiple selection, as many as selected are created. `..` (the parent directory) and a root (a
    drive, etc.) are not targets. If the tree has focus, that node is the target.
  - The operation that created them can be [undone](#undo) (the generated link is sent to the Recycle
    Bin. The entity of the link target is not touched). Redo recreates it in the same place with the
    recorded name. **A link made by overwriting is not undone** (because the existing one was erased). Only
    links newly made in the same operation and links left by the rollback are undone, what was overwritten
    is left, and its count is reported in a toast at the time of Undo (a part is not silently left
    unrestored; #2380). When a link made in the same operation was overwritten by choosing sources of the
    same name multiple times, what was lost was only that operation's own link, so it is not counted as an
    overwrite, and the link that exists now is undone. Redo also recreates only the recorded links. An
    operation in which all were overwrites cannot be undone (it remains in the history). A hard link
    continues to point to the same entity even inside the Recycle Bin, so undoing does not reduce the
    link count of the file, and redoing increases it by 1 (the same as the Undo of a copy leaving a
    duplicate in the Recycle Bin; it disappears if the Recycle Bin is emptied. Measured in the real-machine
    verification of 2026-09-14).
  - **Both the source and the destination are limited to local real paths.** If executed with an item of
    the cloud / an archive / a pseudo folder selected, or if one of them is entered as the destination, it
    returns with the toast "Links can only be created between local folders" and creates nothing.
- **Implementation**: The branch by kind is in `domain::link` (`LinkMode` → `LinkKind`), the capability of
  the file system is `WritableFileSystem::supports_link_creation` / `create_link`, the job is
  `CreateLinksJob` (`file_op::CREATE_LINKS`), and Undo is `OperationRecord::Link`.
- **Related**: [Create Shortcut](#create-shortcut) is a separate command that creates a `.lnk` (a shell
  shortcut) **directly under the current with an automatic unique name**.

---

### Navigation

#### Execute and Go to Directory

- **Behavior**: Executes the "open" action according to the kind of the 1 item with the cursor in the
  active pane (the row of a double click, if double-clicked). A checked multiple selection is not a
  target.
- **Trigger**: The `Enter` key, a mouse double click, "Open" in the context menu, and the command palette.
- **Details**:
  - If the item is `..` (the parent directory): moves up one level (equivalent to `BackSpace`).
  - If the item is a directory: moves into that directory.
  - If the item is an archive (ZIP, etc.): opens the inside of the archive as a virtual folder.
  - If the item is a file: executes it with the associated default application.
  - **Where a folder row leads does not depend on the entry point.** Activation (`Enter` / double click),
    "Open" in the context menu / the command palette, and [Execute](#execute) (`X`) merge into the
    same single place (`listview_notify_handler::open_directory_listing_item`). The rows of the synthetic
    listings of the pseudo roots (`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://` /
    `cloud://` / `pinned://`) point not to "a child of the current location" but to the entity of each
    service, so it opens **the location of the row itself** instead of joining it to the current location,
    and if it is a service root that is not signed in, a sign-in confirmation is inserted. If a branch were
    written for each entry point, a mismatch would arise where the same row can be opened with `Enter` but
    gives an error with "Open" (the form #1718 stepped on; in the measurement, it stopped at the modal
    `This scheme is not supported: onedrive-root://`).
  - Only the [spring transition](../ui/listview.md) of a drag dwell does not pass through this merge
    point. With a synthetic listing, the sign-in confirmation modal would appear during the drag, so the
    same judgment is looked up and it leans to the side of **not transitioning**.
  - **If a modifier key (Ctrl/Shift/Alt) that has an assignment in `[navigation.double_click]` is held
    during a double click on a row, that command is executed instead of the activation** (#1737). The
    target is the 1 row that was double-clicked (the check set, if that row was checked before the click).
    For details, see [Where a double click goes in
    listview.md](../ui/listview.md#where-a-double-click-goes-1506) and [1.17 of
    configuration.md](configuration.md#117-default-navigation-behavior-navigation).

#### Go to Parent Directory

- **Behavior**: Moves to the parent of the current directory (one level up).
- **Trigger**: `BackSpace`, the "Up" button of the command bar, the command palette, a **double click on
  the blank area of the list** (setting `[navigation] blank_double_click_go_up`, off by default), and `←`
  **of the left pane / `→` of the right pane** (setting `[navigation] side_arrow_go_up`, off by default;
  only in details view without group display, #1482).
- **Details**:
  - The parent of a drive root (`C:\`, etc.) is `drives://` (the drive list), and "Up" moves there. In a
    place with no parent (the root of a UNC share, the root of the cloud or SFTP, etc., a section such as
    `drives://` / `cloud://`), it does not move and only re-reads that place. **Only for `BackSpace` of the
    list**, if the setting `[navigation] root_backspace_drives` (off by default, #1482) is turned on, it
    moves from a place with no parent to `drives://` (`drives://` itself and a synthesized view such as
    search results are out of scope). For details, see [configuration.md
    1.17](configuration.md#117-default-navigation-behavior-navigation).
  - **A double click on the blank area of the list does nothing by default** (`[navigation]
    blank_double_click_go_up`, #1506). When turned on, a double click that does not hit a row in details /
    grid display becomes this "Up". The definition of the blank area is the same as the range where a click
    clears the selection, and the column header band, the group heading band and the tree view are out of
    scope. For details, see [configuration.md
    1.17](configuration.md#117-default-navigation-behavior-navigation).
  - **The handling during the [instant filter](#instant-filter) can be chosen in the settings** (`[filter]
    clear_on_go_up`, off by default). When turned on, "Up" while narrowing is applied does not move but
    **first clears the filter**, and pressing again moves to the parent folder. When off (default), it
    moves with one press even during the filter. A [held filter](#toggle-held-filter) (#1347)
    works across folders, so when only the held word is applied, it is not used for clearing even when on,
    and moves with one press. For details, see [configuration.md
    1.13](configuration.md#113-quick-filter-and-always-hidden-filter).
  - It becomes 2 stages only when "Up" is called **while narrowing is actually applied.** Opening the `..`
    row of the list with Enter / double click ([Execute and Go to
    Directory](#execute-and-go-to-directory)), and the spring transition of a drag dwell, move as they are even
    during the filter. `..` is always displayed regardless of the matching word of the narrowing, so this
    route remains even if the setting is turned on.
  - **"Up" executed from the command palette moves with one press regardless of the setting.** The palette
    (`:`) clears the instant filter at the time it is opened (the default behavior of the [command
    palette](#command-palette); the list returns to showing all items on the spot), so at the time the
    command is chosen there are no hidden rows. Using the first press for clearing here would waste one
    operation with nothing changing on the screen.

#### Back / Forward in History

- **Behavior**: Goes back / forward one step in the navigation history of the active pane.
- **Trigger**: `Alt+←` / `Alt+→`, the mouse side buttons (back / forward), the "Back" and "Forward"
  buttons of the command bar, and the command palette.
- **Details**:
  - The target is always the active pane, and does not change even if the tree view has focus. The history
    is independent for each tab.
  - It is a different thing from moving to the parent folder (`BackSpace`). The place to go back to is not
    "one level up" but "the place that was open just before", and normal navigation such as [Sync Panes by
    Path](#sync-panes-by-path) is also stacked here.
  - It is not put in the menu bar (keyboard / mouse / command bar / palette only, the same as [Go to
    Parent Directory](#go-to-parent-directory)). When there is no place to go back or forward to, the button
    of the command bar is disabled, and it does not appear in the candidates of the command palette either.
  - To go back / forward several steps at once, use the [History List](#history-list).

#### History List

- **Behavior**: Lines up the navigation history of the active pane in a popup, newest first, and moves
  directly to the chosen point (equivalent to `Alt+↓` (`cm_DirectoryHistory`) of Total Commander. Issue
  #1389).
- **Trigger**: `Alt+↓` and the command palette (`history-list` / `history` / `dir-history`).
- **Details**:
  - What is lined up is the same stack as [Back / Forward in History](#back--forward-in-history) (independent for
    each tab), and **the current location appears as a disabled item with a check mark.** Above the
    current location is the "forward" side, below it the "back" side. **Both the back side and the forward
    side appear in the same list**, so the forward destinations after having gone back once can also be
    chosen from here.
  - Rows other than the current location are given the digit keys `1` to `9` from the top (in the normal
    state with no forward destination, `1` is the place just before). `↑` / `↓` / `Enter` / `Esc`, and
    advancing by typing the first character, are the same as the other popups.
  - Moving to the chosen point only **moves the position of the history** and does not stack it as a new
    place (the same flow of `peek → enumeration success → commit` as [Back / Forward in
    History](#back--forward-in-history), with the kind `NavKind::Jump`). Therefore, even after going back 2, "Forward"
    can return to those 2 in order. It is also not registered in the history dropdown of the address bar
    (the input history).
  - It is cut off at 30 entries each before and after the current location. The cut-off part is shown
    explicitly with a disabled item "{count} more not shown".
  - It opens even if the history is only the 1 current location (only the disabled current row appears). It
    appears in the candidates of the command palette only when either a back or a forward destination
    exists.
  - The popup appears at the upper left of the list of the active pane (the same position as the user
    command launcher and the quick tag assignment; it is not shown at the mouse cursor position).
  - The target is always the active pane, and does not change even if the tree view has focus. While typing
    in the Omnibar, the binding table has no effect, so `Alt+↓` there stays as the combo box's default
    dropdown.

#### Go to Place

- **Behavior**: Gathers bookmarks, pinned folders, drives, standard folders and visited history into one
  candidate list of the Omnibar, and moves the active pane to the place chosen after narrowing down
  (equivalent to File Pilot's GoTo window and Directory Opus's FAYT Folders mode. Issue #1425).
- **Trigger**: The command palette (`go-to-place` / `places` / `jump`). **It has no default key
  assignment** (the principle of #1379, "do not hand out even if there is a free slot"; it can be assigned
  from `[keybindings]`). The category is Navigation.
- **Details**:
  - The container is the same as the command palette of the Omnibar (`OmnibarMode::Go`). Narrow down by typing
    characters, select with `↑` / `↓`, confirm with `Enter` or a click, and clear with `Esc`. The handling
    of keystrokes shares `CommandInputKeyHandler`, the same as `Command` / `Tabs`.
  - The order is the group order "Bookmarks → Pinned → Drive → Folder → History". A row is `prefix: name  —
    display path` (the prefixes shown are Bookmarks / Pinned / Drive / Folder / History).
  - For rows of the same place (canonical URL), only the earlier group is kept, and the name and keywords
    of the dropped candidate are carried over into the search words of the remaining row (even if Home is
    pinned, it can be found with `home`). A drive row is a different action, "enter the place last visited
    on that drive" (#1350, `navigate_to_drive`), so it is not dropped even if it overlaps with a path row
    pointing to the same root. The place last visited is also shown alongside as the display path.
  - The standard folders are `BuiltinFolder::ALL` (home / desktop / documents / downloads / music /
    pictures / videos). The display name is Explorer's localized name, and they can also be found by the
    English name (the same spelling as `/downloads`). A bookmarked folder can also be found by its alias
    (#1461).
  - The narrowing is in descending order of the maximum of `fuzzy_score` against each of the name, the
    display path and the keywords, with a stable sort (ties in group order).
  - The rows are built only once when opened. Queries that would cause waiting for a response on the UI
    thread (volume labels, the shell display name of a pin) are not made.
  - When confirmed, the mode is closed first, and then the active pane is moved to that place. Moving
    between panes closes it (`ModeBinding::Pane`; the same as `Command` / `Tabs`).
  - The way of opening is aligned with the existing entry points. A pinned row is the same as the pinned
    list of Home (a sign-in confirmation for a cloud service root, and the entry of #1350 for a drive
    root). A row of any other path inserts a sign-in confirmation if not signed in to Google Drive / Box,
    the same as Enter in the address bar.
  - The list of bookmarked folders (`Ctrl+B`, [registered_folders.md
    §3.2](registered_folders.md#32-bookmarks-dialog)) doubles as a management UI and a choice of transfer
    destination, so it is not replaced.
  - The target is always based on the active pane, and it can be opened even if the tree view has focus.
  - Out of scope: integration of confirming a free-form path with subfolder completion (path entry is
    handled by [Direct Path Entry](#direct-path-entry) and the `Edit` mode), using the per-tab back / forward
    stacks as a candidate source, and showing volume labels. For details, see
    [address_bar.md §13](../ui/address_bar.md#13-go-to-place-1425).

#### Open Recycle Bin

- **Behavior**: Opens the Recycle Bin (the shell namespace) in the active pane.
- **Trigger**: "Directory > Open Recycle Bin" in the menu bar and the command palette. It can also be
  moved to the same place from the Recycle Bin node of the folder tree.
- **Details**:
  - The tree can be hidden, so if only the Recycle Bin node of the tree were the route, a state could be
    created in which [Restore](#restore) cannot be reached. It is placed in the menu and the palette as an
    entry point that does not depend on the display state of the tree.
  - The destination is the same shell parsing name as the Recycle Bin node of the tree. Even if the entity
    of the Recycle Bin (`C:\$Recycle.Bin`) is opened as a physical path, the shell's restore function
    cannot be used, so it does not move there.

#### Open Virtual Trash

- **Behavior**: Opens the **restore screen** of the virtual trash (#2714). It reads and lists the
  `manifest.toml` of each unit in the aside folder (`virtual-trash\` next to the exe), and what was set
  aside can be restored even after a restart.
- **Trigger**: "Directory > Open Virtual Trash" in the menu bar and the command palette
  (`open-virtual-trash`, aliases `vtrash` / `virtual-trash`). It has no default key assignment.
- **Details**:
  - **Columns**: Deleted / Name / Original location / Status.
  - **Status** (4 kinds): "Restorable" / "Partly deleted" (a folder whose deletion of the source stopped
    partway; restorable) / "Location unknown" (an old format where the local absolute path cannot be
    supplemented; not restorable) / "Record unreadable" (a unit whose `manifest.toml` is missing or
    unreadable; not restorable, permanent deletion possible).
  - **Buttons**: [Restore] / [Delete] / [Empty all] / [Open folder] / [Close]. [Restore] can be pressed
    only when all the selected rows are restorable, and returns them to the original location (a conflict
    is confirmed). The original file system is looked up from the recorded location with the navigator of
    the active pane, and a unit that cannot be looked up, such as when the connection is not registered, is
    not restored and is reported. The target of [Empty all] is only the units that were visible when the
    screen was opened. The confirmation of [Delete] and [Empty all] is shown after the screen is closed.
    [Open folder] opens the aside folder in the active pane.
  - When the aside folder does not exist yet with [Open folder] (nothing has ever been set aside), it
    **does not create it** and shows the information toast "The virtual trash has not been used yet.
    Deleting from a location without a Recycle Bin moves items here."
  - [Open Recycle Bin](#open-recycle-bin) is the shell's Recycle Bin (a different thing that `undelete` can
    restore from).

#### Go to Root Directory

- **Behavior**: Moves directly to the root directory of the current drive.
- **Details**: At present only local physical paths are supported. Support for virtual paths such as
  SharePoint / OneDrive is planned for later implementation.

#### Go to Previous / Next Drive

- **Behavior**: Moves the active pane to the **root of the adjacent enabled drive** in drive letter order
  (equivalent to `Ctrl+←` / `Ctrl+→` of AFxW). A route for hopping between drives with keys alone, without
  opening the drive bar.
- **Trigger**: `Ctrl+←` (previous) / `Ctrl+→` (next) and the command palette (`prev-drive` /
  `next-drive`).
- **Details**:
  - The target is **the same list as lines up in the drive bar** (`FileSystem::list_drives()` = the
    attached drive letters). A disconnected network drive is also included if its letter remains — asking
    about reachability here would stall the UI for tens of seconds with a single unready drive, so no
    probing is done. When moving to an unreachable drive, it becomes the same navigation error as when
    clicked from the drive bar.
  - **The ends wrap around.** Pressing "next" at the last drive goes to the first, and pressing
    "previous" at the first goes to the last.
  - The origin is the drive of the current path, and the judgment is the same rule as the selection
    display of the drive bar. From a **place that is not under a disk**, such as Home, the cloud and a
    section heading, it moves to the neighbor taking **the drive the drive bar has selected** as the
    origin. Even after moving there, the selection of the drive bar does not change (if you move to the
    cloud after looking at `D:`, the highlight stays at `D:`), so **the highlight on the screen and the
    destination do not disagree** only when this origin is taken. Only when the selection cannot be
    obtained (right after startup, or an old selection after removal) is `C:` taken as the origin, and if
    that does not exist either, the first one.
  - Only when the destination is the same as the current path does it do nothing. In an environment with
    only 1 drive, pressing it from `C:\Windows` returns to `C:\` (the same semantics as choosing the
    current drive again in the drive bar).
  - What moves is **only the active pane**, and the focus does not move. If pressed while showing search
    results, it ends the search and then moves.
  - `Ctrl+←` / `Ctrl+→` are intercepted for the list / tree **only on an exact match.** The same arrow with
    a different combination of modifiers (a bare `←` / `→`, `Shift+←`, `Ctrl+Shift+←`) **passes through to
    the control's default as before**, so the collapse and expand of the tree and the collapse and expand
    of group display are not lost. `Alt+←` / `Alt+→` (back / forward in history) are a different stage of
    the same exact-match lane.

#### Direct Path Entry

- **Behavior**: Shows the path input dialog and moves to the specified path.
- **Details**:
  - The input field can step through places visited in the past (visit history) with `↑` and bookmarked
    folders with `↓` (`Esc` returns to the input being typed). The implementation is a single `EDIT`
    field, and the mode is held by `DialogMode` (`Normal` / `History` / `RegisteredFolder`). It is not a
    combo box.
  - When a relative path is entered, it is interpreted as relative to the current folder.
  - An input that starts with `/name`, `/$volume-label` or `~` is, if it matches as a folder alias,
    expanded to that absolute place and then moved to (#1461. A `/foo` that does not match is treated as
    relative as before. The notation and the resolution order are in [address_bar.md
    §12](../ui/address_bar.md#12-folder-aliases-1461)).
  - However, a **URL with a scheme (`https://…`, `foo://…`, a pseudo root such as `home://`) is not
    interpreted as a relative name** (Issue #1892). A pseudo root is opened as that place, and a URL that
    cannot be opened stops with the **same** "This URL cannot be opened" / "This scheme is not supported"
    as Enter in the address bar and command-line arguments. The judgment is made with `url_scheme()`
    (whether what precedes `://` is a scheme name of 2 or more characters; the only rule shared since #1302
    with the address bar and the judgment of unsupported schemes), and is not decided by
    `Path::is_relative()` alone — that of Windows says only "is neither a drive letter nor UNC" and cannot
    tell a URL from a relative file name, so an absolute URL was `join`ed as the name of a child of the
    current folder and became a "not found" returned by the file system of the current location — an error
    that looks like a spelling mistake though retyping does not fix it.
  - **Leading and trailing whitespace is dropped before interpreting** (Issue #1894). When a URL is pasted,
    whitespace can enter at the head (chat, email, quoted text), and if left, the `url_scheme()` above
    reads the head of `" https"` as not alphabetic and **`join`s a URL with a scheme as a relative name** —
    returning to the same symptom as #1892. Not only the rejected side but also a supported pseudo root
    such as `home://` falls into the same hole. Trailing whitespace also no longer appears in the error
    wording. What is dropped includes tabs and full-width spaces. In exchange, **a name with whitespace at
    the head or the end** (` foo`) cannot be entered as a relative name, but the whitespace of an absolute
    path (`C:\dir\ foo`) is in the middle of the string and is not dropped, so it can be reached from
    there.
  - When only `C` or `C:` is entered, it is normalized to `C:\` and then moved to.

#### Move Cursor

- **Behavior**: Moves the cursor in the list up, down, left and right.
- **Details**: Moves one item at a time with the arrow keys. It does not wrap around when going beyond the
  head or the end of the list.

#### Go to First / Last

- **Behavior**: Moves the cursor of the focused view (the list or the tree) to the first / last item and
  scrolls to a visible position (Issue #1390. Equivalent to `Home` / `End` of TC / Explorer).
- **Trigger**: `Ctrl+Home` (`cursor-first` / `top`), `Ctrl+End` (`cursor-last` / `bottom`),
  `Ctrl+Shift+Home` (`extend-to-first`) and `Ctrl+Shift+End` (`extend-to-last`). It can also be executed
  from the command palette. It is not put in the menu bar.
- **Details**:
  - The mark assignments of a bare `Home` / `End` / `Shift+Home` (mark all / clear, invert) are kept by the
    judgment of #1379, so the jumps are placed with `Ctrl`. `Ctrl+Home` / `Ctrl+End` are not letters, so
    they do not touch the reservation of modifier + letter (incremental search).
  - The 2 with `Shift` select a range while moving the cursor and also link the checks of the section
    passed through (the same convention as `Shift+↓` and others. Existing marks outside the range are not
    cleared. [Chapter 6 of the list spec](../ui/listview.md#range-selection-with-the-keyboard-1423)). The 2
    without modifiers do not touch the marks.
  - The binding is `Scope::Any`, and the target is decided by the focused side (`last_focused_pane`). In
    the tree it moves to the first / last node, and as with a normal selection the pane moves to that node.
    The tree is single-selection, so it does not select a range even with `Shift`. The reason it is not
    assigned to `List` only is that the lane that intercepts with `Ctrl` holds by key without looking at
    the scope (the `Ctrl+End` of the tree would be intercepted and stay unresponsive).
  - **When executed from the command palette, the list is always the target.** The palette returns the
    focus to the list before running the command (#2079 / #2087), so even if you choose `cursor-last` in
    the palette while leaving the focus on the tree, what moves is the list. The tree is moved from a key
    (or an assignment in `[keybindings]`).
  - The move is an asynchronous message to the view (`ILVM_NAV_EDGE`), and goes through the same
    destination calculation as real key presses (the arrows and `End` of `WM_KEYDOWN`; including the grid
    of group display) and the same post-processing (the selection notification of the tree, icon
    resolution by the notification of the visible range).
  - A bare `End` / `Shift+End` remains the control default as before (move to the end / select a range to
    the end) (treated as a free key. [keyboard.md](keyboard.md)).

#### Switch Pane

- **Behavior**: Switches the focus in order among the address bar, the command bar, the tree view and the
  panes.
- **Details**:
  - The order of focus movement: address bar → command bar → folder bar (only while displayed; #1431) →
    tree view → pane 1 → pane 2 (in 2-pane display) → address bar (and so on, looping). It follows the
    arrangement on the screen (address bar row → command bar → left tree → right group of panes), and an
    element that is not displayed drops out of the order.
  - `Shift+Tab` goes around the same arrangement in reverse.
  - When the tree view is hidden: address bar → command bar → pane 1 → pane 2 → address bar (and so on,
    looping).
  - Stopping by at the address bar puts it in **path edit mode**, and the focus moves to the edit field
    with the current path fully selected (the same behavior as the `focus-address-bar` command, so it can
    be retyped as it is). The default breadcrumb display is for mouse operation only and cannot be operated
    from the keyboard, so the place stopped by is made the edit mode. At the time of moving to the next
    place stopped by, the edit is discarded and it returns to the breadcrumb display. If an input mode such
    as the instant filter is still active when coming here, that mode is cleared and it becomes path input.
  - Entering the command bar shows a focus frame on the first enabled button. From then on, choose a button
    with `←` `→` and execute with `Space` / `Enter` ([toolbar.md § Keyboard](../ui/toolbar.md#keyboard)).
    Pressing `Tab` again continues the cycling.
  - The destination when moving to a pane is that pane's **content view**, and while `home://` is displayed
    it is the Home screen (not the hidden list).
  - `Tab` / `Shift+Tab` in a state where nothing has focus starts from pane 1 (not from the band).
  - As an exception, while the address bar is the input field of the **instant filter / command palette /
    search / mark** and **that input field has focus**, `Tab` does not cycle and returns the focus to the
    previous view (the list view or the tree view). These are temporary input modes called up from a view,
    and the narrowed result is meant to be operated by keys as it is. This exception is only when pressed
    from the input field, and `Tab` after returning to the list with `Enter` (the mode remains) cycles as
    usual. The instant filter / search / mark are tied to the list where they were started, so even if
    cycling moves to the opposite pane, the mode remains ([Instant filter](#instant-filter)).

#### Focus Other Pane

- **Behavior**: Moves the focus to the content view of **the other pane** in one stroke (#1404.
  Equivalent to Dyna's "move to the opposite window"). It does not move the displayed path — a command
  that moves **only the focus**, as the counterpart of [Sync Panes by Path](#sync-panes-by-path) and [Swap Pane
  Contents](#swap-pane-contents), which move the contents and keep the focus.
- **Trigger**: `F6` and the command palette (`focus-other-pane` / `switch-pane` / `other-pane-focus`). It
  is not put in the menu bar (keyboard / palette only, the same as sync and swap).
- **Details**:
  - "The other" is decided based on the **active pane**. Even when the tree or the address bar has focus,
    it moves to the pane on the side that is not active.
  - The destination is the same content view that `Tab` of [Switch Pane](#switch-pane) arrives at (the
    Home screen while `home://` is displayed), and the switching of the active pane and the notification
    to the address bar / tree go through the same route as `Tab` (the implementation shares the single
    place `LayoutController::focus_pane` with the `Tab` cycling).
  - The difference from `Tab` cycling is that it **does not pass through the band, the tree or the
    preview.** While in a pane, `Tab` / `Shift+Tab` can also get there in one stroke, but the same key can
    go back and forth without thinking about which side you are on or whether the preview is open, and
    from editing in the address bar or from the preview body too, one stroke moves to the opposite pane
    (the basis is the active pane, so what it arrives at is **the side that is not active**, not "where you
    just were").
  - `F6` is on the allow list of [focus-independent commands](keyboard.md), so it also works when the
    address bar is in path edit mode and when the preview body or the search field has focus. The edit of
    the address bar is discarded as when leaving with `Tab`, and it returns to the breadcrumb display. The
    absolute left/right specifications are also on the same allow list, so if assigned to a function key
    they work from the address bar and the preview (if assigned to a character key, they do not work in an
    input field. The same handling as the cycling).
  - When pressed **during an input mode of the command palette / tab list, that mode is cleared and then**
    it moves (so as not to move only the active pane while leaving the candidate dropdown in the band). The
    instant filter / search / mark are **not cleared** (#2216) — they are tied to the list where they were
    started, and the `Esc` after moving to the opposite side also clears the side where it was started, so
    the opposite side can be operated while looking at the narrowed list. `F6` arrives even while the input
    field has focus, and in that case the input field's focus merely moves to the list on the opposite
    side and the matching word remains.
  - **In single-pane display there is no destination, so it notifies with a toast and does nothing** (the
    same as sync and swap). [Open in the Other Pane](#open-in-the-other-pane) creates 2 panes from a single
    pane because there was explicit intent in the form of a right click. Changing the layout by mistyping a
    focus key is avoided. To make it 2 panes, use `2` ([Dual Pane Display](#dual-pane-view)).
  - As the **absolute left/right specifications**, there are also `focus-left-pane` (`left-pane`; to the
    left pane) and `focus-right-pane` (`right-pane`; to the right pane). Neither has a **default key
    assignment** — the relative `F6` is sufficient to reach, and free slots are not handed out to derived
    forms (principle 1 of #1379). `focus-left-pane` also works in single-pane display (the left pane always
    exists, so it can be assigned in `[keybindings]` as a key to return from the tree or the address bar to
    the list). `focus-right-pane` does nothing but a toast in single-pane display.
  - The reasons `F6` was chosen: it is the common Windows key for "moving between panes in a window"
    (Explorer / Office); `Tab` is reserved regardless of modifiers, so the `Ctrl+Tab` proposal of the Issue
    cannot be used; and focus switching in 2-pane work is more frequent than path sync (`O`), which fits
    principle 1 of #1379 (hand out by frequency). An assignment from the function row is the 2nd example
    after `Shift+F4` (#1494).

#### Exit Application

- **Behavior**: Shows the exit confirmation dialog and exits the application after confirmation.
- **Details**:
  - Choosing "Yes" exits the application.
  - Choosing "No" cancels the exit.
  - **"Close what is open or in progress" takes precedence over the exit confirmation.** An `Escape` while
    any of the Omnibar modes (path edit / instant filter / search / command palette / mark / tab list),
    [incremental search](incremental_search.md) (#2276), internal D&D (#587) and rubber-band selection
    (#838) is in progress only clears that, and the exit confirmation does not appear. If it is none of
    those and a [held filter](#toggle-held-filter) (#1347) is applied to the active tab, `Escape`
    first clears the hold (the exit confirmation does not appear; pressing again gives the exit
    confirmation). The judgment of the drag types is made by the key filter (`keyboard::navigation`)
    looking at process globals (`is_drag_in_progress` / `is_rubber_band_in_progress`). **The filter runs
    before the view's `WM_KEYDOWN`**, so handling `Escape` in the view alone does not stop the exit
    confirmation.
  - When multiple windows are open, the `Escape` exit confirmation closes **only that window.** What closes
    all windows is "Exit" (`exit`) in the menu.
  - When tray storage ([Settings and Configuration 1.32](configuration.md#132-resident-operation-resident))
    is enabled, even if "Yes" is chosen at the `Escape` confirmation, that window is **stored in the tray
    without closing** (the same merge point as ×, `Alt+F4` and minimize). What ends the process is "Exit"
    (`exit`) or "Exit" of the tray menu.

---

### Selection

#### Toggle Selection

- **Behavior**: Inverts the selection state of the item at the cursor position.
- **Details**: After the key input, the cursor automatically moves to the next item (making continuous
  selection easy).

#### Mark All / Clear All

- **Behavior**: Selects or clears all the items displayed in the current list at once.
- **Details**: If even one item is selected, everything is cleared, and if none is selected, everything is
  selected.

#### Select All

- **Behavior**: Selects all the items displayed in the current list.
- **Trigger**: `Ctrl+A` (#2587; list only, and nothing happens in the tree), "Edit > Select All" in the
  menu bar, "…" of the command bar, and the command palette.
- **Details**: Unlike [Mark All / Clear All](#mark-all--clear-all) (`Home`), it **does not toggle.** Even if executed
  when everything is already selected, it is not cleared.

#### Mark by Pattern

- **Behavior**: Marks the items that match a pattern together.
- **Trigger**: `G`, "Edit > Mark by Pattern..." in the menu bar, and the command palette.
- **Details**:
  - The input field of the address bar row (Omnibar) opens in mark mode, and a pattern is entered and
    confirmed with `Enter`. The pattern used last is restored into the input field, which is entered with
    everything selected.
  - The input format is `[switches] pattern` (#1487). If no switch is written at all, the default is "all
    kinds, always mark the matching rows, the same matching rule as the [instant
    filter](#instant-filter)", and the behavior is exactly the same as before #1487.
  - The notation of the default pattern is the same as the file mask of the [instant
    filter](#instant-filter) (`*` `?` `[...]`, multiple `;`-separated masks).
  - When confirmed with an empty input, nothing is applied and the mode is cleared (the remembered last
    pattern is not changed either).
  - `Escape` returns to the breadcrumb display.
  - It is a command for when the list view has focus, and nothing happens in the tree.
  - What the confirmation hits is **the list where the mode was started** (#2216; even if the opposite
    pane is clicked midway through typing the pattern, the marks are put on the side where it was started).
    The conditions under which the mode is closed, and the reassignment when `G` is pressed on the opposite
    side, are the same as the [instant filter](#instant-filter).

**Switches** (#1487; can be written only at the head; case-insensitive)

| Switch | Meaning |
| --- | --- |
| `-D` | Target folders only |
| `-F` | Target files only |
| `-U` | **Remove** the marks of the matching rows |
| `-!` | **Invert** the marks of the matching rows individually |
| `--` | End the switch section here (everything after is the pattern) |

- What is treated as a switch is **only a token that matches a spelling in the table above in its
  entirety.** An unknown spelling such as `-old*.txt` ends the switch section there and becomes the head of
  the pattern. If unknown switches were silently ignored, a mistyping of a single character would make
  **the marking run over all the items while you think it is restricted** — the direction of failure is
  leaned toward "treat it as a pattern (= almost nothing matches)".
- To aim at the name `-D` itself, insert `--` (`-- -D`). What follows `--` is treated entirely as the
  pattern part, so the condition tokens below (`size:` / `after:` / `before:`, etc.) are read the same as
  up to here (`-- size:>1MB` is interpreted as a condition, not a name).
- When switches of the same axis are written twice, **the later wins** (`-D -F` is files only). Making the
  last written one take effect is easier to correct than rejecting as a contradiction an input in which an
  earlier switch is left over midway through retyping.
- `..` (the parent directory) is not a target with any switch.
- An input with only switches and no pattern (such as `-D` alone) is reported with a toast and the mode is
  not closed. It is separated from an empty input (silently closed) so that, when **something was typed but
  not a single item moves**, a typo can be noticed.

**Regular expressions** (#1487 / #1444)

- Writing the pattern as `m/…/` reads it as a regular expression (a notation derived from AFxW). The way
  of reading is `NameMatcher` (#1444), shared with the [instant filter](#instant-filter), and the following
  are also the same: the closing `/` looks at **only the last one**, so there is no need to escape a `/`
  inside a character set; whereas a mask is a **whole-match** of the name, a regular expression defaults to
  a **partial match** (write `^` `$` to anchor to the head / end); and case is ignored by default and can
  be made significant by putting `(?-i)` at the head.
- **Difference specific to marks**: In the instant filter and search, a regular expression that cannot be
  read (no closing `/`, cannot be compiled, etc.) **silently falls back to a partial match** of the string
  as written, but with the pattern mark, `MarkPatternSpec::parse` can receive the error on the spot, so as
  before it **reports the reason with a toast and does not close the mode.**

**Condition tokens** (#1459)

- The pattern part excluding switches reads not only a name but also the same token grammar as the
  [instant filter](#instant-filter) and search (`type:` `after:` `before:` `size:` `attr:` and their
  aliases; the notation is the same as the [instant filter](#instant-filter)). The name part can be
  omitted, and `size:>1MB` alone also holds (example: `-F *.log size:>1MB before:2026-01-01`).
- `size:` does not represent the capacity of a folder, so a condition containing `size:` **never matches a
  folder** (the existing spec, the same as the [instant filter](#instant-filter) and search).
- Metadata conditions (`width:` / `taken:` / `artist:`, etc., #2578) are evaluated with the scanned values
  of the list model (`SortKey.metadata`). If the displayed rows contain unscanned files, a wait
  (`Tab.pending_metadata_mark`) is placed on the tab, a full scan
  (`MetadataSortController::ensure_metadata_scan`, the same scan as sorting by metadata) is triggered, and
  the toast "Reading metadata before marking…" is shown. It is applied only once, at the time the **full
  scan** (`PendingMetadataMark.awaiting`) issued after placing the wait completes, and rows that are still
  unscanned at that point are treated as non-matching (it does not keep waiting for a re-read). It is not
  applied at the completion of a scan that was already in flight before placing it (which can be a scan
  narrowed to the location of an auto-tagging rule), and is applied after scanning the rest again as a full
  scan. If already scanned, it is applied on the spot without waiting. The wait holds the place where it
  was placed (canonical URL), is not discarded on a re-enumeration of the same folder (completion of a
  streaming enumeration, F5) but applied at the scan of the enumeration completion (the wait destination is
  switched to the scan issued at that time), and is discarded when moving and the place changes, when the
  tab is closed, and when another pattern mark is later applied on the spot (the operation confirmed later
  takes priority. It is not discarded by manual mark operations). [Toggle Last Pattern
  Mark](#toggle-last-pattern-mark) also goes through the same wait.
- `content:` / `empty:` / `tag:` / `in:` / `exclude:`, whose evaluation needs I/O or a scan, cannot narrow
  the targets of a mark, so they are refused with a toast and **the mode is not closed** — silently falling
  back to no condition would make the marking run over all the items while you think you narrowed. A
  condition whose key is known but whose value cannot be read (`size:big`, etc.) is likewise refused.
- `..` (the parent directory) is not a target even with condition tokens.
- A regular expression in which the spelling of a known key and whitespace line up (`m/^img type:\d+$/`,
  etc.) has the constraint that, because `m/…/` is not treated as one continuous token, what follows the
  whitespace in the middle is consumed as a condition token. A `m/…/` that contains no whitespace is not
  subject to this constraint.
- In an input that writes even one condition token, consecutive whitespace in the name part is folded into
  one (the same reading as the instant filter and search). An **input of a name only** (writing no
  condition token) matches the original pattern string as it is, so this folding is not applied
  (consecutive whitespace such as `Copy  of*`, and the whitespace inside `m/a  b/`, remains as is).

**Presets** (#1487)

- A frequently used input can be registered with a name and called up with [Mark by
  Preset](#mark-by-preset). Registering, deleting and reordering are done in "Marks > Presets" of the
  settings dialog. For details, see [Settings spec
  1.25](configuration.md#125-mark-pattern-presets-mark_pattern_presets).

#### Mark by Preset

- **Behavior**: Chooses a registered pattern by name and marks on the spot.
- **Trigger**: "Edit > Mark by Preset..." in the menu bar and the command palette. **It has no default key
  assignment** (it can be assigned as `mark-pattern-preset` in `[keybindings]`).
- **Details**:
  - A popup lining up `name — pattern` appears. Choosing one goes through **exactly the same route** as the
    confirmation of [Mark by Pattern](#mark-by-pattern) (the interpretation of switches and regular
    expressions, and remembering it as the last pattern, are the same). Even when a registration whose
    format cannot be read is chosen, even the wording of the toast is the same.
  - When there are 0 registrations, the popup is not shown and a toast reports it (an empty popup would be
    read as "broken").
  - **It is not put in the dropdown of the Omnibar.** The key handling of the mark mode swallows `F4` /
    `↑` / `↓` (#644; because stepping through the path history collides with typing the matching word), so
    lining up candidates there would make a list that **can be chosen only with the mouse.** In addition,
    the COMBOBOX copies the string of the chosen row into the edit field by itself, so the heading `name —
    pattern` would turn into the confirmation target as it is.
  - The candidates are **fixed at the time the popup is opened** and carried around. Even if the settings
    are rewritten while it is open, the registration chosen on the screen and the pattern applied do not
    disagree (the same consideration as #1440 / #1358).
  - Up to 64 entries go on the band, and the part beyond that is not put on, with the omitted count shown
    explicitly in the popup.

#### Toggle Last Pattern Mark

- **Behavior**: With the pattern confirmed last, toggles the marks of the matching rows **as a set**.
- **Trigger**: The "Edit" menu of the menu bar and the command palette. **It has no default key
  assignment** (it can be assigned as `mark-pattern-toggle` in `[keybindings]`. Before #1525 it was
  `End`).
- **Details**:
  - If all the matching rows are already marked, it clears them, and otherwise it adds them. It is **a
    different thing from `-!` (invert each row individually)**: applied to a state where only half are
    marked, `-!` swaps those that were marked with those that were not, whereas this fills in the missing
    part.
  - What is remembered is the input including switches, so the narrowing of the targets (`-D` / `-F` and
    the matcher) is carried over. The action switches (`-U` / `-!`) are **not looked at** — the meaning of
    this command is "fold away / bring back the marks put with the last pattern", and the action is decided
    by the command side (when pressed after confirming `-U`, what "undoing the clearing" would point to
    cannot be decided).
  - If no pattern has ever been confirmed, nothing is done.
  - By removing the default assignment of `End`, `End` returned to the default behavior (move to the end)
    in both the list and the tree. The assignment of [Mark All / Clear All](#mark-all--clear-all) (`Home`)
    remains, so the head / end are asymmetric (the judgment of #1379. The arrangement of the head / end
    jumps is #1390).

#### Invert Marks

- **Behavior**: Inverts the marks of all items except `..` (the parent directory), each individually.
- **Trigger**: `Shift+Home`, "Edit > Invert Marks" in the menu bar, and the command palette.
- **Details**: It is the counterpart command of [Mark All / Clear All](#mark-all--clear-all) (`Home`).

#### Restore Marks

- **Behavior**: Marks again the items that were marked before the last file operation was executed (#1394.
  Equivalent to Total Commander's `cm_RestoreSelection`).
- **Trigger**: "Edit > Restore Marks" in the menu bar and the command palette (`mark-restore` /
  `restore-selection` / `reselect`). **It has no default key assignment** (it can be assigned as
  `mark-restore` in `[keybindings]`).
- **Details**:
  - What notes the marks is the entry point of an operation that takes the marks of the list as its target.
    The table of targets is **the same single one** as the default behavior when operating without marks
    (#1484) (`MARK_CONSUMING_COMMANDS` in `command_handler.rs`), and it does not note for an operation where
    the tree has focus and the target is a node of the tree. To this is added the start of a drag from the
    list (a drag from the tree does not note). When the drag could not be started (there is no item that can
    be carried, the data object cannot be created, etc., and the right drag ends doing nothing), the note is
    canceled and the previous generation is kept (#2448). A drag that started but ended without carrying
    anything (Esc, loss of capture, released where there is no drop target, the drop target did not accept
    it, the menu of the right drag was canceled) is likewise canceled (#2463). If the drop was accepted
    (including a transfer routed to a confirmation dialog), it is kept. When an external drop target
    notifies `Performed DropEffect`, it is counted as carried even if the value is `NONE` (an optimized
    move). If another note enters while the note is carried over until the end of the drag, canceling does
    not crush that one. The note is taken **before** the default behavior without marks reads the cursor row
    as a mark. The note is also updated when canceled in the confirmation dialog (no harm because the marks
    themselves have not changed).
  - What is remembered is **only the last 1 generation**, held one per window. It is not persisted. **When
    operated with 0 marks, it is not overwritten** (the previous generation remains).
  - It restores **only when displaying the same place as when saved.** The matching key is the entity path
    of the item, the same rule as carrying marks across re-enumerations ([Updating the
    list](../ui/listview.md#keeping-the-cursor-marks-and-scroll-position-across-updates-1407)). Without the
    place as a condition, the marks would spread to the same path on another host or an item of the same
    name in another folder, and the subsequent operation would go to a set wider than intended.
  - The restore is a **replacement** (the marks currently on are removed). An item that disappeared by a
    move or delete drops out of the target. When there is not a single matching item, nothing is changed
    and a toast reports it.
  - A mark hidden by the instant filter is not noted and is not removed by the restore either (what is
    replaced is only the displayed rows, and when the filter is cleared the hidden marks return).

#### Mark from Cursor to End

- **Behavior**: Of the displayed rows, adds marks from the cursor row to the end (excluding `..`). Existing
  marks are kept. Only displayed rows are the target, and rows hidden by the instant filter are not marked.
  After execution, it updates the [last mark position](#mark-range-from-last-mark) to the cursor row.
- **Trigger**: "Edit > Mark from Cursor to End" in the menu bar and the command palette (`mark-to-end` /
  `mark-below`). **It has no default key assignment** (it can be assigned as `mark-to-end` in
  `[keybindings]`).

#### Mark from Start to Cursor

- **Behavior**: In the opposite direction to [Mark from Cursor to End](#mark-from-cursor-to-end), adds marks
  from the head to the cursor row among the displayed rows (excluding `..`). Existing marks are kept. After
  execution, it updates the [last mark position](#mark-range-from-last-mark) to the cursor row.
- **Trigger**: "Edit > Mark from Start to Cursor" in the menu bar and the command palette (`mark-to-start`
  / `mark-above`). **It has no default key assignment** (it can be assigned as `mark-to-start` in
  `[keybindings]`).

#### Mark Range from Last Mark

- **Behavior**: Adds marks from the last mark position (below) to the cursor row (excluding `..`). After
  execution it updates the origin to the cursor row, so pressing the same command repeatedly extends the
  marks (the same kind as the command equivalent to PPx's range mark).
- **Trigger**: "Edit > Mark Range from Last Mark" in the menu bar and the command palette
  (`mark-range-from-last` / `mark-range`). **It has no default key assignment** (it can be assigned as
  `mark-range-from-last` in `[keybindings]`).
- **Details**:
  - What updates the "last mark position" is **only** the following operations: toggling a mark with
    `Space`, a click on a checkbox, the 1-row mark that the default behavior of an operation without marks
    (#1484) performs, toggling the mark of 1 row by assistive technology's Toggle, and the 3 range mark
    commands themselves (they move it to the cursor row after execution). The toggling of 1 row also
    updates it when the mark was **removed** (that row becomes the origin). Mark operations other than these
    — `Ctrl`/`Shift` clicks, keyboard range selection such as `Shift`+arrows (#1423), rubber-band (#838),
    `Home`, Invert Marks, bulk marking by pattern, folder comparison mark, Restore Marks — do not update
    it.
  - The origin is remembered not by row number but by the item in the list (the stable ID of the model), so
    it keeps pointing to the same item across sorting, filtering and differential updates. When the list is
    replaced (a folder move, etc., where the model is rebuilt), the origin disappears.
  - When there is no origin, or the item of the origin is not displayed (hidden by the instant filter, in a
    collapsed group, or deleted), nothing is changed and `toast-mark-range-no-anchor` reports it.

#### Mark Same Extension

- **Behavior**: Adds marks to the displayed rows with **the same kind (file/folder) and the same
  extension** as the cursor row (excluding `..`. Equivalent to Directory Opus's Select SIMILAR, #1459 M2).
  Existing marks are kept. The extension is taken from the name (`FileItem::extension_str`; it is taken
  correctly on Google Drive / Box too), so it does not depend on the kind or on the file system that has an
  entity. Items without an extension (such as `README` and `LICENSE`, neither having an extension) are also
  marked in the same way.
- **Trigger**: "Edit > Mark Same Extension" in the menu bar and the command palette
  (`mark-same-extension` / `similar` / `same-ext`). **It has no default key assignment** (it can be
  assigned as `mark-same-extension` in `[keybindings]`).
- **Details**:
  - The kind is also matched because the extension is often used as "a proxy for the kind of the item." Even
    if a folder and a file happen to have the same string in the extension field, they are treated as
    different kinds.
  - The comparison of names follows the name identity rule (`NameEquivalence`) that the active pane's file
    system returns. The judging side does not fold case on its own (#970).
  - Only displayed rows are the target, and rows hidden by the instant filter are not marked. The origin of
    the range mark ([last mark position](#mark-range-from-last-mark)) is not moved.
  - When there is no cursor, or the cursor row is `..`, nothing is marked and `toast-mark-similar-no-cursor`
    reports it.

#### Mark Same Base Name

- **Behavior**: Adds marks to the displayed rows with **the same base name** as the cursor row (the part of
  the display name before the last `.`), regardless of kind (excluding `..`. Equivalent to Directory Opus's
  Select SIMILARBASE, #1459 M2). Existing marks are kept. If the cursor is on `a.psd`, it also marks
  `a.png` and a folder `a`. The extraction of the base name treats the name only as a string and does not
  read `/` `\` as separators (unlike `Path::file_stem`, it is not torn off midway by a separator spelled
  the same as one inside a name).
- **Trigger**: "Edit > Mark Same Base Name" in the menu bar and the command palette
  (`mark-same-basename` / `similar-base` / `same-base`). **It has no default key assignment** (it can be
  assigned as `mark-same-basename` in `[keybindings]`).
- **Details**:
  - The kind is not asked because items whose base names match are assumed to be "derivatives of the same
    thing (a file saved in another format, the folder it came from, etc.)," which makes the handling
    asymmetric to [Mark Same Extension](#mark-same-extension).
  - Name comparison, limiting to displayed rows, and not moving the origin are the same as [Mark Same
    Extension](#mark-same-extension). Likewise, when there is no cursor or the cursor row is `..`, nothing is
    marked and `toast-mark-similar-no-cursor` reports it.

#### Copy Marks to Other Pane

- **Behavior**: Copies the **names** of the marks (the checked displayed rows) of the active pane as marks
  onto the displayed rows of the same names in the opposite pane (excluding `..`. Equivalent to Directory
  Opus's Select SOURCETODEST, #1459 M3). Existing marks are kept (additive).
- **Trigger**: "Edit > Copy Marks to Other Pane" in the menu bar and the command palette
  (`mark-copy-to-other` / `sourcetodest` / `mark-to-other`). **It has no default key assignment.**
- **Details**:
  - The matching key is the **name** (between panes the entities the paths point to differ, and on Google
    Drive / Box the path is an item ID, so it cannot be a matching key). The identity of names follows the
    stricter of the file systems of both panes (`NameEquivalence::stricter`).
  - Rows hidden by the instant filter at the copy destination, and `..`, are not marked (displayed rows
    only). Checks hidden at the copy source are not included either (only the checks the model currently
    holds).
  - The active pane is not switched. The cursor and the origin of the range mark are not moved either.
  - Refusal conditions (in this order; each reports with a toast and changes nothing):
    1. Fewer than 2 panes (`toast-mark-copy-needs-dual`).
    2. The current path of either pane is a list that is not a real folder (a synthesized view, a section
       heading, a synthetic root, the Recycle Bin, a Shell namespace that is not a file system such as This
       PC or Control Panel, `is_non_folder_listing`, #2289 / #2298) (`toast-mark-copy-synthetic-view`).
       Because it is an operation that copies by name, a synthesized view being involved would
       unintentionally spread to files of the same name in other folders (the same reason as folder
       comparison and sync).
    3. 0 marks at the copy source (`toast-mark-copy-none`).
  - On success, the number of displayed rows whose names matched at the copy destination (including rows
    already marked) is reported with `toast-mark-copy-marked`, even when it is 0 (to avoid it looking like
    it had no effect; the same as the folder comparison mark).

#### Copy Marks from Other Pane

- **Behavior**: The opposite direction of [Copy Marks to Other Pane](#copy-marks-to-other-pane) (equivalent to
  Directory Opus's Select DESTTOSOURCE, #1459 M3). Copies the marks of the opposite pane to the active
  pane.
- **Trigger**: "Edit > Copy Marks from Other Pane" in the menu bar and the command palette
  (`mark-copy-from-other` / `desttosource` / `mark-from-other`). **It has no default key assignment.**
- **Details**: The matching key, the refusal conditions and the toasts are the same as [Copy Marks to Other
  Pane](#copy-marks-to-other-pane) (only the direction is reversed).

#### Mark by Folder Comparison

- **Behavior**: Matches the list of the active pane against the opposite pane and marks, in one go,
  the items that meet the condition.
- **Trigger**: "Edit > Mark by Folder Comparison..." in the menu bar and the command palette.
  **It has no default key assignment** (it can be assigned as `compare-mark` in `[keybindings]`.
  Before #1525 it was `W`).
- **Details**:
  - It can run **only in the dual-pane view**. In the single-pane view it reports with a toast and
    does nothing.
  - When either the own pane or the opposite pane shows **a list that is not a real folder** (a
    synthesized view such as search results or a tag aggregation, a section heading such as Pinned, a
    synthetic root of a cloud, the Recycle Bin), it does not even show the condition dialog; it reports
    with a toast and does nothing (#2283 / #2289). The counterpart is looked up by name, so a file of the
    same name in another folder would be matched against the same single item of the opposite pane.
    This is the same judgment as [Synchronize Folders](#synchronize-folders) (see there for the list of
    targets). In addition, a **Shell namespace that is not a file system**, such as This PC or Control
    Panel, is refused with the same toast (#2298): what is listed there are drives and applets, and
    matching them against the names of a real folder is meaningless. A Shell location that resolves to a
    real folder, such as `shell:SendTo`, can be compared (synchronization refuses Shell locations
    wholesale, so only this part differs in what is targeted). If the list of either pane (its tab or
    folder) changes while the condition dialog is open, nothing is marked and a toast reports it.
  - In the condition dialog, choose among "Items missing in the other pane", "Items newer than the other
    pane", "Items with a different size", "Items that also exist in the other pane", "Files with the same
    name and size" and "Files with identical contents (reads files)" (#1349). If the dialog is canceled,
    the marks are not changed.
  - "Items that also exist in the other pane" also matches folder against folder (a difference in kind
    does not match; it is a target of "Items missing in the other pane"). "Files with the same name and
    size" and "Files with identical contents (reads files)" target file against file only and never match
    a directory.
  - "Files with identical contents (reads files)" examines the contents of only the pairs with the same
    name and the same size, by a staged SHA-256 comparison (the first 64 KiB, then the whole file; the same
    method as #879). Because it involves reading, it runs as a background job (with progress and cancel)
    and, on completion, marks together with the results of the other conditions. If the view changes during
    the comparison, or if it is canceled, nothing is marked. A pair that could not be read is not a
    marking target, and a separate toast reports the count.
  - Marking the matching rows is additive: the existing marks of rows that did not match are not removed.
    The number of marked items is reported with a toast.
  - On the own-pane side, **only the rows visible through the filter** are marked, whereas the opposite
    pane is matched against **all items, ignoring its filter**. This is so that an item that is merely
    narrowed out in the opposite pane is not misjudged as "missing in the other pane".
  - Whether name matching is case-sensitive is decided from the capabilities of the file systems of both
    panes.
  - **Newer / older by modification time is judged only by a difference beyond the tolerance**
    (`[file_operations]` `timestamp_tolerance_secs`; default 2 seconds; #1485). FAT/exFAT and the inside
    of an archive can hold timestamps only in 2-second steps, and a round trip through the cloud also
    rounds off the sub-second part, so a strict comparison would keep showing files with identical
    contents as "newer" permanently. The judgment goes through the same index as
    [Synchronize Folders](#synchronize-folders), so the same two folders never disagree between the marks and
    the sync preview.
  - Directory against directory looks at **existence only** (the size is always 0, and the modification
    time just moves with the increase and decrease of direct entries and does not mean the contents are
    newer). A difference in kind (one is a file and the other a directory) is treated as "missing in the
    other pane".
  - After marking, the ordinary copy / move / delete can be used as they are, which makes a differential
    copy work.
---

### View Modes

#### Refresh

- **Behavior**: Re-enumerates the current folder of the active pane and brings the list in line with the
  present state of the file system.
- **Details**:
  - The target is always the active pane, even when the tree view has the focus. The opposite pane is not
    refreshed.
  - It is not a navigation, so nothing is pushed onto the history. It redoes the enumeration in place
    rather than reopening the same path.
  - It can be run with `F5`, and also from the *View* menu, the right-click menu and the command palette.

#### Single Pane View

- **Behavior**: Switches the display to single-pane mode (`1`, command `single-pane`).
- **Details**: The trigger and the behavior are gathered in [Split / Unify Panes](#split--unify-panes).

#### Dual Pane View

- **Behavior**: Switches the display to dual-pane mode (two screens, left and right) (`2`, command
  `dual-pane`).
- **Details**: The trigger and the behavior are gathered in [Split / Unify Panes](#split--unify-panes).

#### Toggle Tree View

- **Behavior**: Toggles the folder tree panel on and off.
- **Details**: The folder tree is displayed on the left side of the window. Selecting a node in the tree
  moves the list view of the active pane to the corresponding folder.

#### Toggle Toolbar

- **Behavior**: Toggles the toolbar (command bar) on and off.
- **Trigger**: "Toolbar" in the *View* menu, the command palette, and the settings dialog "View > Layout".
  It has no default key (it can be assigned as `toggle-toolbar` in `[keybindings]`).
- **Details**:
  - What is hidden is **only the lower row** of the header band; the address bar row (breadcrumbs / path
    input field) remains. The height of the band shrinks by that much, and the file list, the folder tree
    and the preview extend upward.
  - The drive bar built into the toolbar is hidden together with it. Switching drives can still be done
    from the address bar, the drive-cycling commands and the folder tree.
  - When hidden, it is also removed from the stops of the `Tab` cycle. If the toolbar had the focus at the
    moment it is hidden, the focus returns to the active pane.
  - It is persisted in `window.show_toolbar` (default `true`).

#### Toggle Folder Bar

- **Behavior**: Toggles the folder bar (the permanent bar of bookmarks) on and off (#1431).
- **Trigger**: "Folder Bar" in the *View* menu, the command palette (`toggle-folder-bar`; aliases
  `folder-bar` / `bookmark-bar`), and "Show folder bar" in the settings dialog "View > Layout". It has no
  default key (it can be assigned as `toggle-folder-bar` in `[keybindings]`).
- **Details**:
  - The default is **hidden**. When shown, one row is added below the command bar row of the header band,
    and the file list, the folder tree and the preview shrink downward by that much. The folder bar alone
    can be shown even while the command bar is hidden.
  - It lines up the bookmarks, one button each. A left click moves the active pane, a middle click opens a
    new tab, a right click gives [Open / Open in New Tab / Open in Other Pane], and dropping files copies
    / moves them to that folder. The tail that does not fit goes to the "»" list ([Folder Bar
    specification](../ui/folder_bar.md)).
  - When hidden, it is also removed from the stops of the `Tab` cycle (command bar → folder bar → tree).
    If the bar had the focus at the moment it is hidden, the focus returns to the active pane.
  - It is persisted in `window.show_folder_bar` (default `false`).

#### Toggle Status Bar

- **Behavior**: Toggles the status bar on and off.
- **Trigger**: "Status Bar" in the *View* menu, the command palette, and the settings dialog "View >
  Layout". It has no default key (it can be assigned as `toggle-status-bar` in `[keybindings]`).
- **Details**:
  - The cloud connection status icon at the right end is a section of the status bar, so it is hidden
    together with it. The connection status can be checked in the "Network" category of the settings
    dialog.
  - **The string being typed during an incremental search appears only in the status bar**, so it is not
    visible while the bar is hidden ([Status Bar specification](../ui/status_bar.md)).
  - The display position of toast notifications moves down by the height of one bar.
  - It is persisted in `window.show_status_bar` (default `true`).

#### Focus the Address Bar

- **Behavior**: Switches the address bar row from the breadcrumbs to the path input field (the edit mode
  of the Omnibar) and moves the focus there.
- **Details**:
  - The default appearance is the breadcrumbs, with the input field hidden underneath. There are four
    entry points, and all of them lead to the same behavior: `Ctrl+L` (#2587), a click on the blank part
    of the breadcrumbs, landing on it in the `Tab` / `Shift+Tab` cycle (#1532), and the command palette
    (`:` → `address`).
  - The default key is `Ctrl+L` (#2587). The former `4` was removed in #1526 (it sat in the same digit row
    as the display-mode switches `1` to `3` while meaning something different, and its purpose also
    overlapped with `L` (Go to Place)). It can be reassigned to any key as `focus-address-bar` in
    `[keybindings]`.
  - The input field opens with the current path fully selected, so it can be retyped as it is.
  - `Enter` moves to the entered path, and `Escape` returns to the breadcrumbs.
  - Pressing `Tab` advances to the next stop in the cycle (the command bar) (#1532). The edit is discarded
    and the display returns to the breadcrumbs.

#### Toggle Grid/Details View

- **Behavior**: Switches the file list between the details view and the grid (large icon) view.
- **Details**: It is saved as a per-folder view setting and is carried over the next time that folder is
  opened. Thumbnails are generated only in the grid view. It is not saved in search results
  (`search://`).

#### Change Icon Size

- **Behavior**: Switches the size of the icons / thumbnails in the grid view among three levels: Medium
  (96px) / Large (144px) / Extra Large (192px).
- **Trigger**: "Medium Icons", "Large Icons" and "Extra Large Icons" in the *View* menu, or
  `Ctrl+Mouse wheel` over the file list.
- **Details**:
  - Choosing from the menu switches to the grid view even while the details view is shown (choosing a size
    = choosing the icon display).
  - `Ctrl+wheel` walks **Details → Medium → Large → Extra Large** one level at a time (scrolling up
    enlarges, scrolling down reduces). It does not go further at either end (it does not wrap around).
    Even after going down to Details, the icon size is remembered, and going up again returns to the
    previous level.
  - When the size is changed, the **thumbnails are generated again** at that size (the old thumbnails are
    discarded so that an enlarged, coarse image is not shown).
  - It is saved as a per-folder view setting and restored the next time that folder is opened. It is not
    saved in search results (`search://`).
  - A wheel without `Ctrl` scrolls as before. It has no effect over the tree view.

#### Change Sort Order

- **Behavior**: Changes the sort order of the list of the active pane without clicking a column header
  (#1480). There are 16 commands: `sort-by-name` / `sort-by-size` / `sort-by-modified` /
  `sort-by-created` / `sort-by-type`, which choose the key; `sort-by-date-taken` /
  `sort-by-dimensions` / `sort-by-title` / `sort-by-artist` / `sort-by-album` / `sort-by-pages`
  (#2571), which choose the key of the metadata columns (#1385); `sort-ascending` /
  `sort-descending`, which choose the direction; `sort-next-role` / `sort-prev-role`, which cycle
  through the keys (in the order name → size → date modified → date created → type, wrapping around to
  the opposite side at the ends); and `sort-menu`, a popup that lines up the radios of the key and the
  direction with numbers.
- **Trigger**: "Sort By..." in the *View* menu (the popup of `sort-menu`), or the command palette.
  **It has no default key assignment** (principle 1 of #1379; it can be assigned by name in
  `[keybindings]`).
- **Details**:
  - A command that chooses the key **keeps** ascending / descending, and a command that chooses the
    direction keeps the key (each changes only one axis). This differs in meaning from the column header's
    "another column starts ascending, the same column flips".
  - Application merges into the same entry point as the column header
    (`ViewSettingsController::request_sort`). The dispatch to the synchronous / background sort by item
    count and the saving to the folder (`ViewProperties.sort_role` / `sort_descending`; search results
    are not saved) are also the same.
  - It also works in the grid view, which has no column headings. It does nothing in the tree (a
    non-flat model).
  - The checks of the menu / popup represent the **value requested last** (as requested even before a
    background sort completes). When the result is discarded because the tab was deactivated, the request
    is discarded too and the check returns to the actual order of the model.
  - A command that chooses a key and the cycle change the **primary key**, so they clear the secondary
    keys (#1462). The commands that choose the direction change only the direction of the primary key and
    keep the secondary keys.
  - In the popup, the 6 metadata keys go into the submenu "Metadata" right after the 5 keys (laid out
    flat, the `1` to `9` of the numbered labels would not be enough). They can be chosen even when the
    column is not shown, and choosing one reads the metadata of all the files in the folder in the
    background before sorting (items without a value go to the end).
  - **The cycle (`sort-next-role` / `sort-prev-role`) does not include the metadata** (#2571). The cycle
    is for moving quickly back and forth among the basic keys whose values are at hand; entering a
    metadata key starts a scan of all items (heavy on a NAS or the cloud). If one merely passes through,
    the scan is canceled when the cycle moves on and is wasted, and the order would stay treated as
    "no value" for the 6 steps until the values are ready.
    When the cycle is invoked while the primary key is metadata, next goes to name and previous goes to
    type.

#### Multi-Level Sort

- **Behavior**: Items that tie on the primary key are ordered further by another key (#1462; example:
  type → date modified). There are up to 2 secondary keys (3 levels together with the primary key). The
  commands are 11 in number: `sort-then-by-name` / `sort-then-by-size` / `sort-then-by-modified` /
  `sort-then-by-created` / `sort-then-by-type`, and for the metadata columns
  `sort-then-by-date-taken` / `sort-then-by-dimensions` / `sort-then-by-title` /
  `sort-then-by-artist` / `sort-then-by-album` / `sort-then-by-pages` (#2571); plus
  `sort-clear-secondary`, which removes all the secondary keys.
- **Trigger**: `Ctrl`+click on a column header, the "Then Sort By" submenu of the "Sort By" popup in the
  *View* menu, or the command palette. **It has no default key assignment.**
- **Details**:
  - `sort-then-by-*` and `Ctrl`+click follow the same rule: if the key is the primary key, the direction
    of the primary key flips; if it is a secondary key, it cycles ascending → descending → removed; if it
    is an unused key, it is appended at the end as an ascending secondary key (if two are already filled,
    the last secondary key is replaced).
  - In the column header, the primary key gets ▲/▼, and a secondary key gets ▲/▼ and a priority number
    (2, 3).
  - Items that tie on the secondary keys are finally ordered by name (the direction follows the primary
    key).
  - Application, background sort and saving go through the same entry point as Change Sort Order. The
    secondary keys are saved to the folder as `ViewProperties.sort_then`.
  - The checks of the popup submenu represent "the keys included in the secondary keys". The metadata
    keys go into the "Metadata" submenu inside it.

#### Toggle Hidden Files

- **Behavior**: Toggles the display of files and folders with the hidden attribute on and off.
- **Details**: It is saved as a per-folder view setting.

#### Include Subfolders

- **Behavior**: Merges all the files and folders under the current folder into one list without a search
  word (#1424). Running it again returns to the original folder (the base of the search).
- **Trigger**: The *View* menu, or the command palette `toggle-subfolders` (aliases `flatten`
  `subfolders` `unfold` `deep`). It has no default key assignment.
- **Details**:
  - What actually happens is a navigation to `search://{current folder}?q=&flatten=1`, riding on the same
    foundation as search results (streaming enumeration, the Everything index, recursive scan, the
    "Location" column, and following the list live, #2250). The [Instant Filter](#instant-filter) and
    sorting also work as they are.
  - The check mark is shown only while the current location of the active pane is a flattened view (judged
    only by the shape of the path).
  - If the current location is an ordinary search result, it switches to the flattened view with the
    origin (base) of that search.
  - Searching with `S` from the flattened view gives an ordinary search with the same base (the flattening
    is dropped).
  - The tab name is "With subfolders: {folder name}".
  - Under a folder that drops out of the display by the display rules of the list (the hidden attribute,
    the always-hidden patterns), nothing is shown (#2338). The toggle does not rebuild the search FS; it
    only passes the rules again and re-enumerates, so switching the display of hidden files or the
    temporary suspension of the always-hidden patterns changes the descent on the spot.
  - In live following (following the list, #2250) too, a change under a hidden ancestor is removed along
    with its subtree, and when the hidden attribute is put on a folder, its subtree is removed as well.
    However, **the subtree of a folder whose hidden attribute was removed does not come back through this
    following**; it does not appear until the list is rebuilt next (moving to the folder again,
    re-enumerating with `F5`, and so on).

#### Suspend Always-Hidden Patterns

- **Behavior**: Temporarily disables the always-hidden patterns of `[filter] hide_patterns`, and
  re-enumerates all panes and re-fetches the tree nodes of the current folder of each pane (the same
  range as toggling the display of hidden files).
- **Trigger**: The *View* menu, or the command palette `toggle-global-hide`. It has no default key
  assignment.
- **Details**:
  - It lasts for the session only and is not saved to the config (the patterns are back in effect at the
    next launch).
  - The check mark is shown **only while suspended**.
  - It can be pressed even when no pattern is set (the flag flips but the display does not change).
  - For the setting of the patterns, see
    [configuration.md 1.13](configuration.md#113-quick-filter-and-always-hidden-filter).

#### Filter by Preset

- **Behavior**: Chooses a built-in condition (modified today / this week / this month, 1 MB / 10 MB / 100
  MB or larger) from a popup, adds the corresponding token (`after:2026-09-22 before:2026-09-23` /
  `size:>=1MB`) to the input field of the [Instant Filter](#instant-filter) and applies it on the spot
  (#1356).
- **Trigger**: The *View* menu, or the command palette `filter-preset`. **It has no default key
  assignment** (it can be assigned as `filter-preset` in `[keybindings]`).
- **Details**:
  - If it is not in filter mode, it enters it (other input modes are folded first). If a matching word
    has already been entered, the token is **appended at the end, separated by a space**, so adding
    "Modified this month" to `*.jpg` gives "jpg files of this month". After adding, the caret comes to the
    end (so one character typed next does not erase what was added).
  - The date is the **absolute date** at the moment of choosing, added as a pair of `after:` and `before:`
    (a half-open interval) — with the start alone, even future modification times (clock skew, items
    extracted from an archive) would match "today". There is no token of relative dates. "This week"
    counts from Monday up to the next Monday, and "this month" up to the 1st of the next month.
  - No `attr:hidden` preset is provided. Hidden items are dropped at the time of enumeration when "Show
    Hidden Files" is OFF (the default is OFF), so adding it would always give 0 items. Turning the toggle
    ON behind the scenes would have the side effect of rewriting the per-folder setting, which is too
    heavy for a filtering operation to carry.
  - The candidates are merely shortcuts to a grammar that can be written by typing, and after choosing,
    the input field holds the same string as if it had been typed.
  - **The lower section lists the saved filters (#1451).** The user-defined conditions registered in
    `[[saved_filters]]` are lined up after the fixed table under the headings of "name — condition".
    Unlike the choice of a built-in preset, choosing one **replaces the input field** — the name of a
    saved filter points to the whole condition, so simply adding it to the remaining matching words would
    make the name and the contents disagree. If there are none, the lower section does not appear.
  - **It is not shown in the dropdown of the Omnibar.** The reason is the same as for
    [Mark by Preset](#mark-by-preset) (`F4` / `↑` / `↓` are swallowed so it cannot be chosen with the
    keyboard, and the COMBOBOX copies the heading into the matching word).

#### Search with Saved Filter

- **Behavior**: Chooses a user-defined condition registered in `[[saved_filters]]` from a list of "name —
  condition" and navigates directly to `search://{current folder}?...` from the current location of the
  active pane (#1451).
- **Trigger**: The command palette `search-saved-filter`. It has no default key assignment. It is not
  placed in the menu.
- **Details**:
  - Since it only chooses a registration whose condition is fixed, it does not enter the Omnibar and
    navigates directly, in the same form as [Find Empty Folders](#find-empty-folders). If the current
    location is already a search result, the origin (base) is carried over.
  - If not a single condition can be taken (an empty string, or a registration with only whitespace), it
    does nothing.
  - A name pattern that cannot be read (an unclosed `m/…/`, etc.) is reported with a toast and no
    navigation happens (the same handling as confirming a search with `S`).
  - When there are 0 registrations, the popup shows one disabled row ("No saved filters (add one in
    Settings > Filter > Presets)").
  - The list it invokes is shared with the lower section of [Filter by Preset](#filter-by-preset) and
    [Copy Filtered / Move Filtered](#copy-filtered--move-filtered) (they read the same setting).

#### Toggle Held Filter

- **Behavior**: Moves the matching word of the [Instant Filter](#instant-filter) into the held state /
  releases it (#1347). While held, the same matching word is re-applied at every rebuild, even when
  moving to another folder. It affects the display only, and not the targets of operations such as copy.
- **Trigger**: The *View* menu, the command palette `toggle-held-filter`, or `Shift+Enter` while typing
  in the filter. **It has no default key assignment** (when it comes from the menu / palette, it can be
  assigned as `toggle-held-filter` in `[keybindings]`).
- **Details**:
  - `Shift+Enter` while typing in the filter moves the current matching word into the held state (if it
    is empty, it releases). While held, `/` starts the input with the held word already in it. `Escape`
    during input returns to the held word.
  - `Escape` outside any mode releases the hold (no exit confirmation appears). "Up" (`Backspace`) does
    not release the hold (even when `[filter] clear_on_go_up` is on, if only the held word is applied, the
    first step is not spent on releasing).
  - The hold is **per tab** and is not carried over to a new tab, a duplicate, a restore or a restart.
  - The check mark is shown only while held. It can be pressed even when nothing is held. While typing in
    the filter, it moves the current matching word into the held state; otherwise it starts the input of
    the instant filter (the same as `/`; pressing `Shift+Enter` next holds it).
  - While held, the status bar shows "Held: ‹matching word›" right after the item count.

#### Switch Displayed Columns

- **Behavior**: Toggles the display of each column of the details view on and off. The columns that can
  be switched are Name, Size, Type, Modified, Created (#1500), Status (#1105), Zone (#1373), Tags
  (#1317), and the 6 metadata columns (Date taken, Dimensions, Title, Artist, Album, Pages; #1385).
- **Trigger**: "Visible Columns" in the right-click menu of the column header. The same menu also holds the
  two items "Size This Column to Fit" and "Size All Columns to Fit" (`IDM_VIEW_COL_AUTOFIT` /
  `IDM_VIEW_COL_AUTOFIT_ALL`, #1499).
- **Details**:
  - It is saved as a per-folder view setting (by the same route as the column widths).
  - The Name column is required, so it is shown as a disabled item that is checked and cannot be toggled.
  - For the columns shown by default, and for the origin of each column's value and its sorting, see
    [the column table of listview.md](../ui/listview.md) (the Created, Status, Zone, Tags and
    metadata columns are hidden by default).

#### Toggle Preview Pane

- **Behavior**: Toggles the preview pane on the right side of the window on and off.
- **Details**: It shows the contents and the meta information of the item at the cursor. It can be run
  with the `F3` key and also from the *View* menu. The preview is shown in this pane only; the Quick Look
  popup (`F3`) that existed before #1531 was abolished (because the generation route was shared and only
  the container differed).
- **What it follows** (made explicit in #1408):
  - What it follows is the **cursor (highlight)**, and not the checks (marks).
  - **A re-enumeration of a background pane does not take the preview away** (the replacement of the list
    is made to follow only for the active pane). However, when **the cursor itself moved** in a background
    pane, the preview moves there, because the notification route of the selection has no gate of "is it
    the active pane?". This asymmetry was found in the investigation of #1408; correcting it concerns the
    design of the whole following, so it was left out of the scope of that Issue.
  - **It does not branch on the kind of content.** Images, text, formats left to `IPreviewHandler`, and
    the meta display for anything that fits none of them all go through the same single route (decide the
    target → generate asynchronously → draw). There is no difference such as "it follows for images but
    not for handler-based formats".
  - **It follows inside an archive in the same way.** An entry inside an archive has no real file, so only
    the formats handed to `IPreviewHandler` are written out to a temporary file before being handed over
    (those that are too large fall back to the meta display). Images and text are read without being
    written out.
  - There are two triggers for following: **the movement of the selection / focus** (cursor movement, pane
    switching) and **the replacement of the list itself** (folder navigation, tab switching, `F5`,
    re-enumeration by file watching). The latter is needed because the notification of the former is sent
    only on a difference of the display position and does not carry "which list is being viewed" (when the
    cursor position before and after the move coincide, as when returning with `..`, it is never sent
    even once; #1569).
  - It is redrawn **only when what is shown has changed.** A re-enumeration of the same folder does not
    rebuild it, so "Loading" is not interposed and the manual specification of the character encoding
    (`preview-encoding`) is not released either. The specification is released only **when the display
    target itself changes** (the rescue is for "this file that is garbled right now", and it is not a
    setting to be applied to all files afterward).
  - When 2 or more items are marked (checked), a digest (the count and the total size) is shown instead of
    the individual file. The count and the total size are the same values as "N selected" of the status
    bar (`..` is not counted; #2430). However, the landing row of preview advance (`preview-next` /
    `preview-prev`) and of the slideshow is shown while the cursor stays on that row, even if the marks
    remain (because advancing does not change the marks). When there are 0 to 1 marks, the cursor row is
    the target, and when the cursor is on a folder, the information of that folder is shown.

#### Advance Preview Through Files

- **Behavior**: Advances what the preview shows to the next / previous file of the same folder (#1408).
  What actually happens is a cursor move in the list, and the preview switches by following the cursor.
- **Trigger**: The command palette (`preview-next` / `preview-prev`) and the right-click menu of the
  preview. There is no default key assignment.
  - **When the preview has the focus** (after clicking the body, or while in the in-body search field),
    neither the arrow keys of the list nor the `:` of the command palette reaches it (`:` is handled only
    while the list / tree has the focus). The entry point that remains in this state is the **right-click
    menu of the preview**.
  - To advance by key, assign it to a **function key** in `[keybindings]`. Advancing is on the allow list
    of the [focus-independent commands](keyboard.md), so once assigned it works from the preview body,
    the search field and the address bar as well (handled the same as `F1` / `F3`). **If assigned to a
    character key, it does not work in input fields** — that is a restriction so that keystrokes are not
    stolen, and from the list / tree it works as before.

    ```toml
    [keybindings]
    F11 = "preview-next"
    "Shift+F11" = "preview-prev"
    ```
- **Details**:
  - The targets are **files only**; folders and `..` are skipped.
  - What moves is the **cursor (highlight)**, and the checks (marks) do not change.
  - **It works only while the preview is shown.** When it is hidden, a toast reports it without moving the
    cursor.
  - When there are no more files at the edge of the folder, a toast reports it without moving the cursor.
    If the setting [`[preview] advance_across_folders`](configuration.md#130-preview-preview) is turned
    on, browsing continues into the neighboring folder from there.
- **Rules for continuing into a neighboring folder** (when the setting is on):
  - What it moves to is **the neighboring folder at the same level** (the next / previous folder inside
    the parent folder). One advance crosses only one folder, and it neither descends into a folder nor
    goes up above the parent.
  - The order of the neighbors is **by name**. The sort saved in the parent folder (the order chosen in
    the column header) is not consulted.
  - After crossing, the cursor lands on **the first file** if advancing forward and on **the last file**
    if going back. If the destination has no file at all, it stops on the first row, and advancing once
    more goes on to the next neighbor.
  - Reading the parent folder is **done in the background** (the list stays operable in the meantime). If
    the user has moved to another location or tab before the reading finishes, it silently gives up
    without moving.
  - **It does not work in search results (`search://`) or in the tag list (`tag://`).** The rows lined up
    there are entities in other places rather than "children of the current location", so the relation of
    a "neighboring folder" does not exist. These two are rejected before the parent is read.
  - **Directly under a drive or at the root of an archive, it also ends up stopping at the edge.** In
    these cases the parent is read and then it falls into "no neighbor found" (the parent of `C:\` is the
    drive list and the parent of an archive root is the folder where the archive is placed, and neither
    holds a "neighboring sibling folder"). The result visible to the user is the same toast at the edge.

#### Preview Slideshow

- **Behavior**: Keeps advancing what the preview shows to the next file automatically at a fixed interval
  (#2015). One step of advance is exactly the same as `preview-next` of [Advance Preview Through
  Files](#advance-preview-through-files), and there are no rules of its own for the target, what is skipped, or
  the handling of the edge.
- **Trigger**: The command palette (`preview-slideshow`; toggles start and stop) and the right-click menu
  of the preview ("Slideshow"; a check is shown while running). There is no default key assignment. As
  with advancing through files, it is on the allow list of the focus-independent commands, so if it is
  assigned to a function key in `[keybindings]`, it works from the preview body, the search field and the
  address bar as well.
- **Details**:
  - **It starts only while the preview is shown.** When it is hidden, nothing is started and a toast
    reports it (the same wording as advancing through files).
  - On start, a toast "Slideshow started (every { $seconds } seconds)" appears, and it advances to the
    next after **showing what is shown right now for one interval** (it does not advance at the moment of
    starting).
  - The interval is the setting [`[preview] slideshow_interval_secs`](configuration.md#130-preview-preview)
    (default 5 seconds, 1 to 3600). It is read at every start, so a value changed in "Preview" of the
    settings dialog takes effect from the next start.
  - **It does not branch on the kind of content.** Text and PDF are advanced just like images (the same as
    the specification of following). When only images should be seen, narrow the list to images with the
    instant filter and then start — the slideshow goes around the **displayed rows**, so the narrowing
    takes effect as it is.
  - While it is advancing, it can still be moved manually with the arrow keys or with advancing through
    files (`preview-next` / `preview-prev`). When moved manually, **the interval is counted again from
    that point** (the next automatic advance happens after a full interval following the manual move).
  - **The interval is counted from the moment the content is actually shown.** Even for a target whose
    generation takes longer than the interval, such as the cloud or a large image, it never jumps to the
    next while still "Loading" — the automatic advance waits until the generation finishes and then shows
    it for a full interval. The same holds when continuing into a neighboring folder (while the parent is
    being read, and until the list of the destination appears); no advance is stacked on top meanwhile.
  - There are 4 **conditions that stop it**.
    - `preview-slideshow` was run once more ("Slideshow stopped").
    - It reached the edge of the folder ("Slideshow ended"; in this case "No more files in this folder" of
      advancing through files is not shown). If the setting `advance_across_folders` is on, it does not
      stop and continues into the neighboring folder by the same rules as advancing through files.
    - A tab / pane other than the one it started in became active ("Slideshow ended"; the cursor of
      another tab is not moved on its own).
    - The preview was closed (no toast is shown). It stops on the spot when closed, so it does not resume
      on its own even if closed and reopened.
  - When stopping, if it was still waiting for the reading of the parent for continuing into a neighboring
    folder, the result of that reading is discarded (it never moves to the neighboring folder after being
    stopped). If it had already started moving to the neighboring folder, that move is completed.
  - When it could not move to the neighboring folder (it cannot be opened, or the reading failed), it
    shows that error and ends the slideshow (so the failure is not repeated on the same neighbor at every
    interval).
  - It does not wrap around to the start. The rule of stopping at the edge lies on the side of advancing
    through files, and the slideshow does not rewrite it.

#### Pick Archive File Name Encoding

- **Behavior**: Switches the code page used to read the file names of an archive to another value for
  **that archive only** (#1502).
- **Trigger**: The *View* menu, the right-click menu of the file list, and the command palette.
- **Details**:
  - Pressing it opens a popup of candidates. The first is "Default" (with the value of the setting
    [`zip_filename_encoding`](configuration.md#13-initial-determination-of-zip_filename_encoding) shown
    alongside; however, **if the format declares its own default, that one is shown** — LZH is CP932, not
    the setting value), followed by the candidates UTF-8 / Shift_JIS / GBK / UHC / Big5 / OEM /
    Windows-125x. The value currently in effect gets the check.
  - There are only two ways to decide **the target archive**.
    - When inside an archive: that archive (for multi-level nesting, **the outermost physical
      archive**). The selection in the list is not consulted in this case — what an item inside an archive
      holds is a relative path within the archive, which cannot point to the physical archive.
    - When a physical folder is open: when the target is **exactly one file**, that one. If nothing is
      checked, the single row at the cursor is the target (`..` is excluded). **A folder is not made a
      target** — because a folder named `assets.zip` would pass the extension check.
  - In a place where neither decides it (the cloud, search results, a multiple selection, no target), it
    ends with the toast "Select one archive, or run this inside an archive". **An archive inside an
    archive (nested) itself cannot be the target** — the inner one is extracted to a temporary file
    before being opened, so there is no stable path to tie the specification to.
  - For a format that holds the character encoding of file names inside the archive (every format other
    than ZIP and LZH), it ends with the toast "This format stores the encoding of its file names". The
    judgment is not by the extension but by the declaration of the provider that actually performs the
    decoding (`ArchiveProvider::uses_filename_code_page`).
  - **The specification takes effect on both the listing (browsing) and [Extract](#extract) at the same
    time.** Both look up the same decision point with the same archive path, so "the name shown in the
    list differs from the extracted file name" cannot happen (the invariant of #1283). LZH is outside the
    scope of extraction and creation, so what takes effect is the display of the list only (#1633).
  - When chosen, **all the tabs that have that archive open move to the root of the archive**. When the
    code page changes, the names of the internal folders change with it, so the folder one is in now does
    not exist under the new decoding. If no tab has it open, a toast reports the value chosen.
  - **The specification lasts for the session only and is not left in `config.toml`.** To change it
    permanently, correct the setting `zip_filename_encoding` itself.

#### Enter Archive Password

- **Behavior**: The user **explicitly** deposits the key of an encrypted archive (#2177). The place where
  it is deposited is the custodian shared by extraction, listing, preview and content search
  (`ArchivePassword`, session only), so from the moment of depositing it takes effect on every route that
  reads that archive.
- **Trigger**: The *View* menu, the right-click menu of the file list (listed only when the target is
  decided), and the command palette (`archive-password`).
- **Details**:
  - **Why it is needed**: There are originally two routes that ask for the key — [Extract](#extract), and a
    navigation that tried to open `archive://` and failed with "a key is needed" — but an archive whose
    **header is plain text and only the contents are encrypted** (`rar a -p` / `zip -e` / `-mhe=off` of
    7z) passes the listing and so never reaches the latter, and since rar is outside the scope of
    extraction, the former does not exist either. The preview guides with ""{$name}" is password
    protected. Enter the password from View › "Enter Archive Password" to read it", and this command
    becomes the only entry point. For ZIP / 7z too, it works as the entry point when one wants to read
    only the preview without extracting.
  - **How the target archive is decided** is the same two ways as "Pick Archive File Name Encoding", but
    **the handling of nesting is the opposite**.
    - When inside an archive: **the archive one is in right now** (for multi-level nesting, **the
      innermost shell**). The key differs for each archive, so when one is in `outer.zip!/inner.7z!/`,
      the key of `inner.7z` is deposited (the character code takes effect on the physical root archive
      because the decoding result of the root changes the names inside along with it; a key has no such
      relation). The selection in the list is not consulted in this case.
    - When a physical folder is open: when the target is **exactly one file** and its extension is
      handled by one of the archive providers, that one. A folder is not made a target.
  - In a place where neither decides it (the cloud, search results, a multiple selection, no target), it
    ends with the toast "Select one archive, or run this inside an archive".
  - Even when one is inside an archive, if **the name of that archive cannot be expressed with ordinary
    components only** (the internal path of the inner one in a nest contains `..` or a root component), it
    ends with the toast "Archive name too unusual for a password" (#2190). Such an archive cannot have an
    identity and is outside the scope of keys (#1972, "what cannot be expressed cannot be held"). The
    toast wraps at a fixed width (at most 8 lines), so this wording is kept to a length that can be read
    through (before #2772 it was a single line, and was kept to a length whose tail would not turn into
    `…`).
  - For a format that does not accept a key (tar / lzh / cab / iso, etc.), it ends with the toast "This
    format does not take a password". The judgment is not by the extension but by the declaration of the
    provider that actually performs the decoding (`ArchiveProvider::accepts_password`; true for zip / 7z /
    rar).
  - The dialog is the same as the one that comes up from a failure of enumeration, with only the wording
    becoming "Enter the password for "{$name}"." (it does not say "is password protected" because that
    would be a lie when an unencrypted archive is chosen and the command pressed).
  - **It deposits without checking whether the key works** (the same discipline as the enumeration side;
    the means of trying a key is "reading once more" itself). If it is wrong, for a listing the next
    failure asks again with "Incorrect password", and for the preview it shows "The stored password for
    "{$name}" is incorrect. Enter it again from View › "Enter Archive Password"" — in both cases it
    can be overwritten with this command. **A RAR4 archive with only its contents encrypted has no
    verification value**, so a wrong key looks, in the preview, like the generic "Couldn't generate a
    preview" (it cannot be told apart from a broken archive; what can be overwritten is the same).
  - After depositing, **the list is not redrawn** (the names do not change). If one is inside that archive
    and the preview is shown, only the preview is redrawn. Otherwise (an archive was chosen and the key
    deposited / the preview is folded), a toast "Password for "{ $name }" stored for this session"
    reports it.
  - Even if the enumeration of the same archive fails with "a key is needed" while the dialog is open, a
    second one does not come up, and it is handled according to the answer of the closed one (an input
    reopens it, and a cancel only shows the failure). A cancel is treated as the answer "not needed", and
    the enumeration of the same archive that was running at that time is not asked again.
  - **The key lasts for the session only and is left neither in `config.toml` nor in the log.**

#### Apply View Settings to All Subfolders

- **Behavior**: Recursively applies the view settings of the current folder (the display mode, the icon
  size, the sort, the hidden files, the visible columns, the column widths) to all the subfolders under
  it.
- **Details**:
  - It is run from the *View* menu and the right-click menu of the file list.
  - A confirmation dialog is shown before running. The scan of the subtree proceeds as a background job.
  - Anything other than a real directory tree (search results, the pseudo root of a section, the Recycle
    Bin, a Shell namespace that is not a file system such as This PC or Control Panel) is outside the
    scope and nothing happens (it is not even shown in the right-click menu). This is because running it
    on This PC would scan every child drive in full (#2298). A Shell location that resolves to a real
    folder, such as `shell:Downloads`, is a target.
    Even in the middle of the scan, it does not descend into the children of a Shell namespace that is
    not a file system (This PC, Network, Control Panel, etc. lined up directly under `shell:Desktop`).

#### Reset View Settings for This Folder

- **Behavior**: Discards the individual view settings saved for the current folder (the display mode, the
  icon size, the sort, the group display, the hidden files, the visible columns, the column widths) and
  returns to the defaults. It is the reverse operation of [Apply View Settings to All
  Subfolders](#apply-view-settings-to-all-subfolders).
- **Details**:
  - What it returns to is the **global default (`view_defaults`)**, not the hard-coded default. It only
    deletes the `folder_views` entry, so from then on this folder goes through exactly the same resolution
    route as a folder whose settings were never changed ([settings
    specification](configuration.md#viewproperties)). The settings of other folders and the global
    defaults are not touched.
  - Rather than writing "unset" back item by item, it **deletes the whole entry**. The "no grouping" of
    the group display is saved as the sentinel value `"none"`, so it could not be returned to the default
    with the key left in place.
  - It is reflected by **re-enumerating the current folder**. Only the display of hidden files changes the
    set of items itself, so it cannot be returned by writing a value back to the view. If the same folder
    is also open in another pane or tab, that one returns to the default the next time the folder is
    opened again.
  - Even when run on a folder with no individual settings saved, the screen does not change, so a toast
    reports that ("This folder has no view settings of its own"). The menu item itself is always enabled
    (the judgment "are there individual settings?" would be a read of the settings file, and cannot be
    placed in an enabled condition that is evaluated at every selection).
  - Search results (`search://`) have no per-folder saving, so what can be erased is only the display of
    hidden files that was toggled temporarily for that search result.
  - There is no route to discard everything for all folders at once (delete `[folder_views]` of
    `config.toml` directly).

#### Sync Panes by Path

- **Behavior**: Makes the displayed paths of the two panes of the dual-pane view match (`O` = match the
  opposite pane to the own pane, `Ctrl+O` = match the own pane to the opposite pane).
- **Details**:
  - The pane being synced to navigates as an ordinary navigation, so it is pushed onto the history of that
    pane (`Backspace` / Back returns to the original path).
  - The focus and the active pane do not move. Syncing only matches the display position and does not
    change which pane is the target of operations.
  - If both panes already have the same path open, nothing happens (no history of the same path is
    pushed). Use Refresh (`F5`) when a re-enumeration is wanted.
  - In the single-pane view there is no pane to sync to, so a toast reports it and nothing happens.
  - Virtual paths such as the cloud, archives and search results can be synced too. The pane being synced
    to resolves the file system of that path again, so an archive is reopened.
  - It matches once, on the spot, and does not follow later moves. To keep following, use [Navigation
    Sync](#navigation-sync). If it is run while [Navigation Sync](#navigation-sync) is on, the
    result of the matching (both panes at the same place) becomes the new reference point.

#### Navigation Sync

- **Behavior**: While on, every time one pane navigates to a folder, the other pane follows to the
  corresponding place (#1432; equivalent to `synchronize` of Tablacus and Navigation Lock of Directory
  Opus). It is used when walking two trees of the same shape side by side, as when comparing against a
  backup / mirror. Whichever pane moves, the other one follows (bidirectional).
- **Trigger**: "View > Navigation Sync" in the menu bar (a check is shown while on), and the command
  palette (`toggle-nav-sync` / `nav-sync` / `sync-lock` / `navigation-lock`). **It has no default key
  assignment** (for the same reason as [Swap Pane Contents](#swap-pane-contents)). To use it, assign
  `toggle-nav-sync` in `[keybindings]`.
- **Details**:
  - **Reference point**: The places of both panes at the moment it is turned on are noted as the reference
    point, and from then on every destination is decided from this reference point.
    - **When turned on with both panes at the same place (absolute sync)**: the place of the pane that
      moved is copied as it is to the opposite side. Virtual paths such as the cloud, archives and search
      results are copied too (the same range as [Sync Panes by Path](#sync-panes-by-path)).
    - **When turned on at different places (relative replay)**: "the number of levels gone up from the
      reference point, and the names descended from there" of the pane that moved is applied to the
      reference point of the opposite side. For example, if it is turned on with `C:\proj\src` ⇔
      `D:\bak\proj\src`, and the left enters `C:\proj\src\ui`, the right moves to `D:\bak\proj\src\ui`;
      if the left goes up to `C:\proj`, the right moves to `D:\bak\proj`. A difference in case is regarded
      as the same place.
    - In relative replay, it cannot decide the destination and does not follow in these cases: the
      reference point and the destination have no common ancestor (moved to another drive, etc.); the
      opposite reference point cannot go up that many levels (it would go beyond the root of the drive);
      or the place is a cloud identified by ID (Google Drive, Box), a Shell location, the inside of an
      archive, or an aggregated view of search results or tags. Only absolute sync can copy a move that
      enters an archive or walks inside an archive (adding a name in relative mode does not make an
      archive). That it could not be decided is reported with a toast only once, and not repeatedly until
      it returns to a place where it can follow.
  - **Sync is kept even when it could not follow.** If there is no corresponding folder on the opposite
    side, the opposite side stays at its original place and a toast, not an error, reports it (a failure
    other than "not there", such as permissions or a communication loss, is reported as an error as
    usual). The destination is decided from the reference point every time, so if the pane that moved
    returns to a place that has a counterpart, the opposite side follows again. To retake the reference
    point, turn it off once and then on.
  - **The triggers for following** are only successful moves in the displayed tab of each pane (entering a
    folder, going up, the address bar, a tree selection, Back / Forward, a jump from the history, etc.).
    It does not follow on switching tabs, opening a new tab, or refreshing (re-enumeration). Following is
    triggered at the point when the reading of the list at the destination has finished.
  - **A move that the app made automatically also becomes a trigger for following** — the displayed folder
    disappeared and it retreated to an ancestor, a connection was invalidated and it returned to Home, and
    so on (because the promise of this mode is to keep matching the opposite side to the place of the pane
    that moved).
  - If a following happens while a move started by the user on the opposite side is still loading, the
    following takes priority and cancels that loading.
  - The move on the side that followed is pushed onto the history as an ordinary navigation (`Backspace` /
    Back returns to the original place). The focus and the active pane do not move. If the opposite side
    is already at the destination, nothing happens.
  - If the tab on the opposite side is [locked](#toggle-tab-lock), it is not moved and a toast reports it (it
    is not diverted to a new tab — diverting would add a tab at every move). The toast is shown only once
    until it becomes able to follow.
  - If [Sync Panes by Path](#sync-panes-by-path), [Swap Pane Contents](#swap-pane-contents) or [Open in the Other
    Pane](#open-in-the-other-pane) is run while it is on, the actual places of both panes at the point
    when the loading of that move finishes become the new reference point. Even when the move fails, what
    becomes the reference is the actual place, not the place that was not reached (when it was done
    without moving, it is retaken on the spot). The moves these cause do not become triggers for
    following.
  - While on, the status bar shows "Synced". The state is per window and for the session only, and is not
    saved to `config.toml` (the same as the pause of auto update).
  - It cannot be turned on in the single-pane view (a toast reports it), and when switched to the single
    pane while on (including the case where the last tab of one pane is closed and the pane folds), it
    turns off.

#### Swap Pane Contents

- **Behavior**: The two panes of the dual-pane view move **to each other's displayed path** at the same
  time (equivalent to `cm_Exchange` of Total Commander). It is used when one wants to swap the copy source
  and destination.
- **Trigger**: The command palette (`swap-panes` / `swap` / `exchange`). **It has no default key
  assignment** — the `Ctrl+U` that Issue #1393 gave as an example was taken in #2585 by the launcher of
  user commands ([keyboard specification](keyboard.md)), and assigning a different free key was not adopted
  either, because of the principle of default assignment (#1379) "choose by frequency of use, and do not
  hand out a key merely because it is free". To use it, assign `swap-panes` to a chord of your choice in
  `[keybindings]`.
- **Details**:
  - What is swapped is **only the path of the active tab** of each pane, and the tab composition does not
    move. The selection state is not carried to the destination, and the focus lands on the first item.
  - Both panes navigate as ordinary navigations, so **it is pushed onto the history of both** (`Backspace`
    / Back returns to the original path).
  - As with [Sync Panes by Path](#sync-panes-by-path), the focus and the active pane do not move. Only the
    contents of left and right are swapped.
  - If both panes already have the same path open, nothing happens (because only the history would grow
    while the appearance does not change).
  - In the single-pane view there is no counterpart to swap with, so a toast reports it and nothing
    happens.
  - The two navigations are resolved independently, so if the resolution of one side fails, only that side
    remains at its original path (there is no rollback).

#### Split / Unify Panes

- **Behavior**: Switches the display between 1 pane ⇄ 2 panes.
- **Trigger**: The `1` (single-pane view) / `2` (dual-pane view) keys, "View > Single Pane / Dual Pane" in
  the menu bar, the command palette (`single-pane` / `dual-pane`), and "View > Layout" in the settings
  dialog. In the single-pane state, **dragging a tab to the right edge of the list and releasing it** also
  makes it 2 panes (#1497; if the left pane has 2 or more tabs, that tab is moved to the right pane, and
  if it is the last one, it is duplicated. For details, see [tab_control.md
  §8.4.2](../ui/tab_control.md#842-drag-to-the-right-edge-of-the-list-to-make-2-panes-1497)).
- **Details**:
  - When unifying (`single-pane`) is run, the focus moves to the list view of the left pane. When making
    2 panes (`dual-pane`), the screen is divided into left and right, and each shows an independent
    directory. The opposite pane automatically becomes the destination of copy / move operations.
  - In the menu they are **exclusive radios**, and only the current state is checked.
  - Until #1496, it did not appear anywhere in the menu bar, the command bar or the command palette, and
    the only execution routes were the `1` / `2` keys and the checkbox of the settings dialog (the command
    itself existed in the registry but had no `menu_key` and its `in_palette` was false).
  - When made 2 panes, the second one opens the same place as the active pane. When unified, the right
    pane is discarded and its tab composition is lost as well.

#### Open in the Other Pane

- **Behavior**: Opens the folder at the cursor position (the selected node if the tree has the focus) in
  the other pane, **keeping the current location**.
- **Trigger**: "Open in Other Pane" in the right-click menu of the list / folder tree, a right click on a
  breadcrumb segment (#1714), and the command palette (`open-in-other-pane` / `other-pane` /
  `open-other`). **It has no default key assignment** (for the same reason as [Swap Pane
  Contents](#swap-pane-contents)).
- **Details**:
  - Whereas [Sync Panes by Path](#sync-panes-by-path) copies the current location, this one sends **only the
    chosen place**. The pane at hand does not move.
  - **In the single-pane view, it makes 2 panes and then opens** (#1496). Sync and swap take the contents
    of the opposite pane as their material and so need a counterpart, but here the caller passes the target
    and only the container is missing, so it can be created. The panes are 2 at most, so "open in a new
    pane" and "open in the opposite pane" become one and the same operation.
  - The focus and the active pane do not move. Other folders can be sent one after another.
  - If the opposite pane already has that place open, nothing happens (because only the history would grow
    while the appearance does not change).
  - It is listed in the right-click menu **only for the rows that can be opened**, and the item is not
    shown at all for rows that are not folders or for synthesized listings (`cloud://` / `pinned://`,
    etc.). The judgment is the same single place as for "Open in New Tab".

#### Change Theme

- **Behavior**: Switches the color theme of the application.
- **Trigger**: [Open Settings](#open-settings) ("Settings > Open Settings..." in the menu bar) → the "Theme"
  category of the settings dialog. **There is no direct switching item in the menu bar.**
- **Details**:
  - One is chosen from three kinds: System / Light / Dark.
  - The chosen theme is saved to the settings file and carried over to the next launch.

---

### Tab Operations

#### New Tab

- **Behavior**: Adds a new tab to the currently active pane.
- **Details**: A new tab is by default opened at the path currently displayed. If "New tabs open at" in
  the settings dialog "Navigation > Tabs" is set to "Home", it opens at the [Home
  screen](../ui/home_view.md) (`home://`) instead (`window.new_tab_location`). The setting applies equally
  to the + button of the tab bar and to "New Tab" in the menu. Tabs are managed independently in each
  pane. The insertion position follows `window.new_tab_position` (#1994). The default is the end.

#### Close Tab

- **Behavior**: Closes the currently active tab.
- **Details**:
  - If there is only one tab, nothing happens.
  - The tab that becomes active after closing is **selectable in the settings**
    (`window.close_tab_focus`, #1992). The default is "The tab on the right", i.e. the tab next to the
    closed position, and if no tab remains on the right, it goes to the left (the former behavior). The
    others that can be chosen are "The tab on the left", "The first tab", "The last tab" and "The most
    recently active tab". Under any policy, what is chosen is a **remaining tab**, and when a bulk close
    also removes the neighbor, it is the first tab that remains in that direction. For details, see
    [1.28 of the settings](configuration.md#128-where-to-land-after-closing-a-tab-close_tab_focus).
  - The rule **applies equally to every route of closing** — `Ctrl+F4` / the command / the bulk close
    (others / left / right), and "Close Tab" of the middle click and the right-click menu.
  - Besides the `Ctrl+F4` key, a tab can also be closed by clicking it with the middle mouse button.
  - **A [locked tab](#toggle-tab-lock) is not closed** (#1395). Whether one tries to close it with `Ctrl+F4`,
    a middle click or the right-click menu, it is refused and a warning toast is shown ("Close Tab" in the
    right-click menu is grayed out). A lock is shown at the position of the ×, and pressing it only
    selects the tab.
  - **Closing a non-active tab does not change the displayed tab** (the numbers merely move up by the
    amount closed).
  - "Close Tab" (#1734) in the right-click menu of the tab bar closes **the tab that was clicked** (by the
    same route as the middle click, so if it is the last one, in the 2-pane view the pane itself is
    folded).
  - **If the setting is turned on, the tab is also closed automatically when the displayed folder
    disappears externally** (including deletion, and also a rename or a move to another drive)
    (`watch.on_folder_gone = "close-tab"`, #1991). **The default is off**, and as before it moves to the
    nearest existing parent folder. For the conditions for closing and where it falls (the last one is
    not closed; it is not closed on the removal of a removable drive), see [1.14 of the
    settings](configuration.md#114-automatic-refresh-watch).

#### Open in New Tab

- **Behavior**: Opens the folder at the cursor position as a **background** new tab (#1418).
- **Entry points**: A **middle click** on a folder in the file list / folder tree; "Open in New Tab" in
  the right-click menu of each; the command `open-in-new-tab` (command palette / user-assigned key; there
  is no default key); and "Open in New Tab" in the right-click menu of a breadcrumb segment (#1714).
- **Details**:
  - The displayed tab is not switched. The active pane, the keyboard focus and the directory watching do
    not move either (it is an operation that does not change the visible place, so any number of tabs can
    be opened in a row).
  - The tab is added to **that pane** for a middle click in the list, and to **the active pane** for the
    tree, the command and the breadcrumbs.
  - The loading of the contents runs **the first time that tab is switched to** (until then it stays
    "Loading" and enumerates nothing). Even if many tabs of slow-to-reach places are opened, one is not
    made to wait until looking at them.
  - Only folders are targets. Nothing happens on a `..`, a file or an archive row. In the list, the
    synthesized listings of pseudo roots (`cloud://` / `pinned://` / the top of OneDrive and SharePoint)
    are also out of scope — the item path cannot be resolved by ordinary joining, and if not signed in it
    would fall into the sign-in confirmation modal. A row of search results (`search://`) has the absolute
    path of the entity, so it can be opened as it is.
  - The target of the command is decided by the side focused last (the selected node for the tree, the
    focused row of the list otherwise). Only for the breadcrumbs, **the right-clicked segment itself** is
    the target, regardless of the focused row or the selected node (#1714; for details, see [Address Bar
    specification §9.3](../ui/address_bar.md#93-right-click-menu-of-a-segment-1714)).
  - If "Switch to the existing tab instead of opening a duplicate" (`window.new_tab_find_existing`,
    #1712) in the settings dialog "Navigation > Tabs" is turned on, **when that pane already has a tab at
    the same place, no new tab is made and it switches to that tab**. The default is off (always a new
    tab).
    - Only **the pane where the tab was supposed to be added** is searched. Even if the opposite pane has
      a tab at the same place, it is not merged, and a new tab is added here.
    - Only the tab is switched, and neither the active pane nor the keyboard focus moves (a middle click
      with a hand kept on the tree or the address field does not pull one away from there). However, only
      when the list hidden by the switch held the focus, it is moved to the new list so that the
      destination does not disappear. If the merge target is already the active tab, nothing happens.
    - Whether it is the same place is judged by the normalized `VirtualPath`, so it is not missed even for
      a drive-relative path (`W:`) or a difference in display names on Google Drive / Box.
    - `Ctrl+Insert` and the + of the tab bar are **out of scope**. Those are "one more at the place one is
      in now" = always equal to the active tab itself, so merging would make duplicating a tab impossible.
  - The insertion position follows `window.new_tab_position` (#1994). The default is the end.

#### Previous Tab

- **Behavior**: Switches to the tab one before in the active pane.
- **Details**: When run on the first tab, it wraps around to the last tab.

#### Next Tab

- **Behavior**: Switches to the tab one after in the active pane.
- **Details**: When run on the last tab, it wraps around to the first tab.

#### Duplicate Tab

- **Behavior**: Opens the same place as the reference tab in a new tab and switches to that tab (#1428).
- **Entry points**: The command `duplicate-tab` (command palette / user-assigned key; there is no default
  key) — the reference in this case is the active tab. "Duplicate Tab" (#1734) in the right-click menu of
  the tab bar — the reference in this case is **the tab that was clicked**, which is not necessarily the
  active tab.
- **Details**:
  - The difference from [New Tab](#new-tab) is that it does **not look at** the setting "New tabs
    open at" (`window.new_tab_location`). If that one is set to "Home", `Ctrl+Insert` opens `home://`, so
    it would not be a duplicate.
  - The position where it is added follows the setting of the insertion position
    (`window.new_tab_position`, #1994). The default is the end, and when opened it switches there (the
    same as a new tab). When "Next to the active tab" is chosen, **the reference tab is the clicked tab**
    (the active tab if from the command), and if tabs have already been opened from that tab, the new one
    continues to the right of them (to keep the order of opening; [1.29 of the
    settings](configuration.md#129-insertion-position-of-a-new-tab-new_tab_position)).
  - What is carried over is **the place, the cursor position, the marks (checks), the scroll position and
    the navigation history** (#1993). The new tab right after duplication has not been enumerated yet, so
    the display state is carried over for the time being as "a hint to restore after the enumeration
    completes", and is put back at the point when the list is complete. The identification of the cursor
    uses the entity path as the first candidate, so it points to the same row even if the sort setting
    differs.
  - The history is carried over **together with its position**, so right after duplication "Back" and
    "Forward" can be used just as in the source (if the source is in the middle of the history, the
    forward destinations remain too).
  - The first enumeration is submitted as a re-enumeration of the same path (`Replace`). If it were `Push`
    as with a new tab, the history push at completion would erase the forward side of the carried-over
    history.
  - **The expansion state of the tree is out of scope.** There is one tree per window and it is not held
    per tab, so the same tree is visible even after duplicating — there is nothing to carry over in the
    first place (the same design axis as #1456 saving the expansion state per window).
  - The range that is carried over is **fixed** and is not made a setting.

#### Move / Copy Tab to Other Pane

- **Behavior**: Moves or duplicates the reference tab to the other pane, and makes the opposite pane and
  that tab active (#1417).
- **Entry points**: The commands `move-tab-to-other-pane` / `copy-tab-to-other-pane` (command palette /
  user-assigned key; there is no default key) — the reference in this case is the active tab. "Move Tab to
  Other Pane" and "Copy Tab to Other Pane" in the right-click menu of the tab bar — the reference in this
  case is **the tab that was clicked**. Dragging between tab bars (for details, see [Tab Control
  specification](../ui/tab_control.md#841-drag-to-the-opposite-pane-1417) 8.4.1).
- **Details**:
  - What is carried over is the same as [Duplicate Tab](#duplicate-tab): the place, the cursor position, the
    marks (checks), the scroll position and the navigation history. A move additionally **carries the lock
    state** — a duplicate does not (a duplicate is always treated as a "new tab").
  - A move is not left in the **history of closed tabs** ([Close Tab](#close-tab), #1343), because the
    tab was not closed but merely changed its place.
  - **The last tab of a pane cannot be moved** (the pane would become empty). Running it shows a warning
    toast. A duplicate is not subject to this restriction.
  - **In the single-pane view it does nothing.** The items of the right-click menu are grayed out.
  - The position where it is added follows, from the command or the right-click menu, the setting of the
    insertion position (`window.new_tab_position`, #1994), with the **active tab** of the opposite pane as
    the reference. A drag goes in at the position where it was dropped.

#### Toggle Tab Lock

- **Behavior**: Toggles the lock of the reference tab (#1395). A locked tab **cannot be closed**, and
  **a move that the user starts in place is diverted to a new tab** (the same as Lock Tab of Total
  Commander). A feature for the practice of always keeping a fixed-point folder open.
- **Entry points**: The command `toggle-tab-lock` (command palette / user-assigned key; there is no
  default key) — the reference in this case is the active tab. "Lock Tab" (with a check) in the
  right-click menu of the tab bar — the reference in this case is **the tab that was clicked**. It is not
  placed in the menu bar (none of the `IDM_TAB_*` is placed in the menu bar, #1734), so the command has no
  `checked` predicate, and the check is drawn by the right-click menu directly from the lock of the
  clicked tab.
- **Appearance**: A locked tab draws a lock (Segoe Fluent Icons `U+E72E`) at the position of the ×
  ([Tab Control specification](../ui/tab_control.md) 6.6).
- **Closing operations**: It is refused in every route of [Close Tab](#close-tab) and a warning toast is
  shown. Close Other / Left / Right Tabs leave it silently. If the last one in the 2 panes is locked, the
  pane is not folded either. The automatic close when a folder disappears externally
  (`watch.on_folder_gone = "close-tab"`, #1991) also does not close a locked tab and moves it to the
  nearest existing parent folder (the same as the default behavior).
- **Bypassing moves**: The targets are opening a folder, going up, Back, Forward, a jump from the history,
  address input, the breadcrumbs, a tree selection, search, and sync with the opposite pane (when it hits
  the locked tab of the opposite side by `sync-to-other`, etc.). The merge points are two:
  `NavigationController::navigate_to_path` (`Push`) and `dispatch_prepared` (up / Back / Forward /
  `Jump`).
  - The destination of the diversion is a new tab inserted next to the original tab (the insertion
    position follows `window.new_tab_position`), and it switches to that tab. The new tab is not locked.
  - "Back", "Forward" and "a jump from the history" are carried over **together with the history** — the
    new tab has the same history as the original tab and stands at the position of that destination.
    Opening a folder, going up and address input do not carry the history over (the same as opening in a
    new tab).
  - When diverted to the locked tab of the opposite pane, **the active pane is not swapped**.
  - If the destination is the very place where one is now (the current segment of the breadcrumbs, etc.),
    it is not diverted. The current location to protect does not move, and diverting would only add a tab
    of the same place.
  - **Moves that are not stopped**: a refresh (`Replace`), the first enumeration of a new tab (`Settle`),
    and system-originated retreats — from a vanished folder to an ancestor (#552), from an invalidated FS
    to Home, the sweep-out of the file-name encoding of an archive, and the re-navigation after the
    password input of an encrypted archive. These go through `navigate_to_path_as_fallback` and move on the
    spot even when locked (if they did not move, the tab would stay in a nonexistent place / an invalid
    FS).
- **Carrying over**: It is not carried over to a duplicate ([Duplicate Tab](#duplicate-tab)) or to the tab of
  the diversion destination. It moves together with the tab on reordering. It is kept across restarts
  (`window.left_locked_tabs` / `right_locked_tabs`, [Settings](configuration.md)). The lock of a tab that
  is not saved (network, cloud, search results, etc.) is not saved either.
- **Out of scope**: Switching to the single pane (`single-pane`) closes the tabs of the right pane
  together, but since it is an explicit layout operation, it is not stopped by a lock.

#### Rename Tab / Tab Color

- **Behavior**: Gives a display name (custom name) and a color to the **place** the reference tab has open
  (#1437). What is remembered is not the tab but the path (an exact match of
  `VirtualPath::to_canonical_url()`); the same name and color are given to every tab that has the same
  place open, and when it moves, the decoration of the destination replaces it.
- **Entry points**: The command `tab-rename` (command palette / user-assigned key; there is no default
  key) — the reference is the active tab. "Rename Tab…" and "Tab Color ▸" in the right-click menu of the
  tab bar — the reference is **the tab that was clicked**. The color is menu-only ("None" and 7 colors;
  the current color is checked) and has no command.
- **Name**: The initial value of the input dialog is the current custom name (the current display name if
  there is none). Confirming with an empty field removes the custom name and returns to the folder name.
  Canceling changes nothing. The dialog is not opened directly from the handler; it is opened by posting
  `ModalDialogKind::TabRename { path }` (#1940).
- **Color**: The same fixed palette as tags (`TagColor`). A color band is drawn on the lower edge of the
  tab ([Tab Control specification](../ui/tab_control.md) 6.3.1). It is not drawn in high contrast.
- **Saving**: It is written to `tab_decorations` of `config.toml` at the moment of the change
  ([Settings](configuration.md)). There are two write entries, `tab_ops::set_tab_color` and
  `tab_ops::rename_tab`.

#### Close Other Tabs

- **Behavior**: Closes all the tabs other than the reference tab (#1428).
- **Entry points**: The command `close-other-tabs` (the reference is the active tab of the active pane)
  and the right-click menu of the tab bar (the reference is **the tab that was clicked**, #1734).
- **Details**: A [locked tab](#toggle-tab-lock) is silently left (#1395; Close Left / Right Tabs are the
  same). If there is nothing to close (there is only one tab, or all the rest are locked), nothing
  happens. In the right-click menu, that combination is shown **grayed out** (the judgment is the same
  `close_range_targets` for listing and execution). If the reference is the active tab, the displayed tab
  does not change, but **taking a non-active tab as the reference closes the active tab**, so the cleanup
  of the switch (re-enumeration, re-attaching the watch) runs in that case.

#### Close Tabs to the Left

- **Behavior**: Closes all the tabs to the left of the reference tab (#1428).
- **Entry points**: The same two as "Close Other Tabs" (the command `close-left-tabs` / the right-click
  menu).
- **Details**: If the reference is the first, nothing happens (grayed out in the right-click menu). If the
  reference is the active tab, **the displayed tab does not change** (the numbers merely move up by the
  amount closed).

#### Close Tabs to the Right

- **Behavior**: Closes all the tabs to the right of the reference tab (#1428).
- **Entry points**: The same two as "Close Other Tabs" (the command `close-right-tabs` / the right-click
  menu).
- **Details**: If the reference is the last, nothing happens (grayed out in the right-click menu).

#### Reopen Closed Tab

- **Behavior**: Reopens the most recently closed tab and switches to that tab (#1343). Repeating it goes
  back one tab at a time.
- **Entry points**: The command `reopen-closed-tab` (alias `undo-close-tab`; command palette /
  user-assigned key; there is no default key) and the right-click menu of the tab bar (it also appears on
  the blank area; grayed out if the history is empty). There is also an entry point that chooses a row of
  a closed tab from the [Tab List](#tab-list) (#1392).
- **Details**:
  - What is recorded is **when the user closed the tab** — `Ctrl+F4`, a middle click on the band / ×,
    "Close" and "Close Other / Left / Right Tabs" of the right-click menu, and when the last one of a pane
    was closed and the pane itself was folded. There are two things that are not recorded: a tab that was
    closed automatically because the displayed folder disappeared (#1991. It is a place judged to be
    "definitely gone", so even when reopened, the same enumeration failure would run the same judgment and
    close it again, and the same record would keep returning to the top and the records beneath would
    never be reached), and the tabs of the right pane that vanish when switching from the dual pane to the
    single pane (that is a mode switch and not a "close", and the history would be flushed away by the
    number of tabs of the right pane).
  - The history kept is **the latest 20** in a session (`CLOSED_TAB_HISTORY_LIMIT`). The oldest ones drop
    off. Restoration after closing the window is out of scope (the tabs at exit are the job of layout
    persistence).
  - The position it returns to is **the position at the time of closing** (for one closed in the same
    pane, the original display index; if the number of tabs has decreased, it is rounded to the end). The
    setting "New tabs are added" (`window.new_tab_position`, #1994) is **not applied** — for the same
    reason as the restoration of tabs at startup, restoring the original order is what makes sense. When
    a tab closed in another pane is reopened, it goes to the end (from the command it opens in the active
    pane, and from the right-click menu in the pane of the bar that was clicked). "The same pane" is
    judged by the identity of the pane (`PaneId`) — when the left pane was folded and the right pane was
    promoted to number 0, or when it was made 1 pane and then 2 panes were created again, it is a
    different pane, so it goes to the end.
  - What is carried over is the same three as for the duplicate of a tab (#1993) — **the navigation
    history (Back / Forward), the cursor position, and the marks (checks) and the scroll position**. The
    display state is carried over as a hint to restore after the enumeration completes. The first
    enumeration is submitted with `Replace`, as with a duplicate.
  - If the history is empty, nothing happens.

#### Tab Sets

- **Behavior**: Saves the tab composition of both panes under a name (`tab-set-save`), and later chooses
  one from a list and opens it by **replace** (`tab-set-open`) or **append** (`tab-set-append`). One that
  is no longer needed is erased with `tab-set-delete` (#1396).
- **Entry points**: All four are from the command palette / user-assigned keys (there is no default key).
  Saving and "Open (replace)" are also in the right-click menu of the tab bar (they also appear on the
  blank area).
- **What is saved**: The tabs of each pane (the place and the lock, #1395), the active tab of each pane,
  1 / 2 panes, and the active pane. The window dimensions and the display state of the tree and the
  preview are not included.
- **Tabs that can be saved**: They are narrowed by **the same criterion** as the saving of tabs at exit
  (the `left_tabs` family) — the cloud, SFTP / FTP / WebDAV / S3, `search://`, Shell namespaces and UNC
  are dropped (there is no way to wait for the sign-ins and connections of multiple tabs when reopening).
  If any tab was dropped, the count is shown in the toast after saving (the toast wraps at a fixed width
  and the tail is omitted beyond 8 lines, so the count is put at the head of the sentence), and if not a
  single one remains, it is not saved. If only the right pane remains, it is saved as the left pane (it
  becomes a set of 1 pane).
- **Name**: The combo of the input dialog lists the existing names. If it exactly matches an existing
  name, a confirmation of overwriting is inserted, and it is replaced on the spot without changing the
  order of the list. Leading and trailing whitespace is dropped, and if it is empty, it is not saved. Up
  to 64 can be saved (the number that fits in the popup of the list), and a new name beyond that is
  refused.
- **Replace**:
  - The number of panes is matched to the set (2 → 1 pane folds the right pane. Making a single pane is
    outside the scope of locks — the same as [Lock Tab](#toggle-tab-lock)).
  - In each pane, **the tabs of the set are appended to the end first**, and then the old tabs are closed.
    A locked old tab is not closed and remains before the tabs of the set. The closed old tabs enter the
    record of [Reopen Closed Tab](#reopen-closed-tab) (the tabs of the right pane folded in 2 → 1 pane
    do not enter — the same handling as a pane switch).
  - It switches to the active tab and the active pane of the set.
- **Append**: Appended after the current tabs, and the active tab is not moved. A set of 2 panes is
  appended pane by pane (for a window of 1 pane it is made 2 panes; the first tab that is then created
  automatically in the right pane is closed), and a set of 1 pane is appended to the active pane.
- **The right tab that is made automatically**: The first tab that is made automatically in the right
  pane when going from 1 → 2 panes (the current location of the active pane) is closed in both replace and
  append, and is not left in the record of closed tabs either (it is not a tab the user opened).
- **Common**: The settings "Switch to the existing tab instead of opening a duplicate" (#1712) and "New
  tabs are added" (#1994) are **not applied** — in order to reproduce the saved order; if merging were
  applied, in a replace the old tab at the merge destination would be closed as it is and a tab of the
  set would be missing. The enumeration of the opened tabs is deferred until that tab is displayed, as
  with a background tab (#2054). The existence of the place is not checked (if it is gone, the list of
  that tab shows the failure).
- **Storage location**: `tab_sets.toml` beside the exe ([Settings
  specification](configuration.md#24-tab-sets-tab_setstoml)).

#### Tab List

- **Behavior**: Lines up the open tabs and the recently closed tabs in a one-column popup, narrows them
  down, and switches to / reopens the chosen tab (equivalent to `cm_SrcTabsList` of Total Commander and
  the Tab Switcher of Directory Opus. Issue #1392).
- **Trigger**: `Ctrl+↓`, and the command palette (`tab-list` / `tabs` / `switch-tab`).
- **Details**:
  - The container is the same as the command palette of the Omnibar (`OmnibarMode::Tabs`). Typing
    narrows down, `↑` / `↓` select, `Enter` confirms, and `Esc` cancels. The COMBOBOX copies the string
    of the selected row into the edit field.
  - The order is a single column of: the tabs of the active pane in the order of last activation (**the
    currently displayed tab is not listed**) → the tabs of the opposite pane (the displayed one first) →
    the history of [Reopen Closed Tab](#reopen-closed-tab), newest first. Pressing `Enter` with
    nothing typed switches to "the tab that was active just before" with the field left empty (a
    round trip to the previous point, like `Alt+Tab`).
  - In the 1-pane view, no prefix is put on the rows. In the 2-pane view, `Left:` / `Right:` are put to
    show the pane they belong to. Choosing a row of the opposite pane **also switches the active pane**
    (the switch itself merges into the same `activate_tab` as [Previous Tab](#previous-tab) / [Next
    Tab](#next-tab)).
  - The rows of closed tabs are given the prefix `Closed:` and lined up at the end of the list, newest
    first. Choosing one takes out **only that record** and reopens it in the active pane (the position it
    returns to and what is carried over are the same as [Reopen Closed Tab](#reopen-closed-tab)).
  - Matching is done against both the name and the path of the tab (prefix match > substring match >
    subsequence).
  - The rows are held by the identity at the time the popup was opened. If the corresponding tab has
    disappeared while it was open, for example by being closed, choosing it does nothing (the same rule as
    the [History List](#history-list)).
  - The target is always based on the active pane, and it can be opened even when the tree view has the
    focus. While typing in the Omnibar the binding table is not effective, so `Ctrl+↓` there stays as the
    combo box default.
  - It is not placed in the menu bar.
  - If there is only one tab and no record of closed ones, an empty list opens.

#### Move Tab Left / Right

- **Behavior**: Moves the active tab one place left / right on the tab bar (#1428). The keyboard version
  of reordering by dragging with the mouse.
- **Details**:
  - What changes is **only the order of lining up**, and the displayed tab does not change (the moved tab
    follows with the selection kept).
  - **At the ends nothing happens** (unlike switching to the previous / next tab, it does not wrap
    around). If it jumped to the head every time right is pressed on the last tab, the whole row would
    rotate in the middle of reordering.
  - If the place it moved to is outside the visible range of the tab bar, it scrolls to there.

#### Select Tab by Number

- **Behavior**: Switches directly to the 1st to 8th tab, or the last tab, of the active pane (#1428).
- **Details**:
  - The number is **the order of the tabs of that pane**, and 1 is the first. `select-last-tab` points to
    the end regardless of the number of tabs.
  - If there is no tab of the specified number, **nothing happens**. Even if "to the 5th" is pressed when
    there are 3 tabs, it does not pull in to the end (a display that jumps from a mistaken press does more
    harm).

> **About the default keys**: The 15 commands added in #1428 and "Reopen Closed Tab" (#1343) **all have
> no default key**.
> They are run from the command palette (except selection by number) and from `[keybindings]` of
> `config.toml`.
> The reason `Ctrl+1` to `Ctrl+9` (selection by number) and `Ctrl+Shift+K` (duplicate), which other file
> managers use, cannot be made defaults is as follows.
>
> - The start modifier of the incremental search (by default forward `Shift` and backward `Ctrl+Shift`)
>   + a letter is a **reserved band** (`Ctrl+Shift+K` is the start of the backward direction. All 26
>   letters. The start modifier can be changed in `[incremental_search]`, #1380).
> - `Ctrl+1` / `Ctrl+2` / `Ctrl+3` are **already taken**. By the modifier fallback they fall to the plain
>   `1` / `2` / `3`, and the display-mode switching (single pane / dual pane / tree display) runs. If only
>   the free `Ctrl+4` to `Ctrl+9` were handed out, the number and the digit would be misaligned, so they
>   are not handed out.
>
> If one wants to assign selection by number to the `Ctrl` tier, those that do not collide are `Ctrl+4`
> to `Ctrl+9`.
> For details, see [Keyboard Shortcut List § `Ctrl` tier and `Alt`
> tier](keyboard.md#ctrl-tier-and-alt-tier).

---

### Search / Omnibar

`/`, `S` and `:` all start the input field of the address bar row (the Omnibar) in a different mode. They
can be pressed whichever of the list view and the folder tree has the focus. `Escape` returns to the
breadcrumb display.

#### Incremental Search

Detailed specification: [incremental_search.md](incremental_search.md)

#### Instant Filter

- **Behavior**: Empties the input field, enters the filter mode, and narrows the current list by the
  typed word. In a tab where a [held filter](#toggle-held-filter) (#1347) is applied, it enters
  with the held word put in the input field (and fully selected).
- **Details**:
  - The narrowing is reflected at every typed character. An empty input is treated the same as
    "unfiltered".
  - During filtering, the path display does not overwrite the input through the automatic background
    refresh.
  - `Enter` returns the focus to the list (the narrowing is kept). `Escape` releases it — in a tab that
    is holding, it returns not to all items but to the narrowing by the held word. `Shift+Enter` moves the
    current matching word into the held state (if empty, it releases the hold).
  - **The mode is tied to the list where it was started (the pane and the tab)** (#2216). Even if one
    moves to the opposite pane with `Tab` / [`F6`](#focus-other-pane) / the mouse while narrowed,
    the narrowing remains, and the `Escape` afterward releases **the side where it was started**
    wherever the focus is (the list on the opposite side is not touched). A re-enumeration of the
    opposite side (`F5`, file watching) is independent of the mode, and even if the same folder is open,
    the matching word never flows to the opposite side. Pressing `/` on the opposite side is a
    re-attachment — it releases the narrowing of the side where it started, and then enters again from
    the current pane as the origin with an empty input. **In the meantime, the address bar row keeps
    showing the matching word of the side where it started** (the breadcrumbs and the drive bar do not
    follow the current location of the opposite side. What follows is the tree and the tab band). To see
    the current location of the opposite side in the band, release it with `Escape`.
  - **It is folded when the list where it was started moved to another folder, when the tab was switched
    in that pane (even to the same folder), or when that tab or pane was closed.** On a re-enumeration of
    the same folder (the completion of a file operation, file watching, `F5`), the matching word is
    re-applied to the new list even if the side where it started is in the background.
  - If the setting `[filter] clear_on_go_up` (default off) is turned on, ["Up"](#go-to-parent-directory)
    during narrowing is **first spent on releasing the filter**, and pressing it once more moves to the
    parent folder. When only `/` has been pressed and the matching word is empty, there are no hidden rows,
    so it moves as it is without interposing a release. In a tab that is holding, the first step is used
    to return to the held word only while retyping from the held word, and if it is the held word as it
    is, it moves without interposing a release.
  - In addition to narrowing names with a wildcard mask such as `*.jpg` or multiple masks separated by
    `;`, writing `m/…/` narrows by a regular expression (#1444. A partial match is the default; putting
    `(?-i)` at the head makes it case-sensitive). **A regular expression that cannot be read — an
    unclosed one, an empty body, one that cannot be compiled — falls back to a partial match of the
    string as written** (because making it conditionless would return to displaying all items). Further,
    lining up `type:` / `after:` / `before:` / `size:` / `attr:` separated by spaces narrows by AND
    (#1356). How to write them is the same as the [Search Mode](#search-mode). `content:` / `empty:` /
    `tag:` do not work because they cannot be evaluated by the redraw of the list.
  - **`/` while the tree has the focus narrows the tree** (#1447. It can also be entered from the command
    `tree-filter` and the tree margin menu). The matching rules are the same, and only the matched folders
    and their ancestors are shown. Only the nodes that have been loaded are searched, and the inside of
    unexpanded folders is not searched. `Enter` moves the focus to the tree with the narrowing kept (the
    same for `Shift+Enter`; there is no holding), and releasing with `Escape` returns to the original
    expansion state and shows the current folder. Unlike the narrowing of the list, it is not folded by a
    pane switch or by the list moving to another folder. For details, see [Tree View
    specification](../ui/treeview.md#tree-filtering-1447).

#### Search Mode

- **Behavior**: Empties the input field, enters the search mode, and with `Enter` navigates to a
  `search://` path and lists the search results. The default keys are `S` and `Ctrl+F` (#2587).
- **Details**:
  - The origin of the search is the folder opened by **the pane that started the mode**, and the result
    also opens in that pane (#2216. Even if the pane on the opposite side is clicked while typing the
    search word, the confirmation opens on the side where it started). Besides local folders, cloud
    folders (Google Drive / OneDrive / SharePoint / Dropbox / Box), connection-type folders (SFTP / FTP /
    WebDAV / S3, #1388) and the Recycle Bin can be the origin. The conditions under which the mode is
    folded and the re-attachment when opened again on the opposite side are the same as the [Instant
    Filter](#instant-filter).
  - The input is interpreted with a token grammar such as `report type:image after:2026-01-01`. The name
    part is a regular expression if written as `m/…/` (read the same as the instant filter, #1444);
    otherwise, if it contains `*` / `?`, a whole-match of a wildcard mask (read the same as the instant
    filter, #2217); and if neither, a partial match.
  - If not a single condition can be taken (whitespace only, etc.), it cancels the mode without moving.
  - From a cloud origin, the search feature of each service is used. The results are shown page by page,
    and if one moves to another place midway, it is cut off. `content:` (content search) can also be used
    by this route. When the search word is a mask or a regular expression, the search API of the service
    is not used and the subtree is walked as with Google Drive (because the specification of each service
    has no reading of wildcards / regular expressions. A regular-expression word is not sent to the index
    or the server either, and falls to a recursive scan. #1444. The same handling as a mask).
  - **Only Google Drive is an exception**, and it walks the subfolders one by one with the API. The search
    of Google Drive has no means to limit to the subtree, and even a search of My Drive as a whole also
    picks up "Shared with me" and returns items outside the origin. It takes time depending on the number
    of items and the depth, and if `content:` is specified, it does not move and notifies that it is not
    supported (the conditions of name, type and date modified can be used).
  - **The content search of Dropbox is limited to the Professional / Business or higher plans.** In Basic
    only file names are indexed, so even if `content:` is specified, a match in the body will not be found.
  - The type (`type:`) and the date modified (`after:`) cannot be expressed accurately in the search
    syntax of the service, so the app narrows the results again before showing them.
  - If the cloud is not signed in, it gives the same error as when that folder is opened directly.
  - **From a connection-type (SFTP / FTP / WebDAV / S3) origin, the subtree is walked one by one** (#1388;
    because the server side has no search mechanism). The results are shown in the order found, and if one
    moves to another place, it is cut off. `content:` can also be used, but it **downloads and reads the
    candidate files that passed the conditions of name, type and date modified one by one** (files over 8
    MiB are not read. In S3, the number of GET requests and the transfer volume are billed as they are).
    `in:` is refused with "Search folders (in:) cannot be specified for this location". When the
    connection or authentication to the origin fails, the error is notified (it does not guide to the
    connection dialog as when `sftp://` is typed directly into the address field). If the connection is
    lost in the middle of the scan, it also ends with an error without showing missing results.
  - **The Location column** (the folder where the result resides) is shown for items deeper than directly
    under the origin. The separator is `\` for a local origin and `/` for a cloud / connection-type
    origin.
  - **From the Recycle Bin origin, only directly under it is searched** (#1586). It does not descend into
    deleted folders — what can be returned to the original place are only the items directly under the
    Recycle Bin, so lining up the contents too would mix in items that cannot be [restored](#restore) in the
    results. From the result list, [Restore](#restore) and [Delete Permanently](#delete-permanently) can be done just
    as from the list. In the Recycle Bin, `content:`, `after:` and `empty:folders` cannot be specified
    (because neither the contents of items nor the date modified can be obtained), and it does not move
    and notifies that it is not supported.

#### Find Empty Folders

- **Behavior**: Recursively scans under the current folder and lists the substantially empty folders as
  search results.
- **Trigger**: "Tools > Find Empty Folders" in the menu bar, and the command palette. It has no default
  key assignment.
- **Details**:
  - The condition is fixed, so it does not enter the Omnibar and navigates directly to
    `search://{current folder}?empty=folders`.
  - If the current location is already a search result, the origin (base) of that search is carried over
    (`search://` is not nested).
  - The rows of the results have the paths of the entities, so they can be multiply selected as they are
    and [deleted](#delete) (to the Recycle Bin, [Undo](#undo) possible).

#### Command Palette

- **Behavior**: Empties the input field, enters the command mode, narrows by feature name / command name /
  alias, and runs the chosen command.
- **Details**:
  - Right after starting, all commands are listed as candidates, and they are narrowed by fuzzy matching
    according to the input. For the matching targets and the priority, see [Command Name System §
    Filtering in the Palette](#filtering-in-the-palette).
  - Each row shows the command name alongside the feature name (`Duplicate  —  duplicate`). This is so
    that words that can be typed without using an IME are always on the screen.
  - `Enter` runs the selected candidate (the first one if none is selected). When a command name or alias
    has been typed in full, that command always comes first (because the word space is unique).
  - Commands with no key assignment ([Copy Folder Path](#copy-folder-path), [Batch
    Rename](#batch-rename), [Synchronize Folders](#synchronize-folders), [Find Empty
    Folders](#find-empty-folders), [Open terminal here](#open-terminal-here), [Verify
    Files](#verify-files), [Calculate Folder Size](#calculate-folder-size), etc.) can also be run from
    here.
  - Commands that cannot be run in the current context do not appear as candidates (the enabled
    conditions are shared with the menu and the command bar).

---

### Network Connections

#### Sign in to Microsoft 365

- **Behavior**: Authenticates with a Microsoft 365 account and enables access to SharePoint and OneDrive
  Business.
- **Details**:
  - It is run from the Network menu.
  - The OAuth authentication flow starts, and the authentication wait dialog is shown.
  - After successful authentication, the SharePoint file system and the OneDrive Business file system
    become available.
  - If already authenticated, the authentication flow is skipped and only the file systems not yet created
    are initialized.

#### Sign out of Microsoft 365

- **Behavior**: Releases the authentication of Microsoft 365 and disconnects the connections to SharePoint
  and OneDrive Business.
- **Details**:
  - It is run from the Network menu.
  - It discards the token and invalidates the SharePoint / OneDrive Business file systems.

#### Sign in to OneDrive Personal

- **Behavior**: Authenticates with a Microsoft personal account and enables access to OneDrive Personal.
- **Details**:
  - It is run from the Network menu.
  - The OAuth authentication flow starts, and the authentication wait dialog is shown.
  - After successful authentication, the OneDrive Personal file system becomes available.
  - If already authenticated, the authentication flow is skipped.

#### Sign out of OneDrive Personal

- **Behavior**: Releases the authentication of OneDrive Personal and disconnects the connection.
- **Details**:
  - It is run from the Network menu.
  - It discards the token and invalidates the OneDrive Personal file system.

#### Sign in to / out of Google Drive

- **Behavior**: Authenticates with a Google account and enables / releases access to Google Drive.
- **Details**:
  - It is run from the Network menu.
  - Signing in starts the OAuth authentication flow and shows the authentication wait dialog. After
    success, the Google Drive file system becomes available.
  - Signing out discards the token and invalidates the Google Drive file system.

#### Sign in to / out of Dropbox

- **Behavior**: Authenticates with a Dropbox account and enables / releases access to Dropbox.
- **Details**:
  - It is run from the Network menu.
  - Signing in starts the OAuth authentication flow and shows the authentication wait dialog. After
    success, the Dropbox file system becomes available.
  - Signing out discards the token and invalidates the Dropbox file system.

#### Sign in to / out of Box

- **Behavior**: Authenticates with a Box account and enables / releases access to Box.
- **Details**:
  - It is run from the Network menu.
  - As with Google Drive, it is the **BYO credentials** method. If `client_id` / `client_secret` are not
    registered, it does not start signing in and shows a message urging the setting (the registration is
    in the Box category of the settings dialog).
  - Signing in starts the OAuth authentication flow and shows the authentication wait dialog. After
    success, the Box file system becomes available.
  - Signing out discards the token and invalidates the Box file system.

#### SMB Connect

- **Behavior**: Connects to SMB (a network share).
- **Details**:
  - "Connect to SMB Share" connects by entering the host / share and the authentication information. When
    the connection succeeds, the active pane moves to that UNC path. When it fails, after showing an error
    dialog, if it is a failure that input can fix (an authentication error, access denied 5, unknown share
    name 67, 1244, 31; `needs_connect_dialog`, #2503), it reopens the input dialog with the previous input
    values (the password empty) to urge re-entry. Other failures such as unreachability end by showing the
    error. The classification and the initial values of the reopening are canonically defined in [smb.md
    §2.1](../filesystem/smb.md#21-new-connection).
  - "Manage SMB Connections" lists, edits and deletes the saved connections (the connection information is
    persisted).

#### SFTP Connect

- **Behavior**: Connects to an SFTP server and makes it browsable as `sftp://`.
- **Details**:
  - A dialog opens in which the host / port / user / credentials (a password or a private key) are
    entered.
  - Before authentication, a **TOFU confirmation of the host key** is performed. For an unknown host, or
    when it does not match the recorded key, the fingerprint is presented and acceptance is confirmed. The
    accepted key is recorded.
  - Next, the credentials are verified in advance by actually connecting. This is so that wrong
    credentials are not saved or cached.
  - On success, it moves to the root of the server (`/`). If saving the credentials was chosen, they are
    encrypted with DPAPI and persisted.
  - Also when `sftp://user@host:port` is typed into the address bar and it was not connected, this dialog
    opens with the initial values filled in.

#### FTP / FTPS Connect

- **Behavior**: Connects to an FTP / FTPS server and makes it browsable as `ftp://` / `ftps://`.
- **Details**:
  - The flow is the same type as [SFTP Connect](#sftp-connect). Only when FTPS is chosen, a **TOFU
    confirmation of the server certificate** is performed before authentication.
  - The advance verification of the credentials, the persistence with DPAPI, and the move to the root
    after connecting are also the same as SFTP.
  - Starting as a fallback from the address bar is also supported.

#### WebDAV Connect

- **Behavior**: Connects to a WebDAV server and makes it browsable as `webdav://` / `davs://`.
- **Details**:
  - The flow is the same type as FTP / FTPS, and only when HTTPS (`davs://`) is chosen is a TOFU
    confirmation of the certificate performed.
  - In the advance verification it actually goes through to `PROPFIND`, and checks both the credentials
    and the start path.
  - On success, it moves to the start path specified in the dialog.
  - Starting as a fallback from the address bar is also supported.

#### S3 / S3-Compatible Storage Connect

- **Behavior**: Connects to S3 and S3-compatible storage and makes it browsable as `s3://` /
  `s3http://`.
- **Details**:
  - The host / port / access key ID / secret access key / region / start path are entered.
  - **A TOFU confirmation of the certificate is not performed.** The target services (AWS / Wasabi / R2,
    etc.) have certificates of public CAs, so it is left to the ordinary verification, and a self-signed
    development server uses the plain-text `s3http://`.
  - For the advance verification, if the start path contains a bucket, it issues **a listing of that
    bucket**, and if it does not, `ListBuckets`. Fixing it to `ListBuckets` would not even let a
    least-privilege key granted only on a specific bucket (without `s3:ListAllMyBuckets`) be registered.
  - The identity of a connection is **(scheme, host, port, access key ID)**, so the same endpoint can be
    used with multiple accounts.
  - Starting as a fallback from the address bar is also supported.

#### Seafile Connect

- **Behavior**: Connects to a Seafile server through the Web API and makes it browsable as `seafile://`
  (HTTPS) / `seafilehttp://` (plain-text HTTP) (#2537). A sync client (SeaDrive / Seafile Client) is not
  required.
- **Trigger**: "Connect to Seafile..." in the Network menu, the command palette (`seafile-connect`), "New"
  in Manage Connections, and typing `seafile://` into the address bar (if not connected, it falls back to
  the dialog).
- **Details**:
  - The server / port / user name (an email address) / password / two-factor authentication code
    (optional) / HTTPS / whether to save the credentials are entered.
  - An API token is obtained with the password, and **only the token is saved** (encrypted with DPAPI).
    The password is not saved. This is because an account with two-factor authentication enabled cannot
    reconnect with the password alone, and the token is one per user (the same value at every sign-in), so
    reconnection is possible with that alone.
  - If two-factor authentication is enabled and the code is empty, at the point the server requests it,
    the dialog is reopened with the input values kept, and the code field is pointed at to notify.
  - The identity of a connection is **(scheme, host, port, user name)**.
  - **A TOFU confirmation of the certificate is not performed** (as with S3, it is left to the ordinary
    verification; a self-signed development server uses the plain-text `seafilehttp://`).
  - When the connection succeeds, it moves to the library list (the root). Libraries are **identified by
    ID, not by name**, so the address bar shows them in the form `seafile://user@host/<library ID>/…`
    (because libraries of the same name can be lined up).
  - Even if a connection is deleted, **the token on the server side is not revoked** (it would sign out
    even the other clients of the same account).

#### MEGA Connect

- **Behavior**: Connects to MEGA (mega.nz) through the API and makes it browsable as `mega://` (#2536). A
  sync client (MEGAsync) is not required.
- **Trigger**: "Connect to MEGA..." in the Network menu, the command palette (`mega-connect`), "New" in
  Manage Connections, and typing `mega://` into the address bar (if not connected, it falls back to the
  dialog).
- **Details**:
  - The email address / password / two-factor authentication code (optional) / whether to save the sign-in
    state are entered. The connection target is fixed to `mega.nz`, so there is no input of a server.
  - A session is obtained by signing in with the password, and **only the session is saved** (encrypted
    with DPAPI). The password is not saved. MEGA is end-to-end encrypted, and the session contains the
    master key needed to decrypt names and contents, but it is saved only in the form wrapped with the key
    that the server holds.
  - If two-factor authentication is enabled and the code is empty, at the point the server requests it,
    the dialog is reopened with the input values kept (the same as Seafile).
  - The identity of a connection is the **sign-in name** (case-insensitive). The address bar takes the form
    `mega://<email address>/<node handle>/…`, and folders are **identified by node handle, not by name**
    (because items of the same name can be lined up in the same folder).
  - Deleting a connection also **closes the session on the server side** (a MEGA session is separate for
    each sign-in and does not involve other clients).

#### Manage Connections

- **Behavior**: Lists the **saved connections** of SFTP / FTP / WebDAV / S3 / Seafile / MEGA, and does
  New, Edit, Disconnect and Delete.
- **Trigger**: "Manage Connections..." in the Network menu, and the command palette
  (`connection-manage`).
- **Out of scope**: SMB is handled by [Manage SMB Connections](#smb-connect), and the cloud by [Manage Cloud
  Connections](#manage-cloud-connections) (SMB establishes a connection of the OS and the cloud edits registered
  folders, so the data models differ).
- **Details**:
  - The list has 3 columns: Protocol / Endpoint / Status. **"Connected" in the Status column means "the
    app holds the file system of this endpoint", and not whether a socket is open at this very moment**
    (connection-type FSs are all lazily connected).
  - "New" has the protocol chosen, and then opens the connection dialog of each protocol as it is
    (including the TOFU confirmation and the advance verification of the credentials). When the connection
    succeeds, this dialog is closed and it moves to that connection target.
  - "Edit" opens the same connection dialog with the saved values as the initial values. **Only the items
    saved in the profile are filled in** — values that are not part of the identity of the connection (the
    start path of WebDAV, the start bucket of S3) are not saved and so stay empty. If the connection target
    itself (scheme / host / port / access key ID) is changed, the old entry and the old credentials are
    deleted after saving again (leaving them would leave them as orphans).
  - "Disconnect" only invalidates the file system and removes it from the cache, and **the saved
    connection settings remain**. The next time one navigates to that path, it reconnects automatically
    with the saved credentials (connecting with a different, newly created file system; the invalidated one
    does not come back to life). To disconnect permanently, use "Delete".
  - "Delete" disconnects and then erases even the connection settings, the saved credentials, and the
    trust records of host keys / server certificates. It cannot be undone, so a confirmation listing what
    will be erased is inserted. If deleting the credentials or the trust records fails, it aborts with the
    connection settings left (because if the row disappeared from the list, the same operation could not be
    redone).
  - **Tabs that had a disconnected / deleted connection open move to Home, whether active or in the
    background.** A background tab is not displayed, so only the move is done, and it is loaded when
    switched to.
  - **The file system of a released connection is invalidated, and all later operations fail.** Merely
    removing it from the cache would not reach the tabs and running jobs that hold a file system already
    handed out (in particular, for WebDAV / S3 the HTTP client would remain holding the credentials). The
    I/O in progress may run to completion, but after that the same connection is never reused (for SFTP /
    FTP, the connection that a transfer returned is also closed without being returned to the pool).
  - **A cloud sign-out is reflected to the tabs by the same mechanism** (each sign-out of the Network menu,
    not [Manage Cloud Connections](#manage-cloud-connections)). Invalidating on the file system side is needed
    only for the connection types; for the cloud, the credentials are held by the authentication service,
    so at the point the token is erased by the sign-out, nothing can be done from the old file system. Note
    that when only a background token refresh has failed, the tabs are not moved (because it is not the
    user's intention and can occur from a temporary fault).
  - When the check of "Save credentials" is **removed** and saved again, the previously saved credentials
    are deleted ("do not save" is a declaration of state, and old credentials are not left behind).
  - **No "Reconnect" button is provided.** Connection-type FSs are lazily connected, so pressing it would
    not actually connect and the status display would not change either (the "Reconnect" of SMB has
    substance because WNet establishes the connection of the OS).

#### Manage Cloud Connections

- **Behavior**: Lists the connection targets of cloud storage and manages enabling / disabling and the
  credentials.
- **Trigger**: "Manage Cloud Connections..." in the Network menu, and the command palette. There is no
  default key assignment (the hard-coded `Shift+Q` was removed in #2585). It can be assigned as
  `cloud-manage` in `[keybindings]`.
- **Details**: When the changes are confirmed, they are saved to the settings file and the cloud section of
  the folder tree is rebuilt.

---

### Bookmarks / Pinned Folders

#### Toggle Bookmark

- **Behavior**: Adds the folder opened by the active pane to the bookmarks. If it is already registered,
  it releases it.
- **Details**:
  - A toast notification is shown at every add / release.
  - At the time of this operation only the in-memory list changes, and it is written to the settings file
    at application exit (and when the OK of the settings dialog is confirmed). This differs from the
    immediate saving of Pinned.
  - A path of the Shell namespace ("This PC", etc.) is out of scope and nothing happens.
  - An item of the same name that targets the **folder selected in the list** is also in the context menu
    of a folder row (that one targets the selected row, not the current location).
  - For copy / move with a bookmark as the destination, see [Copy / Move to Bookmarked
    Folder](#copy--move-to-bookmarked-folder).

#### Bookmarks

- **Behavior**: Opens the list dialog of the bookmarks and moves to the chosen path.
- **Trigger**: `Ctrl+B`, "Directory > Bookmarks" in the menu bar, and the command palette.
- **Details**: For the operations of the dialog (direct selection with `1` to `9`, sorting, etc.) and the
  detailed specification of the data model, see [registered_folders.md](registered_folders.md).

#### Toggle Pinned Folder

- **Behavior**: Adds the folder opened by the active pane to the "Pinned" section of the folder tree. If it
  is already pinned, it releases it.
- **Details**:
  - A toast notification is shown at every add / release, and it is saved immediately to the settings
    file.
  - The tree updates only the nodes of the Pinned section by a diff, so the expansion state and the
    selection of the other sections are kept.
  - A path of the Shell namespace and the headings of sections (the Pinned list / the drive list / the
    cloud list / the WSL list) are out of scope and nothing happens. What is out of scope is only the
    heading itself, and the entities under it (`C:\`, `\\wsl.localhost\Ubuntu`, etc.) can be pinned as
    usual.
  - There are two entry points that toggle **by choosing the target**, not the current location: the
    context menu of a folder row in the list (pin / release the selected row) and the context menu of a pin
    node in the folder tree (release that pin).

---

### Window

#### New Window

- **Behavior**: Opens a new top-level window whose first tab is the current location of the active tab,
  shifted to the lower right from the original window. The right pane is built, by the same judgment as at
  startup, only when the setting is "Dual Pane".
- **Trigger**: "File > New Window" in the menu bar and the command palette `new-window`. There is no
  default key (it can be assigned in `[keybindings]`). The command line
  `nextfiler.exe --new-window <path…>` (`-n` also works) makes the running instance open a new window.
  Without a path, it opens at the same place as at startup. The command-line switch `--tray` is added by the automatic start at sign-in.
  Only when started without a path, if tray storage is in effect, it starts with the first window kept
  hidden, and if there is a running instance, it does nothing (when a path or `--new-window` is attached,
  it is the same as without the switch). For details, see [Settings 1.32](configuration.md#132-resident-operation-resident).
- **Details**:
  - Each window has its own tabs, navigation, job progress, toasts, folder watching and Undo
    independently.
  - The OK of the settings dialog and the loading of settings are reflected to all windows.
  - The history, bookmarks, Pinned, tags, the sign-in state of the cloud and the connections are shared by
    all windows.
  - Closing one window is done by the exit confirmation of `Escape`, the ×, and `Alt+F4`, and closing the
    last one ends the process. "Exit" (`exit`) closes all windows. When tray storage ([Settings
    1.32](configuration.md#132-resident-operation-resident)) is enabled, none of these entry points
    destroys the window; they **only hide it**, and the process continues with it remaining in the ledger.
  - `[window]` of `config.toml` (the position, size, tab row and pane composition) saves the state of
    **the window closed last** and becomes the default of the next startup (the tab rows of the other
    windows are not saved). On the Windows sign-out / shutdown / restart (`WM_ENDSESSION`), the windows are
    not closed and the whole process ends, so all the windows open at that point are saved **with the last
    active window saved last**, and that becomes the default (#2194. `WM_ENDSESSION` arrives for each
    window, but the batch of saving runs only once, on the window built first (the primary) — if it were
    run for each window that received it, it would become N² saves and eat the response time to the
    end notification).
  - Sign-in, sign-out and a change of credentials run the retreat of tabs only in the window where they
    were done (the other windows reflect it the next time they open that cloud; handled in a derived
    Issue).
  - The job list is one per process and shows the jobs of the windows that opened it.

---

### Settings / Help

#### Open Settings

- **Behavior**: Opens the settings dialog.
- **Trigger**: "Settings > Open Settings..." in the menu bar, and the command palette.
- **Details**: For the composition of the categories and the responsibility of each panel, see
  [configuration.md §3 Settings Dialog](configuration.md#3-settings-dialog), and for the details of the
  setting items, [configuration.md](configuration.md) (for switching the theme, see [Change
  Theme](#change-theme)).

#### Keyboard Shortcuts

- **Behavior**: Shows the list of keyboard shortcuts (a cheat sheet) by category. It is closed with `Esc`
  or "Close". The window can be widened, and the action column receives the extra width.
- **Trigger**: `F1`, "Help > Keyboard Shortcuts" in the menu bar, and the command palette. `F1` **works
  regardless of the focus** (including while typing in each mode of the address bar and the Omnibar). The
  binding table is reached only when the list / tree has the focus, so `GlobalKeyHandler` picks up
  `binding::FOCUS_INDEPENDENT_COMMANDS` beforehand. Because it is limited to function keys that produce no
  text, even if it is reassigned to a character key in `[keybindings]`, it does not steal keystrokes in
  input fields (in that case it opens only from the list / tree).
  **The only exception is during inline rename in the view (`F2`)**, where `F1` does not work either. When
  the focus moves with the creation of a modal, the EDIT receives `WM_KILLFOCUS` and enters the route of
  confirming the rename, so **the rename would be confirmed with the half-typed name** (measurement).
- **Details**: The list is **rebuilt every time it is opened**. The key notation is derived mechanically
  from the binding table (the effective table), so a key reassigned in `[keybindings]` of `config.toml`
  appears as it is. The display name of an action is looked up from `name_key` of the command registry.
  Only the keys that are not in the binding table (`/` `:` `S`, `Enter` / `Esc` / `Tab` / `Backspace`, the
  arrows of the tree) and the row of the incremental search, whose start modifier changes in
  `[incremental_search]`, come from the handwritten table in `keyboard/cheat_sheet.rs` and the
  composition from the effective values, and a test prevents their double listing with the binding table.
- **Implementation**: [`keyboard/cheat_sheet.rs`](../../../../src/presentation/keyboard/cheat_sheet.rs)
  (contents) and
  [`dialogs/shortcut_help_dialog.rs`](../../../../src/presentation/dialogs/shortcut_help_dialog.rs)
  (display).

#### About

- **Behavior**: Shows the version information dialog. It is closed with `Esc`, `Enter` (the default
  button) or "Close". The window size is fixed (it cannot be widened because the contents are a fixed
  amount).
- **Trigger**: "Help > About" in the menu bar. It is not placed in the command palette.
- **Details**: What is shown are 5 rows: the product name, the version (`version` of `Cargo.toml`), the
  build configuration (`Debug` / `Release`) and the target architecture (`x86_64` / `aarch64`), the
  repository URL, and the license (`license` of `Cargo.toml`). "Open Repository" hands it to the default
  browser (on failure it notifies with an error dialog and does not leave it unresponsive). That the
  repository URL is identical to the repository from which the [update
  check](../../../../src/infrastructure/github_release_source.rs) looks for a new version is fixed by a
  test. The license is burned in with `env!("CARGO_PKG_LICENSE")`, so the origin is only `Cargo.toml`; that
  its spelling matches the heading of `LICENSE` and the license section of `README.md` is fixed by
  `tests/publishing_test.rs` (#1511 / #1838).
- **Implementation**: [`dialogs/about_dialog.rs`](../../../../src/presentation/dialogs/about_dialog.rs).
  The facts to be shown are held by `AboutFacts::current()`, and the dialog devotes itself to being the
  container into which they are poured (the same form as #906). It uses the same `DialogHelper` +
  `dialog_wnd_proc` route as the existing 19 kinds, so following dark (#903) / high contrast (#905) is
  attached automatically.
