# Command Specification

This document specifies the commands available in NextFiler. Click a feature name to jump to its
detailed behavior specification.
Command identifiers (command names) and palette aliases are collected in
[Command name system](#コマンド名の体系コマンド名--エイリアス--機能名).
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
| [Copy](#コピー) | `C` | Copies the selected files to another location |
| [Move](#移動) | `M` | Moves the selected files to another location |
| [Copy Keeping Folders](#階層を保ってコピー--階層を保って移動) | Palette only | Creates a subfolder for each location shown by the list (the "Location" of a search result) and copies into the destination (#1645) |
| [Move Keeping Folders](#階層を保ってコピー--階層を保って移動) | Palette only | Moves with the same layout |
| [Copy Flattening Folders](#階層を畳んでコピー--階層を畳んで移動) | Palette only | Prefixes the file name with its location and copies everything directly under the destination (flatten copy; #1479 / #1984) |
| [Move Flattening Folders](#階層を畳んでコピー--階層を畳んで移動) | Palette only | Moves with the same layout (flatten move) |
| [Copy As](#別名でコピー--別名で移動) | Palette only | Copies one selected item under a new name that the user specifies (#1473) |
| [Move As](#別名でコピー--別名で移動) | Palette only | Moves one selected item under a new name that the user specifies |
| [Copy Filtered](#条件付きコピー--条件付き移動) | Palette only | Copies only the items that match the conditions of a saved filter to the opposite pane (#1451) |
| [Move Filtered](#条件付きコピー--条件付き移動) | Palette only | Moves only the items that match the same conditions to the opposite pane |
| [Copy excluding patterns](#除外してコピー--除外して移動) | Palette only | Copies only the items that do not match the entered exclusion patterns to the opposite pane (#1406) |
| [Move excluding patterns](#除外してコピー--除外して移動) | Palette only | Moves only the items that do not match the exclusion patterns to the opposite pane |
| [Lift Folder Contents](#フォルダーの中身を引き上げ) | Palette only | Moves the direct children of the selected folder into the current folder and removes the folder that became empty (#1439) |
| [Duplicate](#複製) | `B` | Duplicates the selected files in the same location |
| [Delete](#削除) | `D` / `Delete` | Deletes the selected files (sends them to the Recycle Bin) |
| [Delete Permanently](#完全削除) | `Ctrl+D` / `Shift+Delete` | Deletes without going through the Recycle Bin (cannot be undone) |
| [Delete with Saved Filter](#条件付き削除) | Palette only | Sends only the files that match the conditions of a saved filter to the Recycle Bin (#2240) |
| [Restore](#復元) | Menu only | Returns the selected items in the Recycle Bin to their original locations |
| [Restore All](#すべて復元) | Menu only | Returns all items in the Recycle Bin to their original locations |
| [Empty Recycle Bin](#ごみ箱を空にする) | Menu only | Permanently deletes all items in the Recycle Bin (cannot be undone) |
| [Rename](#リネーム) | `R` | Renames the selected files (batch rename when several are selected) |
| [Rename (edit in place)](#その場編集) | `F2` | Edits the name directly in the view |
| [Batch Rename](#一括リネーム) | Menu only | Renames the selected items together by a rule |
| [New Folder](#新規フォルダー作成) | `K` | Creates a new folder in the current directory |
| [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動) | Menu only | Creates a new folder and moves the selected items into it together |
| [New File](#新規ファイル作成) | `N` | Creates a new empty file in the current directory |
| [New from Template](#テンプレートからの新規作成) | Menu only | Creates from a template registered with the shell (ShellNew) |
| [Create Multiple Files](#ファイル一括作成) | Menu only | Creates files with sequentially numbered names together from a template |
| [Change Attributes](#属性変更) | `A` | Changes the attributes of the selected files |
| [Change Timestamp](#タイムスタンプ変更) | `T` | Changes the timestamps of the selected files |
| [Unblock](#ブロックの解除) | Menu only | Removes the Zone.Identifier (Mark of the Web) of the selected items (local only; for a folder, the items under it too) |
| [Edit](#編集) | `E` | Opens the file on the cursor row in the editor (explicit specification and multiple selection via settings) |
| [Open in Viewer](#閲覧) | `V` | Opens the file on the cursor row in the viewer application registered in the settings |
| [Properties](#プロパティ表示) | `I` | Shows the properties of the selected files |
| [Compress](#圧縮) | `P` | Bundles the selected items into a ZIP (local only) |
| [Extract](#展開) | `U` | Extracts the selected archive (local only). If the inside of an archive is open, extracts only the chosen items |
| [Split File](#ファイルの分割) | Menu only | Splits the selected file into sequentially numbered parts of a specified size |
| [Join Files](#ファイルの結合) | Menu only | Restores sequentially numbered parts into one file |
| [Execute](#ファイルの実行) | `X` | Executes the file on the cursor row |
| [Open terminal here](#ターミナルをここで開く) | `Shift+F4` | Opens a terminal with the current folder as its working directory (local only) |
| [Open terminal here as administrator](#管理者としてターミナルをここで開く) | Menu only | Opens the same location in an elevated terminal (local only) |
| [Open in File Explorer](#エクスプローラーで開く) | Menu only | Opens the current folder in Windows File Explorer (local only) |
| [User commands](#ユーザーコマンド) | `Ctrl+U` | Chooses an external command registered in the settings from the launcher and starts it |
| [Tag items (pick with number keys)](#タグを付ける) | Palette only | Lists the registered tags in a popup and toggles them with the number keys |
| [Remove all tags](#タグをすべて外す) | Menu only | Removes the tags attached to the selected items all at once |
| [Group into new temporary tag](#新しい一時タグにまとめる) | Menu only | Groups the selected items under a throwaway tag that is not saved |
| [Verify files (hashes and digital signatures)](#ファイルの検証) | Menu only | Calculates the hashes of the selected files and checks them against known values |
| [Create a checksum file (.sha256 / .sha1 / .md5 / .sfv)](#チェックサムファイルの作成) | Menu only | Writes `.sha256` / `.sha1` / `.md5` / `.sfv` for the selected files |
| [Verify files with a checksum file](#チェックサムファイルで検証) | Menu only | Checks all the files listed in a checksum file at once |
| [Convert encoding and line endings](#文字コード改行コードの変換) | Menu only | Rewrites the encoding and line endings of the selected text files together (the originals are set aside as `.bak`) |
| [Compare with diff tool](#差分ツールで比較) | Menu only | Passes 2 files (or folders) to an external diff tool |
| [Calculate folder size (sum of contents)](#フォルダーサイズの計算) | Menu only | Counts the total size of the selected items including what is under them |
| [Calculate disk usage (allocated size, hard links counted once)](#ディスク使用量の計算) | Menu only | Obtains the total allocated on disk (hard links counted once) in addition to the logical total |
| [File type summary (count and size by extension)](#ファイルタイプサマリー) | Menu / Palette | Shows the current list (the selected items, if any) by extension with count, total size and percentage |
| [Export file list (CSV / TSV)](#ファイル一覧のエクスポート) | Menu / Palette | Writes the current list (only the checked items, if any) to CSV / TSV (#1366) |
| [Find duplicate files (matched by content)](#重複ファイルの検索) | Menu only | Searches under the folder (multiple origins and narrowing possible) for files whose content matches, or for duplicates of the chosen file, and shows them in groups |
| [Create Shortcut](#ショートカット作成) | Menu only | Creates a shortcut (.lnk) to the selected items |
| [Create Link](#リンク作成) | Menu only | Creates a symbolic link / hard link / junction pointing at the selected items in the opposite pane |
| [Copy to Clipboard](#クリップボードにコピー) | `Ctrl+C` | Copies the selected items to the Windows clipboard |
| [Cut to Clipboard](#クリップボードに切り取り) | `Ctrl+X` | Cuts the selected items to the Windows clipboard |
| [Paste from Clipboard](#クリップボードから貼り付け) | `Ctrl+V` | Pastes the files on the clipboard (if none, text / an image turned into a file) into the current folder |
| [Paste into Selected Folder](#選択フォルダーへ貼り付け) | Menu only | Pastes the files on the clipboard (if none, text / an image turned into a file) into the subfolder chosen in the list |
| [Paste from Clipboard History](#クリップボード履歴から貼り付け) | Menu only | Chooses a past generation of the clipboard recorded by NextFiler, puts it back on the clipboard and pastes it into the current folder |
| [Copy Full Path](#フルパスのコピー) | Menu only | Copies the full path of the selected items as a string |
| [Copy Name](#名前のコピー) | Menu only | Copies the name of the selected items as a string |
| [Copy Folder Path](#フォルダーパスのコピー) | Menu only | Copies the path of the folder that the selected items belong to |
| [Copy Quoted Full Path](#パス形式を指定したコピー) | Menu only | Copies the full path enclosed in double quotes |
| [Copy with Forward Slashes](#パス形式を指定したコピー) | Menu only | Copies the full path with the separators replaced by forward slashes |
| [Copy with Double Backslashes](#パス形式を指定したコピー) | Menu only | Copies the full path with the separators replaced by double backslashes |
| [Copy Long Path Form](#パス形式を指定したコピー) | Menu only | Copies the full path in the extended-length form with `\\?\` |
| [Copy 8.3 Short Form](#パス形式を指定したコピー) | Menu only | Copies the full path in the 8.3 short form |
| [Copy Folder Structure (Relative Paths)](#フォルダー構造のコピー) | Menu only | Copies only the folders under the selection as multiple lines of relative paths |
| [Copy to Bookmarked Folder](#登録フォルダーへコピー--移動) | `Ctrl+K` | Chooses the destination from the bookmarks and copies |
| [Move to Bookmarked Folder](#登録フォルダーへコピー--移動) | `Ctrl+M` | Chooses the destination from the bookmarks and moves |
| [Synchronize folders](#フォルダーの同期) | Menu only | Previews the differences against the opposite pane and then transfers |
| [Undo](#取り消し) | `Ctrl+Z` / menu / palette (`undo`) | Undoes the last file operation |
| [Redo](#やり直し) | `Ctrl+Y` / menu / palette (`redo`) | Redoes an operation that was undone |
| [Undo history](#取り消し) | Menu / palette (`undo-history`) | Undoes only the operation chosen from the list of the history (#1463) |

---

## 2. Navigation Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Enter and change directory](#実行とディレクトリ移動) | `Enter` | Moves to the folder or executes the file |
| [Go to parent directory](#親ディレクトリへ移動) | `BackSpace` | Moves up one level |
| [Back in history](#履歴を戻る--進む) | `Alt+←` | Goes back one step in the navigation history |
| [Forward in history](#履歴を戻る--進む) | `Alt+→` | Goes forward one step in the navigation history |
| [History list](#履歴の一覧) | `Alt+↓` | Chooses from a list of the navigation history and moves there |
| [Go to place](#場所へ移動) | Palette (`go-to-place`). No default key | Lists bookmarks, pinned folders, drives, standard folders and visited history in one list, and narrows it down to move |
| [Go to root directory](#ルートディレクトリへ移動) | `\` | Moves to the root of the drive |
| [Go to previous / next drive](#前後のドライブへ移動) | `Ctrl+←` / `Ctrl+→` | Moves to the root of the adjacent enabled drive |
| Safely remove a drive (`eject-drive`) | Menu / Palette | Safely removes a removable local drive (#1495. For details, see [Feature Specification §8](../features.md#8-automatic-refresh-and-following-devices)) |
| Mount as a drive letter (`mount-as-drive`) | Menu / Palette | Assigns the current folder to a free drive letter (equivalent to `subst`; #1414) |
| Unmount a drive (`unmount-drive`) | Menu / Palette | Releases the assignment of the current `subst` drive (#1414) |
| Map a network drive (`map-network-drive`) | Menu / Palette | Assigns a share to a drive letter in the standard OS dialog (equivalent to `net use`; #1378) |
| Disconnect a network drive (`disconnect-network-drive`) | Menu / Palette | Disconnects the current network drive (#1378) |
| [Open Recycle Bin](#ごみ箱を開く) | Menu only | Opens the Recycle Bin in the active pane |
| [Open Virtual Trash](#仮想ごみ箱を開く) | Menu only | Opens the restore screen of the Virtual Trash (Undo / Delete Permanently / Empty All) |
| [Direct path entry](#パス直接入力) | `L` | Moves to the specified path |
| [Cursor movement](#カーソル移動) | Arrow keys | Moves the cursor in the list |
| [Move to first / last](#先頭--末尾へ移動) | `Ctrl+Home` / `Ctrl+End` (range selection with `Shift`) | Moves the cursor of the list / tree to the first / last item |
| [Switch panes](#ペイン切り替え) | `Tab` / `Shift+Tab` | Switches the focus among the address bar, the command bar, the tree view and the panes |
| [Focus Other Pane](#反対側のペインへフォーカス) | `F6` | Moves only the focus to the other pane without going through the bars or the tree (absolute left / right specification is in the palette) |
| [Exit the application](#アプリ終了) | `Escape` | Shows the exit confirmation dialog and exits the application |

---

## 3. Selection Commands

"Selection" and "mark" refer to the same checked state. In what follows, to match the UI wording,
the commands that choose the target of a batch operation are called "mark".

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Select / clear](#選択解除) | `Space` | Toggles the selection at the cursor position |
| [Select all / clear all](#全選択解除) | `Home` | Toggles the selection of all files |
| [Select All](#すべて選択) | `Ctrl+A` (list only) | Selects all files (does not toggle) |
| [Mark by pattern](#パターンでマーク) | `G` | Marks the items that match a pattern together (type restriction, clearing, inversion, regular expressions, presets) |
| [Mark by preset](#プリセットでマーク) | Menu only | Chooses a registered pattern by name and marks |
| [Toggle last pattern mark](#直前パターンのマークを切り替え) | Menu only | Toggles the marks with the pattern confirmed last |
| [Invert marks](#マークを反転) | `Shift+Home` | Inverts the mark of every item except `..` individually |
| [Mark by folder comparison](#フォルダー比較でマーク) | Menu only | Marks the items that fall under the differences against the opposite pane |
| [Restore marks](#マークを復元) | Menu / Palette | Marks again the items that were marked before the last file operation (#1394) |
| [Mark from cursor to end](#カーソル以降をマーク) | Menu / Palette | Adds marks from the cursor row to the end (#1346) |
| [Mark from start to cursor](#カーソル以前をマーク) | Menu / Palette | Adds marks from the start to the cursor row (#1346) |
| [Mark range from last mark](#直前のマーク位置から範囲マーク) | Menu / Palette | Adds marks from the last marked position to the cursor row (#1346) |
| [Mark same extension](#同じ拡張子をマーク) | Menu / Palette | Marks the rows with the same type and the same extension as the cursor row (#1459) |
| [Mark same base name](#同じベース名をマーク) | Menu / Palette | Marks the rows with the same base name as the cursor row regardless of type (#1459) |
| [Copy marks to other pane](#マークを逆ペインへ写す) | Menu / Palette | Copies the marks of the active pane to the items with the same name in the opposite pane (#1459) |
| [Copy marks from other pane](#逆ペインのマークを写す) | Menu / Palette | Copies the marks of the opposite pane to the items with the same name in the active pane (#1459) |

---

## 4. View Mode Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Refresh](#最新の情報に更新) | `F5` | Re-enumerates the active pane |
| [Single pane view](#シングルペイン表示) | `1` | Switches to single pane mode |
| [Dual pane view](#デュアルペイン表示) | `2` | Switches to the side-by-side display of two screens |
| [Toggle the folder tree](#フォルダーツリー切り替え) | `3` | Toggles the display of the folder tree on and off |
| Expand Tree to Current Folder (`tree-reveal-current`) | Tree margin menu / Palette | Opens the tree down to the current folder (#1752) |
| Collapse All Tree Nodes (`tree-collapse-all`) | Tree margin menu / Palette | Collapses all the nodes of the tree (#1752) |
| Collapse Tree Except Current Folder (`tree-collapse-others`) | Tree margin menu / Palette | Collapses the tree leaving only the branch that leads to the current location (#1468) |
| Lock / unlock the tree selection (`toggle-tree-lock`) | View menu / Tree margin menu / Palette (no default key) | While locked, moving the selection in the tree does not move the pane, and `Enter` moves to the selected node. Lasts for the session only (#1898. For details, see "Selection lock" in treeview.md) |
| Filter Tree (`tree-filter`) | `/` (while the tree has focus) / Tree margin menu / Palette | Narrows the nodes of the tree by the typed word (#1447. For details, see [Instant filter](#即時フィルター)) |
| [Toggle the toolbar](#ツールバー切り替え) | Menu / Palette | Toggles the display of the toolbar (command bar) on and off |
| [Toggle the status bar](#ステータスバー切り替え) | Menu / Palette | Toggles the display of the status bar on and off |
| [Focus the address bar](#アドレスバーへフォーカス) | `Ctrl+L` / `Tab` cycle / Palette | Switches the breadcrumbs to an input field to edit the path |
| [Toggle the grid view](#グリッド表示切り替え) | Menu only | Toggles between the details view and the grid (large icon) view |
| [Change the icon size](#アイコンサイズの変更) | `Ctrl+Wheel` | Switches the icon size of the grid among medium / large / extra large |
| [Change the sort order](#並べ替えの変更) | Menu / Palette | Changes the sort key (name / size / date modified / date created / type) and ascending / descending from the keyboard |
| [Multi-level sort](#多段の並べ替え) | `Ctrl`+click on the column header / Menu / Palette | Orders the items that tie on the primary key by a second and a third key |
| Choose Grouping (`group-menu`) | Menu / Palette | Opens a popup to choose the grouping key (for details, see [Group display of the ListView](../ui/listview.md#group-display-880)) |
| Grouping keys (`group-none` / `group-by-*`) | Palette only | Groups by name / type / date modified / date created / size and the metadata columns, or does not group (#880 / #1291 / #2570) |
| [Toggle hidden files](#隠しファイル表示切り替え) | Menu only | Toggles the display of hidden files on and off |
| [Include Subfolders](#サブフォルダーを含めて表示) | Menu / Palette | Merges all the items underneath into one list / returns to the original folder |
| [Suspend always-hidden patterns](#常時非表示パターンの一時解除) | Menu / Palette | Releases / resumes, for the session only, the always-hidden patterns common to all folders |
| Pause auto update (`toggle-auto-update`) | Menu / Palette | Pauses / resumes the auto update (the state is not saved. For details, see [Feature Specification §8](../features.md#8-automatic-refresh-and-following-devices)) |
| [Filter by preset](#プリセットで絞り込み) | Menu / Palette | Adds a built-in condition such as "Modified today", "Modified this month" or "1 MB or larger" to the instant filter |
| [Toggle held filter](#フィルターの保持を切り替え) | Menu / Palette / `Shift+Enter` (while typing a filter) | Moves the matching word of the instant filter to the held state / releases it |
| Toggle applying the held filter to operations (`toggle-held-filter-scope`) | Menu / Palette | Switches whether the matching word of the held filter also applies to copy / move and folder size (#2229. For details, see [Feature Specification §3](../features.md#3-search-and-filtering)) |
| [Switch the displayed columns](#表示する列の切り替え) | Menu only | Toggles the display of each column of the details view on and off |
| [Toggle the preview](#プレビュー表示切り替え) | `F3` | Toggles the display of the preview pane on and off |
| Toggle Details Pane (`toggle-info-pane`) | Menu / Palette | Toggles the display of the details pane (the *Details* tab of the preview pane) (#1507) |
| Toggle Preview in Separate Window (`toggle-preview-window`) | Menu / Palette | Moves the side pane to a floating separate window / returns it to the right dock. No default key (#1443) |
| Toggle Preview Window Always on Top (`toggle-preview-window-topmost`) | Menu / Palette | Switches whether the separate window is always on top (default ON; #1443) |
| Switch Side Pane Tab (`switch-side-pane-tab`) | Palette only | Switches the *Details* / *Preview* tab of the preview pane (#1507) |
| [Advance the preview through files](#プレビューのファイル送り) | Palette / right-click on the preview | Moves what the preview shows to the next / previous file in the same folder (#1408) |
| [Preview slideshow](#プレビューのスライドショー) | Palette / right-click on the preview | Keeps advancing automatically to the next file at a fixed interval (a toggle between start and stop; #2015) |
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
| [Pick Archive File Name Encoding](#書庫の文字コードを指定) | Menu / Palette | Switches the code page used to read the file names of an archive, for that archive only (`archive-encoding`; #1502) |
| [Enter Archive Password](#書庫のパスワードを入力) | Menu / Palette | Explicitly deposits the key of an encrypted archive (`archive-password`; #2177) |
| [Apply view settings to all subfolders](#表示設定の一括適用) | Menu only | Recursively applies the view settings of the current folder to everything under it |
| [Reset View Settings for This Folder](#表示設定を既定に戻す) | Menu / Palette | Discards the individual view settings of the current folder and returns to the default |
| [Sync panes by path](#ペインのパス同期) | `O` / `Ctrl+O` | Makes the displayed path match the other one of the 2 screens |
| [Navigation Sync](#ナビゲーション同期) | Menu / Palette | Keeps the opposite pane following later moves (toggle) |
| [Swap Pane Contents](#ペインの交換) | Palette | Swaps what the left and right panes show |
| [Open in the Other Pane](#もう一方のペインで開く) | Right-click / Palette | Opens the folder at the cursor position in the other pane while keeping the current location (in single pane, switches to 2 panes and opens; #1496) |
| [Change the theme](#テーマ変更) | Settings dialog | Switches the color theme |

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
| [New tab](#タブを新規作成) | `Ctrl+Insert` / `Ctrl+T` | Opens a new tab (by default, the current path) |
| [Close tab](#タブを閉じる) | `Ctrl+F4` / `Ctrl+W` / middle click | Closes the currently active tab (the right-click menu acts on the tab that was clicked) |
| [Open in new tab](#新しいタブで開く) | Middle click | Opens the folder at the cursor position in a new background tab |
| [Previous tab](#前のタブへ移動) | `Ctrl+PageUp` | Switches to the previous tab |
| [Next tab](#次のタブへ移動) | `Ctrl+PageDown` | Switches to the next tab |
| [Tab list](#タブの一覧) | `Ctrl+↓` | Narrows down the open tabs and the closed tabs in a list, chooses one and switches to it |
| [Duplicate tab](#タブを複製) | — | Opens one more tab with the same location, view state and navigation history as the reference tab |
| [Lock tab](#タブをロック) | — | Makes the reference tab unclosable and diverts moves made in place to a new tab |
| [Move tab to other pane](#タブを反対のペインへ移動--複製) | — | Moves the reference tab to the other pane (right-click on the tab bar and drag also work; #1417) |
| [Copy tab to other pane](#タブを反対のペインへ移動--複製) | — | Duplicates the reference tab into the other pane (#1417) |
| [Rename tab / tab color](#タブ名を変更--タブの色) | — | Gives a custom name and color to the location of the reference tab (from a right-click on the tab bar; #1437) |
| [Reopen closed tab](#閉じたタブを開き直す) | — | Reopens the tab closed most recently (`reopen-closed-tab`; #1343) |
| [Close other tabs](#他のタブを閉じる) | — | Closes all tabs other than the reference tab |
| [Close tabs to the left](#左のタブをすべて閉じる) | — | Closes the tabs to the left of the reference tab |
| [Close tabs to the right](#右のタブをすべて閉じる) | — | Closes the tabs to the right of the reference tab |
| [Move tab left / right](#タブを左右へ移動) | — | Reorders the active tab from the keyboard |
| [Select tab by number](#番号でタブを選択) | — | Switches directly to the 1st to 8th / the last tab |
| [Tab sets](#タブセット) | — | Saves the tab layout of both panes under a name, and opens (replace / append) or deletes it |

---

## 6. Network Connection Commands

The list corresponds to the order of the *Network* menu. For the 5 services that use OAuth
(Microsoft 365 / OneDrive Personal / Google Drive / Dropbox / Box), once authenticated, the menu
item itself is replaced with the sign-out one (decided in `WM_INITMENUPOPUP`). Therefore, on the
menu only one of sign-in and sign-out appears.

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Connect to an SMB share](#smb-接続) | Menu only | Enters the host / share and the credentials and connects |
| [Manage connected SMB shares](#smb-接続) | Menu only | Lists, edits and deletes the saved SMB connections |
| [Connect to an SFTP server](#sftp-接続) | Menu only | Registers and opens an `sftp://` destination |
| [Connect to an FTP server](#ftp--ftps-接続) | Menu only | Registers and opens an `ftp://` / `ftps://` destination |
| [Connect to a WebDAV server](#webdav-接続) | Menu only | Registers and opens a `webdav://` / `davs://` destination |
| [Connect to S3 / S3-compatible storage](#s3--s3-互換ストレージ接続) | Menu only | Registers and opens an `s3://` / `s3http://` destination |
| [Connect to a Seafile server](#seafile-接続) | Menu only | Registers and opens a `seafile://` / `seafilehttp://` destination |
| [Manage Connections](#接続の管理) | Menu only | Lists, creates, edits, disconnects and deletes the saved connections of SFTP / FTP / WebDAV / S3 / Seafile |
| [Sign in to Microsoft 365](#microsoft-365-ログイン) | Menu only | Connects to SharePoint / OneDrive Business |
| [Sign out of Microsoft 365](#microsoft-365-ログアウト) | Menu only | Disconnects the Microsoft 365 connection |
| [Sign in to OneDrive Personal](#onedrive-個人用ログイン) | Menu only | Connects to OneDrive Personal |
| [Sign out of OneDrive Personal](#onedrive-個人用ログアウト) | Menu only | Disconnects the OneDrive Personal connection |
| [Sign in to / out of Google Drive](#google-drive-ログイン--ログアウト) | Menu only | Connects to / disconnects from Google Drive |
| [Sign in to / out of Dropbox](#dropbox-ログイン--ログアウト) | Menu only | Connects to / disconnects from Dropbox |
| [Sign in to / out of Box](#box-ログイン--ログアウト) | Menu only | Connects to / disconnects from Box |
| [Manage Cloud Connections](#クラウド接続の管理) | None | Manages enabling / disabling and the credentials of the cloud connections |

---

## 7. Search / Omnibar Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Incremental search](#インクリメンタルサーチ) | `Shift+[A-Z]` | Jumps to the item that starts with the typed characters (the modifier key can be changed with `[incremental_search]`) |
| [Instant filter](#即時フィルター) | `/` | Narrows the displayed list by the typed word |
| [Search mode](#検索モード) | `S` / `Ctrl+F` | Enters a search word and opens the result as `search://` |
| [Find empty folders](#空フォルダーを検索) | Menu only | Opens the empty folders under the current folder as a search result |
| [Search with Saved Filter](#保存したフィルターで検索) | Palette only | Chooses a saved filter and opens the result of searching with its conditions |
| [Command palette](#コマンドパレット) | `:` | Enters a command name and runs the command |

---

## 8. Bookmark / Pinned Folder Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Toggle Bookmark](#登録フォルダーのトグル) | `Q` | Adds / removes the current folder to / from the bookmarks |
| [Bookmarks](#登録フォルダー一覧) | `Ctrl+B` | Opens the dialog that lists the bookmarks |
| Copy to Folder under a Bookmark (`copy-to-folder-menu`) | Palette only | Chooses the destination from the hierarchical menu of the bookmarks and copies (#1359) |
| Move to Folder under a Bookmark (`move-to-folder-menu`) | Palette only | Chooses the destination from the hierarchical menu of the bookmarks and moves (#1359) |
| [Toggle Pinned Folder](#ピン留めのトグル) | `^` | Adds / removes the current folder to / from "Pinned" in the tree |

---

## 9. Settings / Help Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [Open settings](#設定を開く) | Menu only | Opens the settings dialog |
| [Keyboard shortcuts](#ショートカット一覧) | `F1` | Shows the list of keyboard shortcuts |
| [About](#バージョン情報) | Menu only | Shows the version information dialog |
| Notification History (`notifications`) | Menu / Palette | Looks back, in a list, at the toasts that disappeared automatically (#1411) |
| Job List (`jobs`) | Menu / Palette | Lists the running and waiting jobs and cancels them individually. The results of finished jobs can also be reviewed (#2019 / #2020) |
| Operation Log (`operation-log`) | Menu / Palette | Lets the record of file operations that went through `JobManager` (including Undo and Redo, and permanent deletion, compression, extraction and sync, which are outside the scope of Undo) be searched and exported even after a restart. The record is `operation_log.jsonl` next to the exe (#1449) |
| Export Settings (`settings-export`) | Menu / Palette | Writes `config.toml` and the tags together into one zip (for details, see [Configuration 3.4](configuration.md#34-exporting-and-importing-settings)) |
| Import Settings (`settings-import`) | Menu / Palette | Reads the settings from an exported zip (for details, see [Configuration 3.4](configuration.md#34-exporting-and-importing-settings)) |

---

## 10. Window Commands

| Command | Key | Summary |
| :--- | :--- | :--- |
| [New window](#新しいウィンドウ) | Menu only | Opens a new window with the current location as its first tab |
| Center Window (`center-window`) | Palette only | Moves the window to the center of the primary monitor (a manual way to bring it back when it has gone off screen; #1419) |
| [Exit](#アプリ終了) | Menu only | Closes all windows and exits the application (exits without hiding even while stored in the tray) |

---

## コマンド詳細仕様

### ファイル操作

#### 操作の対象

[削除](#削除) / [完全削除](#完全削除) / [リネーム](#リネーム) / [一括リネーム](#一括リネーム) /
[コピー](#コピー) / [移動](#移動)の対象は、**最後にフォーカスがあった側**で決まる。一覧なら選択項目
（選択が無ければカーソル行）、ツリーならツリーの選択ノードである。

対象のファイルシステムは、その対象と**一組で**決める。ツリーの対象ならノードのパスから引き、一覧の
対象ならアクティブペインの現在のファイルシステムを使う。ツリーはアクティブペインと別の場所を指しうる
ため（ローカルを開いたままクラウドのノードを消す、クラウドを開いたままローカルのノードを改名する等）、
対象だけをツリーから取ってファイルシステムをアクティブペインから取ると、パスと組み合わせが食い違った
まま操作が投入される。

ファイルシステムへ渡すパスの形も対象の出どころで決まり、常に**そのファイルシステムの境界形**である
（ローカルは絶対パス、アーカイブは書庫内パス、SFTP / FTP / WebDAV / S3 はサーバー上の絶対パス、
Google Drive / Box は項目 ID）。表示やクリップボードへ出す正規 URL（`sftp://user@host/…`）とは
別物で、これを操作へ渡すとサーバー上の別のパスとして解釈される。

対象のファイルシステムを引けないとき（サインアウト・接続断など）は、アクティブペイン側で代用せずに
操作を行わない。その旨は [コピー](#コピー) / [移動](#移動)・[リンク作成](#リンク作成)・
[登録フォルダーへコピー / 移動](#登録フォルダーへコピー--移動)・[削除](#削除)・[圧縮](#圧縮)・[リネーム](#リネーム)のどれから来ても**同じ 1 つの
メッセージ**で知らせる（#2115。入口ごとに文言を持つと、入口が増えたときに無音の no-op が戻る）。
横断集約一覧（`pinned://` / `tag://{id}`）では行ごとに FS を引くので、解決できなかった**行数と
先頭の行の名前**を添える——「1 件でも解決できなければ選択全体を断る」規約はそのままで、どの行が
原因かだけを利用者に返す。D&D は対象外で、可否はドラッグ中のカーソル（禁止）が示し、投入時には
何も出さない。

#### 読み取り専用の場所

書き込みに対応していないファイルシステム（ネストした書庫の中・ZIP 以外の書庫の中、`drives://` などの
疑似ルート、ごみ箱の一覧）では、書き込みを伴うコマンドを**実行前に**弾く。判定はファイルシステムの
書き込み能力（`as_writable()`）の有無だけで行い、「アーカイブかどうか」のような種別では判断しない。

**物理書庫の ZIP は書き込み可**である（#1477）。ネストした書庫（一時コピーを開いたもの）と、7z / RAR /
tar 系 / 単体圧縮 / CAB / ISO / LZH は従来どおり読み取り専用。ZIP の中では次ができる。

- コピー・貼り付け・ドラッグ＆ドロップによる追加（同名は上書き確認）、新規フォルダー、新規ファイル、
  名前の変更、複製、移動（書庫へ・書庫から・書庫内）、更新日時の変更（作成・アクセス日時は無い）。
- 削除は**ごみ箱を経由せず元に戻せない**（完全削除と同じ扱い）。書庫内の削除は[取り消し](#取り消し)の
  対象にならず、書庫へのコピーも取り消せない。ローカルから書庫への移動は取り消せる（書庫から読み戻して
  書庫側を消す）。
- 属性の変更・ブロック解除・リンクの作成は非対応。ツリー上の書庫内ノードの名前変更も不可。
- 次の書庫は**操作の開始時に**エラーで断る: 暗号化エントリを含む、ZIP64（4 GiB 超・65535 件以上）、
  自己解凍などの先頭データ付き・分割書庫。
- コピー・移動の転送と日時の一括変更は 1 回の書き換えにまとめる。名前の変更（一括リネームを含む）・複製・削除・新規作成は操作 1 回（一括リネームと複製は 1 件）ごとに書庫を書き直すので、大きな書庫では時間がかかる。書き換えは書庫全体を同じフォルダーの一時ファイルへ書き直して原子的に置き換える。
  触らないエントリは元のバイト範囲のまま写すので、既存の名前（文字コードを含む）と圧縮データは変わらない。
  他のプログラムが書庫を開いていると置き換えに失敗し、書庫は変わらない。

**カレントへ書く作成系**（[新規フォルダー作成](#新規フォルダー作成)、[新規ファイル作成](#新規ファイル作成)）
はこれに加えて、検索結果・タグの一覧など**実体を持たない合成ビュー**（カレントの
`as_writable()` が真を返しうる場合を含む——委譲先の基底 FS が書き込み可能なため）も弾く（#2256）。
判定は合成ビューかどうかを先に見てから `as_writable()` を見る——検索結果は基底へ委譲して真を
返すため `as_writable()` だけでは見分けが付かず、タグ集約は `None` なので後に見ると「読み取り専用」
の案内になってしまう（どちらの合成ビューでも同じ案内を出すため）。

**[複製](#複製)は例外**である（#2261）。検索結果では宛先がカレントではなく各項目の元の親
フォルダーに決まるため、合成ビューだからといって一律には弾かない——タグの一覧（項目ごとに
出所 FS が違う）だけを引き続き弾く。

対象は次のコマンドである。

- カレントへ書くもの: [新規フォルダー作成](#新規フォルダー作成)、
  [選択項目を新しいフォルダーへ移動](#選択項目を新しいフォルダーへ移動)、[新規ファイル作成](#新規ファイル作成)、
  [クリップボードから貼り付け](#クリップボードから貼り付け)
- 選んだ**サブフォルダー**へ書くもの: [選択フォルダーへ貼り付け](#選択フォルダーへ貼り付け)
  （判定はカレントではなく、選んだ行から解決したファイルシステムに対して行う）
- 対象そのものを消す / 書き換えるもの: [削除](#削除)、[完全削除](#完全削除)、
  [リネーム](#リネーム)（[その場編集](#その場編集)を含む）、[一括リネーム](#一括リネーム)、
  [複製](#複製)、[タイムスタンプ変更](#タイムスタンプ変更)、[移動](#移動)、
  [階層を保って移動](#階層を保ってコピー--階層を保って移動)、
  [階層を畳んで移動](#階層を畳んでコピー--階層を畳んで移動)

**ごみ箱の一覧だけは、削除系がこの制限の外にある**。ごみ箱の項目は書き込み能力を通らないが、シェルの
`delete` verb で恒久削除できるためである（実機で確認できるごみ箱項目の verb は `undelete` / `cut` /
`delete` / `properties` の 4 つ）。[削除](#削除)・[完全削除](#完全削除)はごみ箱でも有効にし、実体は
どちらもシェル経由の恒久削除にする。**[リネーム](#リネーム)と[一括リネーム](#一括リネーム)は淡色の
まま**である——`rename` verb は存在せず、有効にしても押せるだけで何も起きない。移動・複製・
タイムスタンプ変更も同じ理由で淡色のままとする。

弾き方は 2 段である。

1. メニューバー・コマンドバー・コマンドパレット・コンテキストメニューでは項目を**淡色**にする。
2. 実行時にも同じ判定を行い、実行できない場合は**確認ダイアログや入力ダイアログを出す前に**
   「この場所は読み取り専用です」と警告トーストで返す。`config.toml` の `[keybindings]` で割り当てた
   キーはメニューの淡色表示を経由しないため、こちらが最終的な歯止めになる。

判定に使うファイルシステムは、**対象を決めた側が一緒に決める**。ツリーにフォーカスがあるときの対象は
ツリーの選択ノードなので、ファイルシステムもそのノードのパスから引く。アクティブペインの現在の
ファイルシステムは使わない——ツリーはアクティブペインとは別の場所を指しうる（アーカイブを開いたまま、
ツリー上のローカルフォルダーを消す等）ため、ペイン側を使うと正当な操作を塞ぐ一方で、パスと
ファイルシステムが食い違ったまま操作を投入することにもなる。

したがって 2 段目（実行時）はフォーカスの所在に関係なく必ず判定する。[重複ファイルの検索](#重複ファイルの検索)の
結果からの削除のように、対象のファイルシステムを明示して呼ぶ経路も同じである。

1 段目（淡色表示）だけは例外で、**対象がツリーのノードのときは判定しない**。ノードのファイルシステムを
引くにはルーターを通す必要があり、アーカイブなら実体を開くことになる。この判定はメニューを開くたび・
選択が変わるたびに走るため、そこへ入れられない。淡色にならずに実行して警告トーストで返る形になる。

[コピー](#コピー)と[クリップボードにコピー](#クリップボードにコピー)は制限の対象ではない。
読み取り専用の場所から**取り出す**操作であり、書き込みは発生しないためである。

#### 操作確認ポリシー

「どこで手を止めるか」は設定 `[confirmations]`
（[configuration.md](configuration.md#119-confirmation-policy-confirmations)）で選べる（#1484）。
**既定はすべて現行挙動**で、設定を触っていなければ以下の各コマンドの記述はそのまま当てはまる。

- **操作前の確認**（`before_copy` / `before_move` / `before_delete` /
  `before_permanent_delete`）。削除の 2 つは既定でオンなので、これは確認を**減らす**側の
  トグルになる。コピー / 移動は既定オフで、オンにすると転送の直前に「N 件を『宛先』へ
  コピーします」と訊く。この確認は転送の合流点にあるため、キー・メニューだけでなく
  **ドラッグ＆ドロップ・貼り付け・登録フォルダーへの転送・[選択項目を新しいフォルダーへ
  移動](#選択項目を新しいフォルダーへ移動)にも出る**。[取り消し](#取り消し)の戻し転送には
  出ない。ごみ箱の中の項目を消すときと[ごみ箱を空にする](#ごみ箱を空にする)ときの確認は
  Windows が出すものなので、この設定では消せない。[圧縮](#圧縮)と[展開](#展開)に専用の
  トグルは無い——どちらも実行前に宛先入力ダイアログが必ず出るため、重ねると同じ問いが 2 回に
  なる（書庫の中から取り出す経路は転送を通るのでコピーのトグルが効く）。
  [フォルダーの同期](#フォルダーの同期)にも出ない（あちらは実行前に差分を一覧で見せて
  承認をもらう別のしくみ。**恒久的な例外と決めた**。#1916）。[複製](#複製)は転送の合流点を
  通らないが、**`before_copy` は効く**——1 件のときは名前入力ダイアログが承認を兼ねるので
  重ねず、複数件のときだけ「N 件を複製します」と訊く（#1924。無人モードの側の一覧にも複製が
  挙がっているが、そちらとは別の話）。
  **[選択項目を新しいフォルダーへ移動](#選択項目を新しいフォルダーへ移動)
  だけは、フォルダーを作ったあとに訊く**——作成の完了通知を受けてから転送を投入するため。
  断ると空のフォルダーが残る。
- **マークが無いときの既定動作**（`unmarked_action`）。既定の `"operate"` は各コマンドが書いて
  いる「1つの項目も選択されていない場合は、カーソル位置の項目を対象にする」そのもの。
  `"mark"` はカーソル位置をマークするだけで操作を始めず（もう一度押すと実行される）、
  `"nothing"` は何もしない。効くのは**マーク集合を対象として消費するファイル操作**だけで、
  [ファイルの実行](#ファイルの実行)・[編集](#編集)・[プロパティ表示](#プロパティ表示)の
  ようにカーソル位置の 1 件だけを見るコマンドは変わらない。**フォルダーツリーにフォーカスが
  あるときも、素通りするのは対象がツリーのノードになるコマンドだけ**で、
  [複製](#複製)・[ファイルの分割](#ファイルの分割)・[ファイルの結合](#ファイルの結合)・
  [属性変更](#属性変更)・[タイムスタンプ変更](#タイムスタンプ変更)は対象が一覧固定なので
  フォーカスに関係なく効く。[展開](#展開)は**書庫の中にいるときだけ**一覧固定になる
  （書庫の中からの取り出しは一覧の選択だけを対象にするため）。`..` にカーソルがあるときは
  マークもしない（`..` は操作の対象にならない）。
- **宛先の確認**（`ask_transfer_destination`。#1403）。既定オフ。オンにすると 2 ペインの
  [コピー](#コピー) / [移動](#移動)（階層を保って / 畳んでの変種を含む）でも宛先入力ダイアログを
  挟む。初期値は反対ペイン。**効くのはこの入口だけ**——ドラッグ＆ドロップ・貼り付け・
  [登録フォルダーへコピー / 移動](#登録フォルダーへコピー--移動)・
  [選択項目を新しいフォルダーへ移動](#選択項目を新しいフォルダーへ移動)は宛先が操作そのもので
  決まっているので出ない。操作前の確認とは独立に効く。**ドロップの誤操作を止めたい用途
  （#1403 の後続コメントが挙げた Tablacus の `confirmdrop` 相当）は、この設定ではなく上の
  `before_copy` / `before_move` が担う**——あちらは D&D にも出て、件数と宛先を名乗る。
  この宛先入力ダイアログには「衝突時」コンボ（#2017）も並び、その転送 1 回だけの同名衝突の
  方針を選べる。初期値は `[file_operations] unattended`。1 ペインは元からこのダイアログが
  出るので、この設定に依らず選べる。

なお、この設定はコマンドの淡色表示には反映しない。「実行できるのに押せない」ほうが害が大きい
ためで、[読み取り専用の場所](#読み取り専用の場所)の 1 段目と同じ判断である。

#### コピー

- **動作**: 選択されている1つ以上の項目を、別のフォルダーへコピーする。
- **詳細**:
  - 1つ以上の項目が選択されている場合は、選択されている項目をコピーする。
  - 1つの項目も選択されていない場合は、カーソル位置の項目をコピーする。
  - 1ペイン表示の場合、コピー先フォルダーパス入力ダイアログが表示される。
  - 2ペイン表示の場合、反対側のペインのフォルダーパスがコピー先フォルダーパスとなる。
  - 設定 `[confirmations] ask_transfer_destination`
    （[configuration.md](configuration.md#119-confirmation-policy-confirmations)）が有効なら、2 ペイン
    表示でも宛先入力ダイアログが出る（#1403）。初期値は反対側のペインのフォルダーパスで、その
    まま Enter なら上と同じ結果、書き換えれば任意の場所へコピーできる。ダイアログは 1 ペイン時と
    同じもの。`before_copy` の確認とは独立で、両方有効なら宛先を入力した後に確認も出る。
  - 宛先入力ダイアログ（1 ペイン時・上記設定が有効なとき）には**「衝突時」コンボ**が並ぶ
    （#2017）。「確認する / 上書き / スキップ / 両方残す / 新しい方を残す」から**その転送
    1 回だけ**の同名衝突の方針を選べる。初期値は `[file_operations] unattended` の現在値で、
    そのまま Enter なら設定どおり。選択は設定へ書き戻さず、次の転送・やり直しは設定の値に
    戻る。ローカル同士はシェルのフラグ、それ以外は `ConflictResolver` へ翻訳されるので、
    無人モード（#1448）と同じ経路すべてに効く。ドラッグ＆ドロップ・貼り付け・登録フォルダー
    への転送には選ぶ場が無いので、設定の無人モードのまま。
  - [別名でコピー](#別名でコピー--別名で移動)から開いたときは、このダイアログに「名前」の行も
    加わる（#1473）。素の `C` / `M` では出ない。
  - コピーの宛先入力ダイアログには**「コピー後に検証する」チェック**も並ぶ（#1387。移動の
    ダイアログでは「出所を消す前に検証する」になり、初期値は `verify_after_move`、#2621）。
    チェックすると、コピーの後で運んだファイルの出所と宛先を読み直して SHA-256 で
    照合し、一致しなかったもの・読めずに比べられなかったものを完了時の一覧に出す。初期値は
    `[file_operations] verify_after_copy`（既定オフ）で、選択は設定へ書き戻さない。ダイアログを
    経ない転送は設定の値のまま。詳細は
    [configuration.md](configuration.md#verify_after_copy-1387)。
  - **移動の検証**（#2621。[configuration.md](configuration.md#verify_after_move-2621)）:
    (a) ストリーミング移動（クラウド・SFTP 等をまたぐ）はグループごとにコピー → 照合 →
    一致したトップレベルだけ出所を削除する。(b) 問題の行が 1 件でも属するトップレベルは
    フォルダーごと出所を残す。(c) ボリュームをまたぐローカル移動（C:→D:、ローカル→NAS）は
    シェルの移動に渡さず、シェルのコピー → 照合 → 削除（出所の削除はごみ箱経由）に割る。
    同一ボリュームの移動（付け替え）と同一アカウントのサーバー内で完結する移動は照合しない。
    (d) 出所を残した項目があると Undo の記録は取らない（出所も残る中間状態、#544 と同じ）。
    (e) 照合をキャンセルしたら、照合していない出所は消さない。(f) Undo の戻し転送は照合しない。
  - コピー中は進捗ダイアログが表示され、キャンセルが可能である。
  - コピー先フォルダーが存在しない場合、フォルダーが自動的に作成される。
  - コピー先フォルダーに同名ファイルが存在する場合、上書き確認ダイアログが表示される。ダイアログには
    コピー元とコピー先のサイズ・更新日時が並び、新しい方・大きい方に印が付く。**「新しい」の印は
    更新日時の許容誤差**（`[file_operations]` `timestamp_tolerance_secs`。既定 2 秒。#1485）
    **を超えた差にだけ付く**——比較マーク・フォルダー同期と同じ規則。印が変わるだけで、
    どちらを上書きするかは変わらない。選べるのは
    「上書き」「スキップ」「両方残す」「キャンセル」で、「両方残す」は既存を残したまま `foo~1.txt` の
    ような別名でコピーする。複数項目を操作しているときは「以降の同名ファイルにも適用する」を
    チェックでき、これはどの選択肢にも効く。
  - 同一ローカルドライブ内など、OS のシェル転送で完結する場合は Windows 標準の競合ダイアログが
    代わりに表示される。
  - 設定 `[file_operations] unattended`（[configuration.md](configuration.md#118-copy--move-behavior-file_operations)）で
    **同名衝突の既定動作を先に決めておくと、確認ダイアログを出さずに流す**（無人モード #1448）。
    選べるのは「上書き」「スキップ」「両方残す」「新しい方を残す」で、既定の `"off"` は上記の
    毎回確認する挙動。適用の規約は次のとおり:
    - **コピー・移動と、その[やり直し](#やり直し)にだけ効く**。[取り消し](#取り消し)の戻し転送は
      設定にかかわらず確認する（戻し先の既存を黙って処理すると、取り消しが 2 度目の破壊になる）。
      [複製](#複製)・[フォルダー同期](#フォルダーの同期)・[展開](#展開)には効かない。
    - **「新しい方を残す」で更新日時が片側でも取れない項目はスキップする**（同時刻も同じ）。
      **この判定に許容誤差は効かない**（#1485）——ローカル同士は `FOFX_KEEPNEWERFILE` に
      預けており日時を比べるのは Windows 側で、片方だけ緩めると同じ設定・同じ操作が宛先の
      種類で別物になるため。
      尋ねられない以上どちらかに倒すしかなく、既存を壊さない側を選ぶ。
    - **「両方残す」の命名は経路で違い、ローカル側の綴りは規定しない**。シェル任せで OS と
      ロケールが決めるため（実測では、同じ環境の OS 確認ダイアログが名乗る綴りとすら違った）。
      クラウド / 接続型 / FS 跨ぎは `foo~1.txt`（#801）。
    - **どの方針も、既存フォルダーへはマージして「衝突したファイル」単位で効く**。宛先に同名の
      フォルダーがあるというだけで、フォルダーごとスキップしたり別名にしたりはしない。
    - **「スキップ」と「両方残す」は、衝突したフォルダーを開いてから積む**。前者は対応する
      `FOF_*` が無く、後者の `FOF_RENAMEONCOLLISION` はフォルダーをマージせず丸ごと別名にして
      しまうため（どちらも実測）。両側ともフォルダーなら中へ降り、降りきった葉だけを積む——
      スキップは葉を落とし、両方残すは葉を渡してファイル単位で改名させる。方針どおり外した項目は
      「転送できなかった」としては報せない（利用者が選んだとおりに転送しなかったのであって、
      取りこぼしではない）。降りようとして列挙できなかったフォルダーだけは取りこぼしとして報せる。
    - **スキップでは上書き確認を抑止しない**。衝突項目を渡していないので通常は出ず、出るとしたら
      判定から実行までに別プロセスが同名を作ったレースだけ。そこで抑止すると既存を無確認で
      上書きすることになる（止まるほうが壊すよりまし）。
    - **移動では、開いた出所フォルダーが空になったら消す**。降りた先の子だけが移動され、
      フォルダー自身は移動されないため。スキップした子が残っているフォルダーは残る。
    - **無人モードのときだけ、OS のエラー UI も抑止する**（`FOF_NOERRORUI`。#1904）。付けないと、
      項目が 1 件失敗しただけでシェルのモーダルが出て無人運転がそこで止まる（実測: 宛先を排他で
      開いたままコピーすると「使用中のフォルダー」が出た）。既定（`"off"`）では従来どおり OS の
      エラー UI が出る——利用者が張り付いている前提の経路で、その場で再試行を選べるほうが速い。
  - **運ばれなかった項目は、完了時に一覧で見せる**（#1904）。スキップ・失敗が 1 件でもあれば
    ダイアログを出し、0 件なら出さない。一覧は「名前 / 出所 / 理由」で、チェックを付けた項目を
    そのまま再試行できる。規約は次のとおり:
    - **載るのはトップレベルとは限らない**。フォルダーの中で 1 件だけ失敗したなら、その葉が載る。
      「出所」に親フォルダーを出すのは、同名の葉が複数並びうるため。
    - **スキップと失敗を同じ理由に畳まない**。前者は利用者が選んだとおりの結果、後者は直すべき
      問題で、再試行の意味が違う。運ばれたかどうかが分からない項目は「不明」として残し、
      「運べた」側へ倒さない。
    - **使用中で失敗した項目は、理由に保持者を添える**（#1348）。共有違反・アクセス拒否のコードで
      失敗したとき、Restart Manager で「アプリ名 (PID n)」を引いて「OS の文言（使用中: …）」にする。
      シェルが知らせるのは転送元だけなので、宛先側のコード（`COPYENGINE_E_*_DEST`）は宛先で
      作られるはずのパスを組んで照会する。引けなければ OS の文言だけを出す。
    - **再試行は無人モードを外して投入する**。方針どおりスキップされた項目を同じ方針で投入しても
      同じ理由でまたスキップされるだけで、再試行の意味は「今度は個別に決めたい」だからである。
    - **配下の葉は階層ごと戻す**。`box` を運んで `box\inner\b.txt` が失敗したなら、再試行の着地点
      は `<宛先>\box\inner\b.txt` になる。
    - **再試行は行の出所 FS ごと運び直す**（#2648）。タグやピン留めの一覧のように出所の違う項目を
      まとめて運ぶと、別の SFTP 接続の同じパス（どちらも `/home/u/a.txt`）が同じ一覧に並びうる。
      行ごとに自分の接続から運び直し、パスが同じ別の行を巻き込まない。
    - **一覧が空でも「全部運べた」の保証ではない**。項目ごとの顛末を返さない FS
      （サーバーサイド転送のクラウド）では常に空になる。何が起きたかを語るのは完了時のエラーの
      ほうで、一覧はそれを肩代わりしない。
    - **FS 跨ぎ（ストリーミング）の転送は、最初の失敗でジョブ全体が止まる**。したがって一覧に
      載る「失敗」は最大 1 件で、それ以降の項目は試行されていない。スキップは複数件載る。
      **配下のフォルダーを列挙できなかった**（アクセス拒否・通信エラー等）ときもこの「失敗」に
      なる（中身の欠けたフォルダーを成功として残さない。#2625）。行に載るのは**失敗した葉**
      ——列挙できなかったフォルダー、読み書きできなかったファイル、宛先に作れなかったフォルダー
      ——で、トップレベル自身が失敗したときだけトップレベルの行になる（#2632）。再試行はその葉を
      元の階層へ戻す（フォルダーならその配下ごと運ぶ）。失敗より前に運べた兄弟は宛先に残る。
      **同じトップレベルの中でまだ試していなかった項目は「未試行」として並ぶ**——失敗した葉の行
      だけを再試行すると、その葉しか運ばれず木が欠けるため。失敗の行と未試行の行を一緒に選べば、
      運べた兄弟を送り直さずに木が揃う。**失敗より後ろのトップレベル項目も「未試行」として
      並ぶ**（#2638）——載せないと、10 件選んで 3 件目で止まったとき残り 7 件が運ばれていない
      ことを宛先と見比べないと分からず、再試行でも拾えない。
    - **後続の出所のまとまりは、経路を問わず「未試行」として並ぶ**（#2638）。転送は出所 FS と
      宛先の階層ごとのまとまり単位で順に行い、どこかで失敗するとそれ以降のまとまりには着手
      しない——FS 跨ぎに限らず、ネイティブ転送の失敗・宛先の中間フォルダーを作れなかったとき
      （そのまとまり自身も未試行になる）も同じ。失敗したまとまりが項目ごとの顛末を返さない FS
      や、中間フォルダーの作成の失敗では、**「失敗」の行が無いまま「未試行」の行だけが並ぶ**
      ことがある（何が起きたかは完了時のエラーが語る）。再試行での置き場所と宛先名（集中複写で
      畳んだ名前）は投入時のその項目のものを引き継ぐ。移動でも未試行の項目の出所は消さない。
    - **利用者が止めた（キャンセルした）転送では未試行の行を出さない**——自分で止めたものを
      一覧に並べ直す意味はない。
  - **reparse point（ジャンクション / シンボリックリンク）はリンクではなくリンク先の実体が
    複製される**（コピー先はリンクではなく通常のフォルダー / ファイルになる）。Explorer と同じ
    挙動で、リンク先の実体は元のまま残る。リンクのままコピーする手段は用意していない。
  - **クラウド / SFTP / FTP / WebDAV など、OS のシェル転送に載らない宛先へコピーする場合は、
    配下の reparse point には降りない**（リンクは転送されず、宛先には現れない）。辿ると自分の
    祖先を指すジャンクション（例: `C:\Users\<user>\Application Data`）で走査が際限なく深くなり、
    辿り切れる場合もリンク先の実体を二重に転送することになるためである。ただし
    **ユーザーが明示的に選んだ起点だけは、それ自体が reparse point でも 1 回降りる**
    （[フォルダーサイズの計算](#フォルダーサイズの計算)と同じ規約。「このジャンクションを
    コピーしたい」に対して空のフォルダーだけを作るのは答えになっていない）。
  - **ただし、中身を透過的に読める reparse point は飛ばさず実体として運ぶ**（#2402）。対象は
    Windows Server の重複除去（tag `0x80000013`）のファイルで、OneDrive などクラウドの
    プレースホルダーと WOF 圧縮のファイルは、本アプリの既定のプレースホルダー互換モードでは
    そもそも reparse point に見えない。それ以外の名前代理でない reparse point（DFS link・HSM・
    AppExecLink・AF_UNIX ソケットなど）はリンクと同じく飛ばす。重複除去の担当フィルターが無い
    環境（重複除去ボリュームを付け替えた等）では、そのファイルは読めずに失敗として止まる——
    黙って飛ばすより見える失敗を選んでいる。同じ規則は[移動](#移動)・
    [階層を畳んでコピー / 移動](#階層を畳んでコピー--階層を畳んで移動)・[フォルダーの同期](#フォルダーの同期)・
    [重複ファイルの検索](#重複ファイルの検索)・ドラッグ＆ドロップでの外部への送り出しにも効く。
  - **ローカルどうしのコピーでは、コピー先の ACL はコピー先フォルダーからの継承だけになる**。
    コピー元が持っていた明示（非継承）ACE も、コピー元フォルダーから受け継いでいた継承 ACE も、
    コピー先へは引き継がれない。コピーは宛先に新しいオブジェクトを作る操作だからである。
  - **継承を遮断したフォルダー（「このフォルダーだけ権限を切り離す」設定にしたもの）をコピーすると、
    遮断そのものが失われる**。コピー先では宛先フォルダーの継承が全面的に適用されるため、私的な
    フォルダーを共有フォルダーへコピーした時点で、共有側の権限で中身が読めるようになる。
  - 設定 `[file_operations] copy_acl = "preserve"`（[configuration.md](configuration.md#118-copy--move-behavior-file_operations)）を
    選ぶと、**コピー元の明示 ACE と継承の遮断をコピー先へ持ち込む**。既定は `"inherit"` で
    上記の Windows どおりの扱い。適用対象は次で、条件を外れた項目は既定のまま運ぶ:
    - **転送したトップレベル項目だけ**。配下へは降りない（継承 ACE は OS が子オブジェクトへ
      伝播するので、遮断と明示 ACE をトップレベルへ戻せば配下の実効権限もそれに従う）。
    - **上書きしなかった項目だけ**。上書きした宛先は元から在ったオブジェクトなので、そこに
      付いていた権限を書き換えない。
    - **出所と宛先が同一のローカルボリュームで、そこがアクセス権を保存する場合だけ**。判定は
      ボリューム GUID（`GetVolumeNameForVolumeMountPointW`）の一致で行う——ドライブ文字と
      マウントポイントは同じボリュームに複数付きうるので、根の綴りでは比べられない。クラウド /
      SFTP / FTP / WebDAV はもちろん、**NTFS を backing に持つ SMB 共有も対象外**（ボリューム
      GUID を持たない）。別ボリューム間も対象外で、そこは #1589 が未検証のまま残している範囲。
  - 転送そのものが終わったあとにアクセス権だけ調整できなかった場合は、**転送は成功として扱い**、
    調整できなかった項目を挙げて知らせる。運べているものを運び直させないためで、直す先は
    Windows のプロパティになる。
  - **NextFiler は所有者を付け替えない**。コピー / 複製は宛先に新しいオブジェクトを作るため所有者は
    操作したユーザーになり、[移動](#移動)は同じオブジェクトの付け替えなので所有者はそのまま残る。
    他のユーザーが所有する項目を転送したときの扱いは検証していない（所有者を別ユーザーに設定する
    こと自体に管理者権限が要り、材料を作れないため）。
  - ACL について規定するのは**同一ボリュームのローカル NTFS どうし**の場合だけである。
    ボリュームをまたぐ転送は OS のシェル転送に委ねており、現時点では規定しない（未検証。#1589）。
    ACL を持たない宛先（クラウド / SFTP / FTP / WebDAV、および ACL を保存しない SMB 共有）では、
    そもそもアクセス権は転送されない。
  - **ローカル → ローカルではファイルの更新日時は保持されるが、作られたフォルダーの更新日時は
    「中身を書き込んだ時刻」になる**（OS のシェル転送でも同じ。実測済み）。作成日時はファイル・
    フォルダーとも転送時刻になる。
  - **ストリーミング経路（クロス FS）でもファイルの更新日時を出所の値へ揃える**（#1827）。
    設定を設けないのは、ローカルのネイティブ転送（`IFileOperation`）が設定なしで既に保持しており、
    設定で分けると同じコピー操作の結果が経路によって割れるためである。運び終えたファイルごとに
    書き戻し、条件はフォルダー側と同じ 1 本——**宛先の `timestamp_change_support()` が `None`
    以外のときだけ**で、受け付けない宛先（宣言は
    [§4.3 の表](../ui/dialogs/properties.md#43-filesystem-support-capability-query)）では転送時刻のままになる。
    出所が更新日時を返さない場合も何もしない（現在時刻などで埋めない）。
    **書き戻せなくても転送は成功として扱う**。
    - **書き戻すのは書き込みハンドルを閉じた後**。`flush()` が返った時点で宛先の実体が確定して
      いるとは限らない（Dropbox はアップロードセッションを `Drop` で確定する）。
    - 書き戻す先は**実際に書いた宛先**。上書きなら既存の実体、別名保存（`~1`）なら新しく作った
      ほうで、出所の名前から組み直した合成パスではない。
  - **同一クラウド / 同一接続先の中で完結する転送（サーバーサイドの `copy_items` / `move_items`）**
    はストリーミングを通らないため上記の書き戻しは走らない。**コピーは出所の更新日時を宛先へ載せる**
    （#1835）。サーバーサイドのコピーは新しいオブジェクトを作るので、載せなければ日時はコピー時刻に
    なる。条件はストリーミング経路と同じ 1 本——**宛先の `timestamp_change_support()` が `None` 以外の
    ときだけ**で、値を載せるのは Google Drive（`files.copy` の `modifiedTime`）。**Box は受け付ける
    が載せない**——`content_modified_at` はサーバー側がコピーで継承するため載せる必要が無く、
    結果は同じく出所の日時になる（#1847。`server_side_ops_preserve_modified_time()`。
    詳細は[cloud_storage_providers.md](../../development/cloud_storage_providers.md)）。
    受け付けない宛先（宣言は
    [§4.3 の表](../ui/dialogs/properties.md#43-filesystem-support-capability-query)）ではコピー時刻のままになる。
    **複製（`B`）も同じ扱い**で、ローカルの複製が日時を保つのと揃う。
    - **書き戻せなくても転送は成功として扱う**。出所が更新日時を返さない場合も何もしない
      （現在時刻などで埋めない）。
    - **移動でも出所の更新日時を保つ**。移動そのものは既存オブジェクトの親を付け替えるだけで
      日時を動かさないが、**名前を変える移動は改名でもある**——「両方残す」の別名と、上書きが
      使う一時名がこれにあたり、Google Drive は `name` を載せた更新で更新日時を現在時刻へ
      進める（実測）。名前を変えるときだけ出所の日時を同じ要求に載せる（往復は増えない）。
    - **上書きは最後の改名でもう一度日時が動く**（「一時名で転送 → 既存を削除 → 目的の名前へ
      改名」の 3 手）。**転送より前に採った出所の値**へ戻すので、コピー・移動とも
      **宛先に同名が有るかどうかで結果は変わらない**。
    - **フォルダーの更新日時は設定 `preserve_dir_timestamps` の担当**（下記）。ファイルと違って
      設定を選んだときだけ戻る。
  - 設定 `[file_operations] preserve_dir_timestamps = true`（[configuration.md](configuration.md#118-copy--move-behavior-file_operations)）を
    選ぶと、**運んだフォルダーの更新日時を出所と同じ日時へ戻す**（入れ子のフォルダーも対象）。
    既定は無効で上記のまま。適用の規約は次のとおり:
    - **戻すのは更新日時だけ**。作成日時・アクセス日時には触れない（ファイルの扱いに揃える）。
    - **書き戻すのは配下を全部書き終えた後**。フォルダーの更新日時は子を書き込んだ時点で進むため。
    - **途中で失敗した転送でも、それまでに作ったフォルダーには書き戻す**（ネイティブ経路・FS 跨ぎの
      ストリーミングとも, #2633）。**利用者が中断したときは書き戻さない**（FS 跨ぎの転送。止めた操作の
      あとに宛先へ手を足さない）。
    - **既にあるフォルダーへマージした場合、その宛先フォルダー自身の更新日時も出所の値になる**。
    - **宛先が日時の変更を受け付ける場合だけ**書き戻す（`timestamp_change_support()` が
      `None` 以外。宣言は
      [§4.3 の表](../ui/dialogs/properties.md#43-filesystem-support-capability-query)）。**クラウド / 接続型はベストエフォート**
      で、とくに FTP の `MFMT` はサーバー任意の拡張＋フォルダーを拒むサーバーがあるため、
      多くの環境で転送時刻のまま残る。**書き戻せなくても転送は成功として扱う**。
    - **同一クラウド内で完結する転送（サーバーサイドの `copy_items` / `move_items`）**。宛先の
      子フォルダーを指すには実アドレスが要るが、フラット id 系（Box / Google Drive）で実 id を返すのは
      `create_dir` だけで、サーバーサイド転送はその戻り値を持たない。したがって**転送前に採った
      相対セグメント列からは戻せない**（この経路では走査そのものを行わない）。ただし:
        - **Google Drive のコピーは戻る**（#1854）。Drive はフォルダーのサーバーサイドコピーを
          受け付けないため、**器を作って配下をコピー**する形で階層を再現しており、器を作ったのは
          FS 自身＝実 id を持っている。設定が有効なら、配下を書き終えた後に深いほうから書き戻す。
        - **移動はそもそも日時が動かない**（既存のフォルダーの親を付け替えるだけで、器が新しく
          作られない）。名前を変える移動が改名として日時を進める点はファイルと同じ扱い（上記）。
        - **Box はこの経路の対象外**。フォルダーのコピーをサーバーサイドで受け付けるため器を
          作り直さず、戻すべき「この転送が作ったフォルダー」が無い（`content_modified_at` が
          コピーで継承されることは #1847 でファイルについて実測している）。
        - それ以外の同一クラウド内転送（OneDrive / SharePoint / Dropbox）は、そもそも宛先が日時の
          変更を受け付けない（`timestamp_change_support()` が `None`）ので対象外。
    - **reparse point の配下は対象外**（出所の走査がリンクへ降りないため、転送時刻のまま残る）。
    - [複製](#複製)には効かない。[フォルダー同期](#フォルダーの同期)はフォルダーについては
      対象外だが、**ファイルの更新日時は同期でも保持される**（同じストリーミング経路を通るため。
      保持しないと、同期でコピーしたファイルが次回の比較でも「出所のほうが古い」差分として
      出続ける）。
  - コピー先フォルダーが現在のフォルダーと同じ場合、何もしない。

#### 移動

- **動作**: 選択されている1つ以上の項目を、別のフォルダーへ移動する。
- **詳細**:
  - 1つ以上の項目が選択されている場合は、選択されている項目を移動する。
  - 1つの項目も選択されていない場合は、カーソル位置の項目を移動する。
  - 1ペイン表示の場合、移動先フォルダーパス入力ダイアログが表示される。
  - 2ペイン表示の場合、反対側のペインのフォルダーパスが移動先フォルダーパスとなる。
  - 設定 `[confirmations] ask_transfer_destination` が有効なときの宛先入力ダイアログは
    [コピー](#コピー)と同じ（「衝突時」コンボ #2017 を含む）。[別名で移動](#別名でコピー--別名で移動)
    から開いたときの「名前」の行（#1473）も[コピー](#コピー)と同じ。
  - 移動中は進捗ダイアログが表示され、キャンセルが可能である。
  - 移動先フォルダーが存在しない場合、フォルダーが自動的に作成される。
  - 移動先フォルダーに同名ファイルが存在する場合、[コピー](#コピー)と同じ上書き確認ダイアログが
    表示される。無人モード（`[file_operations] unattended`）の扱いも[コピー](#コピー)と同じ。
  - **同一ボリューム内の移動では reparse point はリンクのまま運ばれる**（移動先もジャンクション /
    シンボリックリンクのままで、リンク先の実体は元の場所に残る）。ボリュームをまたぐ移動での
    扱いは OS のシェル転送に委ねており、規定しない。
  - **クラウド / SFTP / FTP / WebDAV など、OS のシェル転送に載らない宛先への移動では、配下の
    reparse point は[コピー](#コピー)と同じく飛ばす。飛ばしたリンクが 1 つでもあれば、その
    トップレベル項目の移動元は削除せずに残す**。リンクを運ばないまま移動元を消すと、リンク先の
    実体は無傷でもジャンクションそのものが黙って消えるためである（上書き確認で「スキップ」した
    ファイルが配下に残る場合と同じ扱い）。
    配下のフォルダーを列挙できなかった項目も移動元を残す（コピーと同じく失敗としてジョブが止まる。
    #2625）。
  - **同一ボリューム内の移動ではフォルダーの日時もそのまま運ばれる**（OS が同じオブジェクトを
    付け替えるため。実測済み）。ボリューム / FS をまたぐ移動では[コピー](#コピー)と同じく
    フォルダーの更新日時が転送時刻になり、設定 `[file_operations] preserve_dir_timestamps` の
    対象になる（規約は[コピー](#コピー)と同じ）。
  - **同一ボリューム内の移動では、明示（非継承）ACE がそのまま移動先へ運ばれる**。継承 ACE だけは
    移動先フォルダーの分に張り直される（移動元から受け継いでいた継承 ACE は残らない）。同一
    ボリュームの移動は同じオブジェクトの付け替えであり、新しいオブジェクトは作られないためである。
    緩すぎる明示 ACE を付けた項目を制限の厳しい場所へ移しても、その ACE は付いたままになる。
  - **継承を遮断したフォルダーを移動すると、遮断ごと運ばれて移動先フォルダーの権限は一切付かない**。
    私的なフォルダーを共有フォルダーへ移しても、共有側の権限が付いてこない。
  - 設定 `[file_operations] move_acl = "reinherit"`（[configuration.md](configuration.md#118-copy--move-behavior-file_operations)）を
    選ぶと、**遮断を解除し明示 ACE を落として、移動先フォルダーの継承へ揃える**（Windows の
    プロパティで継承を有効に戻すのと同じ状態）。既定は `"keep"` で上記のままである。適用対象・
    適用できなかったときの扱いは[コピー](#コピー)と同じ。
  - **この設定で権限を調整した移動は、[取り消し](#取り消し)で権限も元へ戻る**。移動は同じ
    オブジェクトの付け替えなので、位置だけ戻して権限を放置すると「取り消したのに私的フォルダーの
    遮断が外れたまま」になる。書き戻すのは調整した項目の明示 ACE と遮断で、値は転送時に記録した
    ものを使う（あとから設定を変えても、その移動は記録どおりに戻る）。[コピー](#コピー)は
    Undo で宛先ごとごみ箱へ送るため、調整も一緒に消える。
  - 所有者の扱いと、ACL について規定する範囲（同一ボリュームのローカル NTFS どうしに限る）は
    [コピー](#コピー)と同じである。
  - 移動先フォルダーが現在のフォルダーと同じ場合、何もしない。
  - 移動元が[読み取り専用の場所](#読み取り専用の場所)のときは実行できない（移動は出所の削除を
    伴うため）。同じ状況でも[コピー](#コピー)は行える。

#### 階層を保ってコピー / 階層を保って移動

- **動作**: [コピー](#コピー) / [移動](#移動)と同じ対象・同じ宛先へ運ぶが、宛先の直下に並べるのでは
  なく、**一覧が示している所在ごとサブフォルダーを作って**そこへ置く。
- **詳細**:
  - 所在とは、[検索](#検索モード)結果の「場所」列に出ている、**検索の起点から見たそのファイルのフォルダー**
    である。`C:\proj` を起点に検索した結果から `src\a\x.rs` と `src\b\x.rs` を選んで `D:\out` へ
    階層を保ってコピーすると、`D:\out\src\a\x.rs` と `D:\out\src\b\x.rs` になる。素の[コピー](#コピー)は
    どちらも `D:\out\x.rs` を宛先にするため、後から運んだ方が上書き確認に掛かる。
  - **所在を決めるのは一覧の側**である（[検索](#検索モード)結果の「場所」列と同じ値を使う）。選択した項目の
    パスから共通の親フォルダーを割り出す方式は採らない——Google Drive / Box では項目のパスが ID で
    親を辿れず、ドライブやファイルシステムが混ざれば共通の親そのものが存在しないためである。
  - したがって**所在を持たない一覧では、素の[コピー](#コピー) / [移動](#移動)と同じ結果になる**。
    通常のフォルダーの一覧、および `pinned://` の一覧がこれに当たる（`pinned://` の各項目は
    それ自体が起点なので、宛先の下に作るサブフォルダーが無い）。
  - **タグの横断集約一覧（`tag://{id}`）も素の[コピー](#コピー) / [移動](#移動)へ倒す。** ここの
    「場所」列に出ているのは起点からの相対ではなく**絶対の置き場所**（`C:\work\docs` や
    `sftp://alice@host:22/home/alice`）で、宛先の下へ再現しても意味がないためである。
  - 中間フォルダーは**所在の実数だけ**作る。同じ所在の項目が何件あっても作成は 1 回で、既に同名の
    フォルダーがあればそれを使う。
  - **宛先でフォルダー名にできない所在を持つ項目は、宛先の直下へ置く**。Google Drive のように
    名前に `/` や `:` を許すファイルシステムから来た所在がこれに当たる（`2024/Q1` という 1 つの
    フォルダー名は、宛先では 1 段のフォルダーとして作れない）。段を割って作ると**元の階層とは
    別の場所**へ置くことになるため、そこは従来どおりの配置へ倒し、同名衝突は上書き確認に委ねる。
  - 宛先が現在のフォルダーと同じで、かつ所在を再現すると**元の場所に戻る**場合は何もしない。
    検索の起点そのものを宛先に選んだときがこれに当たる（`C:\src` の検索結果 `C:\src\a\x.txt` を
    `C:\src` へ階層を保ってコピーすると `C:\src\a\x.txt` ＝ 元の場所になる）。
  - 宛先での上書き確認・進捗・キャンセル・reparse point の扱いは[コピー](#コピー) / [移動](#移動)と
    同じである。作られる場所が違うだけで、運び方は変わらない。
  - [取り消し](#取り消し)で戻るのは**運んだ項目**だけである。途中で作った中間フォルダーは残る
    （中身が空のフォルダーとして残り、削除は利用者の操作に委ねる）。
    [やり直し](#やり直し)は**同じ配置で**運び直す（宛先の直下に並べ直したりはしない）。
  - コマンドパレットには、[コピー](#コピー) / [移動](#移動)と同じ条件（対象があるとき）で出る。
    ツリーにフォーカスがあるときも出るが、ツリーの選択には所在が無いので結果は素の
    [コピー](#コピー) / [移動](#移動)と同じになる。
  - 既定のキー割り当ては持たない。使うならコマンドパレットか `[keybindings]` から呼ぶ。
    `[keybindings]` で割り当てた場合、その割り当てが効くのは一覧にフォーカスがあるときだけである。

#### 階層を畳んでコピー / 階層を畳んで移動

- **動作**: [階層を保ってコピー / 階層を保って移動](#階層を保ってコピー--階層を保って移動)と
  **同じ対象・同じ宛先**へ運ぶが、サブフォルダーを作るのではなく、**所在を区切り文字で連結して
  ファイル名の頭に付け**、宛先の直下へ並べる。散らばったファイルを 1 か所へ集めつつ、由来の
  階層を名前として残す。
- **詳細**:
  - 所在の定義は[階層を保ってコピー](#階層を保ってコピー--階層を保って移動)と同じである。
    `C:\proj` を起点に検索した結果から `src\a\x.rs` と `src\b\x.rs` を選んで `D:\out` へ
    階層を畳んでコピーすると、`D:\out\src_a_x.rs` と `D:\out\src_b_x.rs` になる。素の
    [コピー](#コピー)はどちらも `D:\out\x.rs` を宛先にするため、後から運んだ方が上書き確認に
    掛かる。
  - **区切り文字は設定できる**（`file_operations.flatten_separator`、既定は `_`）。ファイル名に
    使える 1 文字でなければならず、そうでない綴りは既定に戻る。
  - **所在を持たない一覧では、選んだファイルは素の[コピー](#コピー) / [移動](#移動)と同じ結果に
    なる**。通常のフォルダーの一覧・`pinned://` の一覧・ツリーの選択がこれに当たり、畳む階層が
    無いためである。**ただしフォルダーを選んだときは配下を降りる**（下の「フォルダーを選んだ
    場合」）——所在が無いのは一覧の側の話で、フォルダーの中の階層はそれとは別に在る。
  - **タグの横断集約一覧（`tag://{id}`）も素の[コピー](#コピー) / [移動](#移動)へ倒す**。理由は
    [階層を保ってコピー](#階層を保ってコピー--階層を保って移動)と同じで、ここの所在は絶対の
    置き場所であり、名前の頭に付けても意味がないためである。
  - **畳んだ結果がファイル名にならない項目は、出所の名前のまま置く**。Google Drive のように
    `/` `:` `*` `?` などを名前に許すファイルシステムから来た所在がこれに当たる（畳んだ結果が
    255 文字を超える場合も同じ）。半端に整形して別の名前で置くより、従来どおりの名前へ倒し、
    同名衝突は上書き確認に委ねる。判定は Windows の規則で固定してあり、**宛先がその綴りを
    受け付けるかは見ない**——見ると、同じ操作が宛先の種類で別の名前になる。
  - **フォルダーを選んだ場合、その配下全階層のファイルを集める**（#1984）。器は作らず、1 ファイル
    1 項目として宛先の直下へ並べる。名前は**マークしたフォルダーの名前を頭に残したまま**、その
    配下での所在を続けて畳む——`C:\proj` を開いてフォルダー `img`（配下に `a\x.png` と `y.png`）
    をマークして `D:\out` へ運ぶと、`D:\out\img_a_x.png` と `D:\out\img_y.png` になる。
    一覧が所在を載せている（検索結果）なら、その所在がさらに頭に付く（`src` に在る `img` なら
    `src_img_a_x.png`）。フォルダーの名前を残すのは、別々のフォルダーの同じ相対位置に在る同名
    ファイル（`img\a\x.png` と `doc\a\x.png`）を同時に集めても衝突させないためである。
  - **配下の空のフォルダーは宛先に現れない**。集めるのはファイルだからである。起点より下の
    reparse point（ジャンクション / シンボリックリンク）には降りず、その先のファイルも運ばない
    （重複除去のファイルのように中身を透過的に読めるものは運ぶ。[コピー](#コピー)と同じ規則）。
    配下全階層ではなく**1 段だけ・名前を変えずに**引き上げたいときは
    [フォルダーの中身を引き上げ](#フォルダーの中身を引き上げ)を使う。
  - **階層を畳んで移動したとき、空になった出所のフォルダーは消す**（#2029）。配下のファイルは
    1 件ずつ移動されるので、運び終えたあとにマークしたフォルダーとその配下のサブフォルダーを
    **深い順に「空のときだけ消す」削除**で始末する。空でない（列挙が返さなかった子・スキップした
    子・運べなかった子が残っている）フォルダーは残る——空でなければ必ず失敗する削除に乗せて
    いるので、残っている子を巻き込むことは無い。中身が空だったサブフォルダーも消える（配下の
    ファイルを集める操作なので、器ごと無くなるのが期待される結果）。この削除を持たない
    ファイルシステム（Google Drive / Dropbox / OneDrive / SharePoint / WebDAV / Seafile / MEGA。
    削除が配下ごと消す API しか無い）では器が残り、要らなくなった器は利用者が[削除](#削除)する。起点が
    ジャンクション / シンボリックリンクのときも残す（リンクはリンク先が空でなくても消えて
    しまう）。取り消した移動や中断した移動では消さない。
  - 畳んだ結果どうしが同名になる場合（`a\b_c.txt` と `a_b\c.txt`）は、通常の上書き確認に掛かる。
  - 宛先での上書き確認・進捗・キャンセル・reparse point の扱いは[コピー](#コピー) / [移動](#移動)と
    同じである。置かれる名前が違うだけで、運び方は変わらない。
  - [取り消し](#取り消し)は運んだ項目を戻し、[やり直し](#やり直し)は**同じ名前で**運び直す
    （出所の名前に戻したりはしない）。
  - フォルダーを選んで集めたとき、配下のファイルに付いていたタグは畳んだ名前の宛先へ追従する
    （#1319）。投入時にはフォルダーしか分かっていないので、追従はジョブが展開時に記録した
    配置（フォルダーの実名からその所在の実名列と実名）から出所キーを組み直して行う。一覧が
    所在を載せていた（検索結果）フォルダーの配下は、元の階層を組めないので追従しない。
  - **フォルダーを選んだ[階層を畳んで移動](#階層を畳んでコピー--階層を畳んで移動)も取り消せる**
    （#2030 / #2033）。取り消しは各ファイルを**元の階層の元の名前へ**戻し、消えていた器は
    戻すときに作り直す（#2029）。ただし、配下にファイルを 1 つも持たなかった空のサブフォルダーは
    戻らず、取り消したあとに[やり直し](#やり直し)をすると作り直した器は残る（やり直しは
    ファイルを運び直すだけで、器の始末はしない）。一覧が所在を載せている（検索結果 / タグ集約）
    場合と、元の名前が 1 段の子として解釈できない綴りを含む場合は、元の階層を組めないので
    取り消せない（記録は残るが逆操作を持たない）。**[階層を畳んでコピー](#階層を畳んでコピー--階層を畳んで移動)は
    常に取り消せる**——あちらの取り消しは運び先に作られたものをごみ箱へ送るだけなので、配下を
    集めた後でも正しく取り消せる。
  - コマンドパレットには、[コピー](#コピー) / [移動](#移動)と同じ条件（対象があるとき）で出る。
    **ツリーにフォーカスがあるときは、選択しているフォルダーの配下を降りる**（ツリーの選択には
    所在が無いので名前の頭に付く所在は無く、フォルダー自身の名前から畳み始める）。
  - 既定のキー割り当ては持たない。`[keybindings]` で割り当てた場合、その割り当てが効くのは
    一覧にフォーカスがあるときだけである。

#### 別名でコピー / 別名で移動

- **動作**: 選択 1 件を、宛先入力ダイアログで**新しい名前を指定して**コピー / 移動する
  （#1473。Directory Opus の Copy As 相当）。
- **詳細**:
  - 2 件以上を選んで実行すると「1 件だけ選んで実行してください」と断る（複数件のワイルドカード
    による一括変換は第 2 段階で未実装）。
  - ペイン数や `[confirmations] ask_transfer_destination` に依らず、常に宛先入力ダイアログが
    出る。行は上から「宛先（初期値は反対ペイン。1 ペインなら現在のフォルダー）」「名前（初期値は
    選択項目の名前。**開いた時点のフォーカスはここ**）」「衝突時（#2017）」。
  - 名前を空のまま・または元の名前のまま確定すると、素の[コピー](#コピー) / [移動](#移動)と
    同じ結果（宛先だけ変える使い方）。Windows で名前にできない綴り（`* ? " < > |`・予約デバイス名・
    末尾のドットやスペース）は投入せずに「無効なファイル名です」で断る。
  - 宛先が現在のフォルダーで名前だけ変えると、[複製](#複製)と同じ結果になる（別名で同じ場所へ
    置く）。
  - 名前の変更はジョブ層の `TransferSource::dest_name`（#1479 の集中複写と同じ口）で運ばれるので、
    同名衝突の確認・[取り消し](#取り消し) / [やり直し](#やり直し)・タグ追従（#1319）・完了一覧
    からの再試行（#1904）は素のコピー / 移動と同じ。
  - メニューバーには載せない。コマンドパレットの `copy-as` / `move-as`（エイリアス `copy-rename` /
    `move-rename`）と `[keybindings]` から呼ぶ。既定のキー割当は無い。

#### 条件付きコピー / 条件付き移動

- **動作**: `[[saved_filters]]` に登録した条件（[保存可能フィルター](configuration.md#133-saved-filter-presets-saved_filters)）を
  「名前 — 条件」の一覧から選び、選択のうち**条件に一致するものだけ**を反対ペインへコピー /
  移動する（#1451。Directory Opus のフィルター付き操作相当）。
- **詳細**:
  - 選んだ**フォルダー**は、配下で条件に一致するファイルだけを**階層を保って**運ぶ（中身の
    展開は[フィルターの保持](#フィルターの保持を切り替え)を操作にも適用したとき（#2229）と同じ仕組み）。一覧で
    **直接選んだファイル**は、条件に一致するものだけを運ぶ——「全部選んで『画像』を選ぶ」で
    画像だけが運ばれる。ツリーで選んだフォルダーにも同じ条件が効く。
  - 保持フィルターの設定とは独立で、重ねない。効くのは選んだ条件だけである。
  - フォルダーを含む転送は、確認の設定に関わらず常に確認を挟み、本文に条件を示す（保持
    フィルターのマスク付き転送と同じ）。条件がメタデータ条件を含むときは、ファイルだけを選んだ
    転送も同じく確認を挟む（直接選んだファイルにも条件を付けてジョブへ渡すため）。
  - 直接選んだファイルが 1 件も一致せずフォルダーも無いときは「選択した項目に、保存した
    フィルターの条件に一致するものがありません」で断る。
  - メタデータ条件（`width:` / `height:` / `pages:` / `taken:` / `title:` / `artist:` / `album:`）も
    使える（#2577）。値は入口では読まず、ジョブが配下と直接選んだファイルを 1 件ずつ読んで判定する
    （名前などの安い条件を先に当て、通ったファイルだけ読む）。そのため入口の判定と確認の件数は
    メタデータ条件を除いた数になり、運んでみて 1 件も一致しなかったときは「条件に一致するファイルは
    ありませんでした」とトーストで知らせる（保持フィルターのマスク付き
    転送で一致が 0 件だったときも同じ）。調べるのに時間がかかる間（0.5 秒を超えたら）は進捗
    ダイアログに「対象を集めています」と件数を出し、そこから中断できる。ローカル実体の無い場所
    （クラウド・SFTP/FTP・書庫）ではメタデータ条件に一致するものは 0 件になる。
  - `content:` / `empty:` / `tag:` を含む登録は、他の条件と混ざっていても断る（これらは一覧の
    即時フィルターと同じく照合から落ちるので、`*.log content:ERROR` を黙って `*.log` として運ぶと
    「絞ったつもりで余分に運ぶ」になる）。条件が空の登録と、名前部が読めない正規表現
    （`m/…` の閉じ忘れ等）、既知のキーなのに値が読めないトークン（`after:tomorrow` / `size:big`
    等。即時フィルターでは入力途中として黙って条件なしになるが、運ぶ入口でそれを許すと日付や
    サイズで外すつもりだったものまで運ぶ）も断る。何も選んでいないときは、条件を検査せずに黙って戻る。
  - 宛先の決め方（2 ペインなら反対ペイン、1 ペインや `ask_transfer_destination` なら宛先入力
    ダイアログ）・ルートの拒否・読み取り専用の場所からの移動の拒否は[コピー](#コピー) /
    [移動](#移動)と同じ。
  - 削除は[条件付き削除](#条件付き削除)が別に受け持つ（確認の出し方が違う）。
  - 登録が 0 件のときは、ポップアップに無効な 1 行（「保存したフィルターはありません」）を出す。
  - メニューバーには載せない。コマンドパレットの `copy-filtered` / `move-filtered`（エイリアス
    `copy-with-filter` / `move-with-filter`）と `[keybindings]` から呼ぶ。既定のキー割当は無い。

#### 除外してコピー / 除外して移動

- **動作**: その場でダイアログに打った除外パターンに一致しないものだけを、選択から反対ペインへ
  コピー / 移動する（#1406。Directory Opus のフィルター付き操作の除外版）。
- **詳細**:
  - 書式は `;` 区切りの複数パターン。各要素は名前 1 段（ワイルドカード可）で、パスの階層は
    書けない。末尾に `/` または `\` を 1 個付けると**フォルダーだけに一致**する
    （`node_modules/` は同名のファイルを除外しないが、`*.tmp` はファイル・フォルダー両方に
    一致する）。大文字小文字は区別しない（例: `*.tmp;node_modules/`）。
  - 一覧・ツリーで**直接選んだ項目**にも効く——選択そのものが一致すれば運ばない。選んだ
    **フォルダー**は、除外物を含まないフォルダーはそのまま運び、配下に除外に一致する項目が
    あればそれだけを取り除いて残りを階層ごと運ぶ。配下が全部除外された場合もフォルダー自体は
    空のまま作る。
  - Undo はコピーなら運んだ項目をごみ箱へ送り、移動なら運んだ項目を元の場所へ戻す。ただし
    宛先に作ったフォルダー（中身が全部除外されて空で作ったものを含む）は Undo で消えない
    ——保持フィルター（#2229）・階層再現（#1645）と同じ既知の限界。
  - 移動では、除外された項目は出所にそのまま残る（運ばれたものだけが出所から消える）。
  - ダイアログのエディット部は編集可能なコンボボックスで、過去の入力履歴（最大 20 件、
    `[history] exclude_patterns`）を上から並べる。初期値は履歴の先頭（無ければ空）。
  - 空欄のまま確定するとキャンセルと同じ（何も転送しない。除外なしで運ぶなら通常の
    コピー / 移動を使う）。パターンの
    途中に区切り文字がある（`a/b` のように末尾以外に `/` や `\` がある）と「パスの区切りを
    含むパターンは使えません」で断る。
  - 選んだ項目が全部除外パターンに一致し、運ぶものが無くなったときは「選んだ項目はすべて
    除外パターンに一致したため、何も転送しません」で断る。何も選んでいないときは、ダイアログを
    開かずに黙って戻る。
  - 保持フィルター・条件付きコピー / 移動のマスクとは独立で、重ねない。宛先の決め方・ルートの
    拒否・読み取り専用の場所からの移動の拒否は[コピー](#コピー) / [移動](#移動)と同じ。
    加えて、選んだフォルダー自身やその配下を宛先にした転送は確認より前に断る（除外付きの
    フォルダーはファイル単位へ分解して運ぶので、シェルの「自分の中へコピー」拒否が働かない）。
  - 確認ダイアログの要否は通常のコピー / 移動の設定に従う（除外は直前のダイアログで打った
    条件なので、保持フィルターのように確認を強制しない）。
  - メニューバーには載せない。コマンドパレットの `copy-excluding` / `move-excluding`（エイリアス
    `copy-with-exclude` / `move-with-exclude`）と `[keybindings]` から呼ぶ。既定のキー割当は無い。

#### フォルダーの中身を引き上げ

- **動作**: 選んだフォルダー（複数可）の**直下の子だけ**をそのままカレントフォルダーへ移動し、
  空になったフォルダーを消す（#1439。Tablacus Explorer の `movecontentup` / Files の Flatten
  相当）。[階層を畳んで移動](#階層を畳んでコピー--階層を畳んで移動)と違って配下全階層は降りず、
  名前も変えない。
- **詳細**:
  - 対象は**一覧の選択だけ**である。ツリーで選んでいるフォルダーは対象にならない。宛先は常に
    アクティブペインのカレントフォルダーである。
  - 検索結果・タグ集約のような**合成ビュー**や、`pinned://` のような**横断集約一覧**がカレント
    のときは「検索結果やタグの一覧へはコピー/移動できません」で断る。宛先に実体のある
    フォルダーが要るためである。
  - ルート（ドライブ直下など）が選択に混ざっていると断る。選択に**フォルダー以外が 1 件でも
    混ざっている**と「フォルダーだけを選んでください」で断る。宛先が
    [読み取り専用の場所](#読み取り専用の場所)（ネストした書庫・ZIP 以外の書庫の中など）のときも、移動と同じ理由で断る。
  - **確認は `[confirmations]` の設定に関わらず常に出る**。空フォルダーの削除を伴う破壊的な
    操作として扱うためで、`before_move` を有効にしていても専用の文言で 1 回だけ確認する。
    1 件のときは「『（フォルダー名）』の中身を『（宛先）』へ移動し、空になったフォルダーを
    削除します。よろしいですか？」、複数件のときは件数で束ねた同趣旨の文言になる。
  - 直下の子は**ファイルもサブフォルダーもそのまま 1 件 1 項目**として運ぶ（サブフォルダーは
    階層ごと運び、中をさらに展開しない）。同名衝突は通常の移動と同じ上書き確認 /
    転送ごとの衝突方針（#2017）に掛かる。**引き上げる器と同じ名前の子**（大文字小文字の区別は
    そのファイルシステムの規則による）は運び先で器自身と衝突するので運ばず、完了一覧に
    「スキップ」として残る。
  - 器の列挙に失敗したときは、その器の中身を運ばず「失敗」として完了一覧に残し、器も消さない。
    選んだ時点ではフォルダーでも、実行までの間に別物になっていた（消えた・ファイルに置き換わった
    等）項目は「スキップ」として残る。
  - 直下の子をすべて運び終えたあと、器を**「空のときだけ消す」削除**（#2029）で片付ける。
    運べなかった子・スキップした子が残っていれば器は残る。この削除を持たないファイルシステム
    （Google Drive・Dropbox・OneDrive・SharePoint・WebDAV・Seafile・MEGA）では器が残るので、要らなくなった
    器は利用者が[削除](#削除)する。器がジャンクション / シンボリックリンクのときは消さない。
    中断した引き上げでも器は消さない。[コピー](#コピー)には引き上げは無い（移動だけの操作）。
  - [取り消し](#取り消し)は、運んだ各子を元の器の中へ戻す。消えていた器は戻すときに
    [階層を畳んで移動](#階層を畳んでコピー--階層を畳んで移動)と同じ経路（#2030 / #2033）で
    作り直す。ただし[やり直し](#やり直し)は子を運び直すだけで、取り消しが作り直した器は
    消さない（#2029 と同じ制約）。
  - 完了一覧からの再試行（#1904）は、器そのものが読めなかった行を「引き上げ」として再投入し、
    器の下の子が個別に読めなかった行はその子だけを素の[移動](#移動)として再投入する。
  - 引き上げた子（サブフォルダーならその配下ごと）に付いていたタグは新しい場所へ追従する
    （#1319）。投入時には器しか分かっていないので、追従はジョブが展開時に記録した配置
    （器の実名と子の実名）から子の出所キーを組み直して行う。
  - コンテキストメニューでは、右クリックした行が**フォルダーで、カレントフォルダーが
    書き込み可能なとき**だけ、項目向けメニューの「選択フォルダーへ貼り付け」の下に
    「フォルダーの中身を引き上げ(&L)」として出る（条件を満たさなければ項目ごと出ない）。
  - メニューバーには載せない。コマンドパレットの `lift-contents`（エイリアス `lift` /
    `move-content-up` / `unnest`）と `[keybindings]` から呼ぶ。既定のキー割当は無い。

#### 複製

- **動作**: 選択されている項目を、同じフォルダー内に名前を変えて複製する。
- **詳細**:
  - 1 つ以上の項目が選択されている場合は、選択されている項目を複製する。1 つの項目も選択されていない
    場合は、カーソル位置の項目を複製する（[削除](#削除)と同じ対象規則）。`..` は対象にしない。
  - 新しいファイル名の初期値は、拡張子の手前に `~1` を挟んだ名前（`report.txt` → `report~1.txt`）とする。
  - 初期値が既に存在する場合には、数値部分をインクリメントして重複しないファイル名にする。元の名前が
    既に `~N` で終わっているときは `N+1` から始める。**同時に複製する項目どうしでも名前は重ならない**
    ——`foo.txt` と `foo~1.txt` を一緒に選んだ場合、採番は `foo~2.txt` と `foo~3.txt` になる。
  - **名前を訊くダイアログが出るのは対象が 1 件のときだけ**である。複数のときはダイアログを出さず、
    上の規則で決まった名前でそのまま複製する（件数ぶん問いを重ねることはせず、まとめて 1 つの名前を
    訊くこともしない。[リネーム](#リネーム)が複数選択で[一括リネーム](#一括リネーム)へ切り替わるのと
    同じく、対象の数がモードを決める）。
  - **`[confirmations] before_copy` を有効にしている場合、複数件の複製は始める前に確認する**
    （#1924）。1 件のときは名前を訊くダイアログが承認を兼ねるので重ねない
    （[操作確認ポリシー](#操作確認ポリシー)）。既定（無効）では従来どおり何も増えない。
  - 複製中は進捗ダイアログが表示され、キャンセルが可能である。
  - **対象が 1 件のときは、名前と一緒に複製数（既定 1、1〜999）を指定できる**（#2677）。2 以上を
    指定すると、1 個目はダイアログで確定した名前のまま、2 個目以降はその名前を基に上の `~N` 規則で
    次の空き番号を取る（`report~1.txt` で 3 個なら `report~1.txt`・`report~2.txt`・`report~3.txt`、
    既にある番号は飛ばす。`notes.txt` と打って 3 個なら `notes.txt`・`notes~1.txt`・`notes~2.txt`）。
    - 名前と複製数を訊いたダイアログが承認を兼ねるので、`before_copy` の確認は複製数に関わらず
      重ねない。複数選択のときはダイアログを出さないので、複製数も指定できない（各 1 個）。
    - 1 から 999 の整数として読めない値（0・空欄・上限超え）なら、警告トーストで知らせて何も
      しない。
    - 2 個目以降の名前は、ダイアログを閉じた後に裏で決める（クラウドでは空きの確認に通信が要る）。
      その間に別のタブ・フォルダーへ移ったり別の項目を複製し始めたりしても、承認した複製は取り
      やめず、元の場所へ作る。
    - N 個は 1 回の操作として[取り消し](#取り消し)・やり直しできる。
    - **連番の 1 つが作れなかった時点で、同じ複製元の残りは作らない**（原因は複製元・複製先に共通の
      はずで、同じ失敗を重ねない）。作れた分は残し、作れなかった分は生成予定の名前を挙げて報告する。
  - 複製先のファイル名が複製元と同じ場合、何もしない（対象が 1 件でダイアログを出したときのみ起きる）。
  - **1 件の失敗で残りを止めない。** 複数選択の複製は独立した N 個の生成なので、シェルで指せない名前
    （末尾ピリオド等）が 1 つ混ざっていても他は複製する。作れなかった項目は名前を挙げて報告し、
    作れた分は 1 回の操作として[取り消し](#取り消し)できる。1 件も作れなかったときは、丸めずに
    その原因をそのまま知らせる。
  - **ファイルの更新日時は複製元の値になる**（#1835）。ローカルは OS のシェル転送が保持し、
    同一クラウド内の複製は[コピー](#コピー)と同じく出所の日時を載せる（宛先の
    `timestamp_change_support()` が `None` 以外のときだけ。値を載せるのは Google Drive で、Box は
    サーバー側が継承するため載せない——どちらも結果は複製元の日時になる）。フォルダーの
    更新日時は設定 `preserve_dir_timestamps` を有効にしても複製には効かない。
  - ACL の扱いは[コピー](#コピー)と同じである。複製先は同じフォルダーの新しいオブジェクトなので、
    そのフォルダーからの継承だけを持ち、複製元の明示 ACE は引き継がれない。**`copy_acl` の設定も
    同じく効く**——複製先は同じ親フォルダーなので継承してくるものは変わらないが、継承を遮断した
    フォルダーを複製すると遮断が外れて中身が親の権限で読めるようになるのはコピーと同じである。
  - 複製先は通常ビューでは対象と同じフォルダーなので、[読み取り専用の場所](#読み取り専用の場所)
    では実行できない。名前を訊くダイアログを出す前に警告トーストで返す。
  - **管理者だけが書ける場所では、シェルの昇格確認に続けて UAC が 2 回出る**（コピーと仕上げの改名。
    #1450）。詳細は [UAC 昇格](elevation.md#3-duplicate)。
  - **検索結果では、各項目をその項目の元の親フォルダーへ複製する**（#2261）。カレント
    （どこも指さない合成ロケーション）ではなく行の側から所在を求めるため、複製先が項目ごとに
    違うことがある。1 件でも親フォルダーを決められない項目（対応する所在情報を運べない一部の
    クラウド検索など）があれば、何も複製せず警告トーストで返す。ごみ箱を基点にした検索結果
    では複製先が無いので実行できない。ただし Box のサーバー検索で親フォルダーの列
    （`path_collection`）を欠いた応答の項目だけは、基点直下の項目と区別できないため、
    基点フォルダーへ複製される（Box の想定外応答で、通常は起きない）。
  - タグの一覧（`tag://{id}`）は実体を持たない合成ビューであり、項目ごとに出所の FS が違ううえ
    複製先を組む前例が無いため、引き続き実行できない（#2256）。

#### 削除

- **動作**: 選択されている項目を削除する。
- **詳細**:
  - 1つ以上の項目が選択されている場合は、選択されている項目を削除する。
  - 1つの項目も選択されていない場合は、カーソル位置の項目を削除する。
  - 削除対象がフォルダーの場合、フォルダーとその中身を再帰的に削除する。
  - **reparse point（ジャンクション / シンボリックリンク）はリンク自体だけを削除し、リンク先の
    実体には触れない**。辿ってしまうとリンク先の実データが消えるデータ損失事故になるためである。
    ディレクトリジャンクション・ディレクトリシンボリックリンク・ファイルシンボリックリンクの
    いずれでも、[完全削除](#完全削除)でも同じである。フォルダーの再帰削除も同様で、配下に
    reparse point があればリンクだけを消してリンク先には降りない。
  - 削除確認ダイアログが表示される。
  - 削除中は進捗ダイアログが表示され、中断（キャンセル）が可能である。
  - **管理者の権限が要る項目は、残りを消したあとでシェルの昇格確認（UAC）を出す**（#1450）。
    続行しなかった項目は「削除するには管理者の権限が必要です」と報告する。[完全削除](#完全削除)でも
    同じ。詳細は [UAC 昇格](elevation.md#4-delete)。
  - **ほかのアプリが使用中で消せなかった項目は、飛ばして残りを消したうえで報告する**（#1348）。
    ローカルの削除は OS のエラー UI を出さない（`FOF_NOERRORUI`）ので、使用中の項目は自動で
    スキップされる。完了後に「次の項目は削除されませんでした」のモーダルを出し、Restart Manager で
    保持者を引けたときは「ファイル名: アプリ名 (PID n)」を添える（引けなければ従来の「使用中の
    可能性があります」の文言）。消えた側は通常どおりごみ箱に入る。
    - 照会するのはローカルのファイルだけで、ネットワークパスは照会しない（RM はこのマシンの
      プロセスしか答えず、共有への到達待ちで止まりうる）。RM はファイル単位でしか答えないので、
      保持者を名指しできるかはシェルがどの単位で失敗を返すかで決まる（実測）:
      [完全削除](#完全削除)は配下を 1 件ずつ消すので、失敗した**配下のファイル**を照会できる。
      ごみ箱送りは、配下に使用中のファイルが 1 つでもあるとフォルダーごと何もせずに失敗する
      ので、失敗はフォルダー自身になり名指しできない（従来の文言になる）。1 回の操作で照会するのは
      10 パスまで。
      シェルで指せない名前（末尾ピリオド等）のフォルダーはこの経路を通らないため、配下は照会
      されず名指しされない。
  - **[取り消し](#取り消し)で戻せるのは、シェルのごみ箱に入った項目と、仮想ごみ箱へ退避した
    項目**である。シェルのごみ箱は削除時に「ごみ箱内のパス」を捕捉できた場合だけ戻せる
    （`WritableFileSystem::delete_items` は捕捉できない場合に空の復元情報を返し、呼び出し側は
    その削除を非可逆として扱う＝履歴に積まない）。捕捉できるのはローカルのごみ箱だけなので、
    ごみ箱の無い保存先は次の**仮想ごみ箱**で受ける（#1434）。
    - **仮想ごみ箱の対象**（`WritableFileSystem::supports_virtual_trash(path)` が真の項目）:
      SFTP / FTP・WebDAV（Nextcloud / ownCloud を除く）・S3、およびローカルの UNC パス
      （`\\server\share`）・ネットワークドライブ・リムーバブルドライブ（`GetDriveTypeW` で判定）。
      これらの通常削除は、削除せずに exe の隣の `virtual-trash\` へ**移動**し、取り消しで元の場所へ
      戻せる。退避するのは利用者が選んだ削除（このコマンド・[条件付き削除](#条件付き削除)）だけで、
      取り消しが生成物を消すとき（コピーの取り消し等）や、外部への移動の出所を消すときは退避しない。
    - **仕組み**: `virtual-trash\<YYYYMMDD-HHMMSS-xxxxxxxx>\`（UTC の退避日時＋乱数）を 1 回の削除の
      器とし、中に `manifest.toml`（削除日時・元の場所・各項目の元パス）と、元の親フォルダーごとに
      番号を振った `<n>\<名前>` を置く。移動は内部で移動ジョブを使う（FS をまたぐときは
      コピーしてから、運べた分だけ出所を削除。照合は `verify_after_move` に従う）。出所を消せなかった
      項目は退避扱いにせず、退避先の複製を消す。ただし**フォルダー**の削除が途中で止まったとき
      （SFTP / FTP の再帰削除で一部の子だけ消えた）は、消えた子の唯一のコピーなので複製と器を残し、
      取り消しの記録には載せない（手で戻すときは[仮想ごみ箱を開く](#仮想ごみ箱を開く)から）。
      1 件も退避できなければ器ごと消す。
    - **上限**: 退避の前に合計サイズを（出所の FS ごとに）測り、`virtual_trash_max_mb`（既定 1024 MiB、1〜1048576 に
      クランプ）を超えるときは**何も消さず**、モーダルで[完全削除](#完全削除)（`Shift+Delete`）を
      案内する。サイズを測れなかったときも同じ。
    - **保持**: `virtual_trash_days`（既定 7、上限 3650）。退避するたびに、名前が器の形で期限を過ぎた
      ものだけを恒久削除する。読めない名前（利用者が置いた物）は消さない。**`0` で仮想ごみ箱を
      無効**にでき、そのときは従来どおり恒久削除になる。設定は
      [configuration.md](configuration.md#118-copy--move-behavior-file_operations)。
    - **取り消し**: 退避先から元の親フォルダーへ**コピー**で戻し、戻せた分の退避先を恒久削除する
      （移動にするとシェルのごみ箱へ複製が溜まるため）。［両方残す］で別名に戻ったときは、やり直し
      の対象もその別名になる（利用者が残した既存の同名は消さない）。同名があれば確認ダイアログを出し、無人
      モードは効かせない。［スキップ］した項目は取り消し側に残る。やり直しはもう一度退避する
      （その間に仮想ごみ箱を無効にしていても退避する。恒久削除には化けない）。
      期限切れで掃除された器の記録は、取り消しの投入前確認で不在と分かり破棄される。設定で無効に
      した後も、退避済みの分は戻せる。
    - アプリを再起動すると取り消し履歴は消えるが、`virtual-trash\` は残る。手で戻すときは
      [仮想ごみ箱を開く](#仮想ごみ箱を開く)から辿る。
    - **Google Drive は仮想ごみ箱ではなく Drive のごみ箱へ送る**（#2712）。通常削除は
      `PATCH /files/{id}` `{"trashed": true}`（ID は変わらない）で、取り消しは
      `{"trashed": false}` で元の場所へ戻し、やり直しは再びごみ箱へ送る。
      完全削除（`Shift+Delete`）は従来どおり `DELETE /files/{id}` で、ごみ箱を経由せず取り消せない。
      取り消しの前に Drive のごみ箱から完全に消された項目（Web で空にした等）は戻せず、その旨の
      エラーが出る。その項目は記録から外れ（戻せた項目はやり直せる）、次の取り消しは前の操作へ
      進む。Drive 側のごみ箱は 30 日で自動的に空になる。
    - **OneDrive 個人用・Box・Dropbox のファイルとフォルダーも同様にサービスのごみ箱へ送り、取り消しで戻せる**（#2713）。
      - OneDrive 個人用: 削除前に `GET ?$select=id` で item id を控え、`POST /me/drive/items/{id}/restore`
        で戻す（id 不変・削除時のパスへ。フォルダーは中身ごと）。
        - 元の親がまだごみ箱に居る間は戻さず記録に残す（親を先に戻せば次の取り消しで戻る）。
        - 元の親（またはその上位のフォルダー）が削除後に移動・改名されていたら戻さず記録に残す（元の場所へ
          戻せば次の取り消しで戻る）。restore は削除時のパスへ戻すので、親が動いた後は失敗するか、旧パスに
          作られた同名の別フォルダーの中へ戻ってしまうため（#2775）。
      - Box: `POST /{files|folders|web_links}/{id}` で戻す（id 不変。フォルダーは中身ごと）。
      - Dropbox のファイル: file id を控え、`files/list_revisions` の最新 rev で `files/restore` する。
      - Dropbox のフォルダー（#2751）: `files/restore` は rev 必須でフォルダーに無く、削除済みフォルダーの中身も
        列挙できないため、**削除の前に** `files/list_folder {recursive}` で配下のファイル（相対パス・id・rev）と
        空のフォルダー（葉）を控え、その控えを復元の鍵（`dbxtree:{JSON}`）にしてから `files/delete_v2` する。
        ファイル 1 件の削除でも列挙の往復が 1 回増える（409 `not_folder` で種別を判定）。列挙から削除までの間に
        足された項目は控えに載らない（Dropbox のごみ箱には残る）。
        - 往復の数（ファイル＋空のフォルダー）が 100 を超えるフォルダー、および列挙に失敗したフォルダーは控えず、
          従来どおりその削除全体が取り消せない記録になる。
        - 取り消しは、元の場所に生きているフォルダーがあれば中身を見て、**控えに無い id のファイル、または控えと別の相対パスに居る控えの id のファイルが 1 つでもあれば
          `AlreadyExists` で何もしない**。控えの id のファイルだけ（またはファイルが無い）なら合流し、足りない
          ファイルだけを控えた rev で `files/restore` し（id は元のまま）、その後に空のフォルダーを
          `create_folder_v2` で作り直す。
        - 409 `in_progress` は呼び直さず（呼び直すと `f (1).txt` のような複製ができる）、同じ id で生きるまで最大
          60 秒待つ。待ちきれなければエラーで止め、記録は残す。
        - 全ファイルがもう戻せなければ「もう戻せない」として記録から外れる。一部だけ戻せないファイルがあっても、
          残りを戻して成功扱いにする（失ったものはログに警告）。
        - 1 件約 3.5 秒かかるので、100 件で最悪約 6 分。取り消しは往復の合間で効く。
      - やり直しは再びごみ箱へ送る。
      - **同名の項目が元の場所にあるときは戻さず止まる**（「既に存在します」）。OneDrive 個人用の restore は
        既存の方を `a(1).txt` に改名し、Dropbox の restore は既存ファイルを黙って上書きするため、戻す前に
        元のパスを確かめ、別の項目がいれば restore を呼ばない（同じ項目ならもう戻っているので成功扱い）。
        Box は 409 `item_name_in_use` で止まる。止まった項目は記録に残り、名前を変えて再び取り消せる。
        確認から復元までの間に別の項目が作られる競争は Dropbox・OneDrive で残る（API に条件指定が無い）。
      - サービスのごみ箱からも消えた項目（OneDrive 404・Box 全族 404・Dropbox の rev / パスが無い）は
        「もう戻せない」として記録から外れ、戻せた分はやり直せる。
    - **MEGA も同様にごみ箱（Rubbish Bin）へ `m` で送り、取り消しで戻せる**（#2756）。
      - 削除時の正規の連鎖を控え、元の親へ `m` で戻す（ハンドル不変。フォルダーは中身ごと）。やり直しは再びごみ箱へ送る。
      - 戻す前にサーバーの最新の状態に追いつき（変更分の受け取り。できなければ一覧全体を取り直す）、**元の親に同名の項目があれば戻さず止まる**（「既に存在します」。MEGA は同名を拒まず並べるため）。止まった項目は記録に残る。確認から `m` までの間に他のクライアントが同名を作る競争は残る。
      - 元の親がまだごみ箱に居る間は戻さず記録に残す（親を先に戻せば次の取り消しで戻る）。
      - 元の親（またはその上位のフォルダー）が削除後に別の場所へ移されていたら戻さず記録に残す（元の場所へ
        戻せば次の取り消しで戻る）。移動先へ戻すと、履歴が持つ元のパスとずれて続くやり直しが失敗するため。
      - ノードがごみ箱からも消えた・元の親が消えた（またはごみ箱以外の Vault 等へ移された）・ごみ箱の外の別の場所へ移されたものは「もう戻せない」として記録から外れる。
    - **業務用 OneDrive / SharePoint も、サイトの recycleBin（Graph beta）から取り消しで戻せる**（#2750。v1.0 の
      `items/{id}/restore` は 400 `notSupported`）。
      - 削除前に `sharepointIds`（site）と `webUrl` を控え、同名の recycleBin 項目を beta で一覧（前）→ v1.0 の
        `DELETE` → 一覧し直し（新行が無ければ 300ms 間隔で計 4 回）、増えた 1 件の id を鍵に足す。2 件以上なら元の親の
        場所（`deletedFromLocation`）で絞る。1 件あたり一覧 2 回ぶん往復が増える。
      - site を組めない・beta の一覧が失敗・1 件に定まらないときは鍵なし＝**その削除は取り消しで戻せない記録**になる
        （削除自体は成功）。beta は予告なく変わりうるが、変わっても削除は成功し取り消しが使えないだけ。
      - 戻す前に確かめる: 元の場所に別の項目があれば呼ばず「既に存在します」（呼ぶと既存が改名される）。同じ id なら
        既に戻っている。ごみ箱に無ければ「もう戻せない」として記録から外れる。元の親のパスに元の親が居ない
        （親がごみ箱・移動/改名・旧パスに同名の別フォルダー）ときはエラーで記録に残す（呼ぶと別フォルダーの中へ戻る）。
      - 戻すのは `POST beta/sites/{site}/recycleBin/items/restore`（1 件ずつ。207 の項目別 error はエラー）。recycleBin の
        id は削除のたびに新しくなるので、やり直しで再削除すると鍵が替わり履歴の `trash_paths` を更新する。
    - **対象外**（従来どおり取り消しでは戻せない。復元は各サービスの Web UI 等から行う）:
      - Dropbox の、往復の数が 100 を超えるフォルダーと、配下の列挙に失敗したフォルダー。**これらを 1 件でも
        含む Dropbox の削除は、その削除全体が取り消せない記録になる**（一部だけ記録すると戻せないフォルダーが
        履歴から黙って消えるため）。
      - Nextcloud / ownCloud・Seafile・pCloud。
      - 書庫（ZIP 等）の中の項目。
    - 退避フォルダーの配下の項目の削除は、退避せず従来どおり消す（自分自身へ入れ子に退避しないため）。
    - ファイルシステムごとの削除の性質は [キーバインド](keyboard.md#file-operations) の表も参照すること。
  - ごみ箱を経由しない削除を明示的に行う場合は[完全削除](#完全削除)を使う。
  - **ごみ箱を開いているときは[完全削除](#完全削除)として実行する**。既にごみ箱にある項目を
    ごみ箱へ送ることはできないため、通常削除としての意味を持たない（Explorer も同じ）。
  - [読み取り専用の場所](#読み取り専用の場所)では実行できない。**削除確認ダイアログを出す前**に
    警告トーストで返す。ごみ箱の一覧は例外で、削除系だけが有効になる。

#### 完全削除

- **動作**: 選択されている項目を、ごみ箱を経由せずに削除する。
- **トリガー**: `Ctrl+D` / `Shift+Delete`、メニューバーの「編集 > 完全に削除」、コマンドパレット。
- **詳細**:
  - 対象の選び方は[削除](#削除)と同じ（チェック済みがあればそれ、無ければカーソル位置）。ただし
    `..`（親ディレクトリ）は入口で対象から外す。取り返しがつかないため、カーソルが `..` にあるだけの
    状態でカレントの親を消してしまう経路を塞いでいる。
  - 取り消せないため、通常削除とは**文言の異なる確認ダイアログ**を表示する。
  - **仮想ごみ箱（#1434）は通らない**。ごみ箱の無い保存先でも退避せずに恒久削除する
    （[削除](#削除)の「取り消し」を参照）。
  - [取り消し](#取り消し)の履歴には**記録だけが積まれる**（取り消せない）。直後に[取り消し](#取り消し)を
    実行すると「取り消せません」と案内し、**その前の操作までは戻らない**。
  - reparse point の扱いは[削除](#削除)と同じで、**リンク自体だけを消す**。
  - 恒久削除を保証できないファイルシステムでは**通常削除として実行**する（確認ダイアログも通常削除の
    文言になる）。OneDrive / SharePoint / Box / Dropbox の削除はサーバー側のごみ箱行きで復元できるため、
    「元に戻せません」と案内しないための扱いである。対応表は
    [キーバインド](keyboard.md#file-operations) を参照すること。
  - [読み取り専用の場所](#読み取り専用の場所)では[削除](#削除)と同じく、確認ダイアログを出す前に
    警告トーストで返す。
  - **ごみ箱の項目に対しては、シェルの `delete` verb で消す**。[削除](#削除)（`D` / `Delete`）で
    実行したときも同じ経路に入る。この場合だけ挙動が次のように変わる。
    - 実体はシェルの `delete` verb で、ごみ箱名前空間の項目に対してのみ実行できる。項目の実体パス
      （`C:\$Recycle.Bin\…\$R…`）をファイルとして消してはならない——対になる `$I…`（元のパスと
      削除日時のメタデータ）が取り残される。[復元](#復元)と同じく、ごみ箱を列挙して実体パスを
      突き合わせ、見つかった名前空間項目に対して実行する。
    - **確認ダイアログはアプリ側で出さない**。シェルがこの verb 自身の確認（「完全に削除しますか?」・
      複数選択なら件数入り）を出すためで、[ごみ箱を空にする](#ごみ箱を空にする)と同じ扱いである。
      この確認は抑止できない（`CMIC_MASK_FLAG_NO_UI` を立てても出る）。
    - **選択が複数でも 1 回の呼び出しにまとめる**。項目ごとに実行すると確認が選択件数ぶん出る。
    - シェルの確認で「いいえ」を選んでも成功が返る。エラーとして通知するのは、verb の実行
      そのものに失敗したときと、選択項目がごみ箱で見つからなかったとき（ほかのアプリが先に
      消した場合）だけである。
    - [取り消し](#取り消し)の履歴には、**実際に消えたときだけ記録が積まれる**（取り消せない）。
      この経路はシェルの API を直接呼ぶため完了通知を持たず、記録もこの場で積む。積むかどうかは
      戻り値ではなく、**対象の実体（`$R…`）が消えたかを確かめて**決める——シェルの確認を
      キャンセルしても成功が返るので、戻り値で決めると何もしていない操作で取り消しが塞がれる。
      判定は選択件数ぶんの存在確認で、ごみ箱の再列挙は行わない（数千件になりうるため）。
    - **ごみ箱を基点にした[検索](#検索モード)の結果一覧でも同じ**（[復元](#復元)と同じ判定に乗る）。
    - フォルダーツリーにフォーカスがあるときはこの経路に入らない。そのときの対象はツリーの選択
      ノード（ごみ箱そのもの）であって、ごみ箱の中の項目ではない。
    - ファイル一覧のコンテキストメニューは、ごみ箱では「削除」ではなく**「完全に削除」**を出す
      （戻せる操作に見せないため）。

#### 条件付き削除

- **動作**: `[[saved_filters]]` に登録した条件を「名前 — 条件」の一覧から選び、選択のうち
  **条件に一致するファイルだけ**をごみ箱へ送る（#2240）。フォルダーそのものは消さない。
- **詳細**:
  - 対象の絞り方は[条件付きコピー / 条件付き移動](#条件付きコピー--条件付き移動)と同じ。選んだ
    **フォルダー**は配下で一致するファイルだけが対象になり、一覧で**直接選んだファイル**は
    一致するものだけが対象になる。ツリーで選んだフォルダーにも同じ条件が効く。
  - 確認の前に配下を調べ（進捗ダイアログが出て中断できる）、**実際に消すファイルの数**を確定
    させる。確認ダイアログには保存したフィルターの名前・条件・ファイル数と、対象のファイルを
    「フォルダー\サブフォルダー\名前」の形で最大 500 行並べる。読み取れなかったフォルダーと
    降りなかったリンクがあれば、その数を本文に添える（そこにある一致ファイルは対象に含めない）。
  - **reparse point（ジャンクション / シンボリックリンク）の中へは降りない**。選んだフォルダー
    自身がリンクでも同じで、リンク先の実ファイルは消さない（[削除](#削除)がリンク自体だけを
    消すのと揃える。条件付きコピー / 移動は選んだリンクの中へ 1 回だけ降りるので、ここが違う）。
  - 確認は**削除確認の設定（`[confirmations]`）に関わらず常に出す**。絞ったつもりで消し残す
    ／消しすぎる被害は転送より大きいためである。
  - 一致するファイルが 1 件も無いときは、確認を出さずにトーストで知らせる。
  - メタデータ条件（`width:` 等）も使える（#2577）。確認前の走査がファイルを 1 件ずつ読んで判定する
    ので、確認の件数は実際に消す数と一致する。
  - **ごみ箱送りだけ**で、完全削除の版は無い。ごみ箱へ送れない名前のファイルは、通常の
    [削除](#削除)と同じく確認より前に対象から外してトーストで知らせる。
  - 空になったフォルダーも残す。ファイルが無くなった枝を消したいときは、別途フォルダーを
    [削除](#削除)する。
  - [取り消し](#取り消し) 1 回で、この操作で消した全ファイルが元の場所に戻る（戻せる条件は
    [削除](#削除)と同じ）。
  - 断る条件は[条件付きコピー / 条件付き移動](#条件付きコピー--条件付き移動)と共通（`content:` /
    `empty:` / `tag:` を含む登録・空の登録・読めない正規表現・値の読めないトークン）。加えて、
    ルートを含む選択、ごみ箱の一覧・ピン留めの一覧、[読み取り専用の場所](#読み取り専用の場所)は
    調べる前に断る。何も選んでいないときは黙って戻る。
  - 調べてから消すまでの間にファイルが変わっても、消すのは調べた時点で確定したファイルだけ
    である（その間に消えたファイルは削除の失敗として通知される）。
  - メニューバーには載せない。コマンドパレットの `delete-filtered`（エイリアス
    `delete-with-filter`）と `[keybindings]` から呼ぶ。既定のキー割当は無い。

#### 復元

- **動作**: ごみ箱を開いているときに、選択項目を元の場所へ戻す。
- **トリガー**: ごみ箱を開いている状態でのファイル一覧のコンテキストメニュー、メニューバーの
  「編集 > 元に戻す」、コマンドパレット。
- **詳細**: シェルの復元機能（`ShellActionFileSystem::restore_items`）に委ねるため、元の場所が
  失われている場合の扱いは Explorer と同じである。復元後はカレントを再列挙する。
  - **ごみ箱を開いていないときは無効**になる（メニューでは淡色、パレットでは候補に出ない）。
    復元の実体であるシェルの `undelete` verb はごみ箱名前空間の項目にしか存在せず、通常の
    フォルダーでは実行できる余地が無いため。
  - **ごみ箱を基点にした[検索](#検索モード)の結果一覧でも有効**（#1586）。検索結果のカレントは
    `search://` だが、判定は基点まで見る——項目の実体パス（`C:\$Recycle.Bin\…`）はローカルの
    物理パスなので、項目側からはごみ箱と判別できない。「すべて復元」「ごみ箱を空にする」も
    同じ条件で余白のコンテキストメニューに出る。
  - 選択項目を個別に恒久削除する場合は[完全削除](#完全削除)を使う（ごみ箱では[削除](#削除)も
    同じ結果になる）。
  - [取り消し](#取り消し)の履歴には、**実際に戻ったときだけ記録が積まれる**（取り消せない）。
    この経路はシェルの API を直接呼ぶため完了通知を持たず、記録もこの場で積む。積むかどうかは
    戻り値ではなく、**対象の実体（`$R…`）がごみ箱から消えたかを確かめて**決める——`undelete` は
    衝突ダイアログをキャンセルされても成功が返るので、戻り値で決めると何もしていない操作で
    取り消しが塞がれる。積まなければ逆に、復元の直後の取り消しが**一つ前の無関係な操作**を
    取り消す。
  - 取り消せないのは、戻した先（元の場所）を持たないため。復元そのものは、もう一度削除すれば
    元に戻せる。

#### すべて復元

- **動作**: ごみ箱の全項目を元の場所へ戻す。
- **トリガー**: ごみ箱を開いている状態でのメニューバーの「編集 > すべて元に戻す」、ファイル一覧の
  余白（選択なし）のコンテキストメニュー、コマンドパレット。
- **詳細**:
  - 対象は**シェルの列挙結果**であって一覧ビューに見えている項目ではない。表示フィルター
    （隠しファイルを表示しない等）で減った一覧を対象にすると、見えていない項目が残る。
  - 元の場所が失われている項目は復元できない。**1 件の失敗で打ち切らず**、残りの項目の復元を
    続けてから失敗件数を通知する。
  - 列挙と復元はジョブ（バックグラウンド）で実行する。ごみ箱の項目数は数千件になりうる。
  - **空のごみ箱でも実行できる**（一覧の列挙が非同期で入る途中に押せなくなるのを避けるため、
    件数は見ない）。そのため[取り消し](#取り消し)の履歴には、[復元](#復元)と同じく**実際に
    戻ったときだけ**記録が積まれる（取り消せない）。1 件も無かった回・すべてキャンセルされた
    回で積むと、何もしていない操作で取り消しが塞がれる。

#### ごみ箱を空にする

- **動作**: ごみ箱の全項目を恒久削除する。
- **トリガー**: メニューバーの「編集 > ごみ箱を空にする」、ごみ箱を開いているときのファイル一覧の
  余白（選択なし）のコンテキストメニュー、コマンドパレット。
- **詳細**:
  - 確認ダイアログ・進捗表示・完了音はシェル（`SHEmptyRecycleBin`）に任せる。アプリ側で
    確認を重ねると、シェルの件数入りダイアログと合わせて同じ問いが 2 回出る。
  - 対象は全ドライブのごみ箱で、ドライブごとに分けて空にする UI は持たない（Explorer と同じ）。
  - [取り消し](#取り消し)の履歴には、**実際に空にしたときだけ記録が積まれる**（取り消せない）。
    シェルの確認をキャンセルしたときは積まない。**判定は戻り値ではなく実体で行う**——
    `SHEmptyRecycleBin` はキャンセルでも成功を返すため、実行前にごみ箱の先頭 1 件を控えておき、
    実行後にそれが消えているかで決める。ごみ箱が元から空だったときも積まない。
  - ごみ箱を開いていなくても実行できる（対象がカレントではなくごみ箱そのものであるため）。

#### リネーム

- **動作**: 選択された項目の名前をダイアログで変更する。
- **詳細**:
  - 1つの項目が選択されている場合は、選択されている項目をリネームする。
  - 1つの項目も選択されていない場合は、カーソル位置の項目をリネームする。
  - **2つ以上の項目が選択されている場合は[一括リネーム](#一括リネーム)ダイアログへ分岐する**。
  - 名前入力ダイアログが表示される。現在の名前がプレフィルされた状態で表示される。
  - **名前入力ダイアログには補助が付く**（#2676。この入口だけで、複製名・タブ名・宛先などの
    入力ダイアログには出ない）。ボタン帯左端の「補助」ボタンのメニューと、入力欄の `Alt` キー:
    - 日付（`%Y-%m-%d`）/ 日時（一括リネームの日時トークンの既定書式 `%Y%m%d_%H%M%S`）の挿入。
    - 開いた時点の名前の貼り付け: 全体 `Alt+F` / 拡張子以外 `Alt+W` / 拡張子のみ（`.` なし）`Alt+E`
      （あふw の拡張改名と同じ割当。入力欄の中だけで効き、主窓のキー束縛とは関係しない）。
    - 「コピー」語尾の除去（` - コピー` / ` - Copy` / ` (N)` / `~N`。N は 1〜3 桁で、重なりは取り切る）。
    - 先頭 / 末尾の数字（全角を含む）を、隣の区切り（空白・`_`・`-`・`.`）ごと除去。
    - 挿入と貼り付けはキャレット位置（選択があれば置き換え）。**ただし開いてからまだ編集していない
      間の全選択（開いた直後の状態）は置き換えず語幹の末尾へ挿す**（名前全体の貼り付けだけは常に
      置き換える）。除去は語幹だけに効き、結果が空になるなら何もしない。拡張子の分け方は一括リネームと
      同じ規則で、フォルダーも区別しない——ただし「拡張子」に空白を含むなら拡張子と見なさない
      （`v1.0 - コピー` の語尾を除去できるように）。どれも `Ctrl+Z` で戻せる。
  - リネーム先のファイル名がリネーム元と同じ場合、何もしない。
  - ツリーにフォーカスがある場合の対象はツリーの選択ノードで、疑似ノード（セクション見出し・
    ドライブ・クラウドルート・ピン留め項目）は改名できないため空振りする。ピン留め項目は実フォルダーの
    パスを持つため、ここで弾かないと参照先そのものを改名できてしまう。
  - [読み取り専用の場所](#読み取り専用の場所)では実行できない。名前入力ダイアログを出す前に警告
    トーストで返す。
  - **横断集約一覧（`tag://{id}`）の行は、行が指す実体をその実 FS で改名する**（#2114）。行は
    別々の場所の実体なので、ペインのカレント FS（読み取り専用のセクション疑似 FS）で可否を
    見ると常に断ってしまう。改名しても[タグは実体に付いていく](../ui/tags.md#following-moves--renames-1319)。
    行の FS を解決できないときは[操作の対象](#操作の対象)と同じ 1 つのメッセージで断る。
    - **`pinned://` の行は改名できない**。行はピンという登録レコードで、参照先の実体を改名する
      操作とは意味が違う（ツリーのピン留めノードと同じ扱い）。「ピン留めは改名できません」の
      トーストで返す。
    - 複数選択の[一括リネーム](#一括リネーム)は、**全行が同じ FS（接続先）にある
      ときだけ**開く。別々のフォルダーや別ドライブ（同じローカル FS）にあるのは構わない（新しい名前は行ごとの親の下に付く）が、
      FS が混ざると「別の接続先の項目は一緒に改名できません」で断る——一括リネームのジョブと
      [取り消し](#取り消し)は「1 バッチ＝1 つの FS」を前提にしているため。

#### その場編集

- **動作**: ビュー内で行のラベルを直接編集して名前を変更する（インラインリネーム）。
- **トリガー**: `F2`。Windows 標準の名前変更キーで、[リネーム](#リネーム)のダイアログ経路と併存する。
- **詳細**:
  - 対象はリストビュー / グリッド表示の単一選択（チェックが無ければカーソル行）、またはフォルダーツリーの
    実ディレクトリノード。
  - `..` とツリーの疑似ノードは**空振り**する（ダイアログへも落とさない）。
  - その場編集を開始できない場合（複数選択・ビュー不在）は、[リネーム](#リネーム)と同じダイアログ動作へ
    フォールバックする。したがって複数選択の `F2` は[一括リネーム](#一括リネーム)ダイアログになる。
  - 確定後の改名ジョブ投入と[取り消し](#取り消し)への登録は、ダイアログ経路と同じ処理へ合流する。
  - **編集中のキーは以下の 4 つだけ**で、他のキー割当は一切効かない（`F1` のヘルプも含む。理由は
    [keyboard.md](../operations/keyboard.md)）。いずれも重ねた `EDIT` が直接
    受けるもので、`[keybindings]` では変えられない。
    - `Enter`: 確定する。名前が空 / 前後空白を除いて元と同じなら、改名は投入しない（取消と同じ）。
    - `Esc`: **元の名前を維持して取り消す。** 打ち込んだ内容は破棄し、改名は投入しない。
    - `F2`: 選択範囲を **幹 → 拡張子 → 全体 → 幹** と巡回する。範囲は打鍵後の**現在の入力**から
      決まるので、打ち換えた後に押しても正しい位置を選ぶ。拡張子の段は区切りのドットを含まない
      （含めると打ち換えで区切り自体が消える）。**拡張子を持たない名前——ディレクトリ、ドットの
      無い名前、`.gitignore` のような先頭ドットのみ——は常に全体**で、押しても変わらない。
    - `Tab` / `Shift+Tab`: 確定して**次 / 前の項目のその場編集へ続ける**。詳細は下記。
  - `Tab` / `Shift+Tab` での連続編集はリスト / グリッドのみ。移る先は**表示順で隣の項目**で、
    グリッドでは同じ段の隣のセル（段の端なら次の段の先頭）になる。
    - 端では**折り返さず**編集を終える。一巡して既に打ち換えた項目へ戻り、同じ項目を二度
      編集させないため。`..` へも移らない（編集を始められない行なので、移ると空振りになる）。
    - 名前を変えずに `Tab` を押したときは、改名を投入しないので一覧は動かず、次の行の編集が
      **すぐ**始まる。名前を変えたときは、投入した改名が完了して一覧が落ち着いてから始まる——
      改名の着地で一覧のモデルが作り直され、先に開いた編集は畳まれてしまうため。待ち方は
      [テンプレートからの新規作成](#テンプレートからの新規作成)と同じ仕組みを使う。
    - **ツリーでは `Tab` は `Enter` と同じ確定終了**で、隣のノードへは移らない。ツリーの可視順には
      セクション見出し・ドライブ・クラウドルート・ピン留めといった改名できない疑似ノードが混じるが、
      どれがそれかの判断はビュー側には無い（ビューは FS もセクション構成も知らない）。
  - [テンプレートからの新規作成](#テンプレートからの新規作成)では、作成した項目が一覧に現れた時点で
    このその場編集が自動的に始まる。
  - [読み取り専用の場所](#読み取り専用の場所)では実行できない。編集を**始める前**に警告トーストで
    返す（打ち換えてから失敗を知らせない）。
  - 横断集約一覧（`tag://{id}`）では、書き込み可否も確定後の投入先も**カーソル行が指す実体の
    FS** で決まる（#2114、[リネーム](#リネーム)と同じ規則）。`pinned://` の行は編集を始めない
    （「ピン留めは改名できません」）。

#### 一括リネーム

- **動作**: 選択された項目の名前を、規則に沿ってまとめて変更する。
- **トリガー**: メニューバーの「編集 > 一括リネーム…」、コマンドパレット、および[リネーム](#リネーム)
  （`R` / `F2`）の複数選択時。既定のキー割当は持たない。メニュー / パレットから呼んだ場合は、選択が
  1 件でも一括リネームダイアログが開く。
- **詳細**:
  - ダイアログの上段で各段のパラメーターを編集し、下段の一覧に「対象名 / 新しい名前 / 状態」を
    リアルタイムでプレビューする。
  - **段はすべて同時に効く**（#1386。それまでは 4 種の操作から 1 つを選ぶ排他だった）。次の順で
    掛かり、後の段は前の段の結果を見る（Total Commander の Multi-Rename Tool / Directory Opus の
    Advanced Rename と同じ順）。どの段も既定では何もしないので、触った段だけが効く。
    1. **名前**: 名前テンプレート。既定は `{name}`（元の名前そのまま）。トークン（下表）と文字を
       組み合わせて名前を作り直す。欄を空にしたときも `{name}` と同じ扱い（入力途中で全件が
       無効名にならない）。
    2. **置換**: 検索文字列を置換する。検索欄が空なら何もしない。検索モードは固定文字列 /
       ワイルドカード（`*` `?` `[...]`、対象範囲の全体一致）/ 正規表現（`regex` クレート構文。
       置換側で `$1` / `${name}` が使える）の 3 種で、「大文字小文字を区別しない」も選べる。
    3. **桁揃え**: 「数値の桁を揃える」を入れたときだけ、名前の中にある数値をゼロ埋めして桁を
       揃える。「自動」は**この段に入る名前**（名前テンプレートと置換を通した後）の最大桁に合わせる。
    4. **大文字小文字**: 変更しない（既定）/ 大文字 / 小文字 / タイトルケース（Unicode 対応）。
  - 「連番」行の開始値・増分・ゼロ埋め桁数は、`{counter}` トークンの既定値である（連番は操作では
    なくトークン。名前テンプレートにも置換文字列にも書ける）。
  - 拡張子を対象に含めるかは全段共通のチェックボックスで切り替える。含めないときは拡張子を除いた
    部分に全段を掛けて元の拡張子を付け直し、含めるときは拡張子を含む名前全体に掛ける
    （拡張子を残すなら名前テンプレートに `{ext}` を書く）。含めるときに名前テンプレートが元の名前
    （`{name}` / `{ext}`）を参照しないと拡張子ごと作り直すことになるので、チェックの文言が
    「拡張子も置き換える」に変わる（#937 の連番と同じ注意。名前としては正しいので衝突には
    ならず、実行は止めない）。
  - 例: 「更新日 + 連番 + 拡張子を小文字に」は、拡張子を含めて名前 `{modified:%Y%m%d}_{counter}{ext}`・
    大文字小文字「小文字」の 1 回で済む。左から 3 文字目の後ろへの挿入は `{name:..3}挿入{name:4..}`、
    2 文字の削除は `{name:..3}{name:6..}`（位置指定の挿入・削除は部分文字列の組み合わせで書く）。
  - **トークン**（#2573 / #1370 / #1386）: 名前テンプレートと置換文字列には、元の名前の一部・連番、
    項目ごとのメタデータ（[メタデータ列](../ui/listview.md#sorting-the-metadata-columns-1385)と同じ
    Windows プロパティシステムの値）、ファイルの日時、所在のフォルダー名を差し込める。各欄の右の
    「差し込み…」ボタンから選ぶと、**その行の欄**のカーソル位置へ入る。

    | トークン | 値 |
    |---|---|
    | `{name}` | 元の名前（拡張子を対象に含めないなら拡張子を除いた部分）。置換文字列の中でも元の名前を指す |
    | `{name:<範囲>}` | 元の名前の一部。位置は **1 始まり・両端を含む**文字単位で、負の値は末尾から数える。`{name:2..5}`（2〜5 文字目）/ `{name:3..}`（3 文字目以降）/ `{name:..5}`（先頭 5 文字）/ `{name:-3..}`（末尾 3 文字）/ `{name:4}`（4 文字目）。範囲外は名前の端で切り詰め、始点が終点を越えれば空 |
    | `{ext}` | 元の拡張子（`.` 付き。無ければ空）。**拡張子を対象に含めるとき用**——含めないときは拡張子が自動で付け直されるので、`{ext}` を書くと二重になる（`a.txt` → `a.txt.txt`）。含めるときの `{name}` は拡張子込みなので、拡張子を残して名前を作り直すなら `{name}` を使わず `{counter}{ext}` のように書く |
    | `{counter}` | 連番。「連番」行の開始値・増分・桁数に従い、一覧の並び順に採番する |
    | `{counter:<開始>+<増分>:<桁数><基数>}` | 連番の指定（TC の `[C10+5:3]` 相当）。どの部分も省略でき、省略した値は「連番」行に従う。`{counter:10+5:3}` は 010, 015, 020…。末尾の `x` / `X` で 16 進（小文字 / 大文字）: `{counter::4X}` は 0001…000A… |
    | `{taken}` / `{taken:<書式>}` | 撮影日時（ローカル時刻）。書式は strftime（例 `{taken:%Y-%m-%d_%H%M}`）、省略時 `%Y%m%d_%H%M%S` |
    | `{created}` / `{created:<書式>}` | 作成日時（ローカル時刻。書式は `{taken}` と同じ）。一覧の「作成日時」列と同じ FS の値 |
    | `{modified}` / `{modified:<書式>}` | 更新日時（同上）。一覧の「更新日時」列と同じ FS の値 |
    | `{parent}` | 項目を含むフォルダーの名前（`C:\Photos\Trip\a.jpg` なら `Trip`） |
    | `{grandparent}` | その 1 つ上のフォルダーの名前（同 `Photos`） |
    | `{width}` / `{height}` | 画像の幅・高さ（画素） |
    | `{title}` | タイトル |
    | `{artist}` | アーティスト（複数は `; ` で連結） |
    | `{album}` | アルバム |
    | `{pages}` | ページ数 |

    - 未知の `{foo}` と閉じない `{` は文字のまま残る（エスケープ記法は無い）。#1386 より前に
      置換文字列へ文字として書いていた `{name}` / `{ext}` / `{counter}` は、#1386 以後は
      トークンとして展開される（保存済みプリセットの置換文字列も同じ）。ただし
      `{name:…}` / `{counter:…}` の指定が読めないとき（`{counter:+}` / `{name:0}` 等）は、不正な
      正規表現と同じく理由をサマリに出して実行を抑止する（書き損じが文字のまま名前に入るのを防ぐ）。
    - `{name}` / `{ext}` / `{counter}` は項目そのものから組むので、読み込みを待たず、値なしにも
      ならない。元の名前の一部は名前として正しい文字列なので、下記の置き換えや前後の空白の除去を
      しない（空白で始まる部分文字列もそのまま入る）。
    - **正規表現モードでは `${title}` のように直前が `$` の `{...}` はキャプチャ参照**で、
      トークンにはならない（名前付きグループを `${title}` で参照していた置換の意味を変えない）。
      `$1{title}` のように参照の直後にトークンを書いても、参照は `$1` のまま効く。書式が不正な
      `{taken:…}` / `{created:…}` / `{modified:…}` は、不正な正規表現と同じく理由をサマリに出して
      実行を抑止する。
    - 値に含まれるファイル名に使えない文字（`\ / : * ? " < > |`・制御文字）は `_` に置き換え、
      前後の空白を落とす。正規表現・ワイルドカードの置換でも、値の `$` `*` `?` は参照として
      解釈されない（文字のまま入る）。
    - **値の無い項目はその項目だけスキップ**する（状態「値なし（スキップ）」・灰色）。衝突では
      ないので実行は止めず、サマリにスキップ件数を出す。スキップした項目は元の名前の位置に
      留まるので、そこへ改名する他の項目はバッチ内重複になる。検索に一致しない項目は値を引かず
      「変更なし」のまま。
    - メタデータと日時は**それらのトークンを使い始めたときに一度だけ**背景で読む（使わない限り
      I/O しない）。読み終えるまで該当行は「読み込み中」で、実行ボタンは無効。メタデータは仮想パス
      （クラウド・接続型・書庫内）とフォルダーには無い。**日時はフォルダーにもあり、クラウド・
      接続型でも FS が返す値を使う**（FS が作成日時を持たない場所では `{created}` が値なしになる）。
      ダイアログを閉じると読み取りは取り消す。
    - `{parent}` / `{grandparent}` は**パスから組むので読み込みを待たない**（このトークンだけなら
      「読み込み中」にならない）。ドライブや共有のルート（`C:\` / `\\server\share`）は名前を持たない
      ので、その直下の項目では値なし。**Windows のパス（ドライブ・UNC）を持つ項目だけが値を持ち**、
      URL の形で項目を指すクラウド・接続型（SFTP / FTP / WebDAV / S3 等）の項目は値なしになる
      ——Google Drive のようにパスの親がフォルダーを表さない場所があり、名前を取り違えないため。
    - **日時は日時のトークンを使うときだけ読む**。クラウド・接続型では 1 件ごとにサーバーへ
      問い合わせるので、メタデータのトークンだけのルールでは読まない。メタデータを読み終えた後に
      日時のトークンを足すと、日時込みでもう一度だけ読み直す（その間は「読み込み中」）。
  - **設定一式に名前を付けて保存し、名前を選ぶだけで呼び出せる**（プリセット）。ダイアログ
    最上段の「プリセット」行が入口で、名前の欄・「保存」・「削除」の 3 つだけを持つ。
    - 名前の欄は**選ぶ欄と名前を付ける欄を兼ねる**（編集可能なドロップダウン）。候補から
      選べばその場で呼び出し、打てば新しい名前になる。別の入力ダイアログは重ねない。
    - 「保存」はその時点の入力一式を、打たれている名前で登録する。名前が空欄の間は押せない。
      **名前の欄で押した `Enter` は「保存」**で、リネームの実行にはならない。
      同名の登録があるときは上書き確認を出す——プリセットは手で詰め直すのに手間が掛かる
      もので、名前が偶然ぶつかっただけで黙って消えては困るためである。
    - 「削除」は**その名前の登録が実在するときだけ**押せる。打ちかけの名前で押せてしまうと、
      何が消えるのか押す前に分からない。削除しても名前の欄の文字は残す（同じ名前で付け直す
      ときに打ち直さずに済む）。
    - 呼び出すと、**全段の入力一式が丸ごと**入れ替わる（効いていない段の値も戻る）。
      **例外は桁揃えの「n 番目」の値**で、対象が「n 番目」でないときの n は保存
      されず 1 に戻る——保存できる形（`NumberTarget`）が n を「n 番目」の中にしか持たない
      ためで、ダイアログがその欄を読む側（対象が「n 番目」のときだけ効く）と同じ扱いである。
    - **候補から選び直せば、同じ名前でも呼び出し直せる。** 呼び出した後に欄を手でいじって
      から元へ戻したい、という流れがそのまま通る（選択が「変わった」ときだけを見ていると
      ここが素通りする）。ドロップダウンを Esc で閉じただけのときは何も起きない。
    - **プリセットの保存・削除は、このダイアログをキャンセルしても残る。** 保存してから
      リネーム自体はやめるのは普通の流れで、そこで登録が消えては保存した意味が無い。逆に
      保存も削除もしなければ設定ファイルには一切触れない。
    - 保存先は設定 [`batch_rename_presets`](configuration.md#122-batch-rename-presets-batch_rename_presets)。
      設定ダイアログには出さない。
    - **#1386 より前（排他の操作だった頃）に保存したプリセットも呼び出せる。** そのとき選んでいた
      操作の段だけが効き、ほかの操作のために残っていた値は効かない。連番だったものは名前テンプレート
      `前置き{counter}後置き` に読み替える。保存し直すと新しい形で書かれる。
  - 衝突（バッチ内での重複・既存ファイルとの重複・無効名）の行は赤字で描き、衝突がある間、または
    変更対象が 0 件の間は実行ボタンを無効にする。不正な正規表現・トークンの書式も同様に実行を
    抑止する。
  - `..`（親ディレクトリ）は入口で対象から外す。
  - ツリーにフォーカスがある場合の対象はツリーの選択ノード 1 件で、疑似ノード（セクション見出し・
    ドライブ・クラウドルート・ピン留め項目）は[リネーム](#リネーム)と同じ門番で空振りする（#2129）。
    ピン留め項目は実フォルダーのパスを持つため、ここで弾かないとメニューバー / `[keybindings]` から
    ピンの参照先そのものを改名できてしまう。
  - ローカルでは全項目の改名を **1 回のシェル操作**で行う（#2346）。途中の項目が改名できないとき
    （使用中・管理者の権限が要る場所など）はシェルが確認を出し、「スキップ」を選べば残りを続ける。
    確認には「同じ処理を現在の項目すべてに適用」が付き、管理者の権限が要る場所でも確認と UAC は
    1 回で済む（[昇格 §2](elevation.md#2-one-prompt-per-operation)）。スキップした項目は改名されず、
    完了は部分的な完了（キャンセル）として扱う。クラウドや接続型のサーバーは項目ごとに改名し、
    最初の失敗で止まる。
  - [取り消し](#取り消し)は **1 バッチ = 1 操作**として扱う。途中キャンセルや部分失敗でも、実際に
    改名できた分だけが履歴に積まれるため、半分だけ改名された状態からそのまま戻せる。
    取り消し・やり直しが一部の項目だけ失敗した場合も同じで、戻せた（やり直せた）項目だけが
    反対側の履歴へ移り、失敗した項目は元の側に残る。もう一度取り消せば残りだけを試し、やり直せば
    戻せた項目だけを改名し直す。タグの付け替えも項目ごとに追従する（#2358）。残りをもう一度
    試しても 1 件も戻らず（やり直せず）、失敗が名前の検証エラー（例: 異常名 `dot.` への戻し）なら、
    毎回失敗する項目と見なして履歴から削除し、警告トーストで知らせる。それより前の操作は引き続き
    取り消せる。キャンセル・シェルの［スキップ］・使用中のファイルなどで戻らなかったときは削除せず、
    残りは履歴に残る（ファイルを閉じてから取り消せる）。
  - [読み取り専用の場所](#読み取り専用の場所)では実行できない。ダイアログを開く前に警告トーストで返す。
  - 横断集約一覧（`tag://{id}`）の行は行ごとの実 FS で改名する（#2114）。**全行が同じ FS に
    あるときだけ**ダイアログを開き、混ざっていれば「別の接続先の項目は一緒に改名できません」で
    返す。別々のフォルダーの行は一緒に改名できる。`pinned://` の行は対象にならない。詳細は
    [リネーム](#リネーム)。

#### 新規フォルダー作成

- **動作**: 現在のフォルダーに新しいフォルダーを作成する。
- **詳細**:
  - フォルダー名を入力するダイアログが表示される。
  - フォルダー名が空の場合、何もしない。
  - フォルダー名が既に存在する場合、エラーメッセージを表示する。
  - **複数のフォルダーを一度に作れる**（#1365）。詳細は[一括作成](#一括作成)。
  - 管理者の権限が要る場所では、Windows の「対象のフォルダーへのアクセスは拒否されました［続行］」を
    経て UAC で昇格して作れる（#2344）。詳細は [UAC 昇格](elevation.md#7-new-folder--new-file)。
  - **一覧に選択があるとき**は「選択項目をこのフォルダーへ移動する」チェックボックスが 1 行
    現れる。詳細は[選択項目を新しいフォルダーへ移動](#選択項目を新しいフォルダーへ移動)。
  - 「作成後にこのフォルダーを開く」チェックボックスが 1 行**常に**現れる。詳細は
    [作成したフォルダーへ進入](#作成したフォルダーへ進入)。
  - [読み取り専用の場所](#読み取り専用の場所)では実行できない。メニュー項目は淡色になり、キー割当
    から呼んだ場合は入力ダイアログを出す前に警告トーストで返す。検索結果・タグの一覧など、実体を
    持たない合成ビューでも同じく実行できない（#2256）。

#### 一括作成

- **動作**: 入力欄に区切りを含めると、複数のフォルダーや階層をまとめて作る（#1365）。
- **書き方**:
  - `|` と改行が**項目**の区切り、`\` と `/` が**階層**の区切り。`2024|2025\Q1\a` は
    `2024`・`2025`・`2025\Q1`・`2025\Q1\a` を作る。
  - 入力欄は 1 行なので、**改行を含むテキストを貼り付けると ` | ` 区切りの 1 行へ畳んで入る**
    （各行の前後の空白と空行は捨てる）。改行を含まない貼り付けは通常どおり。
  - 項目・階層の前後の空白、空の項目、大文字小文字だけが違う重複は捨てる。
  - 区切りで始まる絶対パス・ドライブ指定・`.` / `..`・作れない名前を含む入力は、
    **何も作らずに**警告トーストで知らせる。
  - **区切りを 1 つも含まない入力は従来どおり**そのまま 1 つのフォルダー名として FS へ渡す
    （作れる名前の判定は FS に任せる。クラウドで使える記号を新たに弾かないため）。
  - 区切りを含む入力の名前は、作成先の FS を問わず **Windows で作れる名前**に限る（`?` `:` 等を
    含む名前は、クラウドや SFTP では作れても一括作成では受け付けない）。
- **作り方**:
  - 段ごとに既にあるかを確かめ、無い段だけを作る。**既にあるフォルダーはスキップ**して中へ進む。
    同じ名前のファイルがある項目と、作成に失敗した項目はその項目だけを失敗にして残りを続ける
    （作れた分は巻き戻さない）。
  - 完了時に、作成数・スキップ数（あれば）・失敗数と最初の失敗の理由をトーストで知らせる。
  - バックグラウンドのジョブで作る（クラウドでも UI を止めない）。次の段の親には、作成が返した
    実パスを使う（id ベースのクラウドでも階層を作れる）。
- **取り消し**: 1 回の一括作成が 1 操作。Undo は**この操作で新しく作った最上位のフォルダー**だけを
  ごみ箱へ送り、既にあったフォルダーには触れない。Redo は同じ入力で作り直す（既にあるものは
  スキップ）。Redo で新しく作った段は前回と違いうるので、次の Undo の対象は Redo の結果から
  決め直す。取り消せるのはローカルだけ（[新規フォルダー作成](#新規フォルダー作成)と同じ）。
- **他のチェックボックスとの組み合わせ**:
  - 項目が 1 つ（`a\b\c` のような階層を含む）なら「移動」「開く」が効き、宛先は**末端**の
    フォルダー（既にあっても可）。作り方は上と同じく段ごとで、取り消しも新しく作った段だけ。
  - 項目が 2 つ以上なら「作成後にこのフォルダーを開く」は無視する（どこへ入るかが決まらない）。
    「選択項目を移動」にチェックがあると、移動先が決まらないので**何も作らずに**警告トーストで知らせる。
- **構造の複製**: [フォルダー構造のコピー](#フォルダー構造のコピー)でコピーしたテキストを
  別の場所でこの入力欄へ貼り付けると、同じフォルダー構成が作られる。

#### 作成したフォルダーへ進入

- **動作**: [新規フォルダー作成](#新規フォルダー作成)でフォルダーを作った直後に、そのフォルダーを
  開く。作ってすぐ中で作業を始める流れが 1 手短くなる。
- **入口**: [新規フォルダー作成](#新規フォルダー作成)のダイアログのチェックボックス
  「作成後にこのフォルダーを開く」だけ。専用コマンドもキー割当も持たない。
- **詳細**:
  - チェックボックスは**選択の有無に依らず常に現れる**。中で作業を始めたいかどうかは、いま何が
    選ばれているかと関係が無いため（移動のチェックボックスとはそこが違う）。
  - チェックの状態は設定 [`last_create_dir_enter_created`](configuration.md) に記憶され、次に
    作成するときの初期値になる。既定は「開かない」（従来の挙動）。**1 回きりの選択にしないのは、
    毎回チェックし直すのでは手数が減らないため。**
  - 開く先は**実際に作られた場所**（`WritableFileSystem::create_dir` の戻り値）。合成した
    `{親}/{名前}` は使わない——理由は
    [選択項目を新しいフォルダーへ移動](#選択項目を新しいフォルダーへ移動)と同じである。
  - 作成が失敗（同名が既にある等）したときは進入しない。
  - **開くのは、作成を投入したペインのアクティブタブが作成先にまだ居るときだけ。** 作成は
    ジョブなので、クラウドでは完了までに時間がかかる。その間にフォルダーを移ったりタブを
    切り替えたりした利用者にとって、後からそのタブが飛ぶのは事故になる。判定は
    「いまそのペインが作成先を開いているか」なので、同じ場所を開く別のタブへ切り替えていた
    場合はそちらが開く。進入しなかったことは何も知らせない——画面がそのままであることで
    伝わる。
  - [選択項目を新しいフォルダーへ移動](#選択項目を新しいフォルダーへ移動)とは**独立**で、両方
    選べば両方起きる（移動を投入してからそのフォルダーへ入るので、移動の完了は中で見ることに
    なる）。

#### 選択項目を新しいフォルダーへ移動

- **動作**: 新しいフォルダーを作り、コマンドを起動した時点で選択されていた項目をその中へ
  まとめて移動する。散らばったファイルを 1 つのフォルダーへまとめる操作が 1 手で終わる。
- **入口**: 3 つあり、どれも同じダイアログ・同じ結末になる。
  - [新規フォルダー作成](#新規フォルダー作成)（`K`）のダイアログで **`Shift+Enter`** を押す。
    チェックボックスが立ってから確定する。
  - 同じダイアログのチェックボックスを入れて `Enter` / OK。
  - 「ディレクトリ」メニュー、またはコマンドパレットの
    `new-folder-with-selection`。開いた時点でチェックボックスが入っている。
- **詳細**:
  - チェックボックスが現れるのは、**一覧にフォーカスがあり選択があるとき**だけ。ツリーの
    選択は「その場所そのもの」で、カレント直下に作ったフォルダーへ自分自身や祖先を入れる形に
    なりうるため対象外とする。
  - 移動は通常の[移動](#移動)と同じジョブで行うため、[取り消し](#取り消し)できる。作成と移動は
    **別々の 2 操作**として履歴に積まれる（取り消しを 2 回実行すると、移動が戻ってからフォルダーが消える）。
  - 宛先は**実際に作られた場所**（`WritableFileSystem::create_dir` の戻り値）を使う。合成した
    `{親}/{名前}` は使わない——ローカルでは正規化前のパス、ID ベースのクラウド（Google Drive /
    Box）では存在しない ID になるため。
  - 作成が失敗（同名が既にある等）したときは移動を行わない。
  - 移動そのものが成立しない選択（ルートを含む・出所が読み取り専用・自己や子孫を宛先にする形）
    では、**フォルダーの作成だけを行い**、移動できなかったことを警告トーストで知らせる。判定は
    ドラッグ＆ドロップと同じ規則（`evaluate_drop`）を通す。
  - `Shift+Enter` が意味を持つのはこのチェックボックスだけ。**同じダイアログの
    「作成後にこのフォルダーを開く」**（[作成したフォルダーへ進入](#作成したフォルダーへ進入),
    #1483）、展開先のダイアログ（[展開](#展開)の「単一フォルダーの階層を作らない」, #1364）、
    圧縮のダイアログ（[圧縮](#圧縮)の「選択項目ごとに個別のアーカイブを作成」, #1478）も
    チェックボックスを持つが、`Shift+Enter` の意味づけは**このチェックボックスにしか無い**ので、
    そちらの `Shift+Enter` は素の `Enter` と同じである。修飾を引く側が行の種別を名指しで見て
    いる（`move_selection_row`）ため、チェックボックスを持つ行が増えても意味づけは移らない。
    リネーム・分割にはチェックボックス自体が無い。

#### 新規ファイル作成

- **動作**: 現在のフォルダーに新しい空のファイルを作成する。
- **詳細**:
  - **ダイアログは表示しない**。名前は `New File` 固定で、既に存在する場合は `New File (2)`,
    `New File (3)` … と重複しない名前を自動で決める。
  - 名前を決めてから作成するため、[取り消し](#取り消し)で生成物を特定して削除できる。
  - 管理者の権限が要る場所では、[新規フォルダー作成](#新規フォルダー作成)と同じく確認と UAC を経て
    作れる（#2344）。
  - 名前を付けて作りたい場合は[テンプレートからの新規作成](#テンプレートからの新規作成)を使う
    （作成直後に[その場編集](#その場編集)へ入る）。
  - [読み取り専用の場所](#読み取り専用の場所)では実行できない（[新規フォルダー作成](#新規フォルダー作成)と同じ扱い）。
    検索結果・タグの一覧など、実体を持たない合成ビューでも同じく実行できない（#2256）。
- **将来の実装候補**:
  - ファイル名入力ダイアログを表示する。ファイル名の初期値は複製コマンドと同様とする。

#### テンプレートからの新規作成

- **動作**: シェルに登録された拡張子別テンプレート（ShellNew）から、現在のフォルダーへファイルを作成する。
- **入口**: ファイル一覧の**余白（行の無い場所）を右クリック** →「新規作成」サブメニュー。
  同じサブメニューに「フォルダー」（`K`）と「空のファイル」（`N`）も並び、末尾には
  [ファイル一括作成](#ファイル一括作成)（#2678）が並ぶ。
  行の上での右クリックは従来どおり項目向けメニュー、列ヘッダー上は「表示する列」メニュー。
- **詳細**:
  - 一覧はレジストリ `HKCR\<拡張子>\ShellNew` と `HKCR\<拡張子>\<ProgID>\ShellNew` から作る
    （Office 系は後者にしか登録しない）。値の型ごとに `NullFile`＝空ファイル、`FileName`＝ひな形の
    コピー、`Data`＝バイト列の書き出し。
  - `Command`（アプリ起動）と `Handler`（COM ハンドラー）の 2 型は**対象外**。生成を外部へ委ねる方式で
    生成物をこちらで決められないため、メニューにも出さない。`.lnk` / `.library-ms` がこれに当たる。
  - 表示名は `MenuText` → テンプレートを登録した ProgID の型名 → 拡張子の既定 ProgID の型名の順。
    ファイル名は `ItemName` があればそれ、無ければ「新しい&lt;表示名&gt;」。既存と衝突したら
    「…… (2)」と拡張子の手前へ連番を送る。
  - 作成後、その項目が一覧に現れた時点で**その場編集**（`F2` と同じインラインリネーム）に入る。
  - **ローカルの物理フォルダーでのみ**利用できる。クラウド・アーカイブ・疑似ルート（`drives://` 等）を
    開いているときはテンプレートを並べない（ショートカット作成 #882 と同じ判定を共有する）。
  - 取り消しで作成したファイルを削除できる。

#### 属性変更

- **動作**: 選択された項目の属性を変更する。
- **詳細**:
  - 1つ以上の項目が選択されている場合は、選択されている項目を属性変更する。
  - 1つの項目も選択されていない場合は、カーソル位置の項目を属性変更する。
  - 属性変更ダイアログが表示される。
  - 変更対象の属性は、ファイルシステムごとに異なる。
    - ローカルファイルシステムの場合は、読み取り専用、隠しファイル、システム、アーカイブ、
      インデックスを作成しない、圧縮、暗号化とする（後ろの 3 つは #1464。圧縮と暗号化は排他で、
      対応しないボリュームや Windows Home の暗号化は失敗として通知する）。
  - 属性ビットを持たない場所（クラウド・アーカイブ内・ごみ箱）では、ダイアログの前に
    「この場所は属性変更に対応していません」と警告トーストで返す。
  - フォルダーツリーにフォーカスがある状態の `A` は、**ツリーで選択中のノード 1 件**を対象とする
    別コマンド（`folder-attributes`）として動く。対象とファイルシステムはノード自身から決まるため、
    アクティブペインが別の場所を開いていても取り違えない。セクション見出し（「ドライブ」「クラウド」
    「ピン留め」）とクラウドの疑似ルート、および**ドライブのルート（`C:\` など）**は対象にならず、
    上と同じ警告トーストで返す。
    [取り消し](#取り消し)に使う旧属性はファイルシステムから読み直すため、それが取れない場合は
    通知してダイアログを開かない（旧属性が無いまま取り消すと全属性を落としてしまうため）。

#### タイムスタンプ変更

- **動作**: 選択された項目の作成日時、更新日時などを変更する。
- **詳細**:
  - 1つ以上の項目が選択されている場合は、選択されている項目をタイムスタンプ変更する。
  - 1つの項目も選択されていない場合は、カーソル位置の項目をタイムスタンプ変更する。
  - 日時指定ダイアログが表示される。
  - 日時の決め方は**絶対指定**（既定）と**相対シフト**の 2 通りで、ダイアログ上端のラジオで選ぶ。
    相対シフトは元の日時からずらす指定（`[±]年:月:日 [±]時:分:秒`、時刻だけなら `[±]時:分:秒`）で、
    デジカメの時計ズレ補正のように**各ファイルの日時の間隔を保ったまま**まとめて動かす。ずらす量は
    3 種に共通の 1 つで、どの日時をずらすかはチェックボックスが決める。元の日時を求められない項目は
    その項目ごと対象から外し、件数をトーストで知らせる。
  - 変更対象のタイムスタンプは、ファイルシステムごとに異なる。
    - ローカルファイルシステムの場合は、作成日時、更新日時、アクセス日時とする。
  - **reparse point（ジャンクション / シンボリックリンク）はリンク自体の日時を変更し、リンク先の
    実体は変更しない**。辿ってしまうとリンク先のファイル/フォルダーの日時を意図せず書き換える
    ことになるためである。ダイアログの初期値と[取り消し](#取り消し)用の旧値も同じくリンク自体
    から読む。一覧に出る更新日時もリンク自体のものなので、表示・変更・取り消しの対象が揃う。
  - [読み取り専用の場所](#読み取り専用の場所)では実行できない。従来からダイアログの前に
    「この場所はタイムスタンプ変更に対応していません」と警告トーストで返しており、加えてメニュー・
    パレットの項目も淡色になる。
  - フォルダーツリーにフォーカスがある状態の `T` は、**ツリーで選択中のノード 1 件**を対象とする
    別コマンド（`folder-timestamp`）として動く。対象とファイルシステムはノード自身から決まるため、
    アクティブペインが別の場所を開いていても取り違えない。セクション見出し（「ドライブ」「クラウド」
    「ピン留め」）とクラウドの疑似ルートは実体を持たないので対象にならず、上と同じ警告トーストで返す。
    ごみ箱・書き込めない書庫（ZIP 以外の書庫とネストした書庫。物理書庫の ZIP の中は更新日時だけ
    変更できる。#1477）・タイムスタンプ変更に対応しないクラウドも同じトーストで止まる。判定は
    FS の `as_writable()` と `timestamp_change_support()` で、FS ごとの対応は
    [properties.md §4.3](../ui/dialogs/properties.md#43-filesystem-support-capability-query) の表を正典とする。

#### ブロックの解除

- **動作**: 選択された項目の `Zone.Identifier`（Mark of the Web）ストリームを一括削除する。
  Explorer のプロパティで 1 件ずつ行う「許可する」の一括版。
- **詳細**:
  - 1つ以上の項目が選択されている場合は、選択されている項目を対象とする。
  - 1つの項目も選択されていない場合は、カーソル位置の項目を対象とする（`..` は除外）。
  - 対応はローカルファイルシステムとローカル基底の検索結果だけ
    （`WritableFileSystem::supports_zone_identifier_removal`）。非対応の場所では
    「この場所はブロックの解除に対応していません」と警告トーストで返す。
  - **フォルダーは配下を常に再帰する**（フォルダー自身のストリームも消す）。reparse point
    （ジャンクション / シンボリックリンク）のフォルダーには降りない。
  - 選択にフォルダーが含まれるときだけ確認ダイアログを出す——フォルダーは選択した数より
    多くの項目に触れるため。ファイルだけの選択では、害の無い操作として Explorer の
    「許可する」と同じく無確認で実行する。
  - 削除対象が読み取り専用の場合は、属性を一時的に外して削除し、成否に関わらず元へ戻す。
  - [取り消し](#取り消し)の対象外。ストリームを作り直す逆操作には意味が無い。
  - 完了時に実際に消したストリーム数をトーストで知らせる。**失敗・キャンセルで終わったときは
    件数を出さない**（失敗はエラー通知が出る。途中まで消えた分は「ゾーン」列の再列挙で見える）。
    起点でも配下でも読めないフォルダーがあれば、他の枝の処理は続けたうえで結果は失敗にする（読めなかった
    枝の `Zone.Identifier` が残ったことを成功トーストで隠さない）。詳細表示の「ゾーン」列
    （[listview.md](../ui/listview.md)）は同じストリームを見ているため、完了後の再列挙で
    対象だった項目の値は空になる。
  - **トリガー**: メニューバー「ツール」、選択項目の右クリックメニュー（ローカルの項目で
    ごみ箱でないときだけ）、コマンドパレット（`unblock`）。既定のキー割当は持たない。
    ツリー版のコマンドは無い。

#### 編集

- **動作**: アクティブペインでカーソルのある 1 項目を、エディターで開く。開くアプリは
  `[editor] command` の指定があればそれ、無ければ関連付け（`edit` 動詞）が決める。
- **トリガー**: `E`、コマンドパレット。メニューバーには載せない。**`E` が効くのは一覧に
  フォーカスがあるときだけ**である（`Scope::List`。ツリーにフォーカスがあるあいだはキーが
  転送されても未束縛で何も起きない）。フォーカスに依らない
  [ファイルの実行](#ファイルの実行)（`X`）・[閲覧](#閲覧)（`V`）とはここが違う。
- **詳細**:
  - **開くアプリ**は設定 `[editor] command` で決まる（#1490）。値は[閲覧](#閲覧)（`V`）と
    まったく同じ**コマンドラインの前置き**で、引数も書け、開くファイルのパスは引用符付きで
    末尾へ足される。前置き側の引用は利用者の責任という規約まで含めて `V` と共有しており
    （実装も `external_app_launch` の 1 か所）、「`V` では動く書き方が `E` では動かない」を
    作らない。登録は設定ダイアログの「外部アプリ > エディター」からもできる。
  - **指定が無ければ**従来どおり Windows の **`edit` 動詞**（`ShellExecuteW`）で開く。
    開くアプリは拡張子ごとの関連付けが決める。
  - 対象は既定では**アクティブペインでカーソルのある 1 項目**だけで、チェック済みの複数選択は
    対象にしない。`[editor] multiple` を設定した利用者だけが複数選択に到達する。

    | 値 | 動作 |
    | --- | --- |
    | `"focused"`（既定） | カーソル行の 1 件だけを開く |
    | `"together"` | チェックしたすべてを**1 回の起動**で開く |
    | `"separate"` | チェックしたすべてを**1 件ずつ**別々に開く |

    既定を `"focused"` にしてあるのは、`E` が #1886 まで一貫して 1 件だったから——設定を
    触っていない環境の挙動を黙って変えない。`"together"` は `command` の指定があって初めて
    成立し、無ければ `"separate"` と同じ動作になる（`edit` 動詞は 1 回に 1 ファイルしか
    受け取らない）。**config の値は畳まずそのまま保つ**ので、エディターを指定し直せば
    `"together"` がそのまま効く。
  - 対象が `[editor] confirm_threshold` 件**以上**なら、起動する前に確認ダイアログを出す
    （既定 10 件、`0` で確認しない、#1371）。数えるのは**ファイルの件数**で、起こす
    プロセスの数ではない——`"together"` の 1 プロセスでも 500 件を渡せば事故である。
  - [閲覧](#閲覧)（`V`）は**複数選択に対応しない**まま据え置く。ビューアーは 1 ファイルを
    見るための道具で、まとめて渡す意味が無いから。`E` を対応させたのは、エディターが
    複数のファイルを 1 つのウィンドウで扱う（タブで開く）道具だからで、しかも既定は
    `"focused"` なので**設定した利用者だけが到達する**。`V` にも同じ設定を足すかは
    #1384（ビューアーの外部アプリ振り分け）の領分。
  - 実行先は**アクティブペインの FS**で決まる（#1886）。[ファイルの実行](#ファイルの実行)が
    #857 で移った合流点をこちらも通るので、横断集約一覧（`pinned://` / `tag://{id}`）では
    行ごとに出所の FS を引き直す。
  - 次の場合は起動せず、理由をトーストで知らせる（無反応にはしない）。判定順もこの順で、
    ごみ箱のフォルダー行には「ファイルだけ」を返す——そちらのほうが次に取れる行動に直結する。
    複数選択では、**開けない行が 1 件でも混ざっていれば 1 件も起動しない**。部分的に開くと
    どれが開かなかったかを返す手段が無い（トーストは 1 本で N 件の理由を運べない）ので、
    全部止めて理由を 1 つに定める。
    - 対象がフォルダー（`..` を含む）。書庫（`Archive`）は含まれず、従来どおり開く対象に
      なる（中へ入るのは活性化側の役目）。ただし**複数選択ではフォルダーだけを落として
      残りを開く**——ビュー全体を選んでから押す使い方は普通にあり、混ざっていること自体は
      利用者の誤りではない。落とした結果 0 件なら 1 件のときと同じ文言になる
    - 対象がごみ箱の中の項目（#1672）。行のパスは `C:\$Recycle.Bin\{SID}\$R…` という実在の
      ローカルパスなので、素通しすると**削除済みファイルがエディターで開く**。文言も経路も
      [ファイルの実行](#ファイルの実行)と共有する
    - 置き場所の FS が対象を外部へ渡せない。**判定は開き方で変わる**——`edit` 動詞は FS 自身が
      実行するので「OS シェルへパスを渡せるか」で足りるが、明示指定のエディターは外部
      プロセスへ OS のパスを直接渡すので「ローカル実体 FS か」まで見る。ここに残るのは
      ローカル実体でない OS シェルの名前空間だけで、クラウド / 接続型 / S3 / 書庫は下の
      [リモートファイルの編集](#リモートファイルの編集)へ回る。検索結果（`search://`）の
      ヒット行は基底で決まる（基底がローカルなら**起動し**、非ローカルならリモート編集）
    - リモートの項目を含む**複数選択**（#1458）。リモート編集は 1 件ずつ監視・確認するので、
      まとめて始めるとどの確認がどのファイルのものか取り違えさせる
    - リモートだが**書き戻せない置き場所**（書庫など、#1458）。編集しても保存の行き先が無い
    - 横断集約一覧の行から出所の FS を解決できない（サインアウト / 未対応スキーム）。
      「ローカルファイルだけ」とは別の文言にする——原因が違うため
    - 明示指定のエディターへ渡す**コマンドラインが長すぎる**（`CreateProcessW` の上限は
      終端 NUL を含めて 32,767 文字）。`"together"` で長いパスを大量に選ぶと届く。
      **起動を試みる前に**断る——超えたまま渡すとプロセス生成そのものが失敗し、1 件も
      開かないうえに「外部アプリで開けませんでした（&lt;登録した前置き&gt;…」という
      **原因の違う案内**になる（登録したエディターが悪いように読める）。判定は
      **起動 1 回ぶんごと**なので、`"separate"` なら同じ選択でも開ける
    - `edit` 動詞の経路にこの条件は無い（`ShellExecuteW` は 1 件ずつ渡すため）
  - **起動の失敗もトーストで返す。** とくに `edit` 動詞に応えるアプリが関連付けられていない
    ときは専用の文言になる（`ShellExecuteW` の `SE_ERR_NOASSOC`。`edit` を持つ拡張子は
    `open` を持つ拡張子よりずっと少なく、ここが最頻の失敗になるため）。複数を開く途中で
    失敗しても**残りは開き**、通知は最初の 1 件ぶんだけ出す——諦める判断はアプリのもの
    ではなく、トーストを N 本積むと最初の理由が読めなくなるため。

##### リモートファイルの編集

ローカル実体でもシェルの名前空間でもない FS（SFTP / FTP / WebDAV / S3 / Seafile / クラウド、
およびそれらを基底にした検索結果）の 1 件に `E` を押すと、一時コピーを編集して書き戻す（#1458）。

1. **取得** — 対象を `%TEMP%\nextfiler-edit\<セッション>\<名前>` へ取得する（進捗は他の
   ジョブと同じ。キャンセル・失敗なら一時フォルダーを消して終わる）。取得と同時に内容の
   SHA-256 を取り、これを「書き戻し済みの内容」の初期値にする。
2. **起動** — 開くアプリは上と同じ（`[editor] command`、無ければ `edit` 動詞）。起動した
   プロセスのハンドルを取って終了を待つ。
3. **保存の検知** — 一時フォルダーを監視し、変化のたびに内容のハッシュを取る。書き戻し済み・
   断った・確認中・書き戻し中の内容と同じなら何もしない（**無変更の保存では尋ねない**）。
   変わっていれば「変更を書き戻す」と尋ね（エディターが前面にいるので最前面で出す）、
   ［はい］で**編集した項目そのもの**——取得に使ったパス、ID 方式の FS（Google Drive /
   Box）ならその ID の実体——へ上書きする。コピー（転送）は通らない：宛先を名前で引き
   直すと、同じフォルダーに同名のファイルを置ける Google Drive で別の実体を壊すため。
   操作前の確認（`before_copy`）も通らない（書き戻しの確認が兼ねる）。送るのは確認後に作った
   一時コピーの写しで、**その内容が確認した内容と一致するときだけ**送る。確認の後に保存が
   始まっていて一致しなければ送らず、新しい保存が既に観測されていればその内容で、まだなら
   その保存の通知を待って尋ね直す（写しを 2 回読んで一致しても、保存の途中——切り詰めた
   直後の空など——でないとは言えないため）。
   ［いいえ］の内容は、内容が変わるまでもう尋ねない。書き戻しに失敗した内容は自動では
   尋ね直さず、保存し直せば尋ねる。確認中や書き戻し中に保存された分は、それが終わって
   から改めて尋ねる。確認に出す置き場所は表示中のフォルダー（検索結果なら行の所在）で、
   分からない行では場所を伏せて尋ねる。
4. **終了** — エディターのプロセスが終わったら、その時点の内容で最後の確認をしてから
   セッションを締める。ただし**起動から 5 秒以内に内容を変えずに終わった**ときは、単一
   インスタンスのエディター（VS Code・Notepad++・Windows 11 のメモ帳など）が既存の窓へ
   引き渡したものとみなし、**窓を閉じるまで監視を続ける**。ハンドルが返らない起動
   （DDE など）も同じ。プロセスの終了だけに頼らないのはこのためで、終了で比べるだけだと
   これらのエディターでは編集を一切拾えない。
5. **後始末** — 締めたとき、書き戻していない変更が無ければ一時フォルダーを消す。残って
   いれば**消さずに**場所をトーストで知らせる（利用者の編集がそこにしか無い）。残したものは
   次回起動時に 7 日より古ければ消す。窓を閉じたときも同じ規則で片付ける。

編集中にリモート側が別の人に変更されたかは見ない（書き戻しは常に上書き）。

#### プロパティ表示

- **動作**: 選択された項目のプロパティ情報を表示する。
- **詳細**: Windows標準のプロパティダイアログが表示される。
  - シートを開く FS は**対象の置き場所**で決まる（一覧はそのペイン、ツリーはそのノード、
    IPC は渡されたパス）。OS シェルへ渡せない場所（クラウド／接続型／アーカイブ内）では
    シートを開けないため、その旨をトーストで知らせる。詳細:
    [プロパティダイアログ](../ui/dialogs/properties.md#22-which-fs-is-used-per-entry-point)

#### 圧縮

- **動作**: 選択された項目をアーカイブにまとめる。形式は作成時に選べる（#866）。**項目ごとに
  別々の書庫へ分けることもできる**（#1478）。
- **詳細**:
  - アーカイブ名の入力欄と、**形式選択のドロップダウン**・**圧縮レベルのドロップダウン**・
    **パスワード欄**・**個別圧縮のチェックボックス**を持つダイアログが表示される。作成先は、
    一覧の選択が対象なら現在開いているフォルダー、ツリーのノードが対象ならそのノードの
    親フォルダーである（書庫は対象と同じファイルシステム上に作るため）。対象とファイル
    システムは[削除](#削除)などと同じく**対象を決めた側が一緒に決める**（#1545 / #2086）。
    ドライブやクラウドサービスのルートのように親フォルダーを持たないノードは対象にできず、
    警告トーストで返す。
  - **作成できる形式**は次の 7 種類。`ArchiveFormat`（`src/domain/archive_format.rs`）が
    一覧・拡張子・表示ラベルの単一の定義元で、ここに 1 行足せば UI の選択肢まで追随する。

    | 形式 | 拡張子 | 使用クレート |
    | --- | --- | --- |
    | ZIP（既定） | `.zip` | `zip`（Deflate） |
    | 7z | `.7z` | `sevenz-rust2` |
    | TAR | `.tar` | `tar` |
    | TAR + gzip | `.tar.gz` | `tar` + `flate2` |
    | TAR + bzip2 | `.tar.bz2` | `tar` + `bzip2` |
    | TAR + xz | `.tar.xz` | `tar` + `xz2` |
    | TAR + zstd | `.tar.zst` | `tar` + `zstd` |

  - **圧縮レベルを選べる**（#1454）。段階は形式をまたいで共通の 6 つで、弱い順に
    「無圧縮（格納）／最速／高速／標準／高圧縮／最高圧縮」。既定は**標準**である。
    - **出す段階は形式で変わる。** 単一の定義元は `ArchiveFormat::compression_levels()`。

      | 形式 | 出す段階 | 理由 |
      | --- | --- | --- |
      | ZIP / 7z | 6 段階すべて | 無圧縮を「格納」（ZIP は `Stored`、7z は `COPY`）として本当に表せる |
      | TAR + gzip / bzip2 / xz / zstd | 無圧縮を除く 5 段階 | ここでの「無圧縮」は tar をそのまま置くことであり、それは **TAR 形式を選ぶこと**で得られる |
      | TAR | 無し（欄はグレーアウト） | 器だけで圧縮を持たない |

      形式を変えるとドロップダウンの中身が入れ替わり、**選んでいた段階はできるだけ保たれる**
      （`ArchiveFormat::nearest_level()`）。保てないのは無圧縮の ZIP から tar 系へ移ったときだけで、
      そのときは最速へ寄る。TAR の間は欄が空になり、形式を戻せば元の選択が戻る。
    - **各段階が実際に渡す値**は形式ごとに読み替える（`infrastructure::local_filesystem::archive`）。
      段階の名前が形式をまたいで同じ意味に読めることを優先しており、クレートの既定値には
      合わせていない。

      | 段階 | ZIP (Deflate) | 7z (LZMA2) | gzip | bzip2 | xz | zstd |
      | --- | --- | --- | --- | --- | --- | --- |
      | 無圧縮 | `Stored` | `COPY` | (1) | (1) | (0) | (1) |
      | 最速 | 1 | 1 | 1 | 1 | 0 | 1 |
      | 高速 | 3 | 3 | 3 | 3 | 2 | 3 |
      | 標準 | 6 | 6 | 6 | 6 | 6 | 6 |
      | 高圧縮 | 8 | 8 | 8 | 8 | 8 | 12 |
      | 最高圧縮 | 9 | 9 | 9 | 9 | 9 | 19 |

      括弧付きは**選択肢には出ないが届きうる**組み合わせ（下記）。zstd の最高圧縮を 22 でなく
      19 にしてあるのは、20 以上が展開側にも大きなメモリを要求する「ultra」の領域だからである。
    - **形式が出さない段階が届いたときは、最も近い段階へ寄せて書く。** 名前欄へ打った拡張子は
      形式の選択より優先される（下記）ので、ZIP で無圧縮を選んでから `backup.tar.bz2` と打つ経路が
      残る。パスワードと違って実害が無い（利用者の期待より強く圧縮されるだけ）ため、拒否せず
      そのまま作る。読み替えは**全形式 × 全段階を網羅**しており、「起こらないはず」には
      頼っていない——bzip2 はレベル 0 で panic する。
    - **前回選んだ段階を覚える**（設定 `last_compress_level`）。ただし**その形式が実際に
      選ばせたときだけ**で、TAR で確定しても記憶は動かない（欄が無効なので利用者の選択ではない）。
  - **パスワードを掛けられる**（#1650）。ダイアログの形式の下にパスワード欄があり、入力すると
    その鍵で暗号化した書庫を作る。空欄なら暗号化しない。
    - **対応するのは ZIP（AES-256）と 7z（AES-256）だけ**である。tar 系は形式そのものに暗号化が
      無いため、これらを選んでいる間パスワード欄は無効（グレーアウト）になり、入力済みの鍵は
      そこで消える（無効な欄はその場で打ち直せないため、残すと下の拒否から抜け出せなくなる）。
      対応可否の単一の定義元は `ArchiveFormat::supports_password()` で、形式を足すと網羅 `match`
      が可否の判断を迫る。
    - **名前欄へ直接 tar 系の拡張子を打った場合は、圧縮せずトーストで終わる。** 手入力の拡張子は
      形式の選択より優先される（下記）ため、パスワード欄が有効なまま `backup.tar` と打つ経路が
      残る。ここを通すと利用者が暗号化したつもりの平文の書庫ができるので、パスワードを消すか
      対応する形式を選ぶよう促して投入しない。
    - **7z のファイル名は暗号化しない**（7-Zip の `-mhe=off` 相当）。鍵なしでも一覧は出て、中身の
      取り出しだけが失敗する。その帰結として、**作成した 7z を誤った鍵で展開したときは
      「パスワードが違います」ではなく破損として扱われる**——鍵を認証する材料が書庫に無く、
      誤鍵と破損を原理的に区別できないためである（[展開](#展開)の判定規約を参照）。ZIP は
      パスワード検証値を持つので誤鍵とはっきり分かる。
    - **入力した鍵はどこにも残さない。** 設定ファイルにも履歴にも書かず、ジョブ 1 回ぶんの指定
      として運ぶだけである（残るのは形式とレベルだけ）。作成した書庫をあとで
      閲覧・展開するときは、[展開](#展開)と同じくあらためてパスワードを尋ねられる。
  - **選択項目ごとに個別の書庫を作れる**（#1478）。「選択項目ごとに個別のアーカイブを作成
    （名前は各項目名から）」にチェックを入れると、選択をまとめず **1 項目 = 1 書庫**として
    項目の数だけ圧縮ジョブを投入する。フォルダーを選んでいれば、その中身がまるごと 1 つの
    書庫になる。複数のフォルダーを個別にバックアップする用途を想定した機能である。
    - **出力名は各項目名から作る**（`separate_archive_names`）。基底の取り方は既定名と同じ
      規則（拡張子を 1 つ落とす）で、`report.txt` → `report.zip`、フォルダー `sub` → `sub.zip`
      になる。形式・圧縮レベル・パスワードは全ジョブで共通である。
    - **名前欄の名前部分は使われないが、そこへ打った拡張子は形式の指定として効き続ける。**
      規約を個別圧縮だけ別にすると「手入力の拡張子が優先される」規則が 2 つになるため、
      下記の調停はモードによらず同じ 1 本を通す。個別圧縮のときだけ**名前欄が空でも実行できる**
      ——名前部分が使われない以上「欄を空にする」操作は自然で、そこを弾くと黙って何も起きない。
    - **出力名は選択項目とも、出力名どうしとも衝突しない。** 前者を避けないと `backup.zip` を
      選んだときに宛先が入力自身になり（下記の理由で中身が消える）、後者を避けないと
      `backup.zip` と `backup.txt` を同時に選んだときに両方が `backup~1.zip` になり、
      後のジョブが先に作った書庫を潰す。避け方は既定名と同じ `~N`（`backup~1.zip`,
      `backup~2.zip`）で、判定はファイルシステムの名前規則（`NameEquivalence`）に従う。
    - **チェックの状態は覚えない**（形式・圧縮レベルと違う点）。既定は常にオフである——
      記憶すると、次に「まとめて 1 つ」を作りたい利用者が、名前欄に打った名前が使われないまま
      項目の数だけ書庫を受け取ることになる。
    - ジョブは項目ごとに独立しているため、進捗も履歴に積まれる単位も項目ごとになる
      （圧縮そのものは記録されるだけで[取り消し](#取り消し)はできない。これは単一モードと同じ）。
  - **形式は前回選んだものを覚える**（設定 `last_compress_format`）。既定名は先頭の選択項目から
    拡張子を除いた `<名前>.<前回形式の拡張子>` になる。未設定・未知の値は ZIP へ倒す。
  - **宛先を圧縮対象そのものにはできない。** `backup.7z` を選んで 7z 形式で固めると宛先名が
    その `backup.7z` 自身になりうるが、書き出しは走査より先に宛先を truncate するため、通すと
    入力書庫の中身が消える。既定名は選択項目と衝突する場合に `~1` を挟んで避け（`backup~1.7z`）、
    手入力で同名を指定した場合はジョブを投入せず「圧縮対象と同じ名前は指定できません」の
    トーストで終わる。同名かどうかの判定はファイルシステムの名前規則（`NameEquivalence`）に従う
    ため、Windows ローカルでは `BACKUP.ZIP` と `backup.zip` も同名として扱う。
  - ドロップダウンで形式を変えると、名前欄の拡張子も追従する（名前部分は保たれる）。
    逆に**名前欄へ直接打った拡張子はドロップダウンの選択より優先される**——`backup.7z` と
    打てば、ドロップダウンが ZIP のままでも 7z で作られる。名前が形式を名乗っていないとき
    （`backup.old` や拡張子なし）だけドロップダウンの選択が使われる。
  - **ローカルファイルシステム限定**である。圧縮能力（`CompressibleFileSystem`）を実装しているのは
    ローカルだけで、クラウド・アーカイブ内・検索結果・疑似フォルダーを開いているときは、名前入力
    ダイアログを出す前に「この場所は圧縮に対応していません」のトーストで終わる。
  - 閲覧（ブラウズ）できる書庫形式は上記 7 種類以外にも多数あるが、**読めることと作成・展開できることは
    別**である。対応形式の一覧は [archive_providers.md](../../development/archive_providers.md) を参照。
    なお名前欄で認識される拡張子には、主拡張子の別名（`.tgz` / `.tbz2` / `.txz`）も含まれる。
    `backup.tgz` と打てば TAR + gzip で作られる（作成後の名前は打ったとおり `backup.tgz`）。

#### 展開

- **動作**: 選択された書庫ファイルを展開（解凍）する。**書庫の中を開いている場合は、選んだ
  項目だけを取り出す**（#1364）。
- **詳細**:
  - 展開先の指定ダイアログが表示される。初期値は現在開いているフォルダーである。展開先に検索
    結果・タグの一覧など、実体を持たない合成ビューを入力しても実行できない（#2256）。
  - 対象は**単一選択のときだけ**である。2 件以上選択している場合は何もしない
    （書庫の中から取り出す場合は複数選択できる。下記「[書庫の中から取り出す](#書庫の中から取り出す)」を参照）。
  - **書庫の中身が単一のフォルダーだけなら、その階層を作らずに展開できる**（#1364）。展開先の
    ダイアログにチェックボックスがあり、入れると `dest\src\file.txt` ではなく
    `dest\file.txt` として書き出される。
    - **剥がせるかどうかは書庫が決める。** チェックを入れても、次のいずれかに当てはまる書庫は
      従来どおり展開する。
      - トップレベルのエントリが 2 つ以上ある（＝「単一のフォルダー」ではない）。
      - トップレベルにファイルがある（フォルダー 1 つだけ、ではない）。
      - そのフォルダーの下にエントリが 1 件も無い（空フォルダーを固めただけ。剥がすと
        展開結果が何も残らない）。
      - 先頭のセグメントが平名でない（`..` やドライブ文字）。**剥がすと
        [展開先の外を指すエントリの検査](#展開)を素通りしてしまう**ため、ここは剥がさない。
    - 剥がすかどうかの判定は**書き出しに使うのと同じ名前**で行う。ZIP のエントリ名は
      [`zip_filename_encoding`](configuration.md#13-initial-determination-of-zip_filename_encoding)（および
      [書庫単位の上書き](#書庫の文字コードを指定)）で復号した後の綴りを見るので、日本語の
      フォルダー名でも同じように剥がれる。
    - 剥がしたときも**進捗の分母は書庫内の総エントリ数のまま**で、書き出さないルートの
      エントリぶんも件数は進む。
    - チェックの状態は設定 [`last_extract_skip_single_root`](configuration.md) に記憶され、
      次に展開するときの初期値になる。既定は「作る」（従来の挙動）。
    - **展開先の外を指すエントリの検査は剥がした後の名前に対して働く。** `root/../../x.txt`
      のようなエントリは、剥がして `../../x.txt` になった時点で拒否される。
  - **展開できるのは[圧縮](#圧縮)で作成できるのと同じ 7 形式**である（#1275）。形式は書庫の
    ファイル名から決める——圧縮側と違い、展開側には「この書庫は何か」を名前以外に伝えるものが
    無いためである。判定には主拡張子に加えて閲覧側と同じ**別名拡張子**も使う（`.tgz` / `.tbz2` /
    `.txz`）。
  - **ZIP のエントリ名は閲覧側と同じ復号を通る**（#1283）。UTF-8 フラグが立っていない ZIP の
    名前は設定 [`zip_filename_encoding`](configuration.md#13-initial-determination-of-zip_filename_encoding)
    のコードページで復号するので、Shift-JIS で名前が書かれた書庫でも一覧に出るのと同じ名前で
    ディスクへ書かれる。ディレクトリかどうかの判定と展開先の外の検査も復号後の名前で行う。
    [書庫の文字コードを指定](#書庫の文字コードを指定)で書庫ごとの上書きを設定している場合は、
    展開もその値を使う（一覧と展開が別々の名前になることはない）。
  - **パスワード付きの ZIP / 7z を展開できる**（#1397）。鍵が要る書庫では展開の開始時に
    パスワード入力ダイアログが出て、正しい鍵を入れると展開が進む。間違えると「パスワードが
    違います」を添えて入力し直しになり、キャンセルすると何も展開せずに終わる。
    - **鍵の要否も可否も書き出す前に決まる。** 誤ったパスワードを入れても、展開先には
      **1 バイトも書かれない**（平文エントリが先にある混在 ZIP でも同じ）。判定は形式ごとに違う。
      - ZIP: 中央ディレクトリの暗号化フラグで要否を判定し、可否は暗号化エントリを**末尾まで
        読み捨てて**（AES は認証コード、ZipCrypto は CRC が照合される）確かめる。復号リーダーを
        組めるかだけでは足りない——構築時に見るのは AES で 2 バイト・ZipCrypto で 1 バイトの
        パスワード検証値だけで、誤った鍵をそれぞれ 1/65536・1/256 で受理してしまう。
      - 7z: ブロックのコーダー連鎖で要否を判定し、可否は**中身を最後まで復号して CRC まで
        照合**して確かめる。ヘッダーが平文の 7z は誤った鍵でも書庫を開けてしまい、しかも
        伸長を伴わない格納（`Copy`）では誤鍵の乱数列を読んでもデコーダーが落ちないため、
        途中で打ち切ると誤鍵を成功と誤判定する。代償は暗号化された 7z を復号し直す 1 周ぶん。
        なお **CRC を持たない 7z は誤鍵を検出できない**（照合するものが無い）。
      - どちらの形式でも、検証は**読み取りのたびにキャンセルを見る**。巨大なエントリ 1 件
        （ソリッドなら巨大なブロック）を復号し終えるまでキャンセルが効かない、という状態を
        作らないため。
      - **鍵が既に認証された後の失敗は、パスワードのせいにしない。** ZIP のパスワード検証値を
        通った後や、ヘッダー暗号化 7z を開けた後で内容の照合に失敗するのは、正しい鍵で書庫が
        壊れているケースである。ここで「パスワードが違います」を出すと**同じ正しい鍵を入れ続ける
        限り再入力を促され続ける**ので、「書庫の中身を復元できませんでした。壊れている可能性が
        あります」として終わる。
      - **ヘッダーが平文の 7z は鍵と破損を区別できないので、入力し直しは 1 度まで。** この形式は
        鍵を認証する材料を持たず、誤ったパスワードでも正しいパスワード＋破損でも同じ「復号結果が
        照合を通らない」になる。1 度目は打ち間違いとみて入力し直しになるが、**入れ直した
        パスワードでも同じなら**パスワードの問題ではないと判断して破損として終わる。
      - **復号以前の入出力の失敗（デバイスが外れた・権限が落ちた等）は、その原因のまま出す。**
        パスワードとは無関係なので、入力し直しの対象にしない。判定は失敗の**種別ではなく出所**で
        行う（#2074）——書庫を読む口が自分の失敗を記録し、読み取りが失敗したときにその記録が
        あれば環境側、無ければ復号器（＝書庫の中身）の失敗とみなす。種別の許可リストで環境側を
        当てる形では、NAS（SMB）越しの読み取りで返る「予期しないネットワーク エラー」
        （os error 59）のように分類の無い種別を取りこぼし、「書庫の中身を復元できませんでした」
        と誤診していた。
    - **暗号化されていない書庫では一切訊かない。** 展開は必ず「鍵なし」で試し、鍵が要ると
      分かってから初めて尋ねる。
    - **入れた鍵はそのセッションのあいだ、その書庫について覚えている。** 同じ書庫を続けて
      展開するときも、`archive://` として開いて中を見るときも訊き直さない。設定ファイルへは
      書かないので、アプリを閉じると忘れる。間違った鍵は覚えない。
    - 対応するのは ZIP（ZipCrypto / AES）と 7z。tar 系は形式として暗号化を持たない。
  - **ネットワーク越しの書庫は、一過性のネットワークエラーで読み取りが失敗しても開き直して
    続きから読む**（#2074）。対象は `ERROR_UNEXP_NET_ERR` / `ERROR_NETNAME_DELETED` /
    `ERROR_BAD_NETPATH` 等の接続の瞬断に相当する Win32 エラーで、1 回の読み取りにつき最大 3 回
    （1 秒間隔）。キャンセルされていれば待たずに失敗させ、その失敗は**取り消しとして扱う**
    （入出力エラーのダイアログにはならず、ジョブ履歴も「キャンセル」になる。#2126）。再開しても
    直らなければ、その入出力エラーがそのまま出る。同じ読み口を `archive://` として開く閲覧
    （一覧・プレビュー・書庫の中の書庫への進入）と、圧縮の元ファイルの読み取りも使う
    （#2082 / #2088 / #2089）。**RAR の閲覧だけは例外**で、ライブラリがパスから直接開く
    ため再開されず、瞬断の入出力エラーがそのまま出る（LZH は #2149 で同じ読み口に乗った）。実装側の規則は
    [archive_providers.md の「書庫ファイルの読み口」](../../development/archive_providers.md#reading-archive-files-archivesource)。
  - **展開先がネットワーク越しなら、書き出し側の一過性のネットワークエラーも開き直して続きから
    書く**（#2081）。展開先がネットワークパス（UNC またはネットワークドライブ）のときは出力
    ファイルを**非キャッシュ（`FILE_FLAG_NO_BUFFERING`）の同期書き**で開く。既定のキャッシュ書き
    では `write` の成功がクライアント側のキャッシュへ入ったことしか意味せず、瞬断の後に「どこまで
    相手に届いたか」を知る手段が無い（届いていない区間を穴のまま残して「完全」なファイルを作り
    かねない）。非キャッシュの同期書きなら成功した分は相手が受け取っているので、失敗したら
    開き直して**成功済みの位置へ戻り**、そこから書き直す。対象のエラー・回数・間隔・キャンセル時の
    扱いは読み取り側と同じで、出力ファイルの作成・ディレクトリ作成・末尾の切り詰めにも同じ規則を
    掛ける。開き直した先が成功済みの長さより短ければ（相手が受け取ったはずのデータを失っている）
    再開せず失敗させる。**ローカルの展開先では今までどおりキャッシュ書きで、再開もしない**
    （ローカルディスクはこの種のエラーを返さず、非キャッシュ書きの代償——64 KiB より大きな
    整列した書き込みが要り、実測でキャッシュ書きの 0.6〜0.9 倍の速度——を払う理由が無い）。
    `FILE_FLAG_WRITE_THROUGH` を使わないのは、開発機の NAS で 0.5〜3 MiB/s まで落ちたうえ
    全回失敗したため。
  - **途中で失敗・キャンセルしたときは、書きかけの出力ファイルを消す**（#2074）。切れたファイルは
    見た目が完全なファイルと区別できない。それまでに書き終えたファイルはそのまま残る
    （[ファイルの分割](#ファイルの分割)と同じ規約）。キャンセルは書き出しの途中（64 KiB ごと）でも効く。
    削除自体が一過性のネットワークエラーで失敗したときも、読み取りと同じ規則（最大 3 回・1 秒間隔）で
    やり直す——展開先が NAS なら、書き出しを落とした瞬断が直後の削除にも掛かるため。それでも
    消せなければ警告ログに残して、元の失敗をそのまま出す。
  - **閲覧できるが展開できない形式がある。** `.rar` / `.iso` / `.lzh` / `.cab` / 単体圧縮
    （`.gz` / `.bz2` / `.xz` / `.zst` / `.lz4`）は作成手段が無く、展開コマンドも扱わない。
    実行すると「展開に対応していない形式です」のエラーになる。これらは書庫を `archive://` として
    開き、中身をコピーして取り出す。
  - **展開先の外を指すエントリは書き出さずに飛ばす。** 検査は 2 段で、全形式が同じ経路を通る。
    - **名前の字句検査**: `../` や絶対パス・ドライブ文字を含むエントリ名を拒否する（zip-slip）。
    - **実パスの検査**: 書き込み直前に、既に存在する最も深い親を実パスへ解決し、それが展開先
      （同じく実パスへ解決したもの）の配下に留まることを確かめる。展開先に前から在る
      ジャンクションやシンボリックリンク（例: `dest\link` が `C:\outside` を指す）を辿って
      外へ書くのを防ぐ。名前が `link/victim.txt` なら字句検査は通ってしまうため、字句検査
      だけでは足りない。**リンク先がまだ無いリンク（dangling）も辿らない**——リンクを辿る
      存在判定では「無い」と見えてしまい、書き込みがリンク先に実体を作ってしまうため、
      リンク自体の有無で判定する。展開先そのものがジャンクションでも、その実体の配下なら
      通常どおり展開する。

    どちらで弾いても展開自体はエラーにならず、残りのエントリは通常どおり展開される。
  - **ローカルファイルシステム限定**である。非対応の場所では「この場所は展開に対応していません」の
    トーストで終わる。

##### 書庫の中から取り出す

書庫を仮想フォルダーとして開いている（`archive://`）状態で展開を実行すると、**選んだ項目だけを
取り出す**（#1364）。書庫まるごとの展開とは別の経路で、次の点が違う。

- **複数選択できる。** フォルダーを選べば配下ごと取り出す。
- 展開先の指定ダイアログが**必ず**表示される（2 ペインでも反対ペインへ黙って運ばない）。初期値は
  **書庫ファイルが置かれているフォルダー**——カレントは書庫の中で、ZIP 以外やネストした書庫では読み取り専用であり、そのまま
  確定できる値にならないためである。入れ子の書庫では、実体のある一番外側の書庫の場所まで戻る。
- 実体は通常の[コピー](#コピー)と同じジョブなので、進捗・上書き確認・[取り消し](#取り消し)・
  タグの追随はすべてコピーと同じ規則で動く。
- 「単一フォルダーの階層を作らない」チェックは**出ない**。利用者が項目を名指ししている以上、
  選んだフォルダーを黙って剥がすのは意図に反する。外したい階層があれば、その中へ入って選び直す。
- **`.rar` / `.iso` / `.lzh` / `.cab` / 単体圧縮でも使える。** 書庫まるごとの展開が対応する 7 形式に
  限られるのに対し、こちらは閲覧できる形式ならすべて通る（閲覧側のプロバイダーがそのまま使われる）。
- **入口**: 一覧のコンテキストメニュー「展開...」（書庫の中でだけ現れる）、`U`、
  コマンドパレット（`extract`）。どれも同じコマンド（`IDM_FILE_EXTRACT`）で、対象がどこに
  在るかで動作が分かれる。

#### ファイルの分割

- **動作**: 選択されたファイルを、指定サイズごとの連番ファイルに分ける（#868）。
- **トリガー**: メニューバーの「ツール > ファイルの分割…」、コマンドパレット（`split` / `divide`）。
  **既定のキー割当は持たない**（`[keybindings]` に `split` として割り当てられる）。
- **詳細**:
  - パートの基底名の入力欄と、**分割サイズのドロップダウン**を持つダイアログが表示される。
    作成先は現在開いているフォルダーで、**元のファイルはそのまま残る**（移動ではない）。
  - パート名は **元の名前 + `.001`** である（`report.pdf` → `report.pdf.001`,
    `report.pdf.002`, …）。拡張子を落とさないので、[結合](#ファイルの結合)は `.NNN` を
    剥がすだけで元の名前と拡張子を復元できる。連番は 3 桁ゼロ埋めで、999 を超えると
    `.1000` のように桁が伸びる。
  - **分割サイズはドロップダウンから選んでも手で書いてもよい**（編集可能なコンボ）。プリセットは
    1440 KB（フロッピー）/ 10 MB（メール添付）/ 100 MB / 700 MB（CD-R）/ 2 GB /
    4095 MB（FAT32 上限）。手入力は `10M` / `10MB` / `1.5G` / `1048576`（単位なしはバイト）を
    受け付け、**接頭辞は 1024 進**である（一覧のサイズ表示と同じ尺度）。プリセットの括弧書きは
    読み飛ばされるため、選んだ文字列をそのまま編集して使える。
  - 読めない綴りを指定した場合はジョブを起こさず、「分割サイズを解釈できません」のトーストで終わる。
  - **パートが多くなりすぎる指定は拒否する**。上限は 99,999 個で、`10 MB` のつもりで `10` と
    打ったときのような単位の取り違えを事故にしないための歯止めである。
  - **同じ名前のパートが既にある場合は 1 バイトも書かずに中止する**。上書きすると前回の分割の
    残骸と今回のパートが混ざった連番ができ、結合結果が静かに壊れるためである。
  - **途中で失敗・キャンセルしたときは、作りかけのパートを消す**。半端に残った連番は結合側の
    入力になり得る。元ファイルには触れないので失われるものは無い。
  - 空のファイルも 0 バイトのパートが 1 個できる（結合すれば空のまま戻る）。
  - 対象は**単一ファイルのときだけ**である。複数選択・フォルダー選択では
    「分割するファイルを 1 つ選んでください」のトーストで終わる。
  - **書き込める場所であれば FS を問わない**（ローカル・クラウド・接続型）。読み書きに使うのは
    汎用のストリームだけで、圧縮のような FS 固有の能力を必要としない。アーカイブ内など
    書き込めない場所では「この場所は分割に対応していません」のトーストで終わる。

#### ファイルの結合

- **動作**: [分割](#ファイルの分割)で作られた連番パートを 1 本のファイルに戻す（#868）。
- **トリガー**: メニューバーの「ツール > ファイルの結合…」、コマンドパレット（`join` / `merge` /
  `concat`）。**既定のキー割当は持たない**（`[keybindings]` に `join` として割り当てられる）。
- **詳細**:
  - 出力ファイル名の入力ダイアログが表示される。初期値は選択したパートから `.NNN` を剥がした
    名前で、作成先は現在開いているフォルダーである。
  - 選ぶのは連番のどのパートでもよい。**結合は常に `.001` から始まる**（`.002` を選んでも
    そこから先だけを繋いだ半端なファイルは作らない）。
  - **`.001` から最大番号まで揃っていなければ 1 バイトも書かない**。欠けたところで打ち切ると、
    エラーも出さずに中身が途中までのファイルができるためである。足りないときは「連番の一部が
    見つかりません」として、最初に欠けたパート名を示す。パートと同じ名前のフォルダーがあった
    場合も、読めない実体なので欠番として扱う。
  - **出力名が既に使われている場合は中止する**（結合結果で既存ファイルを潰さない）。分割した
    元のファイルが同じフォルダーに残っている場合は、先に退けるか別の名前を指定する。
  - 途中で失敗・キャンセルしたときは、書きかけの出力ファイルを消す。
  - 連番でない名前を選んだ場合は、ダイアログを開かずに「連番のパート（.001 / .002 …）では
    ありません」のトーストで終わる。
  - 対象 FS の条件は[分割](#ファイルの分割)と同じ。

#### ファイルの実行

- **動作**: アクティブペインでカーソルのある 1 項目を実行する。
- **トリガー**: `X`（ツリーにフォーカスがあっても同じ）、コマンドパレット。メニューバーには
  載せない。
- **詳細**:
  - Windowsの「ファイル名を指定して実行」と同様のコンテキストで、必要に応じて引数を指定して起動する。
  - 対象は**アクティブペインでカーソルのある 1 項目**だけ。チェック済みの複数選択は対象に
    しない（[閲覧](#閲覧)と同じ理由）。ツリーにフォーカスがあるときも対象はアクティブペインの
    カーソル行で、ツリーの選択ノード（常にフォルダー）ではない。
  - カーソル行がフォルダーのときは、[実行とディレクトリ移動](#実行とディレクトリ移動)と同じ
    合流点でその中へ移動する（`..` は「上へ」、書庫は関連付け実行のまま——書庫の中へ入るのは
    活性化側の役目）。
  - **開くアプリはファイル名で上書きできる**（#1358）。`[[open_rules]]` を**上から順に**見て
    最初に一致した行の前置きで起動し、どれにも一致しなければ従来どおり Windows の関連付けへ
    落ちる。**関連付け自体は書き換えない**——この表は上から被せるだけである。パターンの書き方は
    [即時フィルター](#即時フィルター)・[閲覧](#閲覧)と同じで、`;` 区切りの複数マスクを OR で見る
    （`*` / `?` を含まない綴りは部分一致、`m/…/` と書けば正規表現）。詳細は
    [設定仕様の 1.23](configuration.md#123-dispatching-the-apps-to-open-with-open_rules)。
    - **一致した行に 2 つ以上のアプリを書いておくと、どれで開くかのメニューが出る**（#1919）。
      並びは書いた順そのままで、先頭 9 件には数字キーが振られる。`Esc` で閉じれば何も起動
      しない。メニューはアクティブペインの一覧の左上に出る（キーボードからも開くので、
      カーソル位置には出さない）。
    - 振り分けが効くのは**外部プロセスへ OS のパスを渡せる項目だけ**。クラウド・書庫の中・
      疑似 FS・ごみ箱・シェル名前空間では表を引かずに従来経路へ落ちる。候補が 2 つ以上でも
      同じで、渡せない項目にメニューは出ない。
    - **ローカルの `.lnk` は `.lnk` 自身の名前で照合する。** リンク先がフォルダーならペイン内で
      遷移するが（#1054 / #1055）、ファイルを指すローカルのショートカットは `.lnk` 自体をシェルへ
      渡す設計（#1062）で、参照先を取り出して自前で起動すると `.lnk` が持つ**引数・作業ディレクトリ**
      が失われるため。したがって `*.md` の行を書いても `report.md` へのショートカットは関連付けで
      開く（`*.lnk` の行を書けばショートカット自体を振り分けられる）。**リモート FS 上の `.lnk`**
      だけは `.lnk` をシェルへ渡せず参照先を直接実行するので、そのときは**参照先の名前**で照合する。
    - 組み立てたコマンドラインが上限（32,767 文字）を超えるときは、**関連付けへ落とさず**
      トーストで理由を知らせる。落とすと「振り分けを書いたのに既定のアプリで開いた」になり、
      設定が効いていないのと区別が付かない（[閲覧](#閲覧)・[編集](#編集)と同じ規約）。
      候補が 2 つ以上ある行では、この判定は**選んだ後**に候補ごとに行う——並べる前に落とすと
      「登録したはずのアプリがメニューに出ない」という、原因が読み取れない消え方になる。
    - この振り分けは Enter / ダブルクリック / 右クリック「開く」と**同じ 1 か所**（`open_directly`）
      に置いてある。入口ごとに書くと、増えた入口の数だけ取りこぼしが再発する。表を引く関数
      （`launch_by_open_rule`）を呼ぶのは、ここと**リモート FS 上の `.lnk` の参照先を直接実行
      する枝**（上記）の 2 つだけで、判定そのもの（`open_rule_action`）は 1 つ。

#### ターミナルをここで開く

- **動作**: アクティブペインの現在フォルダーを作業ディレクトリとして、ターミナルを開く。
- **トリガー**: `Shift+F4`（#1494。Dolphin の「ツール > ターミナルを開く」に倣った割当で、
  ツリーにフォーカスがあっても同じ動作）、メニューバーの「ツール > ターミナルをここで開く」、
  一覧の余白の右クリックメニュー、コマンドパレット。
- **詳細**:
  - 対象は選択項目ではなく**現在フォルダー**である。何も選択していなくても、`..` にカーソルが
    あっても、開く場所は変わらない。
  - 起動先は Windows Terminal（`wt.exe -d <フォルダー>`）→ PowerShell 7（`pwsh`）→
    Windows PowerShell（`powershell`）の順に試し、最初に起動できたものを使う（先頭を飛ばす条件は
    次項）。Windows Terminal に
    だけフォルダーを引数で渡すのは、それが端末そのものではなく起動役で、作業ディレクトリを
    引き継がず既定プロファイルの開始ディレクトリで開くためである。
  - **Windows の「既定のターミナル アプリ」に従う**（#1503）。利用者が Windows Terminal 以外を
    **明示的に選んでいる**とき（「Windows コンソール ホスト」、および引き渡しに対応した
    サードパーティ端末）は先頭の `wt.exe` を飛ばし、`pwsh` / `powershell` を新しいコンソールで
    起こす。起こしたコンソールをどの端末が受け持つかは OS の**コンソールの引き渡し**が決めるため、
    これで設定どおりの端末が開く。
  - 判定は `HKCU\Console\%%Startup` の `DelegationTerminal` を読んで行う。設定 UI を切り替えながら
    実測した値は「Windows に決定させる」＝`{00000000-…}` / 「Windows コンソール ホスト」＝
    `{B23D10C0-E52E-411E-9D5B-C09FDF709C7D}` / 「Windows ターミナル」＝
    `{E12CFF52-A866-4C77-9A90-F570A7AA2C6B}`。**「Windows に決定させる」と値なし**（引き渡しの
    仕組みが無い Windows 10 など）は端末を選んでいない状態なので、従来どおり `wt.exe` から試す
    ——ここまで OS へ委ねると、設定を一度も触っていない環境の挙動まで変わってしまう。
  - どれも起動できなかった場合はエラートーストで知らせる（無反応にしない）。差し込む製品名は
    **実際に試した候補だけ**にする（`wt.exe` を飛ばしたときに Windows Terminal を探させない）。
  - **ローカル**（UNC 共有を含む）でのみ実行できる。クラウド／アーカイブ／疑似 FS を開いている
    ときはメニューでグレーアウトし、右クリックメニューには項目自体が出ない。ターミナルへ渡せるのは
    OS のファイルシステムパスだけで、これらには対応する実体が無いためである。

#### 管理者としてターミナルをここで開く

- **動作**: [ターミナルをここで開く](#ターミナルをここで開く)と同じ場所を、**管理者として**
  昇格したターミナルで開く（#1360）。
- **トリガー**: メニューバーの「ツール > 管理者としてターミナルを開く」、コマンドパレット。
  既定のキー割当は持たない。
- **詳細**:
  - 対象の決め方・候補の順・「既定のターミナル アプリ」への追従は通常版と**同じ**
    （実装も候補表と判定を共有している）。違うのは `runas` verb で起こすことだけである。
  - 昇格は `CreateProcessW` では起こせない（AppInfo サービスが仲介する）ため、この経路だけ
    `ShellExecuteExW` を使う。UAC の同意ダイアログは OS が出す。
  - **同意しなかったときは何もしない**（通知も出さない）。利用者が自分で断った操作であり、
    Explorer も同じく無言で終わる。
  - **同意しなかった場合に次の候補へ進まない**。ここを通り抜けると、「いいえ」を押すたびに
    次の候補の同意ダイアログが出る。フォールバックを続けてよいのは失敗の理由が
    「その候補が居ない」（`ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND` /
    `ERROR_NO_ASSOCIATION`）のときだけで、**分からない失敗は打ち切る側に倒す**。
    実測値は、実在しない実行ファイルが `2`（`ERROR_FILE_NOT_FOUND`。**同意ダイアログは出ない**）、
    UAC の「いいえ」が `1223`（`ERROR_CANCELLED`）。
  - **起動する実行ファイルは、現在ディレクトリを見ずに絶対パスへ解決してから渡す**。
    裸の実行ファイル名は現在ディレクトリを含む探索順で解決されるため、そこに同名の exe を
    置かれると**利用者が意図した端末のつもりで別のバイナリへ UAC の同意を与える**。
    探索するのはシステムディレクトリ → Windows ディレクトリ → `PATH` の**絶対パスの
    エントリだけ**で、相対エントリ（`.` / `bin` / `\tools`）は落とす。
    通常版の[ターミナル](#ターミナルをここで開く)と[エクスプローラー](#エクスプローラーで開く)も
    同じ解決を通す（`CreateProcessW` も同様に現在ディレクトリを探索するため）。
    - この開発機で同名 exe を現在ディレクトリと `lpDirectory` の両方へ置いて測った限りでは
      **3 候補とも本物が起動した**（`pwsh` / `powershell` は `App Paths` の登録が先に効き、
      `wt.exe` はアプリ実行エイリアスのため）。ただし**その保護は名前ごとにも環境ごとにも
      違う仕組みで、こちらが制御できない**——`App Paths` を持たない配置の `pwsh.exe` は
      ファイルシステム探索へ落ちる。昇格を伴う起動で非保証の挙動には頼らない。
  - **解決しただけでは足りない。昇格に使う前に、その実体を非管理者が差し替えられないことを
    DACL で確かめる**（差し替えられるなら次の候補へ送る）。**絶対パスは信頼境界にならない**——
    `PATH` には利用者が書き換えられるディレクトリが普通に載っている。実測:
    - `wt.exe` は**ユーザー PATH にしか無く**、実体は `%LOCALAPPDATA%\Microsoft\WindowsApps`＝
      **本人が FullControl** を持つ場所。したがってこの開発機では
      **管理者ターミナルは `wt.exe` を使わず `pwsh` になる**（通常版は従来どおり `wt.exe`）。
    - 「マシン PATH（`HKLM`）なら安全」も成立しない——この機のマシン PATH には
      `C:\home\bin\nodejs` と `C:\Users\<user>\AppData\Local\nvm` が入っていた。**どの
      レジストリ由来かでは決められない。**
    - 判定は対象ファイルとルートまでの全ての親を見る。信頼する主体は Administrators /
      LocalSystem / TrustedInstaller だけ。**途中のディレクトリと末端のファイルで見る権限は
      分ける**——`C:\` の既定 ACL は `Authenticated Users` に「フォルダーの作成」を与えており、
      これを危険に数えると**配下のあらゆるパスが信頼できなくなる**（実際、最初の実装は
      System32 まで弾いた）。ディレクトリで見るのは「その要素を消せるか」と「子を消せるか」
      （`FILE_DELETE_CHILD`）。
    - **DACL だけでなく所有者も見る**。所有者は DACL に何が書いてあっても暗黙の `WRITE_DAC` を
      持つので、DACL しか見ないと次の手で抜けられる——自分が所有するディレクトリと exe の
      DACL を「Administrators だけ」に見えるよう書き換えておけば検査を通過でき、起動の直前に
      所有者権限で DACL を戻して中身を差し替えられる。所有者が信頼できる主体でなければ、
      DACL がどれだけ綺麗でも信頼しない。
    - 限界として **TOCTOU は残る**（判定と起動の間の差し替え）。ただし攻撃者はその時点で
      既にそのユーザー権限を持つ必要があり、「書ける場所は最初から使わない」ことで仕込みの
      置き場所そのものを潰している。
    - **非昇格の経路には適用しない**。同じユーザー権限で動くものが差し替わるだけで、権限の
      昇格にならないため。
    - 信頼できずに全候補が尽きたときは、「インストールされているか確認してください」ではなく
      **専用の文言**で知らせる（実体は在ったのに使わなかったので、未インストールの調査へ
      送ってはいけない）。
  - `wt.exe` はアプリ実行エイリアスだが `runas` でも解決され、作業ディレクトリも届く（実測）。
  - **既に昇格した Windows Terminal が動いていると、2 回目以降は同意を求めずそこへ載る**
    （`wt.exe` が既存の昇格インスタンスへ引き渡すため）。本アプリの分岐とは無関係の
    Windows Terminal の挙動だが、キャンセルの検証をするときは先に昇格 WT が居ないことを
    確かめないと**測れていない緑**になる。
  - 昇格そのものに失敗した場合（グループポリシーで禁止されている等）は、理由を添えた
    専用のエラートーストで知らせる。通常版と同じ「インストールされているか確認してください」は
    使わない——未インストールではない失敗にこの文言を出すと、存在しない原因の調査へ送ってしまう。
    全候補が「居ない」で尽きたときだけ、あちらと同じ文言へ合流する。
  - 有効条件は通常版と同じ（ローカルのみ）。「昇格できるか」は押してみるまで分からない
    （UAC の可否はポリシーでも変わる）ため、先読みしてグレーアウトはしない。
  - **一覧の余白の右クリックメニューには出さない**。Explorer の余白メニューにも無く、UAC を
    伴う操作を右クリック直下の常設項目にすると誤操作の代償が大きい。

#### エクスプローラーで開く

- **動作**: アクティブペインの現在フォルダーを、Windows のエクスプローラーで開く（#1360）。
- **トリガー**: メニューバーの「ツール > エクスプローラーで開く」、一覧の余白の右クリック
  メニュー、コマンドパレット。既定のキー割当は持たない。
- **詳細**:
  - 対象は選択項目ではなく**現在フォルダー**である（ターミナルと同じ）。
  - `explorer.exe <フォルダー>` を起こすだけで、昇格はしない。
  - フォルダーは必ず引用符で囲んで渡す。`explorer.exe` は受け取った文字列を
    `CommandLineToArgvW` の規則で解き、さらにカンマを引数の区切りに使う（`/select,<パス>`）ため、
    裸で渡すと `,` を含むフォルダー名が途中で切られて別の場所が開く。**実測**では、
    `a,b` と `a` を両方作って同じ形で渡すと、引用したほうは `a,b` を、引用しないほうは `a` を
    開いた。起動自体は成功するので、**引用しない実装でも一見動いてしまう**。
  - **「管理者でエクスプローラーを開く」は提供しない**。`ShellExecuteExW` に `runas` で
    `explorer.exe` を渡すと**成功を返す**が、開いた窓の持ち主は非昇格の `explorer.exe` だった
    （実測。非昇格プロセスから `OpenProcess` できた）。シェルが常駐プロセスへ引き渡すためで、
    昇格したウィンドウは得られない。「押せるのに効かない」コマンドになるので載せない。
  - 作業ディレクトリ（`lpCurrentDirectory`）は渡さない。渡すと起動したプロセスがそのフォルダーを
    掴み、削除や改名が弾かれる。
  - `explorer.exe` は起動するとすぐ終了し、表示は常駐しているシェルのプロセスが引き受ける。
    したがって検出できるのは「`explorer.exe` を起こせたか」までで、ウィンドウが出たかどうかは
    追えない。
  - **ローカル**（UNC 共有を含む）でのみ実行できる。条件と挙動は
    [ターミナルをここで開く](#ターミナルをここで開く)と同じである。

#### ユーザーコマンド

- **動作**: 設定に登録した外部コマンドをポップアップ（ランチャー）に並べ、選んだものを
  選択状態から作った引数で起動する。
- **トリガー**: `Ctrl+U`、メニューバーの「ツール > ユーザーコマンド…」、コマンドパレット。
  個々の登録は `alias` を書けばコマンドパレット・`[keybindings]`・アドレス欄からも直接起動でき
  （#1344 / #1538）、`context_menus` を書けば一覧（#1440）・フォルダーツリー（#1735）・
  タブ（#1734）の右クリックメニューにも並ぶ。
- **詳細**:
  - 登録は設定ダイアログの「外部アプリ > ユーザーコマンド」、または `config.toml` の
    `[[user_commands]]`（[設定仕様 1.7](configuration.md#17-user-defined-external-commands-user_commands)）。
    1 件が表示名・エイリアス・実行ファイル・引数テンプレート・作業ディレクトリ・掲載を絞る
    ファイル名パターン・右クリックメニューのスコープを持つ。
  - **個々の登録はメニューバーに並べない**。メニューバーは起動時に 1 度だけ組み立てるため、
    設定で足したコマンドが次回起動まで出てこない。ポップアップと右クリックメニューは開くたびに
    組むので、この陳腐化が構造的に起きない。
  - **右クリックメニューへの掲載はオプトイン**（#1440 / #1735 / #1734）。`context_menus` に
    `"item"`（一覧の項目の上）/ `"background"`（一覧の余白）/ `"tree"`（フォルダーツリー）/
    `"tab"`（タブ）を書いた登録だけが、そのメニューの末尾へフラットに並ぶ。
    サブメニューへ畳まないのは、1 クリックで届くことがランチャー（`Ctrl+U`）との違いだから。
    項目 id はランチャーと同じ動的帯を使う。
  - **帯 id は「表示した並びの位置」で、`config.user_commands()` での位置ではない**
    （#1440 / #1358 / PR #1923）。以前は後者だったが、`patterns` の絞り込みが入ると 2 つが
    ずれる——しかも**上限（64 件）の判定が絞り込みより先に効く**ため、条件に合う登録が上限より
    後ろにあると、`Ctrl+U` は「実行できる項目が 1 つも無いポップアップ」になり、右クリック
    メニューは同じ登録を黙って落としていた。**絞り込んでから上限を当て**、id は残った並びの
    位置にする（タグ帯 #1317 と同じ作法）。
  - **起動対象は「メニューを並べたときの並びそのもの」から決める。** 選択後に `config.toml` を
    読み直すと、メニューを開いている隙に外部エディターで登録が並べ替えられた場合に**利用者が
    見てクリックした名前とは別の外部プロセスが起動する**（id が有効な範囲に収まっている限り
    範囲検査でも防げない）。そのためこの帯は `WM_COMMAND` へ流さない——`WM_COMMAND` は id しか
    運べず、受信側は設定を読み直すしかないためである。ポップアップは選ばれた id を同期に返すので、
    `popup_host::with_state` の `PopupRequest::with_data`（#1725 で入った「閉じた後まで持ち越す
    値」の枠）へ `MenuEntries`（並べた登録そのもの）を載せ、`entry_for_command_id` → `run_entry`
    と解決する。**「同じスナップショットを渡す」という呼び出し側の約束事は型が持つ**ので、
    渡し違えようがない。`[keybindings]` の名指し（[ユーザー定義コマンド](#ユーザー定義コマンド1344)）が
    `WM_COMMAND` を通れるのは、運ぶのが index ではなく**エイリアスの slot** で、並べ替えても
    同じ登録を指すからである。
  - **候補を並べる場所は `patterns` で絞れる**（#1358）。書いた登録は対象のファイル名に一致した
    ときだけランチャーと右クリックメニューに並び、書かない登録は従来どおり常に並ぶ。対象は
    `Ctrl+U` と一覧の右クリックがカーソル行 / 押した行、ツリーの右クリックが押したノード、
    タブの右クリックが押したタブのフォルダー名。
    **対象が決まらない場所（一覧の余白）では、`patterns` を書いた登録は出ない。**
    - **これは上の「掲載時には起動できるかを見ない」の例外ではない。** あちらは非ローカルや値
      欠けという**環境側の**事情で、こちらは利用者が「この名前のときだけ出す」と明示的に書いた
      条件である。
    - **エイリアス・`[keybindings]`・アドレス欄からの名指し起動は絞り込まない。** 利用者がその
      登録を名指ししている以上、対象の名前で黙って無反応にするほうが説明が付かない。
    - **項目 id は絞り込んだ後の表示順（slot）で振り、解決も同じ並びへ戻す**（上の帯の項を参照）。
      絞り込みの前に上限を当てると、条件に合う登録が上限より後ろにあるときに到達できなくなる。
  - **候補を並べる場所は `when` でも絞れる**（#1736）。書いた登録は対象が条件
    （`ItemCondition` の検索トークン文法、`type:image` / `size:>1MB` / `attr:hidden` /
    `after:` / 名前マスクなど）に一致したときだけランチャーと右クリックメニューに並ぶ。
    `patterns`（対象のファイル名）とは別欄で、両方書いた登録は **AND**（両方に一致したときだけ
    並ぶ）。
    - 一覧の右クリックとランチャー（`Ctrl+U`）は、**`$MF` と同じ選択集合**（チェック項目、
      未チェックならカーソル行）の**全項目が一致したときだけ**出る。1 件でも不一致なら出ない。
    - ツリー・タブの右クリックは、押したノード／タブのフォルダーを**名前とフォルダーとして**
      照合する。size / 日付 / 属性のように読むのにファイルシステムへの追加アクセスが要る条件を
      含む `when` は、ツリー・タブには出さない（`patterns` と同じ、名前だけで決まる絞り込みの
      範囲に留める）。種類は**常にフォルダー**として見るので、書庫のルートを開いたタブ
      （名前は `a.zip`）でも `type:archive` には一致しない（名前マスク `*.zip` なら一致する）。
    - 対象が決まらない場所（一覧の余白）では、`when` を書いた登録は出ない（`patterns` と同じ）。
    - 設定ダイアログは、値を読めないトークン（`size:big` / `after:tomorrow` など。検索トークンの
      パーサーは黙って捨てるので、保存すると意図より広い条件になる）を含む `when` を拒否し、
      下の落とすトークンを含む `when` は確認のうえで保存する。
    - メタデータ条件（`width:` / `taken:` / `artist:` など、#2578）は落とさず
      （`ItemCondition::parse_for_listing`）、一覧モデルが**既に走査済みの値**
      （`SortKey.metadata`。メタデータでの並べ替え・グループ化・即時フィルター、またはメタデータ条件の
      タグ自動付与ルールで走査されたもの）で評価する。メニューを開くたびに全件を読むことはしない
      ので、ここからは走査を起こさない。未走査・値なしの項目は満たすと確かめられず不一致——その
      登録は出ない（ツリー・タブの「場所」はフォルダーなので常に不一致）。
    - `content:` / `empty:` / `tag:` / `in:` / `exclude:` は `ItemCondition::parse_for_listing` が
      読めずに落とす（`dropped`）。これらのトークンしか書いていない（落とした結果が空になる）ときは
      絞り込みなしとして扱う——書いたのに何も出ない事故より、意図しない条件が効かず常に出る
      事故のほうが実害が小さい。
    - **エイリアス・`[keybindings]`・アドレス欄からの名指し起動は絞り込まない**（`patterns` と
      同じ理由）。
  - 掲載時には**起動できるかを見ない**。非ローカル・マクロの値欠けは実行時のトーストが理由を
    言う（判定は下の「起動しない条件」1 か所のまま）。利用者が明示的にそのメニューへ出すと
    書いた登録を黙って消すと、「設定したのに出ない」になる。
  - 引数テンプレートには次のマクロが書ける。`$$` は `$` そのもので、未知の綴り
    （`$JAVA_HOME` など）はリテラルとして外部ツールへ渡る。綴りの大文字小文字は区別しない。

    | マクロ | 差し込まれる値 |
    | --- | --- |
    | `$F` | カーソル項目のフルパス |
    | `$N` | カーソル項目の名前（拡張子込み） |
    | `$D` | アクティブペインのカレントフォルダー |
    | `$MF` | チェック項目すべて（未チェックならカーソル項目）。**件数ぶんの引数**へ広がる |
    | `$O` | 逆ペインのカレントフォルダー |
    | `$OF` | 逆ペインのカーソル項目のフルパス（#1537） |
    | `$OC` | 逆ペインのカーソル項目の名前（拡張子込み） |
    | `$OX` | 逆ペインのカーソル項目の拡張子を除いた名前。拡張子は最後の `.` 以降で、先頭ドットのみ（`.gitignore`）・末尾ドットは拡張子扱いしない（一括リネームの `split_stem_ext` と同じ規則）。フォルダーにも同じ規則を当てる |
    | `$MO` | 逆ペインのチェック項目すべて（未チェックならカーソル項目）。`$MF` の逆ペイン版 |
    | `$I` | 起動直前に入力ダイアログで尋ねた文字列（1 引数として引用） |
    | `$~` | NextFiler の実行ファイルがあるフォルダー |

    - 綴りの照合は最長一致で、直後が識別子の続き（ASCII 英数字か `_`）なら一致しない。`$O` と
      `$OF` は接頭辞が重なるが、`$OF` は `$OF` として、`$O F` は `$O` + ` F` として読む。
    - 逆ペインの項目（`$OF` / `$OC` / `$OX` / `$MO`）は 2 ペイン表示で、逆ペインがローカルの
      実体を開いているときだけ値を持つ。`$O` がフォルダーとしての可否（`local_physical_dest_ok`）
      で、こちらが項目としての可否（`local_physical_source_ok`）なのは、アクティブ側の `$D` と
      `$F` の使い分けと同じである。`..` は対象にしない。
    - **`$I` は値を選択状態から取らない**ので、下の「起動しない条件」の値欠けの判定から外す
      （外さないと `$I` の登録が常に止まる）。起動を確定させた後に入力ダイアログを出し、
      初期値はカーソル項目の名前（無ければ空）。テンプレートに何度書いても、`per_item` でも
      **尋ねるのは 1 回**で、全起動へ同じ値を配る。キャンセルなら何も起動せずトーストも出さない。
      空のまま OK した場合は値欠けとして止める（空の引数を渡すと外部ツールが別の対象で動く）。
      件数の確認（下の `confirm_threshold`）が要る登録では、**入力を先に**訊く——入力を
      キャンセルした利用者に件数を訊いても意味がない。
    - `$~` の綴りが `$` + 記号なのはだいなファイラーに倣ったもの。`~` は識別子の続きでないので
      `--config=$~\tools.ini` のように続けて書ける。
    - **マクロが効くのは引数テンプレートと作業ディレクトリだけ**で、実行ファイルの欄は環境変数
      （下）しか展開しない。実行ファイルに `$~\tools\x.exe` と書いてもそのまま渡り、起動に
      失敗する。
  - **`%NAME%` は環境変数に展開する**（#1537）。展開するのは引数テンプレートの**リテラル部分**・
    作業ディレクトリ・実行ファイルで、マクロで差し込んだ値（パス）には掛けない——ファイル名に
    `%` を含むパスを壊さないため。展開結果は引用しない（空白を含みうるなら利用者が
    `"%NAME%"` と囲む）。
    - 未定義の変数は `%NAME%` のまま渡す（cmd と同じ）。
    - `NAME` は `%` を含まない空でない文字列で、**空白と `$` を含むものは環境変数とみなさない**。
      その `%` は 1 文字のリテラルとして通し、次の `%` から読み直す——`50% %PATH%` で PATH を
      拾い、`%$F%` の `$F` をマクロとして生かすため。対の無い `%`（`100%`）もリテラルで、`%%` に
      エスケープの意味は無い。

  - **`per_item` を書いた登録は、チェック項目 1 件ごとに 1 回ずつ起動する**（#1345）。各回の
    `$F` / `$N` / `$MF` はその 1 件だけを指し、`$D` / `$O` は据え置く（逆ペインの項目
    `$OF` / `$OC` / `$OX` / `$MO`・`$I`・`$~` も据え置き、反復の判定にも数えない）。
    1 ファイル = 1 プロセスを
    前提とする外部ツール（変換・アップロード系）へ渡すためのもので、`$MF` の「1 プロセスへ
    全件」とは渡し方が違う。既定は書いていない状態＝**1 回だけ**である——既定で反復させると、
    `$MF` を書いた既存の登録が設定を触っていない環境で黙って N プロセスを起こす。
    - **反復するのは項目に紐づくマクロ（`$F` / `$N` / `$MF`）を使っている登録だけ**である。
      `$D` しか使わない登録を N 回起こしても、どの起動もその項目と無関係で、同じ引数の
      プロセスが N 個並ぶだけになる（外部ツール側は成功するので、事故に見えない形の事故に
      なる）。判定の材料はチェックの件数ではなく**テンプレートが何を指しているか**で、これは
      下の「起動しない条件」が「実際に使っているマクロ」だけを見るのと同じ規則である。
    - 対象は `$MF` と同じ集合（`Pane::get_selected_file_items` 由来）なので、未チェックなら
      カーソル行 1 件へ落ち、`..` は除かれる。**対象が空のときは 0 回起動して成功、にはしない**
      ——値が無いことは下の「起動しない条件」の値欠けであって、静かに何もしない状態ではない。
    - 起動順は**マーク順**（＝一覧の並び）。**「直列」なのは起動の順序だけで、前のプロセスの
      終了は待たない**。待つと UI スレッドが外部ツールの実行時間ぶん止まる（`CreateProcessW`
      は起動したら戻る）。完了を待って次を起こす形は #1536（内蔵コマンドの列挙）の領分で、
      ジョブ完了イベントを列の駆動に使えるようにしてから決める。
    - 途中の 1 件が起動できなくても**残りは続ける**。利用者が求めたのは「この並びに対して
      実行すること」で、諦める判断はこちらのものではない（[編集](#編集)の複数起動と同じ）。
      トーストで知らせるのは**最初の失敗だけ**——1 本しか出ないので、N 件ぶん積むと画面が
      埋まって最初の理由が読めなくなる。
    - **ツリーの右クリックから起動したときは対象がノード 1 件**なので、起動も 1 回である。
      ここで一覧のチェック集合を見に行くと、押していないフォルダーの中身に対して N 回起動する
      （#1103 / #1113 と同型）。
    - 起動が `[user_command] confirm_threshold`（既定 10 回、`0` で無効）**以上**になるなら、
      起こす前に確認ダイアログを出す（#1345 / #1371）。数えるのは**起動回数**で、対象の件数
      ではない——`$MF` は件数が伸びてもプロセスは 1 つなので訊かない（#1371 で「趣旨が違うので
      別 Issue」と判断済み）。確認は `&mut WindowState` を握ったまま開けないので、
      `AppMessage`（`ModalDialogKind::UserCommandPrompt`）を投函してから訊く（#1957）。
      `$I` の入力ダイアログも同じ投函に載り、入力 → 件数確認の順に訊く（#1537）。

  - **ツリーの右クリックから起動したときだけ、対象が一覧ではなくツリーのノードになる**
    （#1735）。表の「カーソル項目」「アクティブペインのカレント」がどちらもそのノードを指す。

    | マクロ | ツリーから起動したときの値 |
    | --- | --- |
    | `$F` | 右クリックしたノードのフルパス |
    | `$N` | そのノードの名前。ドライブルート（`C:\`）や UNC 共有のルートは `file_name()` が無いので**接頭辞**（`C:` / `\\server\share`）を使う |
    | `$D` | **そのノード自身**（親フォルダーではない） |
    | `$MF` | そのノード 1 件 |
    | `$O` | 逆ペインのカレントフォルダー（一覧起点と同じ） |
    | `$OF` / `$OC` / `$OX` / `$MO` | 逆ペインの一覧の項目（一覧起点と同じ。#1537） |

    ノードは「項目」であると同時に「場所」で、中身を覗いている容れ物が別にあるわけではない
    ので `$F` と `$D` が一致する。`$D` を親フォルダーにすると、**利用者が押していないフォルダー**
    が対象になり、[操作の対象](#操作の対象)が避けている取り違え（#1103 / #1113）と同じ形になる。
    `$MF` をノード 1 件に落とすのは、一覧側の「未チェックならカーソル行 1 件」と同じ規則の
    適用である（値なしにすると `$MF` を書いた登録だけツリーで黙って動かない）。
    どのノードかは**ツリーの選択ノード**で決まる（[操作の対象](#操作の対象)と同じ規則）。
    行の上での右クリックは `WM_RBUTTONDOWN` がその行を単独選択済みなので押した行と一致するが、
    余白の右クリックでは選択が動かないため、そのときは選択中のノードが対象になる
    （「新しいタブで開く」#1418 と同じ）。
  - ツリーのノードのうち、**セクション見出し**（`pinned://` / `drives://` / `cloud://`）・
    クラウドの合成ルート・クラウド上のフォルダー・アーカイブの中・ごみ箱では、`$F` / `$N` /
    `$D` / `$MF` に値を供給しない（外部プロセスへ渡せる OS のパスが無いため）。マクロを使う
    登録は下の「起動しない条件」の**ローカル限定**で止まる。掲載自体は止めない。
  - **引用は NextFiler が行う**。実行ファイルも差し込むパスも 1 引数として囲まれるので、
    テンプレートに `"` を書く必要はない（書くと二重引用になる）。リテラル部分は囲まないため
    `--input=$F` のような綴りは壊れない。作業ディレクトリは 1 引数として解釈される場所では
    ないので囲まない。
  - `..` にカーソルがあるときは `$F` / `$N` / `$MF` の対象にしない。`..` の項目が持つパスは
    親フォルダー自身で、通すと外部ツールが親フォルダーに対して動くため（[複製](#複製) /
    [プロパティ表示](#プロパティ表示)と同じ扱い）。
  - 起動は `CreateProcessW` を直接呼ぶ（[閲覧](#閲覧)と同じ理由）。対応するのは実行イメージ
    （`.exe` / `.com`）で、「参照…」のフィルターにも `.bat` / `.cmd` は載せない。
  - 次の場合は起動せず、理由をトーストで知らせる（無反応にはしない）。
    - 登録が 1 件も無い（ポップアップも出さない）
    - 登録はあるが、`patterns` / `when` のいずれかに一致しない（#1358 / #1736）。**「登録が無い」
      とは別の文言**にする——絞り込みを書いている利用者に「登録されていません」と出すのは事実と
      違い、直しに行く先（登録を足すのか、`patterns` / `when` を直すのか）も変わる
    - **マクロを使う登録**で、対象がローカルの実体でない（クラウド／アーカイブ／疑似 FS／
      ごみ箱）。マクロを使わない登録（アプリを起動するだけ）はどこを開いていても実行できる
    - 使っているマクロの値が今の状態から取れない（1 ペイン表示で `$O` を使う等）。空文字列で
      埋めて起動すると、外部ツールは引数不足ではなく**別の対象**に対して動いてしまう
    - 上の 2 つのどちらにするかは、**足りないマクロが値を取る側ごと**に決める（#2396）。
      `$F` / `$N` / `$D` / `$MF` は起点（アクティブペイン・押したノードやタブ）、`$O` 系・`$MO`
      は逆ペインを見て、その側がローカルの実体を開いていなければ前者（場所を移せば解決する）、
      開いていれば後者（どのマクロが埋まらなかったかを示す）。1 ペイン表示で逆ペインが無いのは
      ペイン構成の問題なので後者。足りないマクロの側が混ざるときは、書いた場所（引数／作業
      ディレクトリ）の順に依らず前者を優先する
    - 作業ディレクトリの `$MF` / `$MO` が**実際に 2 件以上の項目を指している**（#2395）。
      作業ディレクトリは 1 つのパスしか受け取れず、連結すると存在しないパスになる。
      保存時には拒否しない——`$MF` はチェック 1 件以下・`per_item` の各回・ツリーやタブからの
      起動で、`$MO` は逆ペインのチェックが 1 件以下のときに 1 件に落ち、「チェックした
      フォルダーで起動する」登録として正当に使えるため（`$MO` は `per_item` で割られず、
      ツリーやタブから起動しても逆ペインのチェック全件を指す）。判定は
      `per_item` で割った**後**の各回で行い、入力（`$I`）や件数の確認より前に止める
    - 実行ファイルを起動できなかった（登録の打ち間違い）
  - **掲載する登録**が帯の上限（64 件）を超える分はポップアップに載せず、載せなかった件数を
    その場に出す。数えるのは絞り込みを通った登録だけで、一致しなかった登録は「載りきらなかった」
    に数えない（出るはずのないものが隠れていると読めるため）。

#### タグを付ける

- **動作**: 登録済みのファイルタグ（[tags.md](../ui/tags.md)）をポップアップに並べ、選んだタグを
  選択項目へトグルする。**先頭 9 件には数字キー 1〜9** が振ってあり、押した時点で確定して閉じる。
- **トリガー**: コマンドパレット（`tag-items`）と `[keybindings]`。**既定キーは持たない**
  （[キーバインド § 割り当てる前に](keyboard.md#before-assigning) の原則 1）。項目を右クリック →
  「タグ」サブメニューが常設の入口で、そちらにも同じ番号が付く。
- **詳細**:
  - 対象・トグルの意味・チェックの立ち方は右クリックの「タグ」サブメニューとまったく同じ
    （「選択の全部に付いていれば外す、そうでなければ全部に付ける」。[tags.md § 付与 / 解除](../ui/tags.md#assigning--removing)）。
    ポップアップは**同じタグ帯 id を組み立てるだけ**で、判断は `TagController::handle_toggle_tag`
    1 か所に残る。
  - **並び順 index を載せた帯を `WM_COMMAND` へ流してよい**のがユーザーコマンド（#1440）との
    違いである。受信側が引き直すのはメモリ上のタグ一覧（`TagController::tags`）で、転送は
    `popup_host::forward_as_command` の**同期送信**——閉じてから捌かれるまでにメッセージが
    1 通も挟まらないので、並べたときと同じ一覧になる。ユーザーコマンドが流せないのは、
    受信側が `config.toml` を**読み直す**しかないためだった（そちらは #1358 / PR #1923 で
    `MenuEntries` を持ち回る形になり、id の基準も表示順の slot へ揃っている）。
  - 出す位置はアクティブペインの一覧の左上（ユーザーコマンドのランチャーと同じ
    `popup_host::active_list_anchor`）。キーとパレットから開くので、マウスカーソル位置に出すと
    別モニターに開きうる。
  - 番号を振るのは**先頭 9 件だけ**。`10` は 1 打鍵目が `1` と区別できず、1 件目と取り合いに
    なる。10 件目以降のアクセラレータは従来どおりタグ名の先頭文字になる。
  - タグ名の中の `&` は `&&` へ逃がす。逃がさないと名前の一部が画面から消え、消えた文字が
    アクセラレータを奪う。
  - 定義済みタグが 0 件でも開く（「タグの管理...」が同じポップアップにあるので、そこから作れる）。
  - 次の場合は開かず、理由をトーストで知らせる。右クリックのサブメニューは条件が揃わなければ
    **出ない**ので理由が要らないが、キーとパレットからはいつでも起動でき、黙って何も起きないと
    「効かないキー」に見える。
    - `[tags] enabled = false`（利用者自身のオプトアウト）
    - ごみ箱の中（今のパスに付けても復元後には残らない）
    - 選択が無い、または同一性キーを作れない場所の項目しか選ばれていない

#### タグをすべて外す

- **動作**: 選択項目に付いているタグを一括で外す。1 つも付いていなければ何も起きない。
- **トリガー**: 右クリック →「タグ」→「すべてのタグを外す」、上のポップアップ、コマンドパレット
  （`clear-tags`）。**既定キーは持たない**。
- **詳細**:
  - 対象はタグ帯のトグルと同じ「アクティブペインの選択」で、[起動しない条件](#タグを付ける)も
    同じ。
  - **確認は挟まず、Undo 履歴にも積まない。** 付け外しと同じくタグ付与そのものの編集で、
    ファイル操作の厳密逆順に混ぜる種類の変更ではない（[tags.md § 付与 / 解除](../ui/tags.md#assigning--removing)）。
    同じ操作を繰り返せば付け直せる。実体が見つからない付与の掃除
    （[tags.md § 移動 / リネームへの追従](../ui/tags.md#following-moves--renames-1319)）が確認を挟むのは、
    落ちる対象が画面に見えていないからで、こちらは選択そのものが対象である。
  - メニュー項目の有効 / 無効は「選択のどれか 1 つでもタグが付いているか」で決める。判定は
    ポップアップと右クリックのサブメニューで**同じ関数**を通す（片方だけ押せる状態を作らない）。

#### 新しい一時タグにまとめる

- **動作**: 選択項目を新しい**一時タグ**（使い捨ての作業セット）に付け、名前と件数をトーストで
  知らせる。一時タグは `tags.toml` に保存されず、アプリの終了で消える
  （[tags.md § 一時タグ](../ui/tags.md#temporary-tags-1769)）。
- **トリガー**: 右クリック →「タグ」→「新しい一時タグにまとめる」、[クイック付与ポップアップ](#タグを付ける)、
  コマンドパレット（`new-temporary-tag`）。**既定キーは持たない**。
- **詳細**:
  - 名前は自動採番（`作業セット 1` …）で、色はグレー。改名・色変更・通常タグへの昇格は
    「タグの管理...」で行う（「一時タグ」チェックを外して「更新」）。
  - 対象と[起動しない条件](#タグを付ける)はタグ帯のトグルと同じ。
  - ツリーの「タグ」節やメニューでは名前に「（一時）」が付く。

#### ファイルの検証

- **動作**: 選択したファイルの MD5 / SHA-1 / SHA-256 とデジタル署名（Authenticode）を検証して
  一覧表示し、配布元が公開しているハッシュを貼り付けて一致を判定する。
- **トリガー**: メニューバーの「ツール > ファイルの検証…」、コマンドパレット。既定のキー割当は
  持たない。
- **詳細**:
  - 対象は選択中の**ファイル**である。フォルダーと `..` は落とす（フォルダーを通すと配下の再帰
    ハッシュという別の機能になるため）。ファイルが 1 つも選ばれていなければトーストで知らせ、
    計算は始めない。
  - 計算は `JobManager` の Concurrent レーンで走り、進捗ダイアログでキャンセルできる。転送速度と
    残り時間も出る（全対象のサイズを先に合計できるため）。
  - **ローカルに限らない**。読み取りストリームを開ける FS（ローカル / アーカイブ内 / クラウド /
    SFTP / FTP / WebDAV）はすべて対象で、ダウンロードせずにクラウド上のファイルを検証したり、
    ZIP を展開せずに中のファイルのハッシュを取ったりできる。
  - 3 種類は**ストリームを 1 回読むだけで同時に計算する**。3 回読み直すとネットワーク越しの FS で
    転送量が 3 倍になるためである。
  - 1 件が読めなくても（権限・ロック・ネットワーク断）他のファイルの計算は続き、読めなかった行は
    理由付きで一覧に残る。
  - 期待値の照合に使うアルゴリズムは、貼り付けられた値の**桁数**（MD5=32 / SHA-1=40 / SHA-256=64）
    から決まるため、ユーザーが選ぶ必要はない。`sha256sum` の出力（`<hex>  <ファイル名>`）、
    `certutil -hashfile` のグループ表記、コロン区切りもそのまま貼れる。
  - 桁数が合わない入力は「一致しません」ではなく「読み取れません」と表示する。「一致しません」は
    改ざんを疑わせる主張であり、貼り間違いに対して出すと両者を区別できなくなるためである。
  - 複数ファイルを選んでいるときは、一致したファイル名を示す（「どれがこの値のファイルか」を
    突き止める用途）。
  - **デジタル署名（Authenticode）はローカルのファイルだけが対象**である（#1240）。`WinVerifyTrust`
    が実ファイルパスを要求するため、クラウド・アーカイブ内・接続型 FS・検索結果では検証しない。
    検証しなかった場合はその旨を一覧の下に添える（署名の行が無い理由が結果からは読み取れないため）。
  - 署名は**信頼判定の結論**まで出す。OS のプロパティシートの「デジタル署名」タブは証明書を見せる
    だけで有効かどうかを言わないため、そこが自前で出す価値になる。判定は「有効 / 無効」の 2 つに
    畳まず、「署名されていません」「署名された後にファイルが変更されています」「ルート証明書が
    信頼されていません」「失効しているかどうかを確認できませんでした」等を区別する（取るべき行動が
    それぞれ違うため）。判定が付かなかった場合は HRESULT を添える。
  - **失効確認はチェーン全体に対して行い、ネットワークにも出る**。キャッシュのみに限ると、失効した
    証明書で署名された配布物を「有効」と表示するか、常に「確認できません」になるかのどちらかに倒れ、
    結論を出すという目的が失われるためである。このため署名検証は計算と同じジョブ（Concurrent レーン）で
    走り、UI スレッドからは呼ばない。`WinVerifyTrust` 自体は中断できないので、キャンセルの効きは
    ファイル単位になる。
  - 「署名されていません」は、通常 Authenticode 署名が付く形式（`.exe` / `.dll` / `.sys` / `.msi` /
    `.cab` / `.ps1` / `.msix` など）にだけ表示する。画像やテキストにまで出すと、実行形式が未署名だと
    いう本当に見るべき事実がその中に埋もれるためである。署名が実際に付いていれば拡張子は問わない。
  - **カタログ署名も検証する。** Windows のシステムファイルやドライバーの多くは、ファイルに署名を
    埋め込まず**カタログ**（`.cat`）でのみ署名されている。埋め込み署名が見つからなかった場合は
    ファイルのハッシュから所属カタログを引き当てて検証し、見つかれば「署名の種類: カタログ署名」の
    行を添える。埋め込み署名だけを見て「署名されていません」と断定すると、一般的な Windows バイナリに
    対して逆の結論を表示することになるためである（OS のプロパティシートはそれらにタブを出さないが、
    「無い」と言っているわけではない）。カタログ署名は**ファイルに付いて回らない**ので、別のマシンへ
    コピーした同じファイルは未署名になる — 配布物の検証では埋め込み署名と同一には扱えない。
  - **ハッシュと署名は同じ実体のものであることを確かめる。** 両者はファイルを別々に開くため、その間に
    差し替えられると「旧内容のハッシュ」と「新内容の署名は有効」が同じ行に並びうる（ダウンロードの
    完了や別プロセスの更新で起こる）。読み取りの前後で**ボリューム連番・ファイル ID・サイズ・更新日時・
    変更時刻**を突き合わせ、変わっていればどちらの結果も出さず「検証中にファイルが変更されたため、
    結果を確定できません」と表示する。サイズと更新日時だけでは足りない — 同じ長さのファイルへ
    差し替えて日時を書き戻せば一致してしまう（時刻を保存するコピーでも起こる）ためで、差し替えは
    ファイル ID が、日時の書き戻しを伴う上書きは変更時刻が捕まえる。目印そのものを取得できなかった
    場合も「変わっていない」とは言えないので、理由を分けたうえで同じく結果を出さない。

#### チェックサムファイルの作成

- **動作**: 選択したファイルのハッシュを計算し、チェックサムファイル（`.sha256` / `.sha1` / `.md5` /
  `.sfv`）として現在のフォルダーへ書き出す（#1391）。配布物に添えるチェックサムを作る用途向け。
- **トリガー**: メニューバーの「ツール > チェックサムファイルの作成…」、コマンドパレット
  （`create-checksum`、エイリアス `sfv` `crc-create`）。既定のキー割当は持たない。
- **詳細**:
  - 対象は選択中の**ファイル**で、フォルダーと `..` は落とす（[ファイルの検証](#ファイルの検証)と同じ）。
    ファイルが 1 つも無ければトーストで知らせ、ダイアログは出さない。
  - **ファイルのリンク**（シンボリックリンク・SFTP / FTP のリンク・中身を透過的に読めない reparse point）を
    選択に含むときは、ダイアログを出す前に「リンクは対象にできません: <名前>」と断る（#2634）。
    [チェックサムファイルで検証](#チェックサムファイルで検証)はリンクを辿らないので、リンク先を
    ハッシュした行は自分で検証できなくなるため。リンクだけ黙って落とすと「全部確かめたつもりで一部しか
    見ていない」成果物になるので、選択全体を断る。
  - **作成できるのは、出力を既存のファイルを変えずに作れる場所だけ**——ローカル・SFTP・WebDAV・S3・
    OneDrive / SharePoint・Box・Dropbox・Google Drive・Seafile。FTP（標準で排他的な作成が無い）と、
    書庫内・検索結果・タグの一覧では、ダイアログを出す前にトーストで知らせる（`[keybindings]` で割り当てた
    キーからも同じ）。ほかの FS のファイル作成は既存を空にして成功を返しうるので、計算している間に
    同名のファイルが現れると、それを壊して後始末で消しかねないからである。各 FS は同名があれば作成を
    拒否する（Google Drive だけは同名の別ファイルを作り、既存には触れない。検証では同名が並ぶと照合しない。
    Seafile はサーバーが自動改名した実体を消してから断る——消せなければ `名前 (1)` が残り、エラーでその名前を
    伝える）。WebDAV / S3 / SFTP はサーバーが条件付き要求（`If-None-Match` / `O_EXCL`）を正しく扱うことが
    前提で、条件を無視するサーバーでは既存を上書きしうる（確認したのは wsgidav / Nextcloud / MinIO / OpenSSH）。
    検証はどの FS でもできる。
  - オプションダイアログで選ぶもの: 形式（SHA-256 / SHA-1 / MD5 / SFV (CRC32)。既定は SHA-256）、
    作り方（**1 つのファイルにまとめる** / **ファイルごとに作る**）、まとめるときのファイル名。選んだ設定は
    保存せず、毎回既定から始まる。
    - まとめるときの既定名は、対象が 1 件なら `<その名前>.<拡張子>`、複数ならフォルダー名
      （`dist.sha256`）。フォルダー名が取れない場所（ドライブ直下・クラウドやサーバーのルート・Seafile のライブラリ直下）では `checksums.<拡張子>`。
      1 件でも、その名前が `/`・`\`・`:` を含む（SFTP の `x:y.txt`・Google Drive の `a\b.txt`）ときは複数件と
      同じくフォルダー名か `checksums`（#2664。`/` を含む名前はそもそも作成の入口で断る）。出力名は FS を問わず `/` `\` `:` を含めない——FS が許しても
      NextFiler はパスを割るときに `\` を区切り、`x:` をドライブ指定として読むため。
      形式を切り替えると、名前が前の形式の拡張子で終わっているときだけ拡張子を差し替える（自分で付けた
      名前は書き換えない）。まとめるときに付けた名前が `/` `\` `:` を含む・`.` か `..` のときは、作成を
      始めずにトーストで断る。
    - ファイルごとに作ると、各ファイルの隣に `<ファイル名>.<拡張子>`（`setup.exe.sha256`）を 1 行ずつ書く。
      対象に `:` か `\` を含む名前があると、その名前のチェックサムファイル名を作れないので、作成を始めずに
      トーストで断る（#2664）。名前を変えて作ることはしない（隣の `<ファイル名>.<拡張子>` という対応が崩れる）。
      1 つにまとめれば作成も検証もできる。
  - **書式**: SHA-256 / SHA-1 / MD5 は GNU coreutils の形式 `<16進小文字> *<ファイル名>`、SFV は
    `<ファイル名> <CRC32 の 16 進大文字>`（先頭に `;` のコメント行）。文字コードは UTF-8（BOM なし）、
    改行は LF。Linux / macOS の `sha256sum -c` でそのまま検証できる形にするためである。名前に `\`・改行・CR を
    含む場合は GNU の規則どおり行頭に `\` を付けてエスケープする（CR は coreutils 9 系と同じく `\r` と書く。
    生のまま書くと、名前の末尾の CR が検証で行末の CR として削れるため。#2645）。ただし `\r` を読めるのは
    coreutils 9 系からで、8.x の `sha256sum -c` は名前に CR を含む行を「improperly formatted」として
    読まない（8.32 で実測）。CR を含まない名前の行は 8.x でもそのまま検証できる。SFV は `;` で始まる行をコメントとして
    読み飛ばすので、名前が `;` で始まるファイルを SFV で書こうとすると、ダイアログを閉じたところで
    トースト「「;」で始まる名前は SFV で書けません」で断り、何も計算しない（その行が検証で黙って抜け落ちる
    ため。SHA-256 などなら書ける）。SFV にはエスケープの規則が無いので、名前に `\` か改行を含むファイル
    （Google Drive / SFTP / WebDAV などでは付けられる）は「「\」か改行を含む名前は SFV で書けません」、
    末尾が空白（全角空白を含む）のファイルは「末尾が空白の名前は SFV で書けません」で同じように断る
    （検証で `\` は区切り、改行は行の切れ目として読まれ、末尾の空白は削れて、自分で作ったファイルを
    「見つかりません」にするため。SHA-256 などなら GNU のエスケープで書ける）。
    名前に `/` を含むファイル（Google Drive では付けられる）は、どの形式でも `/` が区切りとして読まれて戻らないので、
    ダイアログを閉じたところでトースト「「/」を含む名前はチェックサムファイルに書けません」で断る。
  - **途中で失敗したら何も残さない**。書き出す名前が 1 つでも既にあれば、**計算も書き込みもせずに**
    エラーにする（上書きはしない——ほかのツールが作った同名のファイルを黙って置き換えないため）。
    読めないファイルが 1 つでもあれば何も書かない（一部の行が欠けたチェックサムファイルは「全部検証した
    つもりで一部しか見ていない」成果物になる）。書き出しの途中でキャンセル・失敗したときは、作った分を
    消す。名前の空きは計算の前に確かめるが、書く直前にも出力をまず新規作成で確保し、その間に同名の
    ファイルが現れていれば（作成が拒否される。Google Drive では同名の別ファイルになる）それには触れずに止める——後始末で
    消すのも、このジョブが作ったものだけ。
  - 計算と書き出しはジョブで行い、進捗ダイアログでキャンセルできる。完了すると作ったファイル数を
    トーストで知らせ、一覧を読み直す。
  - 操作履歴には記録するが、取り消し（Undo）の対象にはしない（作ったファイルを消す逆操作は持たない。
    [ファイルの分割](#ファイルの分割)と同じ扱い）。

#### チェックサムファイルで検証

- **動作**: 選択したチェックサムファイル（`.sha256` / `.sha1` / `.md5` / `.sfv`、`SHA256SUMS` のような
  拡張子の無い名前も可）を読み、書かれた全ファイルのハッシュを計算して一括で照合する（#1391）。
- **トリガー**: メニューバーの「ツール > チェックサムファイルで検証…」、コマンドパレット
  （`verify-checksum`、エイリアス `sfv-check` `crc-check`）。既定のキー割当は持たない。チェックサム
  ファイルを Enter で開いたときの動作（関連付けられたアプリで開く）は変えない。
- **詳細**:
  - 複数のチェックサムファイルを選べる（ファイルごとに作った `*.sha256` をまとめて検証する用途）。
  - **書かれたパスは現在のフォルダーを基準に解決する**。`sub/file.txt` のようなサブフォルダーの指定も、
    `/` と `\` のどちらの区切りも読む。名前はフォルダーの一覧と照合して探すので、大文字小文字の違いや
    Google Drive のようにパスと名前が別物の FS でも見つかる。大文字小文字だけ違う項目が並ぶときは書かれた
    名前と完全に同じ方を選び、完全に同じ名前の項目が複数ある（Google Drive は並べられる）など 1 つに
    決められないときは照合せずに「同じ名前の項目が複数あり、決められません」とする。GNU 形式・BSD 形式で
    エスケープされた行（行頭 `\`）の `\` は名前の一部として扱い、区切りは `/` だけにする（自分で作った、名前に
    `\` を含むファイルの行がそのまま検証できる）。ドライブ指定とみなすのは `C:\…`・`C:/…` のように英字＋`:`＋区切りで始まる行だけで、
    `x:y.txt` のように 2 文字目が `:` の名前（SFTP などでは付けられる）は名前として探す。
    絶対パスや `..` を含む行は基準のフォルダーの
    外を指しうるので読まず、「場所を解決できません」とする。書かれたパスの途中や末尾が**リンク**
    （ローカルのジャンクション・シンボリックリンク、SFTP / FTP のリンク）に当たる行も、字面が素直でも
    リンク先が基準の外でありうるので辿らず、同じく「場所を解決できません」とする（#2634）。中身を
    透過的に読めないその他の reparse point（HSM・Azure File Sync で階層化済みのファイル・DFS link・
    AppExecLink など）も、コピー等の走査と同じく辿らない。重複除去など中身を透過的に読める reparse
    point は実体として通常どおり読む。Google Drive のフォルダーへのショートカットは通常のフォルダーとして
    列挙されるため、この判定の対象外（辿る）。作成も同じ判定でリンクを断るので、本アプリで
    作ったチェックサムの行がこの扱いになることはない。
  - 検索結果・タグ・横断集約（ピン留め）・セクション見出しの一覧では断る（行が別々のフォルダーから
    来ていて基準が定まらないため）。書庫の中・クラウド・接続型 FS のフォルダーでは検証できる。
  - **読める形式**: GNU coreutils の形式（`<hex>  <名前>` / `<hex> *<名前>`、行頭 `\` のエスケープ。
    `\\`・`\n`・`\r` を戻す）、
    BSD の形式（`SHA256 (<名前>) = <hex>`。`sha256sum --tag` が名前に `\`・改行（9 系は CR も）を含むときに書く行頭 `\` の
    エスケープ `\SHA256 (a\\b) = <hex>` も読む）、SFV（`<名前> <CRC32>`。拡張子 `.sfv` のとき。拡張子が違っても、
    GNU / BSD として 1 行も読めず SFV としてなら読めるときは SFV とみなす）。SFV の区切りは半角の空白・
    タブだけで、全角空白などで区切られた行は読めない行として数える。アルゴリズムは
    **行ごとに 16 進の桁数から決まる**（64 桁 = SHA-256 / 40 桁 = SHA-1 / 32 桁 = MD5）ので、拡張子を
    付け間違えたファイルや種類が混在するファイルも正しく照合できる。SHA-512 などそれ以外の桁数は読まない。
    文字コードは UTF-8 / UTF-16（BOM）を見て、どちらでもなければシステムの ANSI コードページで読む。
  - **結果の区別**: 一致 / 不一致 / 見つかりません / 読み取れません（理由付き）/ 場所を解決できません /
    同じ名前の項目が複数あり、決められません（要約ではこの 2 つを「場所を解決できません」の件数に含める）。
    **書式として読めない行は「不一致」にせず、件数だけを「読み取れない行」として知らせる**——不一致は
    改ざんを疑わせる主張で、壊れた行や途中で切れた行に対して出すと区別が付かなくなるため
    （[ファイルの検証](#ファイルの検証)の「読み取れません」と同じ考え方）。チェックサムファイル自体が
    読めない・大きすぎる（16 MiB 超）・読める行が 1 行も無い場合は、そのことを一覧の先頭に出す。
  - 一覧は**問題のある行を先に**並べる（不一致 → 見つかりません → 読み取れません → 場所を解決できません →
    一致）。同じ結果の中ではファイルに書かれた順。下に件数の要約を出し、［結果をコピー］で一覧と要約を
    タブ区切りでクリップボードへ載せる。
  - 列は「結果 / ファイル / 方式」。**チェックサムファイルを 2 つ以上検証したときだけ**、2 列目に行の由来を
    示す「チェックサム」列を足す（#2629。同じ名前の行が複数のチェックサムファイルにあっても、どれが不一致か
    見分けられる）。数には読めなかった・行が無かったチェックサムファイルも含め、その行は名前を「チェックサム」
    列に出して「ファイル」列を空にする。1 つのときは由来が自明なので 3 列のまま、問題の行は名前を「ファイル」
    列に出す。［結果をコピー］の見出しと列も一覧と同じ。由来は名前で示すので、完全に同じ名前の
    チェックサムファイル（Google Drive は同じフォルダーに並べられる）どうしは、この列でも区別できない。
  - 計算はジョブ（読み取り専用、Concurrent レーン）で走り、進捗ダイアログでキャンセルできる。同じ
    ファイルが複数の行（別のアルゴリズム）に出ていても読むのは 1 回。1 件が読めなくても他の照合は続く。

#### 文字コード・改行コードの変換

- **動作**: 選択したテキストファイルの文字コードと改行コードを、まとめて別の形式へ書き換える（#1369）。
  Shift_JIS のファイルを UTF-8 にそろえる、LF と CRLF が混ざったソースを統一する、といった用途向け。
- **トリガー**: メニューバーの「ツール > 文字コード・改行コードの変換…」、コマンドパレット
  （`convert-text`、エイリアス `chgtxt` `encoding`）。既定のキー割当は持たない。
- **対象**: 選択したファイル（フォルダーは対象外）。**実フォルダー（書き込める場所）のみ**で、
  クラウド・書庫・検索結果など書き換えられない場所ではトースト「このフォルダーでは変換できません」で断る。
  ファイルが 1 つも無いときもトーストで断る。
- **流れ**: 判定ジョブが各ファイルの文字コード・改行コードを調べる → ダイアログに一覧
  （ファイル・文字コード・改行・冒頭・状態）を出す → 変換ジョブが書き換える。ダイアログでは
  - 行ごとに**変換元**を選び直せる（判定が外れたとき、また判定不能のファイルを対象に戻すとき）。
    冒頭の表示は選び直した文字コードで読み直した結果になる。
  - **変換先**は UTF-8 / UTF-8 (BOM) / Shift_JIS / UTF-16LE。**改行**は変更しない / CRLF / LF。
  - 「変換前のファイルを .bak として残す」（既定オン）。
- **判定の順**: BOM → ISO-2022-JP のエスケープ列 → UTF-8 → システムの ANSI コードページ →
  （ANSI が Shift_JIS なら）EUC-JP。**欠けなく読めた最初のもの**を採り、どれでも読めなければ
  「判定不能」として既定では対象から外す。
- **対象外**: NUL を含むもの（バイナリ。BOM の無い UTF-16 を含む）、64 MiB を超えるもの、読めなかったもの。
- **無損失**: 変換元として読めないバイト列、または変換先で表せない文字を含むファイルは、
  **置き換えずに失敗**として書かずに飛ばす（残りは続行し、失敗した名前を原因つきで知らせる）。
  変換後が元と同じバイト列になるファイルは「変更なし」で、書かず `.bak` も作らず更新日時も動かさない。
- **`.bak`**: 名前は `name.bak`。既にあれば `name (2).bak`、`name (3).bak` …と進み、**既存の `.bak` は
  決して上書きしない**。元のバイト列を `.bak` へ書いてから本体を置き換える。本体を開けなかったとき
  （元は無傷）は `.bak` を消す。**本体への書き込みの途中で失敗したときは、元が壊れた可能性があるので
  「.bak を残す」の設定に関係なく `.bak` を残し**、トーストで知らせる。
  本体は属性・ACL・作成日時を保ったまま中身だけ置き換える（隠しファイルも変換できる）。
- 計算と書き込みはジョブで行い、進捗ダイアログでキャンセルできる。完了すると変換した件数を
  トーストで知らせ、一覧を読み直す。
- 操作履歴には記録するが、取り消し（Undo）の対象にはしない。戻すときは `.bak` を使う。

#### 画像ファイルの回転

- **動作**: 選択した画像ファイルの画素を左（反時計回り）/ 右（時計回り）へ 90 度回し、ファイルへ書き戻す
  （#2016）。プレビュー内の回転（`preview-rotate-left` / `preview-rotate-right`、#1488）は表示だけを変える別物。
- **トリガー**: メニューバーの「ツール > 画像ファイルを左へ回転 / 右へ回転」、項目の右クリックメニュー
  （回せる画像を選んでいてローカルのフォルダーにいるときだけ出る）、コマンドパレット（`rotate-image-left` /
  `rotate-image-right`、エイリアス `rotate-file-left` / `rotate-file-right`）。既定のキー割当は持たない。
- **対象**: 選択したファイルのうち JPEG（`.jpg` `.jpeg` `.jpe` `.jfif`）・PNG・BMP。**ローカルの実フォルダー
  （SMB を含む）のみ**で、クラウド・書庫・検索結果ではトーストで断る。ファイルへのリンク（シンボリックリンク等）を
  含む選択は全体を断る（書き戻しがリンクそのものを置き換えてしまうため）。GIF・TIFF・WebP・HEIC など対象外の
  形式、付随の画像を持つファイル（MPF を持つ JPEG＝Ultra HDR のゲインマップ・MPO、アニメーション PNG）、
  元の画素形式のまま書き戻せない PNG / BMP は回さず、件数をトーストで知らせる（書き直すと付随の画像や画素の
  表現が失われるため）。ハードリンクを持つファイルは、回した名前だけが新しい中身になり、他のリンク名は元の
  中身のまま残る。
- **JPEG は無劣化で回す**: DCT 係数のまま回すので画質は変わらない。ただし無劣化で回せるのは、右回転なら
  **高さ**、左回転なら**幅**が MCU（4:2:0 なら 16 画素、4:4:4 なら 8 画素）の倍数のときだけ。満たさない JPEG
  には触らず、回転の完了後に件数を示して「再エンコードして回転しますか？」と確認する。承認すると品質 0.95・
  元のサンプリングのまま再エンコードして回す（画質がわずかに落ちる）。
- **PNG / BMP**: 可逆な形式なので画素をそのまま回して同じ形式で書き直す（パレット・解像度・カラープロファイル・
  メタデータを引き継ぐ）。
- **EXIF**: メタデータは引き継ぐ。向き（Orientation）のタグは書き換えず画素を回す。タグが鏡像（2/4/5/7）の
  画像は、見えている絵が頼んだ向きへ回るよう画素を逆向きに回す。回すと合わなくなる埋め込みサムネイルは消し、
  EXIF の画素寸法（`PixelXDimension` / `PixelYDimension`）は入れ替える。
- **書き戻し**: 新しい中身を同じフォルダーの一時ファイルへ書き上げてから `ReplaceFileW` で置き換える。途中で
  失敗しても元のファイルは変わらず、属性・ACL・作成日時は保たれる。読み取り専用のファイルは書き込みの拒否として
  失敗にする。失敗した項目は飛ばして残りを続け、失敗した名前を原因つきで知らせる。
- **取り消し**: 無劣化で回した分は 取り消しで逆向きに回して元の画素へ戻せ、やり直しで回し直せる
  （無劣化の回転の逆も無劣化）。再エンコードで回した分は画質が戻らないので、履歴に記録だけして取り消しの
  対象にしない。
- 回転はジョブで行い、進捗ダイアログでキャンセルできる。完了すると回した件数をトーストで知らせ、一覧を読み直す。

#### 似た名前のフォルダーへの仕分け

- **動作**: 選択した項目を、名前の似たサブフォルダーへ自動で振り分けてコピー / 移動する（#1368）。
  取引先名や作品名を含むファイルを、同名のフォルダーへ片付ける用途向け。
- **トリガー**: メニューバーの「ツール > 似た名前のフォルダーへ仕分け…」、コマンドパレット
  （`sort-similar`、エイリアス `similarcopy` `auto-sort`）。既定のキー割当は持たない。
- **対象**: 一覧側の選択項目（ファイル・フォルダー）。検索結果などの合成ビューとツリー側のフォーカスでは
  トーストで断る。出所に書き込めないときは移動を選べない。
- **候補と照合**: 走査対象は「このフォルダー」と「反対側ペイン」で、ペインに表示されているフォルダーから採る。
  名前は NFKC・小文字・ひらがな→カタカナで正規化し、数字と記号を落として文字だけにする（ファイルは語幹だけ）。
  フォルダー名の文字 bigram が項目名に含まれる割合を点数とし、0.6 以上を候補にする。同点なら一致数の多いほう、
  なお同じなら名前順。1 文字のフォルダーは完全一致のみ、数字だけの名前のフォルダーは候補外。
  選択したフォルダー自身は候補から除く。
- **流れ**: プレビューダイアログに項目ごとの仕分け先を出す → 行ごとに外せる → 確定すると 1 回の転送として
  投入される。1 つの Undo 記録にまとまり、操作前の確認・無人モード・タグ追従は通常の転送と同じ。

#### 差分ツールで比較

- **動作**: 2 件のファイル（または 2 件のフォルダー）を、登録した外部の差分ツール（WinMerge など）へ
  左・右の順で渡す。比較そのものは外部ツールが行う。
- **トリガー**: メニューバーの「ツール > 差分ツールで比較」、コマンドパレット（`compare-files`、
  エイリアス `external-diff`）。既定のキー割当は持たない（#1379 の方針。`[keybindings]` で任意に割り当てる）。
  `diff` は `compare-mark`、`merge` は結合（`join`）、`winmerge` は利用者のユーザーコマンドの例に
  使われているため、エイリアスにはしない。
- **詳細**:
  - **対象の選び方**（Total Commander の「Compare by content」に準拠。純関数 `select_pair` が持つ）:
    1. アクティブペインのマークがちょうど 2 件 → その 2 件（一覧の順）。
    2. アクティブペインのマークが 3 件以上 → トーストで断る。
    3. 1 ペイン表示で、上に当たらない → 断る（2 件そろわない）。
    4. 反対側のペインのマークが 2 件以上 → どれか決められないので断る。
    5. 各ペインの 1 件は、マークがちょうど 1 件ならそれ、0 件ならカーソル項目。`..` は対象にしない。
    6. 左は画面上の左ペイン。アクティブが右ペインなら、反対側のペインの項目が左になる。
    7. 2 件の種別（ファイル / フォルダー）が食い違えば断る。
  - **ローカルの 2 件**（横断集約一覧の行を含む）は、そのパスを差分ツールへ渡す。フォルダーの比較は
    ローカル同士だけ。
  - **コマンド**は `[diff] command`（設定の「差分ツール」）。未設定なら WinMerge（Program Files /
    LOCALAPPDATA 配下の `WinMergeU.exe`）を自動検出し、`/u` を付けて起動する。どちらも無ければ、
    対象の過不足より先に設定の案内をトーストで出す（`V` と同じ）。
  - コマンドラインが上限を超える場合は起動を試みず、専用の理由で断る。
  - **リモートのファイル**（クラウド・アーカイブ内・接続型 FS など）は、一時ファイルへ取得して渡す
    （後述）。リモートのフォルダーは対象外。
  - **事前に断るもの**: ごみ箱の中の項目（削除済みファイルを開かない。`E` / `X` と同じ通知, #1672）、
    横断集約一覧で出所の FS を解決できない行（`E` と同じ通知）、ローカル実体とは別のシェル名前空間の
    項目（取得に使う `open_read` を持たないため。トースト）。

##### リモートのファイルの扱い

外部の差分ツールは OS のパスしか受け取れないため、リモート側（`open_target` で解いた行の FS が
ローカル実体でないもの）は一時ファイルへ取得してから渡す。ローカルの側はそのまま渡す。

- **暗号化書庫の中のファイル**は、コピーと同じく鍵を尋ねる（利用者が明示的に始めた取り出しのため, #2187）。
- **取得はジョブで行う**（`DiffFetchJob`、`op_type = FETCH_FOR_DIFF`、Concurrent レーン）。ネットワーク
  I/O を UI スレッドで行わないため。進捗ダイアログとキャンセルはファイル検証と同じ汎用経路に載り、
  表示中の実体は何も変えないので再列挙はしない（`GenericNoRefresh`）。
- **置き場所**は `%TEMP%\nextfiler-diff\<pid>-<時刻>-<連番>\{left,right}\<表示名>`。1 回の比較ごとに
  新しいディレクトリを作り、左右を別のサブディレクトリに分ける（同名のファイルどうしを比較しても
  潰し合わない）。表示名は差分ツールの見出しと拡張子による構文強調のために保つが、仮想 FS 由来なので
  最後の成分だけを使い、使えない文字・予約デバイス名・末尾のピリオドを無害化する。
- 取得したファイルは**読み取り専用**にする。一時ファイルを編集して保存しても元のファイルへは
  戻らないため、保存の時点で差分ツールに止めさせる（WinMerge は「読み取り専用ファイルを上書き
  しますか？」と尋ねる）。属性を画面に表示するかはツール次第で、WinMerge は表示しない。
- コマンドラインの長さは一時パスが決まった時点で測る（取得してから断ると待たせた分が無駄になる）。
- 取得が**成功**したら差分ツールを起動する。**失敗・キャンセル**、または取得後に**起動に失敗**した
  （`[diff] command` の誤り等）ならそのセッションのディレクトリを消す（差分ツールへは渡っていない）。
  失敗の通知は汎用のエラー表示（起動の失敗は外部起動と同じ表示）が行う。
- **後始末**: 差分ツールがいつ閉じたかは分からない（WinMerge は既存のプロセスへ引き渡して即座に
  終わることがある）ので、比較の直後には消さない。**24 時間より古いセッションを、起動時と、
  リモートの比較を始めるたびに消す**（背景スレッド）。起動時だけでは、常駐運用（#1441）で窓を
  閉じてもプロセスが残る間は「次の起動」が来ない。消せなかったもの（まだ開かれている等）は
  読み取り専用に戻して次の機会に再び試す。取得の完了前に窓を閉じたセッションも、この掃除で消える。

#### フォルダーサイズの計算

- **動作**: 選択項目の合計サイズを求める。フォルダーは配下を再帰的に走査し、ファイルは一覧が持つ
  サイズをそのまま足す（「選択したものは合わせて何バイトか」に答える）。
- **トリガー**: メニューバーの「ツール > フォルダーサイズを計算」、コマンドパレット。既定のキー割当は
  持たない。
- **詳細**:
  - 結果は 2 か所に出る。**ステータスバー**には全対象の合計を、**サイズ列**には対象 1 件ごとの値を
    出す。列の値は行に紐づくのでカーソルを動かしても残り、複数のフォルダーを順に測って見比べられる
    （フォルダー行のサイズ列は通常 ` <dir>` のまま）。列の値は再列挙（`F5`・ファイル操作の完了）で
    消える。
  - 走査は `JobManager` の Concurrent レーンで走る。**進捗ダイアログは出さない**——オンデマンドで
    気軽に押す操作のたびにダイアログが開いては閉じるのを避けるためで、途中経過はステータスバーに
    「計算中... <ここまでの合計>」として出る。
  - **中断は移動と再計算が起こす**。別の場所へ移動すると走査を止めて表示も消す（移動先で前の場所の
    合計が残ると、今いる場所の数字に見えるため）。もう一度計算を始めたときも前の計算を捨てる。
    中断したときは合計を残さない——途中までの数字が最終値の顔で残るためである。
  - **ローカルに限らない**。`list_directory` を持つ FS（ローカル / アーカイブ内 / クラウド / SFTP /
    FTP / WebDAV）はすべて対象である。
  - **名前代理の reparse point（ジャンクション / シンボリックリンク）には降りない**。辿ると junction cycle
    （例: `C:\Users\...\Application Data`）で走査が終わらず、リンク先の実体を二重に数えることにも
    なるためである。ただし**ユーザーが明示的に選んだ起点だけは、それ自体が reparse point でも
    1 回降りる**（「このジャンクションの中身は何バイトか」に 0 と答えるのは答えになっていない）。
  - **フォルダーは、コピー・同期・重複検索と同じ基準（#2402）で降りない**（#2409）。中身を透過的に
    読める tag（重複除去・WOF・Cloud Files）以外の reparse point のフォルダーはすべて飛ばし、
    「一部読み取れず」の根拠に数える。DFS link（`0x8000000A`）へ降りると DFS クライアントが
    別の共有を列挙し、選んだ木の外（別のサーバー・ボリューム）の中身まで合計に入る——ジャンクションと
    同じく、走査がリンクを越えて選んだ範囲の外へ広がる（リンク先が木の中にもあれば二重計上になる）。
    HSM・ProjFS などの名前代理でないフォルダーも飛ばす側になる（本物の DFS・ProjFS は
    未実測で、tag を合成したフォルダーでは降りると列挙が 1920 で失敗することを確かめた）。
    - このため **DFS 名前空間のルート（子がすべて DFS link）を測ると 0 バイト＋「一部読み取れず」**
      になり、但し書き付きの結果なので永続キャッシュにも残らない。リンク先の共有の大きさは、
      その DFS link 自体を選んで測る（明示的に選んだ起点は降りる）。
  - **ファイルは名前代理（reparse tag の `IsReparseTagNameSurrogate`: bit 29）だけ飛ばす**（#1481）。
    ファイルは数えるだけで中身を読まないので、名前代理でない reparse point（AppExecLink など）は
    通常の項目として数える（中身を読めない AppExecLink も 0 バイトとして数える）。
    tag を持たない FS（`0`）の reparse point は、フォルダー・ファイルとも従来どおりリンクとして飛ばす。OneDrive などクラウドの
    プレースホルダーは、本アプリの既定のプレースホルダー互換モードでは reparse point に見えない
    ので、この区別に関係なく数えられる（#2397。pwsh / `fsutil` で tag `0x9000601A` が見えるのは
    expose モードのため）。
  - 配下に読めない枝（権限・通信断）があっても走査は続き、読めた分の合計を返す。ただしその結果には
    「一部読み取れず」と添える。飛ばした reparse point がある場合も同じである。但し書き無しで
    小さい数字を出すと、読めなかった枝ごと数えた値に見えるためである。
  - 対象が 1 件も読めなくても他の対象の結果は返し、読めなかった対象のサイズ列は空のままにする
    （`0` と書くと「空のフォルダー」に見える）。
  - **計算した値は並べ替えにも効く**。サイズ列で並べ替えているときに計算が終わると、その場で
    並べ替え直し、測ったフォルダーが実サイズの位置へ移る。**測っていないフォルダーは 0 バイト
    扱いのまま**で、計算した行だけが実サイズで並ぶ。値は行に紐づくので、フォルダーを順に測って
    いけば大きい順が育っていく。`..` を先頭に、フォルダーをファイルより前に置く並びは変わらない
    （Explorer と同じで、フォルダーがファイルの間へ割り込むことはない）。
  - 計算した値は**サイズ列の表示と同じ寿命**である。再列挙（`F5`・ファイル操作の完了）で消え、
    そのフォルダーの中身が変わったことを監視が知らせたときもその行の値だけ落ちる（中身が
    変わった時点で合計は陳腐化しており、列は空なのに並びだけが古い合計を主張するのを避ける）。
  - グループ表示の「サイズ」はフォルダーを専用のグループにまとめるので、計算しても所属する
    グループは変わらない（グループ内での並びは上のとおり実サイズに従う）。

#### ディスク使用量の計算

- **動作**: [フォルダーサイズの計算](#フォルダーサイズの計算)と同じ走査で、論理サイズの合計に
  加えて**ディスク上の占有サイズの合計**を求め、ステータスバーに
  「フォルダーサイズ <論理>（ディスク上 <占有>）」の形で並べて出す（#1481）。あふw の
  `I`（占有合計）／`Shift+I`（単純合計）の使い分けに当たる。
- **トリガー**: メニューバーの「ツール > ディスク使用量を計算」、コマンドパレット。既定のキー割当は
  持たない。
- **詳細**:
  - **別コマンドにしているのは重いから**である。占有はファイル 1 件ごとに属性だけでハンドルを開いて
    `GetFileInformationByHandleEx(FileStandardInfo).AllocationSize` を読む（ローカル SSD で 1 件
    約 70µs、列挙だけの約 3.5 倍）。通常のフォルダーサイズ計算は従来どおり列挙だけで済ませる。
  - 列挙で得られる AllocationSize は使わない。WOF 圧縮（CompactOS 等）では 0 を返し、ハードリンクの
    片側では古い値のままになる（実測）。ハンドル経由の値は NTFS 圧縮・スパース・WOF 圧縮・
    クラウドのオンライン専用ファイル（0）をすべて反映する。属性だけのオープンはクラウドの
    プレースホルダーを実体化しない。
  - **ハードリンクは 1 回だけ数える**。リンク数が 2 以上のファイルだけ `FileIdInfo`（ボリューム
    シリアル＋128-bit FileId）を取り、同じ実体を選択した全対象をまたいで 1 回にまとめる。除いた
    件数は「ハードリンク重複 N 件を除く」と添える。論理サイズの合計は名前ごとに数える
    （従来どおりの単純合計）。
  - 占有を取れなかったファイル（開けない・消えた）は論理サイズで代用し、結果に「一部読み取れず」と
    添える。この代用は論理サイズの完全性には影響しないので、永続キャッシュ（#1415）への記録は
    通常の計算と同じ条件で行う。
  - サイズ列とキャッシュに載るのは**論理サイズ**のままである（占有は合計だけをステータスバーに出す）。
  - **ローカル（カレントが物理フォルダー）でだけ有効**。クラウド・書庫内・接続型には占有を問える
    実体が無い。
  - プロパティ（エクスプローラー）の「ディスク上のサイズ」とは、ハードリンクを 1 回だけ数える点と、
    MFT に収まる極小ファイルの扱い（エクスプローラーは 0、こちらは数バイト）を除いて一致する。
  - 中断・表示の寿命・投入元のペイン／タブでだけ出す規則は通常の計算と同じである。

#### ファイルタイプサマリー

- **動作**: 今の一覧（選択があれば選択項目）を**拡張子別**に数え、件数・合計サイズ・サイズの
  割合を読むだけのダイアログに出す。
- **トリガー**: メニューバーの「ツール > ファイルタイプサマリー…」、コマンドパレット。既定のキー
  割当は持たない。
- **詳細**:
  - **列挙済みの項目を畳むだけで、I/O は一切しない。** 走査量は表示件数ぶんなので UI スレッドで
    同期に済み、ジョブも進捗も要らない。`list_directory` すら呼ばないため、一覧を出せる FS
    （ローカル / アーカイブ内 / クラウド / 接続型 / 検索結果）ならどこでも同じように出る。
  - **数えるのはフィルター適用後の表示中の行**である（即時フィルター中は隠れている項目を
    数えない）。ステータスバーの件数と食い違わないようにするためで、「今見えているものの
    内訳」がこの機能の問いである。
  - **`..` は数えない**（件数にもサイズにも入らない）。ステータスバーの選択サマリと同じ規則で、
    `..` は今いる場所の中身ではない。
  - **フォルダーは 1 行にまとめ、サイズを数えない。** 一覧が持つフォルダーの `size` は
    フォルダー自身の値（多くの FS で 0）で、足すと「フォルダーはすべて空」に見える。サイズと
    割合の列には `—` を出し、下のサマリー行にも「配下を数えていません」と添える。配下まで
    数えるのは [フォルダーサイズの計算](#フォルダーサイズの計算)の役目である。
  - **拡張子は実名（`FileItem::name`）から取り、大文字小文字は畳む。** パスから取ると
    Google Drive / Box のようなフラット ID の FS で拡張子がまるごと消える（#650 / #865 と
    同じ理由）。`.JPG` と `.jpg` を別の行に出すと、同じ種類が 2 か所に分かれて合計が読めない。
    `README` や `.gitignore` のように拡張子を持たないものは「拡張子なし」の 1 行にまとまる
    （先頭のドットは区切りではない）。
  - **グループ列**（実行 / 画像 / 音声 / 動画 / 文書 / 書庫）は拡張子別色分け（#865）や
    検索の `type=`（#650）と**同じ表**（`FileTypeGroup`）から引く。表に無い拡張子の欄は空で、
    「その他」とは書かない——分類したように見えるが、実際は表に載っていないだけである。
  - **並びは固定**で、フォルダー行が先頭、以降はサイズ降順 → 件数降順 → 拡張子の辞書順。
    フォルダーを先頭に置くのは一覧の並び（フォルダーが先）と揃えるためで、サイズを数えて
    いない行がサイズ降順の最下段に沈むと「フォルダーは 0 バイト」と読めてしまうのも避けている。
  - **対象は「選択項目のみ」チェックで切り替える。** チェックした項目があるときはそちらから
    出し、無ければチェックボックスを無効にする。ここでの選択は他のコマンドと同じ**チェック集合**
    （`Space` / `Ctrl`・`Shift` クリックで入るもの）である。**ハイライトは数えない**——一覧を
    差し替えるたび先頭行へ、矢印でカーソル行へ移る実質カーソルなので、数えると「選択項目のみ」が
    既定でカーソル 1 行だけの表になり、`Space` で選んだ項目は 1 件も入らない。
    `Pane::get_selected_file_items` の「チェックが空ならフォーカス行 1 件」というフォールバックは
    持ち込まない——操作の対象を 1 つに決める規則であって、内訳の集計の対象ではない（ステータスバーの
    「N 個選択」は操作の対象件数を示すので、こちらはフォールバックまで含めて同じ規則で数える, #2424）。
  - **両方の集計は開く前に確定している。** 切替は表示を差し替えるだけで数え直さない。モーダルの
    間もナビゲーション・自動更新は配送されるので、数え直すと別の場所を数えうる。同じ理由で
    投函（`ModalDialogKind::FileTypeSummary`）にも集計そのものを載せている。
  - **数えるものが 1 件も無ければダイアログを出さず**、トーストで返す（空の表を出しても、
    閉じるだけの操作になる）。ファイル検証・重複ファイルの検索と同じ判断である。

#### ファイル一覧のエクスポート

- **動作**: 今の一覧（チェックした項目があればそれだけ）を CSV / TSV ファイルに書き出す。
  棚卸し・監査・納品リストのように、一覧を Excel などへ持ち出す用途向け（#1366）。
- **トリガー**: メニューバーの「ツール > ファイル一覧をエクスポート…」、コマンドパレット
  （`export-list`）。既定のキー割当は持たない。
- **詳細**:
  - **対象はチェック集合、無ければ表示中の全行**（フィルター適用後の見えている行・表示順）。
    ハイライト（カーソル行）は数えない——[ファイルタイプサマリー](#ファイルタイプサマリー)と同じ
    理由で、数えると何も選ばずに押したときにカーソル 1 行だけのファイルになる。`..` は書き出さない。
    対象が 1 件も無ければダイアログを出さずにトーストで返す。**対象は押した時点で確定する**
    （ダイアログを出している間に一覧が再列挙されても、書き出すのは押したときの行）。
  - **検索結果の一覧からも呼べる。** 行は検索にヒットした項目の実パスで出る（ただしサブフォルダー
    の中身は含められない。下記）。横断集約一覧（ピン留め・タグ）やドライブ等のセクション一覧でも
    書き出せる。
  - オプションダイアログで選ぶもの: 形式（CSV / TSV）、UTF-8 BOM の有無（既定はあり。Excel が
    BOM の無い UTF-8 を Shift_JIS と誤読するため）、出力する列（名前 / パス / 拡張子 / サイズ /
    更新日時 / 作成日時 / 属性。既定は名前・パス・サイズ・更新日時）、サブフォルダーの中身も
    含めるか。選んだ設定は保存せず、毎回既定から始まる。続いて保存ダイアログで書き出し先を選ぶ
    （既定名は `filelist-YYYYMMDD-HHMMSS.csv`。既存ファイルの上書き確認は OS が出す）。
  - **値の書き方**: サイズはバイト数（桁区切りなし）で、フォルダーは空欄（一覧が持つフォルダーの
    サイズはフォルダー自身の値で、配下の合計ではない）。日時はローカル時刻の
    `YYYY-MM-DD HH:MM:SS`、持たない FS（S3 の作成日時など）は空欄。拡張子は名前から取り、
    フォルダーは空欄。属性は `R`（読み取り専用）`H`（隠し）`S`（システム）`A`（アーカイブ）の
    並び。パスは[フルパスのコピー](#フルパスのコピー)と同じ表示形（ローカルは実パス、
    アーカイブ内や SFTP / FTP / S3 は正規 URL、クラウドと WebDAV はブラウザーで開ける URL）。
  - **ファイル形式**: 先頭行は列の見出し（表示言語で出る）。行末は CRLF。区切り文字（CSV は
    `,`、TSV はタブ）・`"`・改行を含む値だけを `"` で囲み、`"` は `""` に重ねる（RFC 4180）。
    `=` などで始まる名前も**書き換えない**（ファイル名そのものを変えることになるため）。
  - **サブフォルダーの中身も含める**と、各フォルダーの行の直後にその配下を深さ優先で並べる
    （同じ階層は名前順）。配下の行のパスも**その項目自身から**上と同じ規則で作る（親のパスへ名前を
    継がない——Google Drive / Box の表示パスは ID の URL で、継ぐとどこも指さない文字列になる）。
    ジャンクション・シンボリックリンクには降りない。読めなかったフォルダーは飛ばして書き出しを
    続け、完了のトーストで飛ばした数を知らせる（その中身は含まれていない）。
    - 横断集約一覧とセクション一覧（ドライブ・クラウド・WSL 等）は、降りる先の FS を項目ごとに
      引く。1 つでも引けなければ選べず、理由を添える（引けた分だけ降りると、一部のフォルダー
      だけが黙って中身抜きになる）。
    - **検索結果では選べない。** 行はもともと配下を再帰走査して当たったものの集まりで、フォルダー
      の配下で当たった行も並んでいるため、降りると同じ項目が 2 回出る。
    - 対象にフォルダーが無いときも選べない。
  - **書き出しは再帰の有無にかかわらずジョブ（Concurrent レーン）で行う**（進捗とキャンセル付き）。
    書き出し先が NAS だと UI スレッドを止めうるため。同じフォルダーの一時ファイルへ書いてから
    置き換えるので、キャンセル・失敗で壊れた出力は残らない。完了すると書き出した件数を
    トーストで知らせる。

#### 重複ファイルの検索

- **動作**: 指定フォルダー配下を再帰走査し、**内容が一致する**ファイルを組にして一覧表示する。
  結果から選んだファイルは通常の削除へ渡せる。
- **トリガー**: メニューバーの「ツール > 重複ファイルを検索…」、コマンドパレット。既定のキー割当は
  持たない。
- **詳細**:
  - 走査の前に**オプションダイアログ**を出し、探し方と絞り込みを尋ねる（#1466）。キャンセルすると
    何も走査しない。選んだ探し方と絞り込みは次に開いたときの初期値になる（セッション内のみ。
    config には保存しない。[フォルダー比較でマーク](#フォルダー比較でマーク)の条件と同じ扱い）。
  - 探し方は 2 つ:
    - **すべての重複を探す**: 起点は**選んだフォルダーすべて**。ここでの「選ぶ」は他のコマンドと
      同じで、**マーク（チェック）した項目**、マークが無ければ**カーソル位置の項目**（カーソルが
      フォルダーならそこ）を指す。選んだフォルダーが無ければ現在フォルダー。`..` は落とす（`..`
      の項目はパスが親フォルダー自身なので、通すとカレントの外を走査する）。結果の場所列は、起点が
      2 つ以上のとき `起点名/相対パス` になる（どの起点の下かを見分けるため）。別の場所の同名
      フォルダーを選んだ（検索結果の一覧など）ときは、衝突した起点名をフルパスにする。
    - **「自分自身と重複している」組は 3 段で作らない**（出口が削除なので、同じ実体を組にすると
      「1 個目以外を選択」→削除で唯一の実体が消える。見逃しは許すが偽陽性は出さない）:
      1. **候補をパスで重複排除する。** 入れ子になった起点（親と子を両方選んだ場合など）では同じ
         ファイルが 2 回見つかるが、これで 1 件になる。パスは ID ベースのクラウド FS でも
         ファイルごとに一意なので、この判定は FS を問わない。
      2. **起点が 2 つ以上のときは、リンク（ジャンクション・ディレクトリのシンボリックリンク）の
         フォルダーを起点にしない。** `A` と、`A` を指すジャンクション `J` を両方選ぶと、パスが違う
         `A\x` と `J\x` が同じ実体として組になってしまうため。外した結果起点が 0 個になれば現在
         フォルダー。確認ダイアログの起点表示は外した後の一覧。1 つだけ選んだ場合は従来どおり辿る。
      3. **内容一致が確定した組の最終段で、実体の ID が同じメンバーを 1 件に畳む。** パスの比較では
         見分けられない別名——逆ペインの起点がジャンクション経由（`C:\link` → `C:\data`）、
         ドライブ割り当てと UNC（`Z:\` と `\\nas\share`）、ハードリンク——を拾う。ID はローカル FS の
         ボリュームのシリアル番号と FileId（リンクを辿った先の実体のもの）。畳んだ後に組の成立条件
         （2 件以上、基準モードでは基準を含みかつ基準以外も含む）を再判定し、満たさなければ組を
         捨てる。先勝ちで、基準と同じ実体なら基準を残す。**ID を取れない FS（クラウド等）や取得に
         失敗したときは畳まず、パスの比較（1）だけに頼る。** 確定した組にだけ引くので I/O は少ない。
    - **選んだファイルの複製を探す**（基準ファイルモード）: 自ペインで選んだファイルを**基準**に
      して、**逆ペインの現在フォルダー配下**から同じ内容のファイルを探す。基準と探索先は別の FS
      でもよい（各ファイルを自分の FS で読む）。報告するのは**基準を含み、かつ基準以外も含む組**
      だけで、基準と関係の無いサイズの群は 1 バイトも読まない。探索先で基準と同じパスに当たった
      ファイルは FS を問わず候補から外す（基準が自分自身と組になるのを防ぐ。安全側の見逃しへ倒す）。
      パスが違っても実体が同じ別名は、上の 3 段目（実体の ID）で畳む。**リンク（シンボリックリンク・
      ジャンクション等）は基準にしない**（リンクと実体を組にして実体を消すと、リンクが宙吊りになる。
      走査が配下のリンクを辿らないのと同じ規則）。
      ファイルを 1 つも選んでいない、2 ペインでない、どちらかのペインが実体のフォルダーでない一覧
      （検索結果など）のときは選べない。
  - **絞り込み**は検索と同じ書式（`*.jpg;*.png size:>1MB after:2024-01-01 attr:hidden` など。名前の
    読み方は[即時フィルター](#即時フィルター)と同じ）で、**走査で見つけたファイルにだけ**かける。
    フォルダーは絞らずに降り、基準ファイルにはかけない。中身を読む・サブフォルダーを辿る・タグを
    参照する・検索範囲を指定する条件（`content:` / `empty:` / `tag:` / `in:` / `exclude:`）と、
    読めない正規表現、**値を読めない条件**（`size:big` / `after:tomorrow` / `type:` など。条件として
    残らないので落とされたトークンにも載らず、検査しないと黙って外れる）は OK の時点で弾いて
    ダイアログを閉じない——黙って無視すると絞り込みが効かずに走査が広がり、削除候補が増えるため。
  - 判定は **サイズ → 先頭 64 KiB のハッシュ → 全体のハッシュ**（SHA-256）の段階比較で、次の段へ
    進むのは前の段で一致した組だけ。**サイズが一意なファイルは 1 バイトも読まない。** 先頭ブロックの
    時点で違えば全体は読まない。名前・拡張子・更新日時は判定に使わない（更新日時は下のキャッシュの
    照合にだけ使う）。
  - ファイルが先頭ブロックより短ければ、そのハッシュは既に全体ハッシュなので最後の段を飛ばす。
    「先頭だけ読んだ値」と「読み切った値」は**別のものとして扱う**（同一視すると先頭一致を内容一致
    として報告することになる）。
  - **重複と報告した組の内容は同じである**（最終判定が全体ハッシュのため。ただし次項のキャッシュの
    前提の下で）。逆に、一覧のサイズが実体とずれていると（一覧を取った後に変わった・クラウドが概算を
    返した）その組は見逃しうる。この機能の出口は削除なので、安全側は見逃しの方である。
  - **ハッシュはウィンドウ内でキャッシュする**（#2565）。同じウィンドウで走査を繰り返すと、前回
    計算したハッシュを読み直さずに使う。使うのは **同じ FS インスタンス・同じパスで、一覧のサイズと
    更新日時がどちらも前回と一致するとき**だけで、更新日時を持たない FS では使わない（書庫の中は
    書庫ごとに別の FS なので、別の書庫の同じ相対パスと取り違えない）。
    先頭ブロックのハッシュと全体のハッシュは別のものとして持つ（先頭だけの値を全体として使わない）。
    読めなかったファイルは記録しない。**基準ファイルには使わない**（基準のサイズと日時はダイアログを
    開いた時点のペインの一覧の値で、走査し直していない。一覧が古いと、日時が実際には変わっていても
    古い値で当たり、基準の旧い中身と同じファイルを基準の重複として出してしまう）。キャッシュは
    ウィンドウを閉じると消え、ディスクには保存しない。
    **前提: サイズと更新日時を保ったまま中身だけが変わったファイルは、前回の中身で判定される**
    （[フォルダーの同期](#フォルダーの同期)が中身を読まずに更新日時で「変わったか」を決めるのと
    同じ前提）。ただし同期は許容誤差つきの新旧比較で、こちらは日時の厳密一致による同一判定である。
    日時の粒度が粗い FS（FAT/exFAT の 2 秒きざみ、秒単位の SFTP・S3 など）では、同じ粒度の中で同じ
    サイズのまま書き直されたファイルにも前提が崩れる。日時を書き戻すツールで中身を書き換えた直後など、
    この前提が崩れうる場合は、ウィンドウを開き直してから走査する。
  - 0 バイトのファイルどうしも重複として報告する（内容が同じであるため。読む量はゼロ）。
  - シンボリックリンク / ジャンクションはファイル・フォルダーのどちらも対象外。フォルダーは
    ジャンクションの循環で走査が終わらなくなり、ファイルは独立した複製ではない（消しても容量は
    空かず、実体の側を「複製」と思って消せば参照元が壊れる）。判定は**属性ビットと項目種別の
    両方**で行う——`FILE_ATTRIBUTE_REPARSE_POINT` を立てるのはローカル FS だけで、
    SFTP / FTP はリンクを種別だけで表すため、属性だけを見るとサーバー上のリンクが実体と同じ組に
    並ぶ。件数は結果に併記する。名前代理でない reparse point のうち、重複除去のファイルは
    実体なので候補に入れ、DFS link・AppExecLink などは同じく対象外にする（[コピー](#コピー)と同じ
    規則, #2402）。
  - 逐次読みできない形式（RAR）は上限を超えるエントリの先頭だけを取り出せない。その場合は
    **そのサイズ群だけ先頭比較を飛ばし、全員を全体ハッシュで比べる**。1 件だけを全体ハッシュに
    しても先頭ハッシュを持つ相手とはキーが食い違い、内容が同じでも出会えないため。読めない
    こととは区別するので、「読み取れませんでした」には数えない。
  - 読めなかったフォルダー・ファイルがあっても走査は続き、件数を結果に併記する。**重複が 0 件でも、
    読めなかったものがあれば「見つかりませんでした」とは言わない**（その分だけ走査が不完全で、
    重複でないことを確かめられていないため）。
  - 走査は `JobManager` の Concurrent レーンで走り、進捗ダイアログでキャンセルできる。列挙中は
    総量が分からないため「計算中」と表示し、ハッシュ段に入ると転送速度と残り時間が出る。
    **キャンセルすると結果は出ない**（途中までの一覧を見せると、まだ調べていない場所にある相手を
    見落としたまま削除させることになる）。
  - 結果ダイアログは組ごとに「名前 / 場所 / サイズ」を並べる。**場所は走査起点からの相対パス**
    （起点直下は空欄）で、検索結果の場所列（#653）と同じ規約。実パスから導かないのは、ID ベースの
    クラウド FS（`gdrive://{id}`）では全行が同じ文字列になり、同名ファイルを見分けるという列の
    役目が消えるため。**選択したファイルが削除対象**で、
    「各組の 1 個目以外を選択」で機械的にまとめて選べる（この操作で全部が消える選び方にはならない）。
    削除は通常の削除経路をそのまま通るので、確認ダイアログ・ごみ箱・取り消しが効く。
  - 基準ファイルモードの結果では、基準は各組の先頭に並び、場所列に「（基準）」の目印が付く。
    **基準の行は選択できず、削除対象にならない**（選択の変更を拒否し、削除対象を組み立てる段でも
    除く）。ボタンは「基準以外を選択」になり、各組の基準以外をすべて選ぶ。削除は探索先（逆ペイン）
    の FS へ出す。
  - **ローカルに限らない**。列挙と読み取りができる FS はすべて対象。

#### 取り消し

- **動作**: 直前に完了したファイル操作（コピー / 移動 / 削除 / リネーム等）を取り消して元の状態へ戻す。既定のキーは `Ctrl+Z`（#2587。`Z` 単押しは #2586 で外した）。
- **詳細**:
  - 履歴は複数段で、取り消しを繰り返すと新しいものから順に取り消す。
  - すべての操作が取り消せるわけではない。可逆性の判定と取り消せない条件は [undo_redo.md](../../architecture/undo_redo.md) を参照すること。
  - 完全削除（`Shift+Delete` / `Ctrl+D`。#2585 で `Shift+D` から移した）は取り消せない。ただし**履歴には記録だけが積まれる**ので、
    直後の取り消しは「取り消せません」となり、その前の操作を取り消してしまうことはない。
    [ごみ箱の項目の完全削除](#完全削除)と[ごみ箱を空にする](#ごみ箱を空にする)も同じ扱いだが、
    そちらは**シェルの確認をキャンセルしたときだけ何も積まない**（実体が失われていないため）。
  - **途中の操作だけを取り消す**（`undo-history`、#1463）: 編集メニュー「取り消し履歴…」（コマンドパレット
    の `undo-history`。既定のキー割当は持たない）が履歴を新しい順に「時刻 / 操作 / 対象 / 場所 / 状態」で
    並べ、選んだ操作だけを新しい操作を残したまま取り消す（複数選択可）。他の操作に依存する段の扱い・
    実行の流れは [undo_redo.md の「取り消し履歴と任意選択 Undo」](../../architecture/undo_redo.md#the-undo-history-and-arbitrary-selection-undo-1463)
    を参照すること。

#### やり直し

- **動作**: [取り消し](#取り消し)で戻した操作を、もう一度実行する。既定のキーは `Ctrl+Y`（#2587）。
- **詳細**: 取り消した順とは逆順にやり直す。新しいファイル操作を行うとやり直し履歴は破棄される。

#### 閲覧

- **動作**: フォーカス中のファイルを、設定に登録した**閲覧専用アプリ（ビューアー）**で開く。
- **トリガー**: `V`、コマンドパレット。
- **詳細**:
  - Windows の関連付けに従う[ファイルの実行](#ファイルの実行)（`X`）とも、edit 動詞の
    [編集](#編集)（`E`）とも独立した枠。
  - 登録は設定ダイアログの「外部アプリ > ビューアー」、または `config.toml` の `[viewer]`。値は
    コマンドラインの**前置き**で、開くファイルのパスは引用符付きで末尾へ追加される。前置きには
    引数も書ける（`"C:\Program Files\…\app.exe" -readonly`）。
  - **開くアプリは対象の名前で決まる**（#1384）。`[[viewer.rules]]` を**上から順に**見て最初に
    一致した行の前置きで起動し、どれにも一致しなければ `[viewer] command` へ落ちる。パターンの
    書き方は[即時フィルター](#即時フィルター)と同じで、`;` 区切りの複数マスクを OR で見る
    （`*` / `?` を含まない綴りは部分一致、`m/…/` と書けば正規表現）。詳細は
    [設定仕様の 1.6](configuration.md#16-viewer-viewer)。
  - **一致した行に 2 つ以上のアプリを書いておくと、どれで開くかのメニューが出る**（#1919）。
    [ファイルの実行](#ファイルの実行)（`X`）側とまったく同じ意味で、器（`[viewer]` か
    `[[open_rules]]` か）が違っても行の読み方は 1 つ。フォールバック（`[viewer] command`）は
    1 本しか書けないので、どの行にも一致しなかったときにメニューが出ることはない。
  - 対象は**アクティブペインでカーソルのある 1 項目**だけ。チェック済みの複数選択は対象に
    しない（1 ファイルを見るための道具で、10 件を一斉に別プロセスで開くのは事故に近い）。
    ツリーにフォーカスがあるときも対象はアクティブペインのカーソル行で、ツリーの選択ノード
    （常にフォルダー）ではない。
  - [編集](#編集)（`E`）が #1490 で複数選択に対応したのに対し、**こちらは据え置く**。
    エディターは複数のファイルを 1 つのウィンドウで扱う道具だが、ビューアーはそうではない。
    #1384 で拡張子別の振り分けが入った後も、対象は 1 件のまま。
  - 起動は `CreateProcessW` を直接呼ぶ（`ShellExecuteW` は失敗しても成功値を返すことがあり、
    登録の打ち間違いを利用者へ返せないため）。
  - 次の場合は起動せず、理由をトーストで知らせる（無反応にはしない）。**理由ごとに別の文言**に
    する——直しに行く先が違うので、畳むと事実と違う案内になる。
    - ビューアーが未登録（振り分けも `command` も 1 件も無い）
    - 対象がフォルダー
    - 対象がローカルの実体ファイルでない（クラウド / アーカイブ / 疑似 FS / ごみ箱）。
      外部プロセスへ渡せる OS のファイルシステムパスが無いため。判定は
      [ターミナルをここで開く](#ターミナルをここで開く) / [ショートカット作成](#ショートカット作成)とは
      **別条件**で、あちらが「カレントが書き込み先になれるか」を見るのに対し、こちらは
      「一覧の項目をそのまま外部へ渡せるか」を見る
    - 振り分けはあるが対象の名前に一致する行が無く、`[viewer] command` も未登録（#1384）
    - 組み立てたコマンドラインが `CreateProcessW` の 32,767 文字の上限を超える。判定は
      **組み立てた結果**で起動 1 回ぶんごとに行い、超えるなら起動を試みない（#1490 と同じ規約。
      試みると「登録したアプリが悪い」と読める別の文言になる）
  - 拒否条件は**振り分けの解決より先**に見る。フォルダーや非ローカルの項目に「一致する行が
    ありません」と返すと、直す先がパターンだと誤って読める。
  - 検索結果ロケーション（`search://`）のヒット行は**起動する**。カレント自身は実体を持たない
    が、項目は実ローカルファイルだから。基底がクラウド・接続型（SFTP / FTP / WebDAV / S3）の検索では起動しない
  - 一覧が空でフォーカス行が無いときは、警告も出さずに何もしない。

#### ファイル一括作成

- **動作**: テンプレート（または空のファイル）から、連番の名前を付けたファイルを現在のフォルダーへまとめて作成する。コマンド名は `bulk-create`（エイリアス `new-files` / `bulk-new` / `filenewex`）。
- **トリガー**: メニューバーの「ファイル > ファイル一括作成...」、一覧の右クリック「新規作成」サブメニューの末尾、コマンドパレット。既定のキー割当は持たない。
- **詳細**:
  - ダイアログの入力は、種類・前置き・後置き・開始値・桁数・作成数・拡張子。
    - 種類の先頭は「空のファイル」で、続いて[テンプレートからの新規作成](#テンプレートからの新規作成)と同じ ShellNew テンプレートを並べる（`Command` / `Handler` 型は対象外）。
    - 名前は「前置き + ゼロ埋め番号 + 後置き + 拡張子」。桁数はゼロ埋めの最小桁数（0〜32）で、溢れた番号は切り詰めない。作成数は 1〜1000。
    - 拡張子はテンプレートを選んだときは固定、空のファイルのときは入力する。
    - 既定は、前置き＝テンプレートからの新規作成と同じ既定名＋空白、開始値 1、桁数 2、作成数 10。
  - プレビューに各名前と状態（作成 / 既存と衝突 / 使えない名前）を並べる。既存との照合は一覧のフィルター前の全項目に対して大文字小文字を区別せずに行い、I/O はしない。使えない名前は Windows のファイル名にならないもの（使えない文字・予約デバイス名・末尾のドットや空白・長すぎる名前）。**1 行でも「作成」以外があると OK を押せない**。
  - 実行はジョブ（`CreateFilesFromTemplateJob`、op `CREATE_FILES_FROM_TEMPLATE`、Exclusive レーン）で行う。プレビューの後に現れた同名（一覧に出ていない隠しファイル等）は上書きせず、その項目だけ失敗にして残りを続ける。完了トーストで作成数を知らせ、失敗があれば最初の失敗名と理由を添える。
  - 作成した操作は 1 回の[取り消し](#取り消し)で戻せる（作れた分だけをごみ箱へ送る）。やり直しは同じ名前・同じ中身で作り直し、既に埋まっている名前はその項目だけ失敗にする。取り消し／やり直しが一部だけ済んだときは、済んだ分と残りへ記録を分ける。
  - **ローカルの物理フォルダーを開いているときだけ実行できる**（テンプレートからの新規作成と同じ判定）。それ以外ではメニューが淡色になり、キーやコマンドパレットから呼んでもトースト「一括作成はローカルフォルダーでのみ行えます」で断る。

#### ショートカット作成

- **動作**: 選択された項目を指す Windows ショートカット（`.lnk`）を、現在のディレクトリに作成する。
- **トリガー**: メニューバーの「ファイル」、一覧のコンテキストメニュー、コマンドパレット（`create-shortcut` / `link` 等）。既定のキー割当は持たない。
- **詳細**:
  - 作成される名前は Explorer と同じ「`<元の名前> - ショートカット.lnk`」で、元の拡張子は名前の一部として残る。
  - 同名の `.lnk` が既にある場合、および複数選択で同名が競合する場合は「 (2)」「 (3)」… の連番で回避する。
  - 複数選択時は選択されたぶんだけ作成する。`..`（親ディレクトリ）は対象にしない。
  - 生成は `IShellLinkW` + `IPersistFile` で行い、作業ディレクトリにはリンク先の親フォルダーを設定する。
  - 作成した操作は[取り消し](#取り消し)できる（生成された `.lnk` を削除する）。
  - **ローカルのフォルダーを開いているときだけ実行できる**。クラウド／アーカイブ／疑似フォルダー（ピン留め一覧等）ではグレーアウトし、コンテキストメニューにも現れない。`.lnk` のリンク先はローカルの実体パスに限られるため、クラウドやアーカイブ内の項目も対象外となる。
- **関連**: `Ctrl+Shift` を押しながらのドラッグ＆ドロップでも、同じ命名規則で任意のフォルダーへショートカットを作成できる。

#### クリップボードにコピー

- **動作**: 選択項目を Windows クリップボードへ載せ、Explorer など他のアプリへ渡せるようにする。
- **トリガー**: メニューバーの「編集 > クリップボードにコピー」、ファイル一覧のコンテキストメニュー、
  コマンドパレット。既定のキーは `Ctrl+C`（#2587。ツリーにフォーカスがあるときは、ツリーで選んだノードが対象）。
  アドレスバー・プレビュー・入力欄にフォーカスがあるときは EDIT の既定動作（テキストのコピー）が働き、この束縛は効かない。
- **詳細**:
  - [コピー](#コピー)（`C`）はペイン間の転送を実行するコマンドで、こちらは**クリップボードに載せるだけ**の
    別コマンドである。
  - ローカルの選択はシェル製のデータオブジェクト（実体を持つ `CF_HDROP`）として載せる。
  - クラウド / アーカイブの選択は、遅延レンダリングの独自データオブジェクトとして載せる。貼り付け側が
    要求した時点で中身を取り出すため、コピー操作そのものは即座に終わる。
  - フォルダーを含む選択では、**渡す項目の一覧（配下の再帰列挙）も背景で用意する**（#1521）。
    列挙を待つのは貼り付け側が一覧を要求したときで、待つのもそのアプリのスレッドである。したがって
    コピーの瞬間に固まることはなく、列挙に失敗したときだけ後から警告トーストが出る。
  - 疑似フォルダー（ピン留め一覧・ドライブ一覧等）など、どちらの形式にもできない選択は警告トーストを
    出して何もしない。

#### クリップボードに切り取り

- **動作**: 選択項目をクリップボードへ載せ、貼り付け側に「移動」を指示する。
- **トリガー**: [クリップボードにコピー](#クリップボードにコピー)と同じ。既定のキーは `Ctrl+X`（#2587。対象は `Ctrl+C` と同じ）。
- **詳細**:
  - コピーに加えて `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` を付与し、切り取った項目を一覧上で
    薄く表示する（Explorer と同じ見た目）。
  - **ローカルファイルシステム限定**である。クラウド / アーカイブの選択は警告トーストを出して何もしない
    （遅延レンダリングでは貼り付けの回数も時点も確定せず、元を削除する契機を定義できないため）。

#### クリップボードから貼り付け

- **動作**: Windows クリップボードのファイルを、アクティブペインのカレントへ貼り付ける。
- **トリガー**: メニューバーの「編集 > クリップボードから貼り付け」、ファイル一覧の**余白**の
  コンテキストメニュー、コマンドパレット。既定のキーは `Ctrl+V`（#2587）。宛先はツリーにフォーカス
  があっても一覧にあっても、アクティブペインのカレント（メニューと同じ）。
- **詳細**:
  - コピーと移動のどちらになるかは修飾キーではなく、切り取り元アプリが指定した
    `CFSTR_PREFERREDDROPEFFECT` で決まる。
  - 貼り付け先は常にアクティブペインのカレントである。書き込み可能ならクラウドでもよく、
    [読み取り専用の場所](#読み取り専用の場所)、および実体を持たない検索結果ロケーションでは
    実行できない（メニュー項目は淡色になり、キー割当から呼んだ場合は警告トーストで返す）。
  - クリップボードの中身により 4 経路に分かれる。自分で載せたクラウド / アーカイブのデータは遅延
    レンダリングを経由せず直接転送し、`CF_HDROP` はローカルパスをソースとして転送し、他アプリの仮想
    ファイル（Outlook の添付など）は一時ディレクトリへ実体化してから転送する。4 つ目は
    **スマートペースト**（#1367）で、下の項に書く。
  - **スマートペースト**: クリップボードに**ファイル形式（`CF_HDROP` / 自前の仮想データ /
    `FileGroupDescriptor`）が 1 つも無いときだけ**、テキストか画像から新しいファイルを作る
    （合流点は `paste_to`）。ファイル形式が 1 つでもあれば従来の 3 経路が優先される。`CF_HDROP` が
    載っているのに取り出せなかったとき（他アプリが握っている等）も、テキストへは進まず警告トースト
    「貼り付けるデータを取得できませんでした」で返す（ファイルと名前のテキストを並べて載せるアプリで、
    ファイルを貼ったつもりが `.txt` になるのを避ける）。テキストの形式はあるのに空だったときも同じ
    トーストで返す。
    - 優先順は**テキスト、次に画像**である。テキストは UTF-8・BOM なし・改行は変換せずそのままの
      `.txt` で、空文字列のときは作らない。
    - 画像は、登録形式 `"PNG"` があればそのバイト列を（PNG シグネチャを検証し、確保の余りを
      `IEND` の終わりで切り詰めて）そのまま `.png` にする。無ければ `CF_DIB`（24 / 32bpp の `BI_RGB`、標準マスクの 32bpp `BI_BITFIELDS`）を PNG へ
      変換する。32bpp でアルファが全部 0 のときは不透明として扱う（ヘッダーがアルファマスクを明示して
      いれば透明のまま残す）。それ以外の形式は警告トースト
      「この形式の画像は貼り付けられません」で返す。変換と PNG 化は貼り付けた UI スレッドで行うため、
      画素数は約 6700 万（8K の正方形相当）で頭打ちにし、それを越える画像も同じトーストで断る。
    - 名前は `[file_operations] paste_name_format`（strftime 書式・拡張子なし、既定
      `clip_%Y%m%d_%H%M%S`。[設定](configuration.md#118-copy--move-behavior-file_operations)）で決まる。
      不正な書式、およびファイル名に使えない結果（`:` を含む・空）は警告ログを残して既定を使う。同名が
      あれば `名前 (2).txt` から連番を送る。
    - 宛先は**ローカルの物理フォルダー限定**である。カレントへ貼るときはメニュー項目が淡色になる
      （`needs_paste`）。
    - 作成は[テンプレートからの新規作成](#テンプレートからの新規作成)（#884）の Data と同じジョブ・記録
      （`CreateKind::FromTemplate`）である。[取り消し](#取り消し)はごみ箱送り、やり直しは同じバイト列で
      作り直す。そのため**取り消し履歴は貼り付けた中身を持ち続ける**（大きな画像を何度も貼ると、
      その分のメモリが履歴に残る）。履歴の件数に上限が無いのは他の操作と同じである。
    - カレントを表示しているときは、作った行へカーソルを合わせる（その場リネームには入らない）。
  - 移動の完了は、転送ジョブの成功が確定してから切り取り元アプリへ申告する。投入直後に申告すると、
    後で失敗・キャンセルされても相手には「移動完了」と伝わったままになるためである。
  - 実際の転送は[コピー](#コピー) / [移動](#移動)と同じジョブ経路に乗るため、進捗ダイアログ・上書き確認・
    [取り消し](#取り消し)の扱いも同じである。

#### 選択フォルダーへ貼り付け

- **動作**: Windows クリップボードのファイルを、ファイル一覧で選んでいる**サブフォルダーの中へ**
  貼り付ける。そのフォルダーを開く必要がない。
- **トリガー**: メニューバーの「編集 > 選択フォルダーへ貼り付け」、ファイル一覧のコンテキスト
  メニュー（対象がフォルダー 1 件のときだけ項目が出る）、コマンドパレット。**既定のキー割当は
  持たない**（`[keybindings]` に `paste-into-folder` として割り当てられる）。
- **詳細**:
  - [クリップボードから貼り付け](#クリップボードから貼り付け)との違いは**宛先だけ**である。
    コピー / 移動の決まり方（`CFSTR_PREFERREDDROPEFFECT`）・3 経路の振り分け・上書き確認・
    [取り消し](#取り消し)・移動の完了申告は、すべて同じ実装を通る。
  - ファイル形式が無くテキスト / 画像だけのクリップボードでは、[スマートペースト](#クリップボードから貼り付け)
    の経路になる。このときメニュー項目はカレントがローカルの物理フォルダーのときだけ有効で
    （クラウド / 書庫 / 検索結果などでは淡色）、それでも宛先がローカルの物理フォルダーでなければ、
    実行時に警告トースト「テキストや画像からのファイル作成はローカルフォルダーでのみ行えます」で返す。
    作った行へのカーソル移動はしない。
  - 対象は**ファイル一覧の選択がちょうど 1 件のフォルダー**のときだけである。マークが 1 件も
    無ければカーソル行が対象になり（[削除](#削除)などと同じ規則）、`..` は対象にならない。
    複数選択・ファイル選択のときはメニューに項目自体が出ない。
  - **ツリーにフォーカスがあるときは実行できない**。そのときの利用者の対象はツリーのノードで
    あり、一覧の選択で実行すると別の場所へ貼ることになるためである。キー割当から呼んだ場合は
    警告トーストで返す。
  - 宛先のファイルシステムは、カレントではなく**選んだ行から**解決する。したがって
    [検索結果](#検索モード)のヒット行がフォルダーであれば、そこへ直接貼り付けられる（カレントの
    `search://` は実体を持たないが、行が指すのは基底ファイルシステムの実体である）。ピン留め
    一覧・タグ一覧の行も同様に、その行自身の場所へ貼り付ける。
  - 宛先が[読み取り専用の場所](#読み取り専用の場所)のときは警告トーストで返す。行から宛先を
    導けない場所（ごみ箱・`drives://` などのセクション見出し）では、「選び直せば通る」場合とは
    **別の文言**で知らせる——フォルダーを選んでいるのに「フォルダーを選べ」と案内すると、
    誤った理由の警告になるためである。

#### クリップボード履歴から貼り付け

- **動作**: NextFiler の「クリップボードにコピー / 切り取り」が記録した過去の世代を一覧で選び、
  その世代をクリップボードへ載せ直してからカレントへ貼り付ける。
- **トリガー**: メニューバーの「編集 > クリップボード履歴から貼り付け」、ファイル一覧の余白の
  コンテキストメニュー、コマンドパレット。**既定のキー割当は持たない**（`[keybindings]` に
  `clipboard-paste-history` として割り当てられる）。
- **詳細**:
  - 記録するのは NextFiler の[クリップボードにコピー](#クリップボードにコピー) /
    [クリップボードに切り取り](#クリップボードに切り取り)だけである。他アプリのコピーは記録しない。
  - 新しい順に `[file_operations] clipboard_history_size` 世代（既定 15・0 で記録しない・上限 100）を
    保持する。同じ集合を載せ直すと先頭へ移り、種別（コピー / 切り取り）は最新の操作になる。
  - 選ぶとその世代をクリップボードへ載せ直し、以降は[クリップボードから貼り付け](#クリップボードから貼り付け)
    と同じ経路を通る。選んだ世代はクリップボードに残るので、Explorer にも貼り付けられる。
  - 切り取りの世代は、NextFiler での貼り付けで移動が完了すると履歴から消える。Explorer など他アプリへ
    貼って移動された世代は残り、選ぶと転送が「見つからない」で失敗する。
  - 設定で世代数を減らすと、次にコピー / 切り取りしたときか、一覧を開いたときに古い世代から捨てる。
  - 書き込めない場所（[読み取り専用の場所](#読み取り専用の場所)・検索結果など）では淡色で、
    載せ直しもしない。
  - 履歴はアプリ終了で消える（永続化しない）。履歴が空のときも淡色になる。

#### フルパスのコピー

- **動作**: 選択項目のフルパスを、**文字列として**クリップボードへコピーする。
- **トリガー**: コンテキストメニューの「パスのコピー」サブメニュー、メニューバーの「編集」、
  コマンドパレット。**既定のキー割当は持たない**（かつては `V` だったが、[閲覧](#閲覧)へ譲った）。
  `config.toml` の `[keybindings]` で `copy_path` を任意のキーへ割り当てられる。
- **詳細**:
  - ファイルの実体を載せる[クリップボードにコピー](#クリップボードにコピー)とは別で、載せるのは
    テキスト（`CF_UNICODETEXT`）だけである。したがってローカル限定の制約は無い。
  - 複数選択時は改行区切りで並べる。コピーした件数をトーストで知らせる。
  - クラウド / アーカイブなど仮想パスの表現はファイルシステムごとに決まる（ブラウザーで開ける URL か、
    アドレスバーへ貼り戻せる正規 URL か）。
  - 接続型 FS は、SFTP / FTP / S3 が `sftp://user@host:port/…` のようなスキーム URL、WebDAV が
    ブラウザーで開ける http(s) の URL になる。検索結果の行も同じ形（検索の基点から組む）。
  - ツリーにフォーカスがある場合は、ツリーで選択中のノードが対象になる。

#### 名前のコピー

- **動作**: 選択項目の名前（拡張子込み）だけを文字列としてクリップボードへコピーする。
- **トリガー**: [フルパスのコピー](#フルパスのコピー)と同じ入口。**既定のキー割当は持たない**
  （かつては `Shift+V`）。`[keybindings]` の `copy_name` で割り当てられる。
- **詳細**: 複数選択時の扱いはフルパスのコピーと同じ（改行区切り・件数トースト）。

#### フォルダーパスのコピー

- **動作**: 選択項目が属するフォルダーのパスを文字列としてクリップボードへコピーする。
- **トリガー**: コンテキストメニューの「パスのコピー」サブメニュー、メニューバーの「編集」、
  コマンドパレット。**既定のキー割当は持たない**（`[keybindings]` に `copy-parent-path`
  として割り当てられる。#1530 以前はコマンド名のカタログ非掲載で割当もできなかった）。
- **詳細**: 対象がすべてルート（親が無い）で 1 行も作れない場合は何もしない。

#### パス形式を指定したコピー

- **動作**: [フルパスのコピー](#フルパスのコピー)と同じ対象・同じ並べ方で、**綴りだけを変えて**
  クリップボードへコピーする。5 形式ある。

  | コマンド | 出力 |
  | --- | --- |
  | `copy-path-quoted` | `"C:\dir\a.txt"`（二重引用符で囲む） |
  | `copy-path-forward-slash` | `C:/dir/a.txt` |
  | `copy-path-double-backslash` | `C:\\dir\\a.txt`（ソースコード / JSON への埋め込み用） |
  | `copy-path-extended` | `\\?\C:\dir\a.txt` / `\\?\UNC\server\share\a.txt` |
  | `copy-path-short` | `C:\PROGRA~1\a.txt`（8.3 短縮形式） |

- **トリガー**: コンテキストメニューの「パスのコピー」サブメニュー、コマンドパレット。
  **メニューバーの「編集」には載せない**（形式違いで 5 項目増えると帯が縦に伸びるため）。
  既定のキー割当は持たず、`[keybindings]` で上表のコマンド名へ割り当てられる。
- **詳細**:
  - **対象は選択項目のフルパスだけ**である。名前のコピー・フォルダーパスのコピーに形式違いは
    無い（名前はパスではなく、フォルダーパスは形式を替える用途が薄いため）。
  - **区切りの入れ替え・`\\?\`・8.3 はローカル / UNC のパスにしか適用しない。** クラウドの
    Web URL やアーカイブの正規 URL は綴りを変えると貼り付け先で開けなくなるだけなので、
    [フルパスのコピー](#フルパスのコピー)と同じ表現をそのまま出す。**行は落とさない**
    ——混在選択で「その形式にできない項目だけ黙って消える」ほうが害が大きく、件数トーストも
    選択と食い違ってしまうためである。引用符だけは例外で、空白を含む URL にも要るため
    全ファイルシステムへ適用する。
  - 引用符付きの形式は、名前に `"` を含む項目（ローカルでは作れないがクラウドでは作れる）でも
    **エスケープしない**。Windows のコマンドライン引数のエスケープ規則はシェルごとに違い、
    1 つに決めると別のシェルで壊れるためである。
  - 8.3 形式は `GetShortPathNameW` で引く。**短縮名を引けなかった項目は元のパスのまま出し、
    その件数をトーストで知らせる**。黙って別の形式を貼ると、利用者は 8.3 のつもりの文字列を
    8.3 でしか通らない場所へ貼ることになる。なお 8.3 の生成が無効なボリュームでは
    この API は失敗せず、短縮の要らない部分をそのまま返す（＝入力と同じ文字列になりうる）。
  - **メニューの有効条件は[フルパスのコピー](#フルパスのコピー)と同じ**（対象があれば有効）で、
    「ローカルの物理パスのときだけ」へは絞らない。絞る材料が無いためである——有効条件が見る
    のはアクティブペインのカレントであって対象ではなく（ツリーにフォーカスがあるときは
    別の場所を指す）、8.3 に至っては可否の判定自体がファイル I/O を伴い、到達不能な共有では
    メニューを開くだけで UI スレッドが止まる。

#### フォルダー構造のコピー

- **動作**: 配下の**フォルダーだけ**を、相対パスの複数行（CRLF 区切り・末尾改行なし）として
  クリップボードへコピーする（#1365）。[一括作成](#一括作成)へ貼り付けて、フォルダー構成を
  別の場所へ複製するためのもの。
- **トリガー**: コンテキストメニューの「パスのコピー」サブメニュー、コマンドパレット
  （`copy-dir-tree`）。既定のキー割当は持たない。
- **対象と基準**:
  - 一覧で**フォルダーを選んでいれば**それらが対象で、各行は選んだフォルダー名から始まる
    （`Template`、`Template\sub`、`Template\sub\a` …）。選択中のファイルは無視する。
  - 選択が無ければ（カーソルが `..` か空の一覧）、**カレントの配下全体**が対象で、カレント自身の
    行は出さない。検索結果・ピン留め・タグなど配下を持たない一覧では対象なしになる。
  - 選択がファイルだけなら対象なしとしてトーストで知らせる（カレント全体へは倒さない）。
  - ツリーにフォーカスがあれば、選択ノードが対象で行はノード名から始まる。
- **詳細**:
  - 列挙はバックグラウンドのジョブで行い、深さ優先・名前の大文字小文字を無視した順に並べる。
    ジャンクション / シンボリックリンクのフォルダーは行を出すが中へは降りない。
  - 相対パスは辿った名前を `\` でつないで作る（FS を問わず `\`）。
  - 読めなかったフォルダーがあれば、その数を添えた警告トーストにする（コピーした構造は不完全）。

#### 登録フォルダーへコピー / 移動

- **動作**: 宛先を[登録フォルダー](registered_folders.md)から選んで、選択項目をコピー / 移動する。
- **トリガー**: `Ctrl+K`（コピー）/ `Ctrl+M`（移動）、コマンドパレット。
- **詳細**:
  - 登録フォルダーの一覧ダイアログが「コピー」/「移動」ボタン付きで開き、そこで選んだパスが宛先になる。
    2 ペイン表示である必要は無い。
  - 登録フォルダーが 1 件も無いときは警告トーストを出して何もしない。
  - 登録フォルダーとして検索結果・タグの一覧など、実体を持たない合成ビューは選べない
    （選んでも実行できずエラーで返す, #2256）。
  - 宛先がカレントと同じ場合は何もしない。以降は[コピー](#コピー) / [移動](#移動)と同じジョブ経路で、
    進捗ダイアログ・上書き確認・[取り消し](#取り消し)も同様に働く。
  - **リストビューにフォーカスがあるときのコマンド**である。ツリーにフォーカスがある状態の
    `Ctrl+K` / `Ctrl+M` を押しても何もしない（`Ctrl`+英字は素の英字へフォールバックしないので、
    `C` / `M` の通常のコピー / 移動にもならない。#2585 で `Shift+C` / `Shift+M` から移した）。
    コマンドパレットから実行した場合も、パレットを畳むときにフォーカスが一覧へ戻ってから
    コマンドが走るので、対象は常に一覧の選択になる。
  - 対象と出所 FS は[コピー](#コピー) / [移動](#移動)と同じ規則で項目ごとに決まる。横断集約一覧
    （`pinned://` / `tag://{id}`）の行は行ごとの実 FS で投入され、アクティブペインのカレント
    （セクション疑似 FS）は使わない（#1545 / #2079）。

#### フォルダーの同期

- **動作**: アクティブペインのフォルダーを同期元、逆ペインを同期先として、差分をプレビューしてから
  まとめて転送する。
- **トリガー**: メニューバーの「編集 > フォルダーの同期…」、コマンドパレット。既定のキー割当は持たない。
- **詳細**:
  - **2 ペイン表示のときだけ**実行できる。シングルペインではトーストで知らせて何もしない。
  - 同期元・同期先のどちらかが**実体のフォルダーでない一覧**のときは走査すら始めず、トーストで
    知らせて何もしない（#2256 / #2289）。対象は、検索結果・タグ集約のような合成ビュー、
    セクション見出し（ホーム・ピン留め・タグ・ドライブ・クラウド・WSL）、クラウドの合成ルート
    （OneDrive / SharePoint のルート・SharePoint のサイト・各サービスのルート）、ごみ箱。
    いずれも別の場所にある実体を並べた一覧で、そこに物を置けず、配下も同じ場所として列挙できない。
    同期元にすると、コピーは必ず失敗するのにミラーの削除だけが同期先で成立してしまう。
    その配下の実体（ドライブ `C:\`・WSL のディストリビューション・実クラウドフォルダー）は対象外で、
    通常どおり同期できる。
  - Shell 名前空間（PC・コントロールパネル・`shell:` の場所）がどちら側にあっても走査せず、
    別文言のトーストで知らせる（#2297）。一覧が実フォルダーでも（`shell:SendTo` 等）Shell 経由の
    一覧からは読み書きできず、同期元にするとコピーは必ず失敗するのにミラーの削除だけが成立する
    ため。同期先にしても書き込めないのでコピーも削除も成立せず、実行できない計画を見せるだけになる。
    ごみ箱は前項の一覧の扱い。
  - 同期元と同期先が同じ場所、または入れ子になっている組み合わせは走査すら始めない。ミラーは
    「同期先にしか無い」項目を削除するため、同期先が同期元の親だと同期元自身を消してしまうためである。
  - 走査 → プレビュー → 実行の 3 段で進む。走査と実行はバックグラウンドジョブ（進捗・キャンセル付き）に
    出すため、深いフォルダーでも UI が固まらない。
  - プレビューダイアログで操作の一覧を確認してから実行する。モードは
    **更新**（同期先に無いもの・同期元のほうが新しいものだけを送る。既定）と、**ミラー**（同期先を
    同期元と同一にする。同期先のほうが新しくても上書きし、同期先にしか無い項目は削除する）の 2 種。
  - 一覧には**走査で見つかった差分の全行**を走査順に並べ、行ごとに操作（→ コピー / → 上書き /
    ← コピー / ← 上書き / 削除 / 何もしない）と理由（左のみ・右のみ・内容が違う・サイズが違う・
    左が新しい・右が新しい）を出す（#1383）。更新モードで送らない行（右のほうが新しい・右にしか
    無い）も「何もしない」として並ぶ。実行順は一覧の並びと独立で、常に削除 → コピーの順。
  - **行ごとの上書き**（#1383）: 選択した行（複数可）に「→ 右へ」「← 左へ」「除外」「既定に戻す」を
    当てられる。既定と違う操作になった行には `*` が付く。
    - 「← 左へ」は同期先の版を同期元へコピーする（同期元に同名があれば上書き）。同期先にしか無い
      行にも使え、ミラーでも削除せず同期元へ持ってくる。**同期元にしか無い行と種別違いの行には
      使えない**（前者は同期元の削除を、後者は種別の置き換えを意味するため）。
    - 「→ 右へ」は同期先にしか無い行では削除になる（更新モードでも、明示すれば消す）。
    - 「除外」はその行に何もしない。
    - 上書きは相対パスで覚えるので、モードを切り替えても、下の「内容も比較」で走査し直しても残る。
    - サマリは右→左の件数を別に数える（同期元が書き換わることを読み取れるように）。
  - **日付を無視**（#1383）: 新旧だけの差を差分として扱わず、サイズ（と内容比較を有効にしたときは
    内容）だけで判定する。計画の段で効くので走査し直さない。
  - **内容も比較**（#1383）: 同名・同サイズのファイルの組を中身まで比べる（フォルダー比較マークの
    内容比較と同じ SHA-256 の段階比較）。走査の段で効くため、切り替えるとプレビューを閉じて走査し
    直す。中身が一致した組は日付が違っても差分から外す（転送しない）。サイズ・日付が同じでも中身が
    違えば「内容が違う」として転送の対象になる。更新モードでは同期先のほうが新しい組は守る
    （日付を無視するときは守らない）。読めなかった組は「違う」とは扱わず日付で判定したまま残し、
    件数をサマリに出す。
  - 日付を無視・内容も比較の選択はモードと同じくセッション内で覚え（config へは保存しない）、
    次回の走査・プレビューの初期値になる。
  - 差分が 1 件も無い場合は、**内容まで比べた走査に限り**トーストで知らせてプレビューを開かない。
    内容比較なしの走査で差分ゼロのときは空のプレビュー（実行ボタンは無効）を開く——日付・サイズが
    同じで中身だけ違うファイルは内容比較なしでは差分に現れず、「内容も比較」はプレビューから
    しか選べないため（#1383）。読めなかったフォルダー、内容を読めなかったファイル、または
    同期対象から外したリンクがあるときも、件数を示すために空でもプレビューを開く。
  - ジャンクション / シンボリックリンク（中身を透過的に読めない reparse point）は左右どちらの
    側でも中へ降りず、同期対象から外して件数をサマリに出す（「リンク N 件は対象外」）。左の
    実フォルダーと組になった右のジャンクションも同じで、降りない（#2732。降りるとミラーが
    リンク先——同期先の外——のファイルを消したり書き込んだりする）。重複除去ファイルのように
    中身を透過的に読めるものは実体として同期する。
  - 名前照合の大文字小文字の区別は、両ペインのファイルシステムの能力から決める。
  - **更新日時の新旧は許容誤差を超えた差だけで付ける**（`[file_operations]`
    `timestamp_tolerance_secs`。既定 2 秒。#1485）。FAT/exFAT と書庫の中は日時を 2 秒きざみ
    でしか持てず、クラウドとの往復でも秒未満が丸められるため、厳密比較にすると中身の同じ
    ファイルが恒久的に「新しい」と出続ける。判定は[フォルダーの同期](#フォルダーの同期)と
    同じ索引を通るので、同じ 2 つのフォルダーがマークと同期プレビューで食い違うことはない。
  - ディレクトリ同士は**存在の有無だけ**を見る（サイズは常に 0、更新日時は直下エントリの増減で
    動くだけで中身が新しいことを意味しない）。種別違い（一方がファイル・他方がディレクトリ）は
    「逆ペインに無い」として扱う。

#### リンク作成

- **動作**: 選択された項目を指すリンク（シンボリックリンク / ハードリンク / ジャンクション）を、
  入力した宛先フォルダーへ**出所と同じ名前**で作成する（#1342）。
- **トリガー**: メニューバーの「ファイル」、一覧のコンテキストメニュー（出所がローカルの実体のとき
  だけ現れる）、コマンドパレット（`create-link` / `symlink` / `hardlink` / `junction` / `mklink`）。
  既定のキー割当は持たない（`[keybindings]` で割り当てられる）。
- **詳細**:
  - **宛先入力ダイアログを常に出す**。初期値は反対ペインの現在フォルダー（1 ペインなら自分の
    現在フォルダー）で、[コピー](#コピー)の宛先入力と同じ入力欄・履歴・登録フォルダー補完を持つ。
    `[confirmations] ask_transfer_destination` には従わない——種類を選ぶ行があるため。
  - ダイアログの「種類」は 2 択:
    - **シンボリックリンク** — ファイルにもフォルダーにも作れる。Windows では作成に特権が要り、
      開発者モードが無効で管理者でもなければ失敗する（理由はトーストで案内）。
    - **ハードリンク / ジャンクション** — 対象がファイルならハードリンク、フォルダーなら
      ジャンクション。どちらも特権不要。ハードリンクは出所と同じボリュームに限られる（別ボリューム
      は理由をトーストで案内）。ジャンクションはネットワークパスを指せない。
  - 「相対パスで作成」チェックはシンボリックリンクにだけ効く。宛先フォルダーから見た相対形
    （`..\src\a.txt`）で保存するので、共通の親ごと移動・改名してもリンクが生きる。別ドライブ
    など相対にできないときは絶対パスのまま作る。
  - 宛先に同名の項目があるときは[上書き確認](#コピー)と同じダイアログを出す。「上書き」は既存が
    ファイル・リンク・**空の**フォルダーのときだけ置き換え、中身のあるフォルダーは失敗させる
    （木を消さない）。置き換えは**既存を一時名へ退避 → リンクを作成 → 退避を削除**の順で行い、
    作成に失敗しても既存は元の名前へ戻る（先に消す順序だと、特権不足や別ボリュームで作成が
    失敗したときに既存だけが消える）。元の名前へ戻せなかったとき（戻し先が作りかけのジャンクションの
    器や他のプロセスの項目で埋まっている等）は既存を一時名（`{名前}.replaced`）のまま残し、その名前を
    元の失敗に添えてモーダルで知らせる（#2359）。退避を消せず巻き戻しで作ったリンクも消せなかった
    とき（作成はできるが削除できない ACL の下で、退避を他のプロセスが開いている等）は、リンクが
    元の名前に残る。そこにあるのが作ったリンク自身だと確かめられたとき（作成直後に控えた種別・
    作成日時と一致）だけ、このリンクは失敗した操作の実績として履歴に載り、取り消しで消せる——
    取り消しが消すのはリンクだけで、既存は一時名のまま残る（#2362）。このときはエラーの文言にも、
    元の名前に作ったリンクが残っていることとリンクを消せなかった理由を添え、取り消しで消せるときは
    その旨も添える（#2365。同じ操作で先に別の名前の置き換えが成功していても、残ったリンクは置き換えたリンクとは
    別に履歴へ載るので添える（#2380。同じ名前を先に上書きしていたときは、その名前ごと取り消さないので添えない）。やり直し（Redo）の失敗は履歴に載らないので添えない）。照会が失敗して
    確かめられないときは、作成直後の控えがあれば載せ（文言は「残っている可能性」）、取り消しの時点で
    控えと照合し直してから消す。控えも無ければ載せず、文言にも添えない（他のプロセスの項目を
    取り消しで消さないため。#2369）。既存が**リンク先そのもの**（1 ペインで宛先を初期値のまま
    にしたときの選択元）なら置き換えを断る——ハードリンクなら元を消して作成に失敗し、
    シンボリックリンクなら元が自己参照になるため。「両方残す」は複製と同じ `foo~1.txt` の採番。
    設定 `[file_operations] unattended` はコピーと同じく効く。
  - 複数選択時は選択されたぶんだけ作成する。`..`（親ディレクトリ）とルート（ドライブ等）は
    対象にしない。ツリーにフォーカスがあればそのノードが対象。
  - 作成した操作は[取り消し](#取り消し)できる（生成したリンクをごみ箱へ送る。リンク先の実体には
    触れない）。やり直しは記録した名前で同じ場所へ作り直す。**上書きして作ったリンクは取り消さない**
    （既存を消しているため）。同じ操作で新規に作ったリンクと巻き戻しで残ったリンクだけを取り消し、
    上書きした分は残して、その件数を取り消しのときにトーストで知らせる（黙って一部だけ戻さない。
    #2380）。同名の出所を複数選んで同じ操作の中で作ったリンクを上書きしたときは、失ったのが
    その操作自身のリンクだけなので上書きに数えず、今あるリンクを取り消す。やり直しも記録したリンクだけを作り直す。全件が上書きだった操作は取り消せない（履歴には
    残る）。ハードリンクはごみ箱の中でも同じ実体を指し続けるので、
    取り消してもファイルのリンク数は減らず、やり直すと 1 本増える（コピーの取り消しがごみ箱に
    複製を残すのと同じ。ごみ箱を空にすれば消える。2026-09-14 の実機検証で実測）。
  - **出所・宛先ともローカルの実体パスに限る**。クラウド／アーカイブ／疑似フォルダーの項目を
    選んで実行した場合、および宛先にそれらを入力した場合は「ローカル限定」のトーストで返し、
    何も作らない。
- **実装**: 種別の分岐は `domain::link`（`LinkMode` → `LinkKind`）、FS の能力は
  `WritableFileSystem::supports_link_creation` / `create_link`、ジョブは `CreateLinksJob`
  （`file_op::CREATE_LINKS`）、Undo は `OperationRecord::Link`。
- **関連**: [ショートカット作成](#ショートカット作成)は `.lnk`（シェルのショートカット）を
  **カレント直下に自動一意名で**作る別コマンド。

---

### ナビゲーション

#### 実行とディレクトリ移動

- **動作**: アクティブペインでカーソルのある 1 項目（ダブルクリックならその行）の種類に応じて
  「開く」アクションを実行する。チェック済みの複数選択は対象にしない。
- **トリガー**: `Enter` キー、マウスダブルクリック、コンテキストメニューの「開く」、コマンドパレット。
- **詳細**:
  - 項目が `..`（親ディレクトリ）の場合：1つ上の階層へ移動する（`BackSpace` と同等）。
  - 項目がディレクトリの場合：そのディレクトリの中へ移動する。
  - 項目がアーカイブ（ZIP等）の場合：アーカイブ内を仮想フォルダーとして開く。
  - 項目がファイルの場合：関連付けられた既定のアプリケーションで実行する。
  - **フォルダー行の行き先は入口に依らない。** 活性化（`Enter` / ダブルクリック）、
    コンテキストメニューの「開く」／コマンドパレット、[ファイルの実行](#ファイルの実行)（`X`）は
    同じ 1 か所（`listview_notify_handler::open_directory_listing_item`）へ合流する。
    疑似ルートの合成リスティング（`onedrive-root://` / `sharepoint-root://` /
    `sharepoint-site://` / `cloud://` / `pinned://`）の行は「現在地の子」ではなく各サービスの
    実体を指すため、現在地との連結ではなく**行のロケーションそのもの**を開き、未ログインの
    サービスルートならログイン確認を挟む。入口ごとに分岐を書くと、同じ行なのに `Enter` では
    開けて「開く」ではエラーになる食い違いが出る（#1718 が踏んだ形。実測では
    `このスキームには対応していません: onedrive-root://` のモーダルで止まっていた）。
  - ドラッグ滞留の[スプリング遷移](../ui/listview.md)だけはこの合流点を通らない。合成リスティングでは
    ログイン確認のモーダルがドラッグ中に出てしまうため、同じ判定を引いて**遷移しない**側に倒す。
  - **行の上のダブルクリックに `[navigation.double_click]` の割り当てがある修飾キー（Ctrl/Shift/
    Alt）が押されていれば、活性化の代わりにそのコマンドを実行する**（#1737）。対象は
    ダブルクリックした行 1 件（その行がクリック前にチェック済みならチェック集合）。詳細は[listview.md のダブルクリックの行き先](../ui/listview.md#where-a-double-click-goes-1506)・
    [configuration.md の 1.17](configuration.md#117-default-navigation-behavior-navigation)。

#### 親ディレクトリへ移動

- **動作**: 現在のディレクトリの親（1つ上の階層）へ移動する。
- **トリガー**: `BackSpace`、コマンドバーの「上へ」ボタン、コマンドパレット、**一覧の余白の
  ダブルクリック**（設定 `[navigation] blank_double_click_go_up`、既定オフ）、**左ペインの `←` /
  右ペインの `→`**（設定 `[navigation] side_arrow_go_up`、既定オフ。詳細表示でグループ表示して
  いないときだけ, #1482）。
- **詳細**:
  - ドライブのルート（`C:\` 等）の親は `drives://`（ドライブ一覧）で、「上へ」はそこへ移動する。
    親の無い場所（UNC 共有のルート・クラウドや SFTP 等のルート・`drives://` / `cloud://` などの
    セクション）では移動せず、その場所を読み直すだけになる。**一覧の `BackSpace` に限り**、設定
    `[navigation] root_backspace_drives`（既定オフ, #1482）をオンにすると親の無い場所から
    `drives://` へ移動する（`drives://` 自身・検索結果などの合成ビューは対象外）。
    詳細は [configuration.md の 1.17](configuration.md#117-default-navigation-behavior-navigation)。
  - **一覧の余白のダブルクリックは既定では何も起きない**（`[navigation]
    blank_double_click_go_up`、#1506）。オンにすると詳細表示・グリッド表示で行に当たらない
    ダブルクリックがこの「上へ」になる。余白の定義はクリックで選択が解除される範囲と同じで、
    列ヘッダー帯・グループ見出し帯・ツリービューは対象外。詳細は
    [configuration.md の 1.17](configuration.md#117-default-navigation-behavior-navigation)。
  - **[即時フィルター](#即時フィルター)中の扱いは設定で選べる**（`[filter] clear_on_go_up`、既定オフ）。
    オンにすると、絞り込みが掛かっているあいだの「上へ」は移動せず**まずフィルターを解除**し、
    もう一度押して親フォルダーへ移動する。オフ（既定）ならフィルター中でも 1 回で移動する。
    [保持フィルター](#フィルターの保持を切り替え)（#1347）はフォルダーを跨いで効くものなので、
    保持語だけが掛かっているときはオンでも解除に充てず 1 回で移動する。
    詳細は [configuration.md の 1.13](configuration.md#113-quick-filter-and-always-hidden-filter)。
  - 2 段階になるのは、**絞り込みが実際に掛かっている状態で**「上へ」が呼ばれたときだけである。
    一覧の `..` 行を Enter / ダブルクリックで開く操作（[実行とディレクトリ移動](#実行とディレクトリ移動)）と、
    ドラッグ滞留のスプリング遷移はフィルター中でもそのまま移動する。`..` は絞り込みの照合語に
    依らず常に表示されるので、この導線は設定をオンにしても残る。
  - **コマンドパレットから実行する「上へ」は、設定に関わらず 1 回で移動する。** パレット
    （`:`）は開いた時点で即時フィルターを解除する（[コマンドパレット](#コマンドパレット)の既定の
    挙動で、一覧はその場で全件表示に戻る）ため、コマンドを選ぶ時点で隠れている行が無い。
    ここで 1 回目を解除に充てると、画面が何も変わらないまま操作が 1 回空振りする。

#### 履歴を戻る / 進む

- **動作**: アクティブペインのナビゲーション履歴を 1 つ戻る / 進む。
- **トリガー**: `Alt+←` / `Alt+→`、マウスのサイドボタン（戻る / 進む）、コマンドバーの
  「戻る」「進む」ボタン、コマンドパレット。
- **詳細**:
  - 対象は常にアクティブペインで、ツリービューにフォーカスがあっても変わらない。履歴はタブごとに
    独立している。
  - 親フォルダーへの移動（`BackSpace`）とは別物である。戻る先は「1 つ上の階層」ではなく「直前に
    開いていた場所」で、[ペインのパス同期](#ペインのパス同期)のような通常のナビゲーションもここに積まれる。
  - メニューバーには載せない（[親ディレクトリへ移動](#親ディレクトリへ移動)と同じくキーボード /
    マウス / コマンドバー / パレット専用）。戻り先・進み先が無いときは、コマンドバーのボタンが無効に
    なり、コマンドパレットの候補にも出ない。
  - 数段まとめて戻る / 進むには[履歴の一覧](#履歴の一覧)を使う。

#### 履歴の一覧

- **動作**: アクティブペインのナビゲーション履歴をポップアップに新しい順で並べ、選んだ地点へ直接移動する（Total Commander の `Alt+↓`（`cm_DirectoryHistory`）相当。Issue #1389）。
- **トリガー**: `Alt+↓`、コマンドパレット（`history-list` / `history` / `dir-history`）。
- **詳細**:
  - 並べるのは[履歴を戻る / 進む](#履歴を戻る--進む)と同じスタック（タブごとに独立）で、**現在地はチェック印付きの無効項目**として出る。現在地より上が「進む」側、下が「戻る」側。**戻る側も進む側も同じ一覧に出る**ので、一度戻った後の進み先もここから選べる。
  - 現在地以外の行には上から順に `1`〜`9` の数字キーが付く（進み先が無い通常の状態では `1` が直前の場所）。`↑` / `↓` / `Enter` / `Esc` と、先頭文字の打鍵による送りはほかのポップアップと同じ。
  - 選んだ地点への移動は**履歴の位置を動かす**だけで、新しい場所として積まない（[履歴を戻る / 進む](#履歴を戻る--進む)と同じ `peek → 列挙成功 → 確定` の流れで、種別は `NavKind::Jump`）。したがって 2 つ前へ戻っても「進む」でその 2 件へ順に戻れる。アドレスバーの履歴ドロップダウン（入力履歴）にも登録しない。
  - 現在地の前後それぞれ 30 件で打ち切る。打ち切った分は「他 N 件は表示していません」の無効項目で明示する。
  - 履歴が現在地 1 件だけでも開く（無効の現在行だけが出る）。コマンドパレットの候補には、戻り先か進み先のどちらかがあるときだけ出る。
  - ポップアップはアクティブペインの一覧の左上に出る（ユーザーコマンドのランチャー・タグのクイック付与と同じ位置。マウスカーソルの位置には出さない）。
  - 対象は常にアクティブペインで、ツリービューにフォーカスがあっても変わらない。Omnibar に入力中は束縛表が効かないので、そこでの `Alt+↓` はコンボボックス既定のドロップダウンのまま。

#### 場所へ移動

- **動作**: 登録フォルダー・ピン留め・ドライブ・定番フォルダー・訪問履歴を Omnibar の 1 つの候補一覧にまとめ、絞り込んで選んだ場所へアクティブペインを移動する（File Pilot の GoTo 窓、Directory Opus の FAYT Folders mode に相当。Issue #1425）。
- **トリガー**: コマンドパレット（`go-to-place` / `places` / `jump`）。**既定のキー割当は持たない**（#1379 の原則「空きがあっても配らない」。`[keybindings]` から割り当てられる）。カテゴリーは Navigation。
- **詳細**:
  - 器は Omnibar のコマンドパレットと同じ（`OmnibarMode::Go`）。文字入力で絞り込み、`↑` / `↓` で選択、`Enter` またはクリックで確定、`Esc` で解除する。打鍵の扱いは `Command` / `Tabs` と同じ `CommandInputKeyHandler` を共用する。
  - 並びはグループ順「登録フォルダー → ピン留め → ドライブ → 定番フォルダー → 訪問履歴」。行は `接頭辞: 名前  —  表示パス`（日本語表示の接頭辞は 登録 / ピン / ドライブ / 定番 / 履歴）。
  - 同じ場所（正規 URL）の行は先のグループだけを残し、落とした候補の名前とキーワードは残る行の検索語へ引き継ぐ（ホームをピン留めしても `home` で引ける）。ドライブ行は「そのドライブで最後に居た場所へ入る」（#1350、`navigate_to_drive`）別の動作なので、同じルートを指すパスの行と重ねても落とさない。最後に居た場所を表示パスとして併記する。
  - 定番フォルダーは `BuiltinFolder::ALL`（home / desktop / documents / downloads / music / pictures / videos）。表示名は Explorer のローカライズ名で、英語名（`/downloads` と同じ綴り）でも引ける。登録フォルダーはエイリアス（#1461）でも引ける。
  - 絞り込みは名前・表示パス・キーワードそれぞれへの `fuzzy_score` の最大値の降順で、安定ソート（同点はグループ順）。
  - 行は開いたときに 1 度だけ組む。UI スレッドで応答待ちを起こす問い合わせ（ボリュームラベル、ピンのシェル表示名）はしない。
  - 確定するとモードを畳んでから、アクティブペインをその場所へ移動する。ペインを移ると畳む（`ModeBinding::Pane`。`Command` / `Tabs` と同じ）。
  - 開き方は既存の入口に揃える。ピン留めの行はホームのピン留め一覧と同じ（クラウドのサービスルートはログイン確認、ドライブのルートは #1350 の入場）。それ以外のパスの行は、Google Drive / Box で未ログインならアドレス欄の Enter と同じくログイン確認を挟む。
  - 登録フォルダーの一覧（`Ctrl+B`、[registered_folders.md §3.2](registered_folders.md#32-bookmarks-dialog)）は管理 UI と転送先の選択を兼ねるので置き換えない。
  - 対象は常にアクティブペイン基準で、ツリービューにフォーカスがあっても開ける。
  - 範囲外: 自由入力のパス確定とサブフォルダー補完の統合（パス入力は[パス直接入力](#パス直接入力)と `Edit` モードが担う）、タブごとの戻る / 進むスタックを候補源にすること、ボリュームラベルの表示。詳細は [address_bar.md §13](../ui/address_bar.md#13-go-to-place-1425)。

#### ごみ箱を開く

- **動作**: アクティブペインでごみ箱（シェル名前空間）を開く。
- **トリガー**: メニューバーの「ディレクトリ > ごみ箱を開く」、コマンドパレット。フォルダーツリーの
  ごみ箱ノードからも同じ場所へ移動できる。
- **詳細**:
  - ツリーは非表示にできるため、ツリーのごみ箱ノードだけを導線にすると[復元](#復元)へ到達
    できない状態が作れてしまう。ツリーの表示状態に依らない入口としてメニューとパレットに置く。
  - 行き先はツリーのごみ箱ノードと同じシェルの解析名。ごみ箱の実体（`C:\$Recycle.Bin`）を
    物理パスとして開いてもシェルの復元機能は使えないため、そちらへは移動しない。

#### 仮想ごみ箱を開く

- **動作**: 仮想ごみ箱の**復元画面**（#2714）を開く。退避フォルダー（exe の隣の `virtual-trash\`）の
  各単位の `manifest.toml` を読んで一覧し、再起動後も退避した物を戻せる。
- **トリガー**: メニューバーの「ディレクトリ > 仮想ごみ箱を開く」、コマンドパレット
  （`open-virtual-trash`、別名 `vtrash` / `virtual-trash`）。既定のキー割当は持たない。
- **詳細**:
  - **列**: 削除日時 / 名前 / 元の場所 / 状態。
  - **状態**（4 種）: 「戻せます」／「一部のみ削除」（出所の削除が途中で止まったフォルダー。戻せる）／
    「元の場所が不明」（旧形式でローカルの絶対パスを補えない。戻せない）／
    「記録を読めません」（`manifest.toml` が無い・読めない単位。戻せない、完全な削除は可）。
  - **ボタン**: ［元に戻す］／［完全に削除］／［すべて空にする］／［フォルダーを開く］／［閉じる］。
    ［元に戻す］は選んだ行がすべて戻せるときだけ押せ、元の場所へ戻す（衝突は確認する）。元の FS は
    記録した場所からアクティブペインのナビゲーターで引き当て、接続が登録されていないなど引き当て
    られない単位は戻さずに知らせる。［すべて空にする］の対象は画面を開いたときに見えていた
    退避単位だけ。［完全に削除］と［すべて空にする］の確認は画面を閉じた後に出す。
    ［フォルダーを開く］は退避フォルダーをアクティブペインで開く。
  - ［フォルダーを開く］で退避フォルダーがまだ無いとき（一度も退避していない）は、**作らずに**情報トースト
    「仮想ごみ箱はまだ使われていません。ごみ箱の無い保存先で削除すると、ここに退避されます。」
    を出す。
  - [ごみ箱を開く](#ごみ箱を開く)はシェルのごみ箱（`undelete` で戻せる別物）。

#### ルートディレクトリへ移動

- **動作**: 現在のドライブのルートディレクトリへ直接移動する。
- **詳細**: 現時点はローカルの物理パスのみ対応している。SharePoint / OneDrive などの仮想パスへの対応は今後実装予定。

#### 前後のドライブへ移動

- **動作**: アクティブペインを、ドライブレター順で**隣にある有効ドライブのルート**へ移動する（あふw の `Ctrl+←` / `Ctrl+→` 相当）。ドライブバーを開かずにキーだけでドライブを渡り歩くための導線。
- **トリガー**: `Ctrl+←`（前へ）/ `Ctrl+→`（次へ）、コマンドパレット（`prev-drive` / `next-drive`）。
- **詳細**:
  - 対象は**ドライブバーに並ぶのと同じ一覧**（`FileSystem::list_drives()` ＝装着済みのドライブレター）。切断されたネットワークドライブもレターが残っていれば含まれる——ここで到達性を問い合わせると未準備ドライブ 1 台で UI が数十秒止まるため、探査はしない。到達できないドライブへ移った場合は、ドライブバーからクリックしたときと同じナビゲーションエラーになる。
  - **端は巡回する**。末尾のドライブで「次へ」を押すと先頭へ、先頭で「前へ」を押すと末尾へ回る。
  - 起点は現在パスのドライブで、判定はドライブバーの選択表示と同じ規則。ホーム・クラウド・セクション見出しなど**ディスク配下でない場所からは、ドライブバーが選択しているドライブ**を起点として隣へ移る。そこへ移ってもドライブバーの選択は変わらない（`D:` を見た後にクラウドへ移ればハイライトは `D:` のまま）ため、**画面のハイライトと行き先が食い違わない**のはこの起点を採ったときだけになる。選択が取れないとき（起動直後・取り外し後の古い選択）だけ `C:`、それも無ければ先頭を起点にする。
  - 行き先が現在パスと同じときだけ何もしない。ドライブが 1 台しか無い環境で `C:\Windows` から押すと `C:\` へ戻る（ドライブバーで現在のドライブを選び直したときと同じ意味論）。
  - 移動するのは**アクティブペインだけ**で、フォーカスは動かない。検索結果を表示中に押した場合は検索を終了してから移る。
  - `Ctrl+←` / `Ctrl+→` はリスト / ツリーの**完全一致でのみ**横取りする。同じ矢印でも修飾の組み合わせが違うもの（単押しの `←` / `→`・`Shift+←`・`Ctrl+Shift+←`）は**従来どおりコントロールの既定へ素通しする**ので、ツリーの折りたたみ・展開とグループ表示の畳む・展開は失われない。`Alt+←` / `Alt+→`（履歴の戻る / 進む）は同じ完全一致レーンの別の段。

#### パス直接入力

- **動作**: パス入力ダイアログを表示し、指定されたパスへ移動する。
- **詳細**:
  - 入力欄は `↑` で過去に訪れた場所（訪問履歴）、`↓` で登録フォルダーを順にたどれる（`Esc` で打ちかけの入力へ戻る）。実装は 1 本の `EDIT` 欄で、モードは `DialogMode`（`Normal` / `History` / `RegisteredFolder`）が持つ。コンボボックスではない。
  - 相対パスを入力した場合は、現在のフォルダーからの相対パスとして解釈される。
  - `/名前` `/$ボリュームラベル` `~` で始まる入力は、フォルダーエイリアスとして一致すればその絶対の場所へ展開してから移動する（#1461。一致しない `/foo` は従来どおり相対扱い。書式と解決順は [address_bar.md §12](../ui/address_bar.md#12-folder-aliases-1461)）。
  - ただし**スキーム付き URL（`https://…`・`foo://…`・`home://` などの疑似ルート）は相対名として解釈しない** (Issue #1892)。疑似ルートはその場所として開き、開けない URL はアドレスバーの Enter・コマンドライン引数と**同じ**「この URL は開けません」/「このスキームには対応していません」で止まる。判定は `url_scheme()`（`://` の手前が 2 文字以上のスキーム名か。#1302 でアドレスバー・未対応スキーム判定と共有している唯一の規則）で行い、`Path::is_relative()` だけで決めない——Windows のそれは「ドライブレターでも UNC でもない」しか言っておらず URL と相対ファイル名を区別できないため、絶対 URL が現在のフォルダーの子の名前として `join` され、現在地のファイルシステムが返す「見つかりません」——打ち直しても直らないのに綴りの誤りに見えるエラー——になっていた。
  - **前後の空白は落としてから解釈する** (Issue #1894)。URL を貼り付けると先頭へ空白が入ることがあり（チャット・メール・引用符付きの本文）、残したままだと上の `url_scheme()` が `" https"` の先頭を英字でないと読んで**スキーム付き URL を相対名として `join` する**——#1892 と同じ症状に戻る。弾く側だけでなく `home://` のような対応済みの疑似ルートも同じ穴に落ちる。末尾の空白はエラー文言にも載らなくなる。落とす対象はタブと全角空白も含む。引き換えに**先頭または末尾に空白を持つ名前**（` foo`）は相対名としては入力できないが、絶対パス（`C:\dir\ foo`）の空白は文字列の途中なので落ちず、そちらから到達できる。
  - `C` や `C:` のみ入力した場合は `C:\` に正規化してから移動する。

#### カーソル移動

- **動作**: リスト内のカーソルを上下左右に移動する。
- **詳細**: 矢印キーで1項目ずつ移動する。リストの先頭・末尾を超えた場合は折り返しを行わない。

#### 先頭 / 末尾へ移動

- **動作**: フォーカスのあるビュー（一覧またはツリー）のカーソルを先頭 / 末尾の項目へ移し、
  見える位置までスクロールする（Issue #1390。TC / Explorer の `Home` / `End` 相当）。
- **トリガー**: `Ctrl+Home`（`cursor-first` / `top`）、`Ctrl+End`（`cursor-last` / `bottom`）、
  `Ctrl+Shift+Home`（`extend-to-first`）、`Ctrl+Shift+End`（`extend-to-last`）。コマンド
  パレットからも実行できる。メニューバーには載せない。
- **詳細**:
  - `Home` / `End` / `Shift+Home` 単押しのマーク割当（すべてマーク / 解除・反転）は #1379 の
    判断で残すため、ジャンプは `Ctrl` 併用に置く。`Ctrl+Home` / `Ctrl+End` は英字ではないので
    修飾 + 英字の予約（インクリメンタルサーチ）には触れない。
  - `Shift` 併用の 2 つはカーソルを動かしながら範囲選択し、通過区間のチェックも連動させる
    （`Shift+↓` などと同じ規約。範囲外の既存マークは消さない。[一覧仕様 6 章](../ui/listview.md#range-selection-with-the-keyboard-1423)）。
    無修飾の 2 つはマークに触れない。
  - 束縛は `Scope::Any` で、対象はフォーカスのある側（`last_focused_pane`）で決める。ツリーでは
    先頭 / 末尾のノードへ移り、通常の選択と同じくペインがそのノードへ移動する。ツリーは単独選択
    なので `Shift` 併用でも範囲選択はしない。`List` だけに割り当てないのは、`Ctrl` 併用の横取り
    レーンがスコープを見ずキー単位で握るため（ツリーの `Ctrl+End` が横取りされたまま無反応になる）。
  - **コマンドパレットから実行したときは常に一覧が対象になる。** パレットはコマンドを走らせる前に
    一覧へフォーカスを戻す（#2079 / #2087）ため、ツリーにフォーカスを置いたままパレットで
    `cursor-last` を選んでも動くのは一覧。ツリーを動かすのはキー（または `[keybindings]` の割当）から。
  - 移動はビューへの非同期メッセージ（`ILVM_NAV_EDGE`）で、実キー押下（`WM_KEYDOWN` の矢印・
    `End`）と同じ行き先計算（グループ表示のグリッドを含む）と後処理（ツリーの選択通知・可視範囲の
    通知によるアイコン解決）を通る。
  - 単押しの `End` / `Shift+End` は従来どおりコントロール既定（末尾へ移動 / 末尾まで範囲選択）の
    まま残る（空きキー扱い。[keyboard.md](keyboard.md)）。

#### ペイン切り替え

- **動作**: フォーカスをアドレスバー・コマンドバー・ツリービュー・各ペイン間で順に切り替える。
- **詳細**:
  - フォーカス移動の順序: アドレスバー → コマンドバー → フォルダーバー（表示中だけ。#1431） → ツリービュー → ペイン1 → ペイン2（2画面時）→ アドレスバー（以降ループ）。画面の並び（アドレスバー行 → コマンドバー → 左のツリー → 右のペイン群）どおりで、表示されていない要素は順序から抜ける。
  - `Shift+Tab` は同じ並びを逆回りする。
  - ツリービューが非表示の場合: アドレスバー → コマンドバー → ペイン1 → ペイン2 → アドレスバー（以降ループ）。
  - アドレスバーへ立ち寄ると**パス編集モード**になり、現在パスが全選択された編集欄にフォーカスが移る（`focus-address-bar` コマンドと同じ動作で、そのまま打ち直せる）。既定のパンくず表示はマウス操作専用でキーボードからは操作できないため、立ち寄り先は編集モードとしている。次の立ち寄り先へ移った時点で編集は破棄され、パンくず表示に戻る。即時フィルターなどの入力モードが有効なままここへ来た場合は、そのモードが解除されてパス入力になる。
  - コマンドバーへ入ると先頭の有効なボタンにフォーカス枠が出る。以降は `←` `→` でボタンを選び、`Space` / `Enter` で実行する（[toolbar.md § キーボード](../ui/toolbar.md#keyboard)）。もう一度 `Tab` を押すと巡回を続ける。
  - ペインへ移るときの行き先はそのペインの**コンテンツビュー**で、`home://` を表示している間はホーム画面（隠れている一覧ではない）。
  - どこにもフォーカスが無い状態の `Tab` / `Shift+Tab` はペイン1から始まる（帯からではない）。
  - 例外として、アドレスバーが**即時フィルター / コマンドパレット / 検索 / マーク**の入力欄になっていて**その入力欄にフォーカスがある**間の `Tab` は巡回せず、直前のビュー（リストビューまたはツリービュー）にフォーカスを戻す。これらはビューから呼び出す一時的な入力モードで、絞り込んだ結果をそのままキー操作したいため。この例外は入力欄から押したときだけで、`Enter` で一覧へ戻ったあと（モードは残っている）の `Tab` は通常どおり巡回する。即時フィルター / 検索 / マークは始めた一覧に結びついているので、巡回で反対側のペインへ移ってもモードは残る（[即時フィルター](#即時フィルター)）。

#### 反対側のペインへフォーカス

- **動作**: フォーカスを**もう一方のペイン**のコンテンツビューへ一発で移す（#1404。だいなの「反対側ウィンドウへ移動」相当）。表示パスは動かさない——[ペインのパス同期](#ペインのパス同期)・[ペインの交換](#ペインの交換)が中身を動かしてフォーカスを留めるのと対になる、**フォーカスだけ**を動かすコマンド。
- **トリガー**: `F6`、コマンドパレット（`focus-other-pane` / `switch-pane` / `other-pane-focus`）。メニューバーには載せない（同期・交換と同じくキーボード / パレット専用）。
- **詳細**:
  - 「もう一方」は**アクティブペイン**を基準に決める。ツリーやアドレスバーにフォーカスがあるときも、アクティブでない側のペインへ移る。
  - 行き先は[ペイン切り替え](#ペイン切り替え)の `Tab` が着くのと同じコンテンツビュー（`home://` を表示している間はホーム画面）で、アクティブペインの切替とアドレスバー / ツリーへの通知も `Tab` と同じ経路を通る（実装は `LayoutController::focus_pane` の 1 か所を `Tab` 巡回と共有する）。
  - `Tab` 巡回との違いは**帯・ツリー・プレビューを経由しない**こと。ペインの中にいる限り `Tab` / `Shift+Tab` でも 1 打で行けるが、どちら側にいるか・プレビューが開いているかを考えずに同じキーで往復でき、アドレスバーの編集中やプレビュー本文からも 1 打で反対側のペインへ移れる（基準はアクティブペインなので、着くのは「今いた場所」ではなく**アクティブでない側**）。
  - `F6` は[フォーカス非依存コマンド](keyboard.md)の許可リストに載せてあるので、アドレスバーがパス編集モードのとき・プレビュー本文や検索欄にフォーカスがあるときも効く。アドレスバーの編集は `Tab` で離れたときと同じく破棄され、パンくず表示へ戻る。左右の絶対指定も同じ許可リストに載せてあるので、ファンクションキーへ割り当てればアドレスバー・プレビューから効く（文字キーへ割り当てた場合は入力欄では効かない。送りと同じ扱い）。
  - コマンドパレット / タブ一覧の**入力モード中に押すと、そのモードを解除してから**移る（候補のドロップダウンを帯に残したままアクティブペインだけ移さない）。即時フィルター / 検索 / マークは**解除しない**（#2216）——これらは始めた一覧に結びついていて、反対側へ移ったあとの `Esc` も始めた側を解除するので、絞り込んだ一覧を見ながら反対側を操作できる。`F6` は入力欄にフォーカスがある間でも届き、そのときは入力欄のフォーカスが反対側の一覧へ移るだけで照合語は残る。
  - **シングルペイン表示では移る先が無いため、トーストで通知して何もしない**（同期・交換と同じ）。[もう一方のペインで開く](#もう一方のペインで開く)が単一ペインから 2 ペインを作るのは、右クリックという明示的な意図があった場面のため。フォーカスキーの誤打でレイアウトが変わるのは避ける。2 ペインにしたいときは `2`（[デュアルペイン表示](#デュアルペイン表示)）を使う。
  - **左右の絶対指定**として `focus-left-pane`（`left-pane`。左ペインへ）・`focus-right-pane`（`right-pane`。右ペインへ）も持つ。どちらも**既定のキー割当は持たない**——相対の `F6` があれば十分に届き、派生形に空きを配らない（#1379 の原則 1）。`focus-left-pane` はシングルペイン表示でも効く（左ペインは常に在るので、ツリーやアドレスバーから一覧へ戻すキーとして `[keybindings]` に割り当てられる）。`focus-right-pane` はシングルペイン表示ではトーストで何もしない。
  - `F6` を選んだ理由: Windows 共通の「ウィンドウ内のペイン間を移動する」キー（Explorer / Office）であること、`Tab` は修飾に依らず予約なので Issue の `Ctrl+Tab` 案は使えないこと、2 ペイン作業でのフォーカス切替はパス同期（`O`）より頻度が高いので #1379 の原則 1（頻度で配る）に適うこと。ファンクション段からの割当は `Shift+F4`（#1494）に続く 2 例目。

#### アプリ終了

- **動作**: 終了確認ダイアログを表示し、確認後にアプリケーションを終了する。
- **詳細**:
  - 「はい」を選択するとアプリケーションが終了する。
  - 「いいえ」を選択すると終了をキャンセルする。
  - **「開いているもの・進行中のものを閉じる」が終了確認より優先される。** Omnibar の各モード（パス編集 / 即時フィルター / 検索 / コマンドパレット / マーク / タブ一覧）、[インクリメンタルサーチ](incremental_search.md)（#2276）、内部 D&D（#587）、矩形選択（#838）のいずれかが進行中の `Escape` はそれを解除するだけで、終了確認は出ない。そのどれでもなく
    アクティブなタブに[保持フィルター](#フィルターの保持を切り替え)（#1347）が掛かっているときは、
    `Escape` はまず保持を解除する（終了確認は出ない。もう一度押すと終了確認）。ドラッグ系の判定はキーフィルター（`keyboard::navigation`）がプロセスグローバル（`is_drag_in_progress` / `is_rubber_band_in_progress`）を見て行う。**フィルターはビューの `WM_KEYDOWN` より前に走る**ため、ビュー側だけで `Escape` を処理しても終了確認は止まらない。
  - 複数ウィンドウを開いているときは、`Escape` の終了確認は**そのウィンドウだけ**を閉じる。全ウィンドウを閉じるのはメニューの「終了」（`exit`）。
  - トレイ格納（[設定・構成 1.32](configuration.md#132-resident-operation-resident)）が有効なときは、`Escape` の確認で「はい」を選んでもそのウィンドウは**閉じずにトレイへ格納**される（×・`Alt+F4`・最小化と同じ合流点）。プロセスを終えるのは「終了」（`exit`）かトレイメニューの「終了」。

---

### 選択

#### 選択/解除

- **動作**: カーソル位置にある項目の選択状態を反転させる。
- **詳細**: キー入力後、カーソルは自動的に次の項目へ移動する（連続選択が容易になる）。

#### 全選択/解除

- **動作**: 現在のリストに表示されている全項目の選択・解除を一括で行う。
- **詳細**: 1つでも選択されている項目がある場合は全解除、1つも選択されていない場合は全選択となる。

#### すべて選択

- **動作**: 現在のリストに表示されている全項目を選択する。
- **トリガー**: `Ctrl+A`（#2587。一覧専用で、ツリーでは何も起きない）、メニューバーの「編集 > すべて選択」、コマンドバーの「…」、コマンドパレット。
- **詳細**: [全選択/解除](#全選択解除)（`Home`）と違い**トグルしない**。既に全選択の状態で実行しても
  解除されない。

#### パターンでマーク

- **動作**: パターンに該当する項目をまとめてマークする。
- **トリガー**: `G`、メニューバーの「編集 > パターンでマーク…」、コマンドパレット。
- **詳細**:
  - アドレスバー行の入力欄（Omnibar）がマークモードで開き、パターンを入力して `Enter` で確定する。
    入力欄には直前に使ったパターンが復元され、全選択された状態で入る。
  - 入力の書式は `[スイッチ] パターン`（#1487）。スイッチを 1 つも書かなければ、既定は
    「全種別・該当行を必ずマーク・[即時フィルター](#即時フィルター)と同じ照合規則」で、
    #1487 以前とまったく同じ挙動になる。
  - 既定のパターンの書式は[即時フィルター](#即時フィルター)のファイルマスクと同じ
    （`*` `?` `[...]`、`;` 区切りの複数マスク）。
  - 空入力で確定した場合は何も適用せずモードを解除する（記憶している直前パターンも変えない）。
  - `Escape` でパンくず表示へ戻る。
  - リストビューにフォーカスがあるときのコマンドで、ツリーでは何も起きない。
  - 確定で当たるのは**モードを始めた一覧**（#2216。パターンを打っている途中で反対側のペインを
    クリックしていても、始めた側にマークが付く）。モードが畳まれる条件・反対側で `G` を押した
    ときの付け替えは[即時フィルター](#即時フィルター)と同じ。

**スイッチ**（#1487。先頭にだけ書ける。大文字小文字は区別しない）

| スイッチ | 意味 |
| --- | --- |
| `-D` | フォルダーだけを対象にする |
| `-F` | ファイルだけを対象にする |
| `-U` | 該当行のマークを**外す** |
| `-!` | 該当行のマークを**各々反転する** |
| `--` | スイッチ区間をここで終える（以降は全部パターン） |

- スイッチとして扱うのは**上表の綴りに丸ごと一致するトークンだけ**である。`-old*.txt` のような
  未知の綴りはそこでスイッチ区間を終わらせ、パターンの先頭になる。知らないスイッチを黙って
  無視する形にすると、綴りを 1 文字打ち間違えただけで**限定したつもりのまま全件へマークが走る**
  ——落ちる方向を「パターンとして扱う（＝ほぼ何も該当しない）」側へ倒してある。
- `-D` という名前そのものを狙いたいときは `--` を挟む（`-- -D`）。`--` の後ろは丸ごとパターン部
  として扱われるので、下の条件トークン（`size:` / `after:` / `before:` 等）もここまでと同じく
  読む（`-- size:>1MB` は名前ではなく条件として解釈される）。
- 同じ軸のスイッチを 2 つ書いたときは**後勝ち**（`-D -F` はファイルのみ）。打ち直しの途中で前の
  スイッチが残った入力を矛盾として弾くより、最後に書いたものを効かせる方が直しやすい。
- `..`（親ディレクトリ）はどのスイッチでも対象にならない。
- スイッチだけでパターンが無い入力（`-D` だけなど）は、トーストで知らせてモードを畳まない。
  空入力（黙って畳む）と分けてあるのは、**何か打ったのに一件も動かない**ときに打ち間違いへ
  気付けるようにするためである。

**正規表現**（#1487 / #1444）

- パターンを `m/…/` と書くと正規表現として読む（あふw 由来の書き方）。読み方は
  [即時フィルター](#即時フィルター)と共通の `NameMatcher`（#1444）で、閉じの `/` は**末尾の
  1 つ**だけを見るので文字集合の中の `/` をエスケープする必要は無いこと、マスクが名前の
  **全体一致**なのに対し正規表現は**部分一致**が既定であること（先頭・末尾に固定したいときは
  `^` `$` を書く）、大文字小文字は既定で無視し `(?-i)` を先頭に付けると区別できることも同じ。
- **マーク固有の違い**: 即時フィルターと検索では、読めない正規表現（閉じの `/` が無い・
  コンパイルできない等）は書いたとおりの文字列の**部分一致へ黙って倒れる**が、パターンマークは
  `MarkPatternSpec::parse` がその場でエラーを受け取れるため、従来どおり**トーストで理由を
  知らせてモードを畳まない**。

**条件トークン**（#1459）

- スイッチを除いたパターン部は、名前だけでなく[即時フィルター](#即時フィルター)・検索と同じ
  トークン文法（`type:` `after:` `before:` `size:` `attr:` とその別名。書式は
  [即時フィルター](#即時フィルター)と同じ）を読む。名前部は省略でき、`size:>1MB` だけでも
  成立する（例: `-F *.log size:>1MB before:2026-01-01`）。
- `size:` はフォルダーの容量を表さないため、`size:` を含む条件は**フォルダーへ常に不一致**
  （[即時フィルター](#即時フィルター)・検索と同じ既存仕様）。
- メタデータ条件（`width:` / `taken:` / `artist:` など、#2578）は、一覧モデルの走査済みの値
  （`SortKey.metadata`）で評価する。表示中の行に未走査のファイルがあれば、タブに待ち
  （`Tab.pending_metadata_mark`）を置いて全件走査（`MetadataSortController::ensure_metadata_scan`、
  メタデータでの並べ替えと同じ走査）を起こし、トースト「メタデータ取得後にマークします…」を出す。
  待ちを置いた後に出た**全件走査**（`PendingMetadataMark.awaiting`）が完了した時点で 1 回だけ当て、
  その時点でまだ未走査の行は不一致にする（読み直しを待ち続けない）。置く前から飛んでいた走査
  （タグ自動付与ルールの場所で絞った走査でありうる）の完了では当てず、残りを全件走査し直してから
  当てる。走査済みなら待たずにその場で当てる。待ちは置いた場所（正規 URL）を持ち、同じフォルダーの
  再列挙（ストリーミング列挙の完了・F5）では捨てずに列挙完了の走査で当て（待ち先はそのとき出た走査へ
  付け替える）、移動して場所が変わったとき・タブを閉じたとき・後から別のパターンマークをその場で
  当てたときに捨てる（後から確定した操作が優先する。手動のマーク操作では捨てない）。[直前パターンのマークを切り替え](#直前パターンのマークを切り替え)も同じ待ちを通る。
- 評価に I/O や走査が要る `content:` / `empty:` / `tag:` / `in:` / `exclude:` はマークの対象を
  絞れないため、トーストで断って**モードを畳まない**——黙って条件なしへ倒すと、絞ったつもりの
  まま全件へマークが走るため。既知キーなのに値が読めない条件（`size:big` 等）も同様に断る。
- `..`（親ディレクトリ）は条件トークンでも対象にならない。
- 既知キーの綴りと空白が並ぶ正規表現（`m/^img type:\d+$/` 等）は、`m/…/` が 1 つの継続した
  トークンとして扱われないため、途中の空白の後ろが条件トークンとして食われる制約がある。
  空白を含まない `m/…/` にはこの制約は掛からない。
- 条件トークンを 1 つでも書いた入力では、名前部の連続した空白は 1 つに畳まれる（即時フィルター・
  検索と同じ読み方）。**名前だけの入力**（条件トークンを 1 つも書かない）は元のパターン文字列を
  そのまま照合するため、この畳みは掛からない（`Copy  of*` のような連続空白や `m/a  b/` の中の
  空白もそのまま残る）。

**プリセット**（#1487）

- よく使う入力は名前を付けて登録し、[プリセットでマーク](#プリセットでマーク)で呼び出せる。
  登録・削除・並べ替えは設定ダイアログの「マーク > プリセット」で行う。詳細は
  [設定仕様 1.25](configuration.md#125-mark-pattern-presets-mark_pattern_presets)。

#### プリセットでマーク

- **動作**: 登録済みのパターンを名前で選び、その場でマークする。
- **トリガー**: メニューバーの「編集 > プリセットでマーク…」、コマンドパレット。
  **既定のキー割当は持たない**（`[keybindings]` に `mark-pattern-preset` として割り当てられる）。
- **詳細**:
  - `名前 — パターン` を並べたポップアップが出る。選ぶと[パターンでマーク](#パターンでマーク)の
    確定と**まったく同じ経路**を通る（スイッチ・正規表現の解釈も、直前パターンとして記憶する
    ことも同じ）。書式が読めない登録を選んだ場合もトーストの文言まで同じである。
  - 登録が 0 件のときはポップアップを出さず、トーストで知らせる（空のポップアップは
    「壊れている」と読まれる）。
  - **Omnibar のドロップダウンには出さない。** マークモードのキー処理は `F4` / `↑` / `↓` を
    握り潰す（#644。パス履歴の走査が照合語の入力と衝突するため）ので、そこへ候補を並べると
    **マウスでしか選べない**一覧になる。加えて COMBOBOX は選んだ行の文字列を編集欄へ自分で
    写すため、`名前 — パターン` という見出しがそのまま確定対象に化ける。
  - 候補は**ポップアップを開く時点で確定**させて持ち回る。開いている隙に設定が書き換わっても、
    画面で選んだ登録と適用するパターンが食い違わない（#1440 / #1358 と同じ配慮）。
  - 帯に載るのは 64 件までで、超えた分は載せずに省略件数をポップアップへ明示する。

#### 直前パターンのマークを切り替え

- **動作**: 直前に確定したパターンで、該当行のマークを**集合として**トグルする。
- **トリガー**: メニューバーの「編集」、コマンドパレット。**既定のキー割当は持たない**
  （`[keybindings]` に `mark-pattern-toggle` として割り当てられる。#1525 以前は `End` だった）。
- **詳細**:
  - 該当行がすべてマーク済みなら解除し、そうでなければ付与する。**`-!`（各行を個別に反転）とは
    別物**で、半分だけマーク済みの状態に当てると `-!` は付いていた分と付いていなかった分を
    入れ替え、こちらは不足分を埋める。
  - 記憶しているのはスイッチ込みの入力なので、対象の絞り込み（`-D` / `-F` と照合器）は引き継ぐ。
    動作スイッチ（`-U` / `-!`）は**見ない**——このコマンドの意味は「直前のパターンで付けた
    マークを畳む / 戻す」で、動作はコマンドの側が決めているからである（`-U` を確定した後に
    押したとき「解除の解除」が何を指すかは決められない）。
  - パターンをまだ一度も確定していない場合は何もしない。
  - `End` の既定割当を外したことで、`End` はリスト / ツリーとも既定動作（末尾へ移動）に戻った。
    [全選択/解除](#全選択解除)（`Home`）は割当が残るため、先頭 / 末尾は非対称である（#1379 の
    判断。先頭 / 末尾ジャンプの整備は #1390）。

#### マークを反転

- **動作**: `..`（親ディレクトリ）を除く全項目のマークを、各々反転する。
- **トリガー**: `Shift+Home`、メニューバーの「編集 > マークを反転」、コマンドパレット。
- **詳細**: [全選択/解除](#全選択解除)（`Home`）と対になるコマンドである。

#### マークを復元

- **動作**: 直前のファイル操作を実行する前にマークしていた項目を、再びマークする（#1394。
  Total Commander の `cm_RestoreSelection` 相当）。
- **トリガー**: メニューバーの「編集 > マークを復元」、コマンドパレット（`mark-restore` /
  `restore-selection` / `reselect`）。**既定のキー割当は持たない**（`[keybindings]` に
  `mark-restore` として割り当てられる）。
- **詳細**:
  - マークを控えるのは、一覧のマークを対象に取る操作の入口である。対象の表はマーク無しで
    操作したときの既定動作（#1484）と**同じ 1 つ**（`command_handler.rs` の
    `MARK_CONSUMING_COMMANDS`）で、ツリーにフォーカスがあって対象がツリーのノードになる操作では
    控えない。これに一覧からのドラッグ開始を加える（ツリーからのドラッグは控えない）。ドラッグを
    始められなかった（運べる項目が無い・データオブジェクトを作れない等で右ドラッグが何もせず
    終わる）ときは控えを取り消し、前の世代を残す（#2448）。始まっても何も運ばずに終わった
    ドラッグ（Esc・キャプチャ喪失・ドロップ先の無い所で離した・ドロップ先が受理しなかった・
    右ドラッグのメニューを取り消した）も同じく取り消す（#2463）。受理されたドロップ（確認
    ダイアログへ回した転送を含む）なら残す。外部のドロップ先が `Performed DropEffect` を通知した
    ときは、値が `NONE`（最適化移動）でも運んだ側に数える。控えをドラッグの終わりまで持ち越す
    間に別の控えが入ったら、取り消してもそちらは潰さない。控えるのは
    マーク無しの既定動作がカーソル行をマークへ読み替えるより**前**である。確認ダイアログで
    取り消した場合も控えは更新される（マーク自体は変わっていないため害は無い）。
  - 覚えるのは**直前 1 世代だけ**で、ウィンドウに 1 つ持つ。永続化はしない。**マークが 0 件の
    まま操作したときは上書きしない**（前の世代が残る）。
  - **保存した時と同じ場所を表示しているときだけ**復元する。照合キーは項目の実体パスで、
    再列挙をまたいだマークの持ち越し（[一覧の更新](../ui/listview.md#keeping-the-cursor-marks-and-scroll-position-across-updates-1407)）
    と同じ規則である。場所を条件にしないと、別ホストの同じパスや別フォルダーの同名項目まで
    マークが広がり、その後の操作が意図より広い集合へ向かう。
  - 復元は**置き換え**である（今付いているマークは外れる）。移動・削除で消えた項目は対象から
    落ちる。一致する項目が 1 件も無いときは何も変えず、トーストで知らせる。
  - 即時フィルターで隠れていたマークは控えられず、復元でも外れない（置き換えるのは表示中の行
    だけで、フィルターを解除すると隠れていたマークが戻る）。

#### カーソル以降をマーク

- **動作**: 表示中の行のうち、カーソル行から末尾までを加算でマークする（`..` を除く）。既存の
  マークは保持する。表示中の行だけが対象で、即時フィルターで隠れている行はマークしない。
  実行後は[直前のマーク位置](#直前のマーク位置から範囲マーク)をカーソル行へ更新する。
- **トリガー**: メニューバーの「編集 > カーソル以降をマーク」、コマンドパレット（`mark-to-end` /
  `mark-below`）。**既定のキー割当は持たない**（`[keybindings]` に `mark-to-end` として
  割り当てられる）。

#### カーソル以前をマーク

- **動作**: [カーソル以降をマーク](#カーソル以降をマーク)と逆方向で、表示中の行のうち先頭から
  カーソル行までを加算でマークする（`..` を除く）。既存のマークは保持する。実行後は
  [直前のマーク位置](#直前のマーク位置から範囲マーク)をカーソル行へ更新する。
- **トリガー**: メニューバーの「編集 > カーソル以前をマーク」、コマンドパレット（`mark-to-start` /
  `mark-above`）。**既定のキー割当は持たない**（`[keybindings]` に `mark-to-start` として
  割り当てられる）。

#### 直前のマーク位置から範囲マーク

- **動作**: 直前のマーク位置（下記）からカーソル行までを加算でマークする（`..` を除く）。実行後は
  起点をカーソル行へ更新するため、同じコマンドを続けて押すとマークが伸びていく（PPx の
  範囲マーク相当のコマンドと同種）。
- **トリガー**: メニューバーの「編集 > 直前のマーク位置から範囲マーク」、コマンドパレット
  （`mark-range-from-last` / `mark-range`）。**既定のキー割当は持たない**（`[keybindings]` に
  `mark-range-from-last` として割り当てられる）。
- **詳細**:
  - 「直前のマーク位置」を更新するのは次の操作**だけ**である: `Space` によるマーク切り替え、
    チェックボックスのクリック、マーク無し操作の既定動作（#1484）が行う 1 行マーク、支援技術の
    Toggle による 1 行のマーク切り替え、および範囲マークの 3 コマンド自身（実行後にカーソル行へ
    移す）。1 行の切り替えはマークを**外した**ときも更新する（その行が起点になる）。これ以外の
    マーク操作——`Ctrl`/`Shift` クリック、`Shift`+矢印等のキーボード範囲選択（#1423）、
    ラバーバンド（#838）、`Home`、マーク反転、パターン一括マーク、フォルダー比較マーク、
    マーク復元——は更新しない。
  - 起点は行番号でなく一覧内の項目（モデルの安定 ID）で覚えるため、並べ替え・フィルター・
    差分更新を跨いで同じ項目を指し続ける。一覧が差し替わる（フォルダー移動など、モデルを
    作り直す）と起点は消える。
  - 起点が無い、または起点の項目が表示されていない（即時フィルターで隠れている・畳んだ
    グループの中にある・削除された）ときは何も変えず、`toast-mark-range-no-anchor` で知らせる。

#### 同じ拡張子をマーク

- **動作**: カーソル行と**同じ種別（ファイル/フォルダー）かつ同じ拡張子**の表示中の行を加算で
  マークする（`..` を除く。Directory Opus の Select SIMILAR 相当、#1459 M2）。既存のマークは
  保持する。拡張子は名前から取る（`FileItem::extension_str`。Google Drive / Box でも正しく
  取れる）ので、種別・実体のあるファイルシステムを問わない。拡張子なし同士（`README` と
  `LICENSE` のように、どちらも拡張子を持たない）も同じ扱いでマークする。
- **トリガー**: メニューバーの「編集 > 同じ拡張子をマーク」、コマンドパレット
  （`mark-same-extension` / `similar` / `same-ext`）。**既定のキー割当は持たない**
  （`[keybindings]` に `mark-same-extension` として割り当てられる）。
- **詳細**:
  - 種別まで揃えるのは、拡張子が「その項目の種類の代理」として使われることが多いためである。
    フォルダーとファイルがたまたま同じ文字列を拡張子欄に持っていても別種類として扱う。
  - 名前の比較はアクティブペインのファイルシステムが返す名前同一性規則
    （`NameEquivalence`）に従う。判定側は独自に大文字小文字を畳まない（#970）。
  - 表示中の行だけが対象で、即時フィルターで隠れている行はマークしない。範囲マークの起点
    （[直前のマーク位置](#直前のマーク位置から範囲マーク)）は動かさない。
  - カーソルが無い、またはカーソル行が `..` のときは何もマークせず、`toast-mark-similar-no-cursor`
    で知らせる。

#### 同じベース名をマーク

- **動作**: カーソル行と**同じベース名**（表示名の最後の `.` より前）の表示中の行を、種別を問わず
  加算でマークする（`..` を除く。Directory Opus の Select SIMILARBASE 相当、#1459 M2）。既存の
  マークは保持する。`a.psd` にカーソルがあれば `a.png` や、フォルダー `a` もマークする。
  ベース名の切り出しは名前を文字列としてだけ扱い、`/` `\` を区切りとして読まない
  （`Path::file_stem` とは違い、名前の中の区切り文字と同じ綴りで途中から千切れない）。
- **トリガー**: メニューバーの「編集 > 同じベース名をマーク」、コマンドパレット
  （`mark-same-basename` / `similar-base` / `same-base`）。**既定のキー割当は持たない**
  （`[keybindings]` に `mark-same-basename` として割り当てられる）。
- **詳細**:
  - 種別を問わないのは、ベース名が一致する項目が「同じ物の派生（別形式で保存したファイル・
    元になったフォルダー等）」であることを想定しているためで、
    [同じ拡張子をマーク](#同じ拡張子をマーク)とは非対称な扱いになる。
  - 名前の比較・表示中限定・起点を動かさない点は[同じ拡張子をマーク](#同じ拡張子をマーク)と
    同じ。カーソルが無い、またはカーソル行が `..` のときも同様に何もマークせず、
    `toast-mark-similar-no-cursor` で知らせる。

#### マークを逆ペインへ写す

- **動作**: アクティブペインのマーク（表示中のチェック行）の**名前**を、逆ペインの同名の
  表示中の行へマークとして写す（`..` を除く。Directory Opus の Select SOURCETODEST 相当、
  #1459 M3）。既存のマークは保持する（加算）。
- **トリガー**: メニューバーの「編集 > マークを逆ペインへ写す」、コマンドパレット
  （`mark-copy-to-other` / `sourcetodest` / `mark-to-other`）。**既定のキー割当は持たない**。
- **詳細**:
  - 照合キーは**名前**（ペイン間ではパスが指す実体が違い、Google Drive / Box ではパスが
    項目 ID なので照合キーにできない）。名前の同一性は両ペインの FS の厳しい方
    （`NameEquivalence::stricter`）に従う。
  - 転写先で即時フィルターに隠れた行と `..` はマークしない（表示中の行だけ）。転写元で
    隠れているチェックも含めない（モデルが今持つチェックだけ）。
  - アクティブペインは切り替えない。カーソル・範囲マークの起点も動かさない。
  - 断る条件（この順、いずれもトーストで知らせ何も変えない）:
    1. ペインが 2 未満（`toast-mark-copy-needs-dual`）。
    2. どちらかのペインの現在パスが実フォルダーでない一覧（合成ビュー・セクション見出し・
       合成ルート・ごみ箱・PC やコントロールパネルのようなファイルシステムでない Shell 名前空間、
       `is_non_folder_listing`、#2289 / #2298）（`toast-mark-copy-synthetic-view`）。
       名前で写す操作なので、合成ビューが絡むと別フォルダーの同名ファイルまで意図せず
       広がるため（フォルダー比較・同期と同じ理由）。
    3. 転写元にマークが 0 件（`toast-mark-copy-none`）。
  - 成功時は転写先で名前が一致した表示中の行数（既にマーク済みの行を含む）を
    `toast-mark-copy-marked` で、0 件でも知らせる（効いていないように見えるのを避ける、
    フォルダー比較マークと同じ）。

#### 逆ペインのマークを写す

- **動作**: [マークを逆ペインへ写す](#マークを逆ペインへ写す)と逆方向（Directory Opus の
  Select DESTTOSOURCE 相当、#1459 M3）。逆ペインのマークをアクティブペインへ写す。
- **トリガー**: メニューバーの「編集 > 逆ペインのマークを写す」、コマンドパレット
  （`mark-copy-from-other` / `desttosource` / `mark-from-other`）。**既定のキー割当は持たない**。
- **詳細**: 照合キー・断る条件・トーストは
  [マークを逆ペインへ写す](#マークを逆ペインへ写す)と同じ（向きだけが逆）。

#### フォルダー比較でマーク

- **動作**: アクティブペインの一覧を逆ペインと突き合わせ、条件に該当する項目をまとめてマークする。
- **トリガー**: メニューバーの「編集 > フォルダー比較でマーク…」、コマンドパレット。
  **既定のキー割当は持たない**（`[keybindings]` に `compare-mark` として割り当てられる。
  #1525 以前は `W` だった）。
- **詳細**:
  - **2 ペイン表示のときだけ**実行できる。シングルペインではトーストで知らせて何もしない。
  - 自ペイン・逆ペインのどちらかが**実体のフォルダーでない一覧**（検索結果・タグ集約のような
    合成ビュー、ピン留めなどのセクション見出し、クラウドの合成ルート、ごみ箱）のときは条件
    ダイアログも出さず、トーストで知らせて何もしない（#2283 / #2289）。相手を名前で引くため、
    別フォルダーの同名ファイルが逆ペインの同じ 1 件と突き合わされてしまう。
    [フォルダーの同期](#フォルダーの同期)と同じ判定である（対象の一覧もそちらを参照）。
    これに加えて、PC・コントロールパネルのような**ファイルシステムでない Shell 名前空間**も同じ
    トーストで断る（#2298）。並ぶのはドライブやアプレットで、実フォルダーの名前と突き合わせる意味が無い。
    `shell:SendTo` のように実フォルダーへ解決する Shell の場所は比較できる（同期は Shell を一律に断るので
    ここだけ対象が違う）。条件ダイアログを開いている間に
    どちらかのペインの一覧（タブ・フォルダー）が変わった場合も、何もマークせずトーストで知らせる。
  - 条件ダイアログで「逆ペインに無い」「逆ペインより新しい」「サイズが異なる」「逆ペインにもある」
    「同名で同サイズ」「内容が一致」を選ぶ（#1349）。ダイアログをキャンセルした場合はマークを変えない。
  - 「逆ペインにもある」はフォルダー同士も該当する（種別違いは該当しない。「逆ペインに無い」の対象）。
    「同名で同サイズ」「内容が一致」はファイル同士だけが対象で、ディレクトリには立たない。
  - 「内容が一致」は、同名・同サイズの組だけを対象に SHA-256 の段階比較（先頭 64KiB → 全体、#879 と
    同じ方式）で内容を調べる。読み取りを伴うためバックグラウンドジョブ（進捗・中止つき）として実行し、
    完了時にほかの条件と合わせてまとめてマークする。比較中に表示が変わった場合・中止した場合は何も
    マークしない。読めなかった組はマーク対象にせず、件数を別途トーストで知らせる。
  - 該当行の付与は加算的で、該当しなかった行の既存マークは外さない。マークした件数はトーストで知らせる。
  - 自ペイン側はフィルターで**見えている行だけ**をマークし、逆ペイン側は**フィルターを無視した全項目**で
    突き合わせる。逆ペインで絞り込んでいるだけの項目を「逆ペインに無い」と誤判定しないためである。
  - 名前照合の大文字小文字の区別は、両ペインのファイルシステムの能力から決める。
  - **更新日時の新旧は許容誤差を超えた差だけで付ける**（`[file_operations]`
    `timestamp_tolerance_secs`。既定 2 秒。#1485）。FAT/exFAT と書庫の中は日時を 2 秒きざみ
    でしか持てず、クラウドとの往復でも秒未満が丸められるため、厳密比較にすると中身の同じ
    ファイルが恒久的に「新しい」と出続ける。判定は[フォルダーの同期](#フォルダーの同期)と
    同じ索引を通るので、同じ 2 つのフォルダーがマークと同期プレビューで食い違うことはない。
  - ディレクトリ同士は**存在の有無だけ**を見る（サイズは常に 0、更新日時は直下エントリの増減で
    動くだけで中身が新しいことを意味しない）。種別違い（一方がファイル・他方がディレクトリ）は
    「逆ペインに無い」として扱う。
  - マークしたあとは通常のコピー / 移動 / 削除がそのまま使えるため、これで差分コピーが成立する。

---

### 表示モード

#### 最新の情報に更新

- **動作**: アクティブペインのカレントフォルダーを再列挙し、一覧を今のファイルシステムの状態へ合わせる。
- **詳細**:
  - 対象は常にアクティブペインで、ツリービューにフォーカスがあっても変わらない。逆ペインは更新しない。
  - 移動はしないため履歴には積まれない。同じパスを開き直すのではなく、その場で列挙をやり直す。
  - `F5` のほか「表示」メニュー・右クリックメニュー・コマンドパレットからも実行できる。

#### シングルペイン表示

- **動作**: 表示をシングルペインモードに切り替える（`1`、コマンド `single-pane`）。
- **詳細**: トリガー・挙動は [ペインの分割 / 単一化](#ペインの分割--単一化) にまとめてある。

#### デュアルペイン表示

- **動作**: 表示をデュアルペイン（左右2画面）モードに切り替える（`2`、コマンド `dual-pane`）。
- **詳細**: トリガー・挙動は [ペインの分割 / 単一化](#ペインの分割--単一化) にまとめてある。

#### フォルダーツリー切り替え

- **動作**: フォルダーツリーパネルの表示・非表示をトグルする。
- **詳細**: フォルダーツリーはウィンドウ左側に表示される。ツリーでノードを選択すると、アクティブペインのリストビューが対応するフォルダーへ移動する。

#### ツールバー切り替え

- **動作**: ツールバー（コマンドバー）の表示・非表示をトグルする。
- **トリガー**: 「表示」メニューの「ツールバー」、コマンドパレット、設定ダイアログ「表示 › レイアウト」。既定キーは持たない（`[keybindings]` で `toggle-toolbar` として割り当てられる）。
- **詳細**:
  - 隠すのはヘッダー帯の**下段だけ**で、アドレスバー行（パンくず / パス入力欄）は残る。帯の高さがその分縮み、ファイル一覧・フォルダーツリー・プレビューが上へ伸びる。
  - ツールバーに組み込まれているドライブバーも一緒に隠れる。ドライブの切り替えはアドレスバー・ドライブ巡回コマンド・フォルダーツリーから行える。
  - 隠すと `Tab` 巡回の立ち寄り先からも外れる。隠す時点でツールバーにフォーカスがあった場合は、アクティブペインへ戻す。
  - `window.show_toolbar`（既定 `true`）へ永続化する。

#### フォルダーバー切り替え

- **動作**: フォルダーバー（登録フォルダー常設バー）の表示・非表示をトグルする（#1431）。
- **トリガー**: 「表示」メニューの「フォルダーバー(&6)」、コマンドパレット（`toggle-folder-bar`。別名 `folder-bar` / `bookmark-bar`）、設定ダイアログ「表示 › レイアウト」の「フォルダーバーを表示する」。既定キーは持たない（`[keybindings]` で `toggle-folder-bar` として割り当てられる）。
- **詳細**:
  - 既定は**非表示**。出すとヘッダー帯のコマンドバー行の下に 1 行増え、ファイル一覧・フォルダーツリー・プレビューがその分下へ縮む。コマンドバーを隠していてもフォルダーバーだけを出せる。
  - 登録フォルダーを 1 件 1 ボタンで並べる。左クリックでアクティブペインを移動、中クリックで新しいタブ、右クリックで［開く・新しいタブで開く・もう一方のペインで開く］、ファイルのドロップでそのフォルダーへコピー / 移動する。入りきらない末尾は「»」の一覧へ回る（[フォルダーバー仕様](../ui/folder_bar.md)）。
  - 隠すと `Tab` 巡回の立ち寄り先（コマンドバー → フォルダーバー → ツリー）からも外れる。隠す時点でバーにフォーカスがあった場合は、アクティブペインへ戻す。
  - `window.show_folder_bar`（既定 `false`）へ永続化する。

#### ステータスバー切り替え

- **動作**: ステータスバーの表示・非表示をトグルする。
- **トリガー**: 「表示」メニューの「ステータスバー」、コマンドパレット、設定ダイアログ「表示 › レイアウト」。既定キーは持たない（`[keybindings]` で `toggle-status-bar` として割り当てられる）。
- **詳細**:
  - 右端のクラウド接続状態アイコンはステータスバーの区画なので一緒に隠れる。接続状態は設定ダイアログの「ネットワーク」カテゴリで確認できる。
  - **インクリメンタルサーチの打鍵中の文字列はステータスバーにしか出ない**ため、隠しているあいだは見えない（[ステータスバー仕様](../ui/status_bar.md)）。
  - トースト通知の表示位置はバー 1 本ぶん下がる。
  - `window.show_status_bar`（既定 `true`）へ永続化する。

#### アドレスバーへフォーカス

- **動作**: アドレスバー行をパンくずからパス入力欄（Omnibar の編集モード）へ切り替え、フォーカスを移す。
- **詳細**:
  - 既定の姿はパンくずで、入力欄は重ねて隠されている。入口は 4 つあり、いずれも同じ動作になる——`Ctrl+L`（#2587）、パンくず空白部のクリック、`Tab` / `Shift+Tab` の巡回で立ち寄ること（#1532）、コマンドパレット（`:` → `address`）。
  - 既定キーは `Ctrl+L`（#2587）。かつての `4` は #1526 で撤去した（`1`〜`3` の表示モード切替と同じ数字段にありながら意味が異なり、`L`（指定場所へ移動）とも目的が重なるため）。`[keybindings]` で `focus-address-bar` として任意のキーへ割り当て直せる。
  - 入力欄には現在のパスが全選択された状態で入るため、そのまま打ち直せる。
  - `Enter` で入力したパスへ移動し、`Escape` でパンくずへ戻る。
  - `Tab` を押すと巡回の次の立ち寄り先（コマンドバー）へ進む（#1532）。編集は破棄され、パンくず表示に戻る。

#### グリッド表示切り替え

- **動作**: ファイル一覧を詳細表示とグリッド（大アイコン）表示で切り替える。
- **詳細**: フォルダー単位の表示設定として保存され、次回そのフォルダーを開いたときにも引き継がれる。グリッド表示時のみサムネイルを生成する。検索結果（`search://`）では保存しない。

#### アイコンサイズの変更

- **動作**: グリッド表示のアイコン/サムネイルの大きさを、中（96px）/ 大（144px）/ 特大（192px）の 3 段で切り替える。
- **トリガー**: 「表示」メニューの「中アイコン」「大アイコン」「特大アイコン」、またはファイル一覧上での `Ctrl+マウスホイール`。
- **詳細**:
  - メニューから選ぶと、詳細表示中でもグリッド表示へ切り替わる（サイズを選ぶ＝アイコン表示にする）。
  - `Ctrl+ホイール` は **詳細 → 中 → 大 → 特大** を 1 段ずつ辿る（上回転で拡大・下回転で縮小）。両端ではそれ以上進まない（巡回しない）。詳細まで下げてもアイコンサイズは覚えていて、上げ直すと元の段へ戻る。
  - サイズを変えると、そのサイズで**サムネイルを生成し直す**（拡大した粗い画像を出さないため、古いサムネイルは破棄する）。
  - フォルダー単位の表示設定として保存され、次回そのフォルダーを開いたときに復元される。検索結果（`search://`）では保存しない。
  - `Ctrl` を押さないホイールは従来どおりスクロールする。ツリービュー上では働かない。

#### 並べ替えの変更

- **動作**: アクティブペインの一覧の並べ替えを、列ヘッダーをクリックせずに変える（#1480）。
  基準を選ぶ `sort-by-name` / `sort-by-size` / `sort-by-modified` / `sort-by-created` /
  `sort-by-type`、メタデータ列（#1385）の基準を選ぶ `sort-by-date-taken` / `sort-by-dimensions` /
  `sort-by-title` / `sort-by-artist` / `sort-by-album` / `sort-by-pages`（#2571）、昇降を選ぶ
  `sort-ascending` / `sort-descending`、基準を巡回する `sort-next-role` / `sort-prev-role`
  （名前→サイズ→更新日時→作成日時→種類の順で、端では反対側へ回る）と、基準と昇降のラジオを
  番号付きで並べるポップアップ `sort-menu` の 16 コマンド。
- **トリガー**: 「表示」メニューの「並べ替え」（`sort-menu` のポップアップ）、またはコマンド
  パレット。**既定のキー割当は持たない**（#1379 原則 1。`[keybindings]` に名前で割り当てられる）。
- **詳細**:
  - 基準のコマンドは昇順/降順を、昇降のコマンドは基準を**保つ**（片方の軸だけを変える）。
    列ヘッダーの「別の列は昇順から・同じ列は反転」とは意味が違う。
  - 適用は列ヘッダーと同じ入口（`ViewSettingsController::request_sort`）へ合流する。件数による
    同期/背景ソートの振り分け・フォルダーへの保存（`ViewProperties.sort_role` /
    `sort_descending`、検索結果は保存しない）も同じ。
  - 列見出しの無いグリッド表示でも効く。ツリー（非フラットモデル）では何もしない。
  - メニュー / ポップアップのチェックは**最後に要求した値**を表す（背景ソートの完了前でも
    要求どおり）。結果がタブの非アクティブ化で捨てられたときは要求も捨て、モデルの実際の
    並びへ戻る。
  - 基準のコマンドと巡回は**主キー**を替えるので副キー（#1462）を消す。昇降のコマンドは主キーの
    向きだけを替え、副キーを保つ。
  - メタデータの 6 基準は、ポップアップでは 5 基準の直後のサブメニュー「メタデータ」に入る
    （平置きすると番号付きラベルの `1`〜`9` が足りない）。列を表示していなくても選べ、選ぶと
    フォルダー内のファイルのメタデータを背景で全件読んでから並ぶ（値の無い項目は末尾）。
  - **巡回（`sort-next-role` / `sort-prev-role`）にはメタデータを載せない**（#2571）。巡回は値が
    手元にある基本の基準を素早く行き来するためのもので、メタデータの基準へ入ると全件走査（NAS や
    クラウドでは重い）が始まる。通り過ぎるだけなら走査は巡回を抜けた時点で取り消されて無駄になり、
    値が揃うまでの並びも値なし扱いのまま 6 段続くため。
    主キーがメタデータのときに巡回すると、次へは名前、前へは種類へ移る。

#### 多段の並べ替え

- **動作**: 主キーで同じ値になった項目を、さらに別の基準で並べる（#1462。例: 種類 → 更新日時）。
  副キーは 2 つまで（主キーと合わせて 3 段）。`sort-then-by-name` / `sort-then-by-size` /
  `sort-then-by-modified` / `sort-then-by-created` / `sort-then-by-type` と、メタデータ列の
  `sort-then-by-date-taken` / `sort-then-by-dimensions` / `sort-then-by-title` /
  `sort-then-by-artist` / `sort-then-by-album` / `sort-then-by-pages`（#2571）の 11 コマンドと、
  副キーを全部外す `sort-clear-secondary`。
- **トリガー**: 列ヘッダーの `Ctrl`+クリック、「表示」メニューの「並べ替え」ポップアップの
  「次の基準で並べ替え」サブメニュー、またはコマンドパレット。**既定のキー割当は持たない**。
- **詳細**:
  - `sort-then-by-*` と `Ctrl`+クリックは同じ規則で動く: 主キーの基準なら主キーの向きを反転、
    副キーの基準なら昇順 → 降順 → 解除の巡回、未使用の基準なら昇順の副キーとして末尾へ足す
    （2 つ埋まっていたら最後の副キーを置き換える）。
  - 列ヘッダーでは主キーに ▲/▼、副キーに ▲/▼ と優先順の番号（2・3）が付く。
  - 副キーで同値になった項目は、最後に名前で並ぶ（向きは主キーに従う）。
  - 適用・背景ソート・保存は並べ替えの変更と同じ入口。副キーは `ViewProperties.sort_then` として
    フォルダーへ保存される。
  - ポップアップのサブメニューのチェックは「副キーに含まれる基準」を表す。メタデータの基準は、
    その中の「メタデータ」サブメニューに入る。

#### 隠しファイル表示切り替え

- **動作**: 隠し属性のファイル・フォルダーの表示/非表示をトグルする。
- **詳細**: フォルダー単位の表示設定として保存される。

#### サブフォルダーを含めて表示

- **動作**: 現在フォルダー配下の全ファイル・全フォルダーを、検索語なしで 1 枚の一覧へ合流させる
  （#1424）。もう一度実行すると元のフォルダー（検索の base）へ戻る。
- **トリガー**: 「表示」メニュー、またはコマンドパレット `toggle-subfolders`（エイリアス `flatten`
  `subfolders` `unfold` `deep`）。既定のキー割り当ては無い。
- **詳細**:
  - 実体は `search://{現在フォルダー}?q=&flatten=1` への移動で、検索結果と同じ基盤（ストリーミング列挙・
    Everything 索引・再帰走査・「場所」列・一覧の追従 #2250）に乗る。[即時フィルター](#即時フィルター)・
    ソートもそのまま効く。
  - チェックマークはアクティブペインのカレントが平坦化表示の間だけ付く（パスの形だけで判定する）。
  - 現在地が通常の検索結果なら、その検索の起点（base）で平坦化表示へ切り替える。
  - 平坦化表示から `S` で検索すると、同じ base の通常の検索になる（平坦化は外れる）。
  - タブ名は「サブフォルダーを含む: {フォルダー名}」。
  - 一覧の表示の規則（隠し属性・常時非表示パターン）で表示から落ちるフォルダーの配下は
    出さない（#2338）。トグルは検索 FS を作り直さず、規則を渡し直して再列挙するだけなので、
    隠しファイル表示や常時非表示パターンの一時解除を切り替えればその場で降下も変わる。
  - ライブ追従（一覧の追従 #2250）でも、隠し祖先の配下の変更は配下ごと除き、フォルダーに
    隠し属性が付いたら配下ごと除く。ただし**隠し属性を外したフォルダーの配下はこの追従では
    戻らず**、次に一覧を作り直す（フォルダーを移り直す・`F5` で再列挙する等）まで出てこない。

#### 常時非表示パターンの一時解除

- **動作**: `[filter] hide_patterns` の常時非表示パターンを一時的に無効にし、全ペインの再列挙と
  各ペインの現在フォルダーのツリーノードの取り直し（隠しファイル表示のトグルと同じ範囲）を行う。
- **トリガー**: 「表示」メニュー、またはコマンドパレット `toggle-global-hide`。既定のキー割り当ては無い。
- **詳細**:
  - セッション限りで、config へは保存しない（次に起動するとパターンが効いた状態に戻る）。
  - チェックマークは**解除している間だけ**付く。
  - パターンを何も設定していなくても押せる（フラグは反転するが表示は変わらない）。
  - パターンの設定は[configuration.md 1.13](configuration.md#113-quick-filter-and-always-hidden-filter)を参照。

#### プリセットで絞り込み

- **動作**: 組み込みの条件（今日 / 今週 / 今月に更新・1 MB / 10 MB / 100 MB 以上）を
  ポップアップから選び、対応するトークン（`after:2026-09-22 before:2026-09-23` / `size:>=1MB`）を
  [即時フィルター](#即時フィルター)の入力欄へ足してその場で適用する（#1356）。
- **トリガー**: 「表示」メニュー、またはコマンドパレット `filter-preset`。**既定のキー割当は
  持たない**（`[keybindings]` に `filter-preset` として割り当てられる）。
- **詳細**:
  - フィルターモードでなければ入る（他の入力モードは先に畳む）。入力済みの照合語があれば
    **空白で区切って末尾へ足す**ので、`*.jpg` に「今月」を足せば「今月の jpg」になる。足した後は
    キャレットが末尾に来る（続けて打った 1 文字で足した分ごと消えない）。
  - 日付は選んだ時点の**絶対日付**で、`after:` と `before:` の対（半開区間）として足す——開始だけ
    だと未来の更新日時（時計のずれ・書庫から展開した項目）まで「今日」に一致してしまう。
    相対日付のトークンは持たない。「今週」は月曜起算で次の月曜まで、「今月」は翌月 1 日まで。
  - `attr:hidden` のプリセットは置かない。隠し項目は「隠しファイルを表示」が OFF だと列挙の時点で
    落ちている（既定は OFF）ので、足しても常に 0 件になる。トグルを裏で ON にするのはフォルダー
    単位の設定を書き換える副作用で、絞り込みの操作が持つには重い。
  - 候補は打鍵で書ける文法のショートカットにすぎず、選んだ後の入力欄には打ったのと同じ文字列が
    残る。
  - **下段に保存したフィルターを載せる（#1451）。** `[[saved_filters]]` に登録した利用者定義の
    条件を「名前 — 条件」の見出しで固定表の後に続けて並べる。選ぶと組み込みプリセットの選択とは
    違って**入力欄を置き換える**——保存したフィルターの名前は条件全体を指すので、残っている
    照合語へ単純に足すと名前と中身が食い違うため。1 件も無ければ下段は出ない。
  - **Omnibar のドロップダウンには出さない。** 理由は[プリセットでマーク](#プリセットでマーク)と同じ
    （`F4` / `↑` / `↓` が握り潰されるためキーボードで選べず、COMBOBOX が見出しを照合語へ写す）。

#### 保存したフィルターで検索

- **動作**: `[[saved_filters]]` に登録した利用者定義の条件を「名前 — 条件」の一覧から選び、
  アクティブペインの現在地から `search://{現在フォルダー}?...` へ直接移動する（#1451）。
- **トリガー**: コマンドパレット `search-saved-filter`。既定のキー割当は持たない。メニューには
  載せない。
- **詳細**:
  - 条件が固定の登録を選ぶだけなので Omnibar へは入らず、[空フォルダーを検索](#空フォルダーを検索)
    と同じ形で直接ナビゲートする。現在地が既に検索結果の場合は起点（base）を引き継ぐ。
  - 条件が 1 つも取れない（空文字・空白のみの登録）ときは何もしない。
  - 読めない名前パターン（`m/…/` の閉じ忘れ等）はトーストで知らせて移動しない（検索の確定
    `S` と同じ扱い）。
  - 登録が 0 件のときは、ポップアップに無効な 1 行（「保存したフィルターはありません」）を出す。
  - 呼び出す一覧は[プリセットで絞り込み](#プリセットで絞り込み)の下段・
    [条件付きコピー / 条件付き移動](#条件付きコピー--条件付き移動)と共通（同じ設定を読む）。

#### フィルターの保持を切り替え

- **動作**: [即時フィルター](#即時フィルター)の照合語を保持へ移す／解除する（#1347）。保持中は
  フォルダーを移っても同じ照合語が再構築のたびに再適用される。表示だけに効き、コピー等の操作
  対象には効かない。
- **トリガー**: 「表示」メニュー、コマンドパレット `toggle-held-filter`、またはフィルター入力中の
  `Shift+Enter`。**既定のキー割当は持たない**（メニュー / パレット由来は `[keybindings]` に
  `toggle-held-filter` として割り当てられる）。
- **詳細**:
  - フィルター入力中の `Shift+Enter` は今の照合語を保持へ移す（空なら解除）。保持中は `/` で
    保持語が入った状態で入力が始まる。入力中の `Escape` は保持語へ戻る。
  - モード無しの `Escape` で保持を解除する（終了確認は出ない）。「上へ」（`Backspace`）は保持を解かない
    （`[filter] clear_on_go_up` がオンでも、保持語だけが掛かっているときは 1 段目を解除に充てない）。
  - 保持は**タブ単位**で、新規タブ・複製・復元・再起動へは引き継がない。
  - チェックマークは保持中だけ付く。保持していなくても押せる。フィルター入力中なら今の照合語を
    保持へ移し、それ以外では即時フィルターの入力を始める（`/` と同じ。続けて `Shift+Enter` で保持する）。
  - 保持中はステータスバーに「保持: 〈照合語〉」を件数の直後に出す。

#### 表示する列の切り替え

- **動作**: 詳細表示の各列の表示・非表示をトグルする。切り替えられる列は、名前・サイズ・種類・
  更新日時・作成日時（#1500）・状態（#1105）・ゾーン（#1373）・タグ（#1317）と、メタデータ 6 列
  （撮影日時・画像サイズ・タイトル・アーティスト・アルバム・ページ数。#1385）。
- **トリガー**: 列ヘッダーの右クリックメニュー「表示する列」。同じメニューに「この列の幅を内容に
  合わせる」「すべての列の幅を内容に合わせる」（`IDM_VIEW_COL_AUTOFIT` / `IDM_VIEW_COL_AUTOFIT_ALL`、
  #1499）の 2 項目が並ぶ。
- **詳細**:
  - フォルダー単位の表示設定（列幅と同じ経路）として保存される。
  - 名前列は必須のため、チェック済みかつトグル不可の無効項目として表示する。
  - 既定で出る列、各列の値の出所・並べ替えは [listview.md の列の表](../ui/listview.md)
    を参照（作成日時・状態・ゾーン・タグ・メタデータ列は既定非表示）。

#### プレビュー表示切り替え

- **動作**: ウィンドウ右側のプレビューペインの表示/非表示をトグルする。
- **詳細**: カーソル位置の項目の内容やメタ情報を表示する。`F3` キーのほか「表示」メニューからも実行できる。プレビューの表示先はこのペインだけで、#1531 以前にあった Quick Look ポップアップ（`F3`）は廃止された（生成経路が共通で差が器だけだったため）。
- **何に追随するか**（#1408 で明文化）:
  - 追随するのは**カーソル（ハイライト）**であって、チェック（マーク）ではない。
  - **背景ペインの再列挙ではプレビューを奪わない**（一覧の差し替えはアクティブペインに限って追随させる）。ただし背景ペインで**カーソルそのものが動いた**場合は、選択の通知経路に「アクティブペインか」の関門が無いためプレビューがそちらへ移る。この非対称は #1408 の調査で見つかったもので、是正は追随全体の設計に関わるため本 Issue の範囲外とした。
  - **内容の種別では分岐しない。** 画像・テキスト・`IPreviewHandler` に委ねる形式・どれにも当てはまらないメタ表示のいずれも、同じ 1 本の経路（対象を決める → 非同期に生成する → 描く）を通る。「画像なら追随するがハンドラー系では追随しない」という差は無い。
  - **書庫の中でも同じように追随する。** 書庫内のエントリは実ファイルを持たないため、`IPreviewHandler` に渡す形式だけは一時ファイルへ書き出してから渡す（大きすぎるものはメタ表示へ落ちる）。画像とテキストは書き出さずに読む。
  - 追随のきっかけは 2 系統ある。**選択・フォーカスの移動**（カーソル移動・ペイン切替）と、**一覧そのものの差し替え**（フォルダー移動・タブ切替・`F5`・ファイル監視による再列挙）である。後者が要るのは、前者の通知が表示位置の差分でしか飛ばず「どの一覧を見ているか」を持たないため（`..` で戻ったときのように移動前後でカーソル位置が一致すると 1 度も飛ばない, #1569）。
  - 出し直すのは**出すものが変わったときだけ**である。同じフォルダーの再列挙では作り直さないので、「読み込み中」が挟まらず、文字コードの手動指定（`preview-encoding`）も解除されない。指定が解除されるのは**表示対象そのものが変わったとき**だけである（救済は「いま化けているこのファイル」に対するもので、以後のすべてのファイルへ効かせる設定ではない）。
  - 2 件以上マーク（チェック）しているときは個々のファイルではなくダイジェスト（件数と合計サイズ）を表示する。件数と合計サイズはステータスバーの「N 個選択」と同じ値である（`..` は数えない, #2430）。ただしプレビュー送り（`preview-next` / `preview-prev`）とスライドショーの着地行は、カーソルがその行に居るあいだマークが残っていてもその行を表示する（送りはマークを変えないため）。マークが 0〜1 件のときはカーソル行を対象にし、フォルダーにカーソルがあるときはそのフォルダーの情報を表示する。

#### プレビューのファイル送り

- **動作**: プレビューが映す対象を、同じフォルダーの次/前のファイルへ送る（#1408）。実体は一覧のカーソル移動で、プレビューはカーソルに追随して切り替わる。
- **トリガー**: コマンドパレット（`preview-next` / `preview-prev`）、プレビューの右クリックメニュー。既定のキー割り当てはない。
  - **プレビューにフォーカスがあるとき**（本文をクリックした後・本文内検索の欄にいるとき）は、一覧の矢印キーもコマンドパレットの `:` も届かない（`:` はリスト / ツリーにフォーカスがあるときだけ処理される）。この状態で残る入口は**プレビューの右クリックメニュー**である。
  - キーで送りたい場合は `[keybindings]` で**ファンクションキー**へ割り当てる。送りは[フォーカス非依存コマンド](keyboard.md)の許可リストに載せてあるので、割り当てるとプレビュー本文・検索欄・アドレスバーからも効く（`F1` / `F3` と同じ扱い）。**文字キーへ割り当てた場合は入力欄では効かない**——そちらは打鍵を奪わないための制限で、リスト / ツリーからは従来どおり効く。

    ```toml
    [keybindings]
    F11 = "preview-next"
    "Shift+F11" = "preview-prev"
    ```
- **詳細**:
  - 対象は**ファイルだけ**で、フォルダーと `..` は飛ばす。
  - 動かすのは**カーソル（ハイライト）**で、チェック（マーク）は変わらない。
  - **プレビューを表示しているときだけ動く。** 非表示のときはカーソルを動かさずトーストで知らせる。
  - フォルダーの端でそれ以上ファイルが無いときは、カーソルを動かさずトーストで知らせる。設定 [`[preview] advance_across_folders`](configuration.md#130-preview-preview) を on にすると、そこで隣のフォルダーへ続けて閲覧する。
- **隣のフォルダーへ続けるときの規則**（設定が on のとき）:
  - 移るのは**同じ階層の隣のフォルダー**（親フォルダーの中で次/前にあるフォルダー）。1 回の送りで越えるのは 1 つだけで、フォルダーの中へ降りたり親より上へ出たりはしない。
  - 隣の順は**名前順**である。親フォルダーに保存した並べ替え（列ヘッダーで選ぶ順序）は見ない。
  - 越えた先では、次へ送ったなら**最初のファイル**、前へ戻したなら**最後のファイル**にカーソルが乗る。移動先にファイルが 1 つも無ければ先頭行で止まり、もう一度送ればさらに隣へ進む。
  - 親フォルダーの読み取りは**背景で行う**（一覧はその間も操作できる）。読み終えるまでに別の場所やタブへ移っていた場合は、移動せずに黙って取りやめる。
  - **検索結果（`search://`）とタグの一覧（`tag://`）では働かない。** 並んでいる行は「現在地の子」ではなく別の場所の実体なので、「隣のフォルダー」という関係が無いためである。この 2 つは親を読みに行く前に弾く。
  - **ドライブ直下や書庫のルートでも、結果として端で止まる。** こちらは親を読みに行ったうえで「隣が見つからない」に落ちる（`C:\` の親はドライブの一覧、書庫のルートの親は書庫が置かれたフォルダーで、いずれも中に「隣の兄弟フォルダー」を持たない）。利用者から見える結果は端のトーストで同じである。

#### プレビューのスライドショー

- **動作**: プレビューが映す対象を、一定間隔で自動的に次のファイルへ送り続ける（#2015）。1 回ぶんの送りは[ファイル送り](#プレビューのファイル送り)の `preview-next` とまったく同じで、対象・飛ばすもの・端の扱いに独自の規則は無い。
- **トリガー**: コマンドパレット（`preview-slideshow`。開始と停止のトグル）、プレビューの右クリックメニュー（「スライドショー」。走行中はチェックが付く）。既定のキー割り当てはない。ファイル送りと同じくフォーカス非依存の許可リストに載せてあるので、`[keybindings]` でファンクションキーへ割り当てればプレビュー本文・検索欄・アドレスバーからも効く。
- **詳細**:
  - **プレビューを表示しているときだけ始まる。** 非表示のときは何も始めず、トーストで知らせる（ファイル送りと同じ文言）。
  - 開始すると「スライドショーを開始しました（N 秒間隔）」のトーストが出て、**いま映しているものを 1 間隔見せてから**次へ送る（開始した瞬間には送らない）。
  - 間隔は設定 [`[preview] slideshow_interval_secs`](configuration.md#130-preview-preview)（既定 5 秒、1〜3600）。開始のたびに読むので、設定ダイアログの「プレビュー」で変えた値は次に始めたときから効く。
  - **内容の種別では分岐しない。** テキストや PDF も画像と同じように送る（追随の仕様と同じ）。画像だけを見たいときは、即時フィルターで一覧を画像に絞ってから始める——スライドショーは**表示されている行**を巡るので、絞り込みがそのまま効く。
  - 送っている間も、矢印キーやファイル送り（`preview-next` / `preview-prev`）で手動で動かせる。手動で動かすと**その時点から間隔を数え直す**（次の自動送りは、手で動かした後にまる 1 間隔置いて起きる）。
  - **間隔は内容が実際に映った時点から数える。** クラウドや大きい画像のように生成に間隔以上かかる対象でも、「読み込み中」のまま次へ飛ぶことはない——生成が終わるまで自動送りは待ち、映ってからまる 1 間隔見せる。隣のフォルダーへ続けるとき（親の読み取り中・移動先の一覧が出るまで）も同じで、その間に重ねて送ることはない。
  - **止まる条件**は 4 つ。
    - もう一度 `preview-slideshow` を実行した（「スライドショーを停止しました」）。
    - フォルダーの端に達した（「スライドショーを終了しました」。このときファイル送りの「これ以上ファイルがありません」は出ない）。設定 `advance_across_folders` が on なら止まらず、ファイル送りと同じ規則で隣のフォルダーへ続く。
    - 開始したのと別のタブ／ペインがアクティブになった（「スライドショーを終了しました」。別のタブのカーソルを勝手に動かさない）。
    - プレビューを閉じた（トーストは出さない）。閉じたその場で止まるので、閉じて開き直しても勝手に再開しない。
  - 止めたとき、隣のフォルダーへ続けるための親の読み取りをまだ待っていたなら、その読み取りの結果は捨てる（止めた後で隣のフォルダーへ移ることはない）。既に隣のフォルダーへ移り始めていた場合は、その移動は完了する。
  - 隣のフォルダーへ移れなかった（開けない・読み取りに失敗した）ときは、そのエラーを出してスライドショーを終える（同じ隣へ間隔ごとに失敗を繰り返さない）。
  - 先頭へ巡回はしない。端で止まる規則はファイル送りの側にあり、スライドショーはそれを書き換えない。

#### 書庫の文字コードを指定

- **動作**: 書庫のファイル名を読むコードページを、**その書庫だけ**別の値に切り替える（#1502）。
- **トリガー**: 「表示」メニュー、ファイル一覧の右クリックメニュー、コマンドパレット。
- **詳細**:
  - 押すと候補のポップアップが開く。先頭が「既定」（設定
    [`zip_filename_encoding`](configuration.md#13-initial-determination-of-zip_filename_encoding) の値を併記。
    ただし**形式が自分の既定を申告していればそちら**——LZH は CP932 で、設定値ではない）で、
    以降が UTF-8 / Shift_JIS / GBK / UHC / Big5 / OEM / Windows-125x の候補。いま効いている
    値にチェックが付く。
  - **対象の書庫の決め方**は 2 通りだけである。
    - 書庫の中を開いているとき: その書庫（多段ネストなら**一番外側の物理書庫**）。このとき
      一覧の選択は見ない——書庫の中の項目が持つのは書庫内の相対パスで、物理の書庫を指せない。
    - 物理フォルダーを開いているとき: 対象が**ちょうど 1 件のファイル**のとき、その 1 件。
      チェックが無ければカーソル行 1 件が対象になる（`..` は除く）。**フォルダーは対象に
      しない**——`assets.zip` という名前のフォルダーは拡張子判定を通ってしまうため。
  - どちらでも決まらない場所（クラウド・検索結果・複数選択・対象なし）では「書庫を 1 つ選ぶか、
    書庫の中で実行してください」のトーストで終わる。**書庫内書庫（ネスト）そのものは対象に
    できない**——内側は一時ファイルへ展開してから開くため、指定を結び付ける安定したパスが無い。
  - ファイル名の文字コードを書庫の中に持つ形式（ZIP と LZH 以外のすべて）では「この形式は
    ファイル名の文字コードを書庫の中に持っています」のトーストで終わる。判定は拡張子ではなく、
    復号を実際に行うプロバイダーの申告（`ArchiveProvider::uses_filename_code_page`）による。
  - **指定は一覧（閲覧）と[展開](#展開)の双方へ同時に効く**。どちらも同じ決定点を同じ書庫パスで
    引くので、「一覧に出た名前と展開されたファイル名が違う」は起こらない（#1283 の不変条件）。
    LZH は展開・作成の対象外なので、効くのは一覧の表示だけである（#1633）。
  - 選ぶと、**その書庫を開いている全タブが書庫のルートへ移る**。コードページが変われば内部の
    フォルダー名ごと変わるため、いま居るフォルダーは新しい復号のもとでは存在しないからである。
    どのタブも開いていなければ、選んだ値をトーストで知らせる。
  - **指定はセッション限りで、`config.toml` には残らない**。恒久的に変えたいときは設定
    `zip_filename_encoding` そのものを直す。

#### 書庫のパスワードを入力

- **動作**: 暗号化された書庫の鍵を、利用者が**明示的に**預ける（#2177）。預け先は展開・一覧・
  プレビュー・内容検索が共有する預かり所（`ArchivePassword`、セッション限り）なので、預けた
  瞬間からその書庫を読むすべての経路に効く。
- **トリガー**: 「表示」メニュー、ファイル一覧の右クリックメニュー（対象が決まるときだけ掲載）、
  コマンドパレット（`archive-password`）。
- **詳細**:
  - **なぜ要るか**: 鍵を尋ねる経路は本来 2 つ——[展開](#展開)と、`archive://` を開こうとして
    「鍵が要る」で失敗したナビゲーション——だが、**ヘッダーが平文で中身だけ暗号化された書庫**
    （`rar a -p` / `zip -e` / 7z の `-mhe=off`）は一覧が通ってしまい後者に届かず、rar は展開
    対象外なので前者も無い。プレビューは「〜はパスワードで保護されています。表示メニューの
    『書庫のパスワードを入力』で鍵を預けると読めます」と案内し、このコマンドが唯一の入口になる。
    ZIP / 7z でも、展開せずにプレビューだけ読みたいときの入口として効く。
  - **対象の書庫の決め方**は「書庫の文字コードを指定」と同じ 2 通りだが、**ネストの扱いが逆**
    である。
    - 書庫の中を開いているとき: **いま居る書庫そのもの**（多段ネストなら**最内殻**）。鍵は書庫
      1 つずつ違うので、`outer.zip!/inner.7z!/` に居るときは `inner.7z` の鍵を預ける（文字
      コードが根の物理書庫に効くのは、根の復号結果として内側の名前ごと変わるため。鍵にはその
      関係が無い）。このとき一覧の選択は見ない。
    - 物理フォルダーを開いているとき: 対象が**ちょうど 1 件のファイル**で、いずれかの書庫
      プロバイダーが扱う拡張子のとき、その 1 件。フォルダーは対象にしない。
  - どちらでも決まらない場所（クラウド・検索結果・複数選択・対象なし）では「書庫を 1 つ選ぶか、
    書庫の中で実行してください」のトーストで終わる。
  - 書庫の中に居ても、**その書庫の名前が通常成分だけで表せない**（ネストの内側の内部パスに
    `..` やルート成分を含む）ときは「名前が特殊な書庫には鍵を預けられません」のトーストで
    終わる（#2190）。そのような書庫は同一性を持てず、鍵の対象外である（#1972「表せないものは
    持てない」）。トーストは固定幅で折り返す（最大 8 行）ので、この文言は読み切れる長さに収めてある（#2772 より前は 1 行で、末尾が `…` に化けない長さに収めていた）。
  - 鍵を受け付けない形式（tar / lzh / cab / iso 等）では「この形式はパスワードに対応して
    いません」のトーストで終わる。判定は拡張子ではなく、復号を実際に行うプロバイダーの申告
    （`ArchiveProvider::accepts_password`。zip / 7z / rar が真）による。
  - ダイアログは列挙の失敗から出るものと同じで、文言だけ「『{書庫名}』のパスワードを入力して
    ください」になる（「保護されています」と言わないのは、暗号化されていない書庫を選んで押した
    ときに嘘になるため）。
  - **通る鍵かは確かめずに預ける**（列挙側と同じ規律。鍵を試す手段が「もう 1 度読む」こと
    そのもの）。間違えていれば、一覧なら次の失敗が「パスワードが違います」で尋ね直し、
    プレビューなら「預かっているパスワードが違います」を出す——どちらもこのコマンドで上書き
    できる。**RAR4 の中身だけ暗号化は検証値を持たない**ので、誤鍵はプレビューでは汎用の
    「プレビューを生成できませんでした」に見える（壊れた書庫と区別できない。上書きできるのは同じ）。
  - 預けた後、**一覧は描き直さない**（名前は変わらない）。その書庫の中に居てプレビューが
    出ていればプレビューだけ描き直す。それ以外（書庫を選んで預けた／プレビューを畳んでいる）は
    「『{書庫名}』のパスワードを預かりました（このセッションの間）」のトーストで知らせる。
  - 開いている間に同じ書庫の列挙が「鍵が要る」で失敗しても 2 枚目は出ず、閉じた答えのとおりに
    捌く（入力なら開き直し、中断なら失敗の表示だけ）。中断は「要らない」の答えとして扱い、
    その時点で走っていた同じ書庫の列挙は尋ね直さない。
  - **鍵はセッション限りで、`config.toml` にもログにも残らない。**

#### 表示設定の一括適用

- **動作**: 現在のフォルダーの表示設定（表示モード・アイコンサイズ・ソート・隠しファイル・可視カラム・列幅）を、その配下のすべてのサブフォルダーへ再帰的に適用する。
- **詳細**:
  - 「表示」メニューとファイル一覧の右クリックメニューから実行する。
  - 実行前に確認ダイアログを表示する。サブツリーの走査はバックグラウンドジョブとして進行する。
  - 実ディレクトリツリー以外（検索結果・セクションの疑似ルート・ごみ箱・PC やコントロールパネルのような
    ファイルシステムでない Shell 名前空間）は対象外で、何もしない（右クリックメニューにも出さない）。
    PC で走らせると子の各ドライブを丸ごと走査してしまうため（#2298）。`shell:Downloads` のように実フォルダーへ
    解決する Shell の場所は対象になる。
    走査の途中でも、ファイルシステムでない Shell 名前空間の子へは降りない（`shell:Desktop` の直下に並ぶ PC・
    ネットワーク・コントロールパネル等）。

#### 表示設定を既定に戻す

- **動作**: 現在のフォルダーに保存されている個別の表示設定（表示モード・アイコンサイズ・ソート・グループ表示・隠しファイル・可視カラム・列幅）を捨て、既定へ戻す。[表示設定の一括適用](#表示設定の一括適用)の逆向きの操作。
- **詳細**:
  - 戻る先は**グローバル既定（`view_defaults`）**であり、ハードコード既定ではない。`folder_views` のエントリを消すだけなので、以降このフォルダーは一度も設定を変えていないフォルダーとまったく同じ解決経路（[設定仕様](configuration.md#viewproperties)）を通る。他のフォルダーの設定とグローバル既定には触らない。
  - 項目ごとに未設定を書き戻すのではなく**エントリごと消す**。グループ表示の「グループ化しない」は番兵値 `"none"` として保存されており、キーを残したままでは既定へ戻せないためである。
  - 反映は**現在フォルダーの再列挙**で行う。隠しファイルの表示だけは項目集合そのものが変わるため、ビューへ値を書き戻す形では戻せない。同じフォルダーを別のペイン・タブでも開いている場合、そちらは次にそのフォルダーを開き直したときに既定へ戻る。
  - 個別設定が保存されていないフォルダーで実行しても画面は変わらないので、その旨をトーストで返す。メニュー項目自体は常に有効（「個別設定があるか」の判定は設定ファイルの読み取りになり、選択のたびに評価される有効条件には置けない）。
  - 検索結果（`search://`）はフォルダー単位の保存を持たないため、消せるのはその検索結果に対して一時的にトグルした隠しファイル表示だけである。
  - 全フォルダー分をまとめて捨てる導線は持たない（`config.toml` の `[folder_views]` を直接消す）。

#### ペインのパス同期

- **動作**: デュアルペイン表示の 2 ペインで表示パスを合わせる（`O` = 逆ペインを自ペインに合わせる、`Ctrl+O` = 自ペインを逆ペインに合わせる）。
- **詳細**:
  - 同期先ペインは通常のナビゲーションとして遷移するため、そのペインの履歴に積まれる（`Backspace` / 戻るで元のパスへ戻れる）。
  - フォーカスとアクティブペインは動かない。同期は表示位置を合わせるだけで、操作対象のペインを変えない。
  - 両ペインが既に同じパスを開いている場合は何もしない（同一パスの履歴を積まない）。再列挙したい場合は更新（`F5`）を使う。
  - シングルペイン表示では同期先が無いため、トーストで通知して何もしない。
  - クラウド・アーカイブ・検索結果など仮想パスも同期できる。同期先ペインではそのパスのファイルシステムを解決し直すため、アーカイブは開き直しになる。
  - その場で 1 回合わせるだけで、以後の移動には追従しない。追従させ続けたいときは[ナビゲーション同期](#ナビゲーション同期)を使う。[ナビゲーション同期](#ナビゲーション同期)のオン中に実行すると、合わせた結果（両ペインが同じ場所）が新しい基準点になる。

#### ナビゲーション同期

- **動作**: オンの間、片方のペインでフォルダーを移動するたびに、もう一方のペインが対応する場所へ追従する（#1432。Tablacus の `synchronize`・Directory Opus の Navigation Lock 相当）。バックアップ／ミラーとの比較のように、2 つの同じ形のツリーを並べて歩くときに使う。どちらのペインで移動しても、もう一方が追う（双方向）。
- **トリガー**: メニューバーの「表示 > ナビゲーション同期」（オンの間はチェックが付く）、コマンドパレット（`toggle-nav-sync` / `nav-sync` / `sync-lock` / `navigation-lock`）。**既定のキー割当は持たない**（[ペインの交換](#ペインの交換)と同じ理由）。使いたい場合は `[keybindings]` で `toggle-nav-sync` を割り当てる。
- **詳細**:
  - **基準点**: オンにした時点の両ペインの場所を基準点として控え、以後の行き先は毎回この基準点から決める。
    - **両ペインが同じ場所でオンにした場合（絶対同期）**: 移動した側の場所をそのまま反対側へ写す。クラウド・アーカイブ・検索結果など仮想パスも写す（[ペインのパス同期](#ペインのパス同期)と同じ範囲）。
    - **違う場所でオンにした場合（相対再生）**: 移動した側の「基準点から上がった段数と、そこから下った名前」を反対側の基準点に当てはめる。例えば `C:\proj\src` ⇔ `D:\bak\proj\src` でオンにして左が `C:\proj\src\ui` へ入れば右は `D:\bak\proj\src\ui` へ、左が `C:\proj` へ上がれば右は `D:\bak\proj` へ移る。大文字小文字の違いは同じ場所とみなす。
    - 相対再生では次の場合に行き先を決められず、追従しない: 基準点と移動先に共通の祖先が無い（別ドライブへ移った等）、反対側の基準点からその段数だけ上がれない（ドライブのルートを越える）、場所が ID で識別されるクラウド（Google ドライブ・Box）・シェルの場所・書庫の中・検索結果やタグの集約ビューである。書庫へ入る・書庫の中を歩く移動を写せるのは絶対同期だけ（相対で名前を足しても書庫にはならない）。決められなかったことはトーストで 1 回だけ知らせ、追従できる場所へ戻るまでは重ねて知らせない。
  - **追従できなかったときも同期は保つ**。反対側に対応するフォルダーが無い場合、反対側は元の場所に残り、エラーではなくトーストで知らせる（権限・通信断など「無い」以外の失敗は通常どおりエラーとして知らせる）。行き先は毎回基準点から決めるので、移動した側が対応のある場所へ戻れば反対側も再び追従する。基準点を取り直したいときは、いったんオフにしてからオンにする。
  - **追従のきっかけ**になるのは、各ペインの表示中のタブで成功した移動（フォルダーに入る・上の階層・アドレスバー・ツリーの選択・戻る / 進む・履歴からの移動など）だけ。タブの切り替え・新しいタブを開く・更新（再列挙）では追従しない。追従は移動先の一覧の読み込みが終わった時点で起こす。
  - 表示中のフォルダーが消えて祖先へ退避した・接続が無効になってホームへ戻ったなど、**アプリが自動で行った移動も追従のきっかけになる**（移動した側の場所に反対側を合わせ続けるのがこのモードの約束なので）。
  - 反対側で利用者が起こした移動の読み込み中に追従が起きた場合は、追従が優先してその読み込みを取り消す。
  - 追従した側の移動は通常のナビゲーションとして履歴に積まれる（`Backspace` / 戻るで元の場所へ戻れる）。フォーカスとアクティブペインは動かない。反対側が既に行き先にいる場合は何もしない。
  - 反対側のタブが[ロック](#タブをロック)されている場合は動かさず、トーストで知らせる（新しいタブへ逃がさない——逃がすと移動のたびにタブが増える）。知らせるのは追従できるようになるまで 1 回だけ。
  - [ペインのパス同期](#ペインのパス同期)・[ペインの交換](#ペインの交換)・[もう一方のペインで開く](#もう一方のペインで開く)をオン中に実行すると、その移動の読み込みが終わった時点の両ペインの実際の場所が新しい基準点になる。移動に失敗した場合も、辿り着かなかった場所ではなく実際の場所が基準になる（動かさずに済んだ場合はその場で取り直す）。これらが起こした移動は追従のきっかけにならない。
  - オンの間はステータスバーに「同期中」と出る。状態はウィンドウごと・セッション限りで、`config.toml` には保存しない（自動更新の一時停止と同じ）。
  - シングルペイン表示ではオンにできず（トーストで通知）、オン中にシングルペインへ切り替える（片方のペインの最後のタブを閉じて畳む場合を含む）とオフになる。

#### ペインの交換

- **動作**: デュアルペイン表示の 2 ペインが、**互いの表示パスへ**同時に移動する（Total Commander の `cm_Exchange` 相当）。「コピー元と先を入れ替えたい」ときに使う。
- **トリガー**: コマンドパレット（`swap-panes` / `swap` / `exchange`）。**既定のキー割当は持たない**——Issue #1393 が例示していた `Ctrl+U` は #2585 でユーザーコマンドのランチャーが使うことになり（[キーボード仕様](keyboard.md)）、空いている別のキーを充てることも「使用頻度で選び、空いているからでは配らない」という既定割当の原則（#1379）で採らなかった。使いたい場合は `[keybindings]` で `swap-panes` を好きな chord へ割り当てる。
- **詳細**:
  - 交換するのは各ペインの**アクティブタブのパスだけ**で、タブ構成は動かない。移動先での選択状態は引き継がず、先頭の項目にフォーカスが当たる。
  - どちらのペインも通常のナビゲーションとして遷移するため、**両方の履歴に積まれる**（`Backspace` / 戻るで元のパスへ戻れる）。
  - [ペインのパス同期](#ペインのパス同期)と同じく、フォーカスとアクティブペインは動かない。左右の中身だけが入れ替わる。
  - 両ペインが既に同じパスを開いている場合は何もしない（見た目が変わらないのに履歴だけが伸びるため）。
  - シングルペイン表示では交換相手が無いため、トーストで通知して何もしない。
  - 2 本のナビゲーションは独立に解決されるので、片側の解決に失敗するとその側だけが元のパスに残る（巻き戻しはしない）。

#### ペインの分割 / 単一化

- **動作**: 表示を 1 ペイン ⇄ 2 ペインに切り替える。
- **トリガー**: `1`（シングルペイン表示）/ `2`（デュアルペイン表示）キー、メニューバーの「表示 > シングルペイン表示 / デュアルペイン表示」、コマンドパレット（`single-pane` / `dual-pane`）、設定ダイアログの「表示 › レイアウト」。単一ペインのときは、**タブを一覧の右端へドラッグして離す**ことでも 2 ペイン化できる（#1497。左ペインに 2 枚以上あればそのタブを右ペインへ移し、最後の 1 枚なら複製する。詳細は [tab_control.md §8.4.2](../ui/tab_control.md#842-drag-to-the-right-edge-of-the-list-to-make-2-panes-1497)）。
- **詳細**:
  - 単一化（`single-pane`）を実行すると、フォーカスは左ペインのリストビューに移る。2 ペイン化（`dual-pane`）では、画面を左右に分割し、それぞれ独立したディレクトリを表示する。コピー・移動操作の反対側ペインが自動的に転送先となる。
  - メニューでは**排他のラジオ**として今の状態にだけチェックが付く。
  - #1496 まではメニューバー・コマンドバー・コマンドパレットのどこにも現れず、実行経路は `1` / `2` キーと設定ダイアログのチェックボックスだけだった（コマンド自体はレジストリに在ったが `menu_key` を持たず `in_palette` が偽だった）。
  - 2 ペインにすると 2 枚目はアクティブペインと同じ場所を開く。単一化すると右ペインは破棄され、そのタブ構成も失われる。

#### もう一方のペインで開く

- **動作**: カーソル位置のフォルダー（ツリーにフォーカスがあれば選択ノード）を、**現在地を保ったまま**もう一方のペインで開く。
- **トリガー**: 一覧 / フォルダーツリーの右クリックメニュー「もう一方のペインで開く」、パンくずセグメントの右クリック（#1714）、コマンドパレット（`open-in-other-pane` / `other-pane` / `open-other`）。**既定のキー割当は持たない**（[ペインの交換](#ペインの交換)と同じ理由）。
- **詳細**:
  - [ペインのパス同期](#ペインのパス同期)が現在地を写すのに対し、こちらは**選んだ場所だけ**を送る。手元のペインは動かない。
  - **シングルペイン表示なら 2 ペインにしてから開く**（#1496）。同期・交換は逆ペインの中身を材料に取るので相手が要るが、こちらは対象を呼び出し側が渡しており足りないのは器だけなので作れる。ペインは 2 枚が上限なので、「新しいペインで開く」と「反対ペインで開く」は同じ 1 つの操作になる。
  - フォーカスとアクティブペインは動かない。続けて別のフォルダーを送れる。
  - 逆ペインが既にその場所を開いていれば何もしない（見た目が変わらないのに履歴だけが伸びるため）。
  - 右クリックメニューへの掲載は**開ける行だけ**で、フォルダー以外・合成リスティング（`cloud://` / `pinned://` など）の行では項目ごと出さない。判定は「新しいタブで開く」と同じ 1 か所。

#### テーマ変更

- **動作**: アプリケーションのカラーテーマを切り替える。
- **トリガー**: [設定を開く](#設定を開く)（メニューバーの「設定 > 設定を開く…」）→ 設定ダイアログの
  「テーマ」カテゴリ。**メニューバーに直接の切り替え項目は無い**。
- **詳細**:
  - システム / ライト / ダークの 3 種類から選択する。
  - 選択したテーマは設定ファイルに保存され、次回起動時にも引き継がれる。

---

### タブ操作

#### タブを新規作成

- **動作**: 現在アクティブなペインに新しいタブを追加する。
- **詳細**: 新しいタブは既定で現在表示しているパスで開かれる。設定ダイアログ「移動 › タブ」の
  「新規タブで開く場所」を「ホーム」にすると、代わりに[ホーム画面](../ui/home_view.md)
  （`home://`）で開く（`window.new_tab_location`）。設定はタブバーの + ボタンとメニューの
  「新しいタブ」にも同じく効く。タブは各ペインで独立して管理される。挿入位置は
  `window.new_tab_position`（#1994）に従う。既定は末尾。

#### タブを閉じる

- **動作**: 現在アクティブなタブを閉じる。
- **詳細**:
  - タブが1つしかない場合は何もしない。
  - 閉じた後にアクティブになるタブは**設定で選べる**（`window.close_tab_focus`, #1992）。
    既定は「右のタブ」＝閉じた位置の次のタブで、右に残るタブが無ければ左へ回る（従来の挙動）。
    ほかに「左のタブ」「先頭のタブ」「末尾のタブ」「直前にアクティブだったタブ」を選べる。
    どの方針でも選ぶのは**残っているタブ**で、一括クローズで隣が一緒に消えるときはその向きで
    最初に残るタブになる。詳細は [設定の 1.28](configuration.md#128-where-to-land-after-closing-a-tab-close_tab_focus)。
  - 規則は**閉じる経路すべてに同じく効く**——`Ctrl+F4` / コマンド / 一括クローズ
    （他 / 左 / 右）と、中クリック・右クリックメニューの「タブを閉じる」。
  - `Ctrl+F4` キーのほか、タブをマウス中ボタンでクリックしても閉じることができる。
  - **[ロック中のタブ](#タブをロック)は閉じない**（#1395）。`Ctrl+F4`・中クリック・
    右クリックメニューのどれで閉じようとしても拒否し、警告トーストを出す（右クリックメニューの
    「タブを閉じる」は淡色）。× の位置には錠が出て、押してもタブの選択になるだけ。
  - **非アクティブなタブを閉じても表示中のタブは変わらない**（閉じたぶんだけ番号が
    繰り上がるだけ）。
  - タブバーの右クリックメニュー「タブを閉じる」（#1734）は**押したタブ**を閉じる
    （中クリックと同じ経路なので、最後の 1 枚なら 2 ペイン表示ではペインごと畳む）。
  - **設定を入れると、表示中のフォルダーが外部からなくなったときにもそのタブが自動で閉じる**
    （削除のほか、名前の変更や別ドライブへの移動も含む）
    （`watch.on_folder_gone = "close-tab"`, #1991）。**既定はオフ**で、従来どおり最寄りの
    既存の親フォルダーへ移る。閉じる条件と落とし先（最後の 1 枚は閉じない・リムーバブルの
    取り外しでは閉じない）は
    [設定の 1.14](configuration.md#114-automatic-refresh-watch)を参照。

#### 新しいタブで開く

- **動作**: カーソル位置のフォルダーを、**バックグラウンド**の新規タブとして開く（#1418）。
- **入口**: ファイル一覧・フォルダーツリーのフォルダーを**マウス中ボタンでクリック**、
  それぞれの右クリックメニュー「新しいタブで開く」、コマンド `open-in-new-tab`
  （コマンドパレット / ユーザー割当のキー。既定キーは無い）、パンくずセグメントの
  右クリックメニュー「新しいタブで開く」（#1714）。
- **詳細**:
  - 表示中のタブは切り替わらない。アクティブペイン・キーボードフォーカス・ディレクトリ監視も
    動かない（見えている場所が変わらない操作なので、続けて何枚でも開ける）。
  - タブが増えるのは、一覧の中クリックでは**そのペイン**、ツリー・コマンド・パンくずでは
    **アクティブペイン**。
  - 中身の読み込みはそのタブへ**初めて切り替えたとき**に走る（それまでは「読み込み中」の
    まま何も列挙しない）。到達の遅い場所を何枚も開いても、見に行くまで待たされない。
  - 対象になるのはフォルダーだけ。`..`・ファイル・書庫の行では何も起きない。一覧では
    疑似ルートの合成リスティング（`cloud://` / `pinned://` / OneDrive・SharePoint のトップ）
    も対象外——項目パスを通常の連結で解決できず、未ログインならログイン確認のモーダルへ
    落ちるため。検索結果（`search://`）の行は実体の絶対パスを持つのでそのまま開ける。
  - コマンドの対象は最後にフォーカスした側で決まる（ツリーなら選択ノード、それ以外は
    一覧のフォーカス行）。パンくずだけは**右クリックしたセグメントそのもの**が対象で、
    フォーカス行にも選択ノードにも依らない（#1714。詳細は
    [アドレスバー仕様 §9.3](../ui/address_bar.md#93-right-click-menu-of-a-segment-1714)）。
  - 設定ダイアログ「移動 › タブ」の「同じフォルダーのタブがあれば新規タブを作らず切り替える」
    （`window.new_tab_find_existing`, #1712）を on にすると、**そのペインに同じ場所のタブが
    既にあるときは新規タブを作らず、そのタブへ切り替える**。既定は off（常に新規タブ）。
    - 探すのは**タブが増えるはずだったペイン**だけ。逆ペインに同じ場所のタブがあっても
      合流せず、こちらへ新しいタブが増える。
    - 切り替わるのはタブだけで、アクティブペインもキーボードフォーカスも動かない（ツリーや
      アドレス欄に手を置いたまま中クリックしても、そこから引き剥がされない）。ただし切替で
      隠れる一覧がフォーカスを持っていたときだけは、宛先が消えないよう新しい一覧へ移す。
      合流先が既にアクティブタブなら何も起きない。
    - 同じ場所かどうかは正規化した `VirtualPath` で判定するので、ドライブ相対（`W:`）や
      Google Drive / Box の表示名違いでも取りこぼさない。
    - `Ctrl+Insert` とタブバーの + は**対象外**。あちらは「いま居る場所をもう 1 枚」＝
      アクティブタブ自身と必ず一致するため、合流させるとタブの複製ができなくなる。
  - 挿入位置は `window.new_tab_position`（#1994）に従う。既定は末尾。

#### 前のタブへ移動

- **動作**: アクティブペインの1つ前のタブに切り替える。
- **詳細**: 最初のタブで実行すると、最後のタブへ循環する。

#### 次のタブへ移動

- **動作**: アクティブペインの1つ後のタブに切り替える。
- **詳細**: 最後のタブで実行すると、最初のタブへ循環する。

#### タブを複製

- **動作**: 基準タブと同じ場所を新しいタブで開き、そのタブへ切り替える（#1428）。
- **入口**: コマンド `duplicate-tab`（コマンドパレット / ユーザー割当のキー。既定キーは無い）
  ——このときの基準はアクティブタブ。タブバーの右クリックメニュー「タブを複製」（#1734）
  ——このときの基準は**押したタブ**で、アクティブタブとは限らない。
- **詳細**:
  - [タブを新規作成](#タブを新規作成)との違いは、設定「新規タブで開く場所」
    （`window.new_tab_location`）を**見ない**こと。あちらを「ホーム」にしていると
    `Ctrl+Insert` は `home://` を開くので複製にならない。
  - 増える位置は挿入位置の設定（`window.new_tab_position`, #1994）に従う。既定は末尾で、
    開いたらそこへ切り替える（新規タブと同じ）。「アクティブタブの右隣」を選んでいるときの
    **基準タブは押したタブ**（コマンドからならアクティブタブ）で、そのタブから既に開いている
    タブがあればその右へ続く（開いた順を保つため。[設定の 1.29](configuration.md#129-insertion-position-of-a-new-tab-new_tab_position)）。
  - 引き継ぐのは**場所・カーソル位置・マーク（チェック）・スクロール位置・ナビゲーション履歴**
    （#1993）。複製直後の新タブはまだ列挙前なので、表示状態はいったん「列挙完了後に復帰させる
    ヒント」として持ち越し、一覧が出そろった時点で戻す。カーソルの同定は実体パスが第一候補
    なので、並び順の設定が違っても同じ行を指す。
  - 履歴は**位置ごと**引き継ぐので、複製直後から「戻る」「進む」が複製元と同じように使える
    （複製元が履歴の途中に居れば、進む先も残る）。
  - 初回列挙は同一パスの再列挙（`Replace`）として投入する。新規タブと同じ `Push` にすると、
    完了時の履歴 push が引き継いだ履歴の前進側を消してしまうため。
  - **ツリーの展開状態は対象外。** ツリーはウィンドウに 1 本でタブごとに持っていないため、
    複製しても同じツリーが見えている——引き継ぐ対象がそもそも無い（#1456 が展開状態を
    ウィンドウ単位で保存しているのと同じ設計軸）。
  - 引き継ぐ範囲は**固定**で、設定にはしない。

#### タブを反対のペインへ移動 / 複製

- **動作**: 基準タブをもう一方のペインへ移動、または複製し、反対ペインとそのタブをアクティブに
  する（#1417）。
- **入口**: コマンド `move-tab-to-other-pane` / `copy-tab-to-other-pane`（コマンドパレット /
  ユーザー割当のキー。既定キーは無い）——このときの基準はアクティブタブ。タブバーの右クリック
  メニュー「タブを反対のペインへ移動」「タブを反対のペインへ複製」——このときの基準は
  **押したタブ**。タブバー間のドラッグ（詳細は[タブコントロール仕様](../ui/tab_control.md#841-drag-to-the-opposite-pane-1417) 8.4.1）。
- **詳細**:
  - 引き継ぐのは[タブを複製](#タブを複製)と同じ場所・カーソル位置・マーク（チェック）・
    スクロール位置・ナビゲーション履歴。移動はさらに**ロック状態も運ぶ**——複製は運ばない
    （複製は常に「新しいタブ」として扱う）。
  - 移動は**閉じたタブの履歴**（[タブを閉じる](#タブを閉じる)、#1343）には残らない。閉じたのでは
    なく居場所を変えただけのため。
  - **ペインの最後の 1 枚は移動できない**（ペインが空になるため）。実行すると警告トーストを
    出す。複製はこの制約を受けない。
  - **単一ペインでは何もしない。** 右クリックメニューの項目は淡色になる。
  - 増える位置は、コマンド・右クリックメニューからなら挿入位置の設定
    （`window.new_tab_position`, #1994）に従い、反対ペインの**アクティブタブ**を基準にする。
    ドラッグは落とした位置に入る。

#### タブをロック

- **動作**: 基準タブのロックを切り替える（#1395）。ロック中のタブは**閉じられず**、
  **利用者がその場で起こした移動は新しいタブへ逃がす**（Total Commander の Lock Tab と同じ）。
  定点のフォルダーを常に開いておく運用のための機能。
- **入口**: コマンド `toggle-tab-lock`（コマンドパレット / ユーザー割当のキー。既定キーは無い）
  ——このときの基準はアクティブタブ。タブバーの右クリックメニュー「タブをロック」（チェック付き）
  ——このときの基準は**押したタブ**。メニューバーには載らない（`IDM_TAB_*` はメニューバーに
  1 つも載らない、#1734）ので、コマンドは `checked` 述語を持たず、チェックは右クリックメニューが
  押したタブのロックから直接引く。
- **見た目**: ロック中のタブは × の位置に錠（Segoe Fluent Icons `U+E72E`）を描く
  （[タブコントロール仕様](../ui/tab_control.md) 6.6）。
- **閉じる操作**: [タブを閉じる](#タブを閉じる)の全経路で拒否して警告トーストを出す。
  他 / 左 / 右を閉じるでは黙って残す。2 ペインで最後の 1 枚がロック中なら、ペインも畳まない。
  外部からフォルダーが消えたときの自動クローズ（`watch.on_folder_gone = "close-tab"`, #1991）も
  ロック中のタブは閉じず、最寄りの既存の親フォルダーへ移る（既定の挙動と同じ）。
- **移動の迂回**: 対象は、フォルダーを開く・上へ・戻る・進む・履歴からのジャンプ・アドレス入力・
  パンくず・ツリーの選択・検索・反対ペインとの同期（`sync-to-other` 等で反対側のロック中タブに
  当たったとき）。合流点は `NavigationController::navigate_to_path`（`Push`）と
  `dispatch_prepared`（上へ / 戻る / 進む / `Jump`）の 2 本。
  - 逃がした先は元のタブの隣へ挿す新しいタブで（挿入位置は `window.new_tab_position` に従う）、
    そのタブへ切り替わる。新しいタブはロックされない。
  - 「戻る」「進む」「履歴からのジャンプ」は**履歴ごと**持ち越す——新しいタブは元のタブと同じ
    履歴を持ち、その行き先の位置に立つ。フォルダーを開く・上へ・アドレス入力は履歴を持ち越さない
    （新規タブで開くのと同じ）。
  - 反対ペインのロック中タブへ逃がしたときは、**アクティブペインを入れ替えない**。
  - 行き先が今いる場所そのもの（パンくずの現在セグメント等）なら逃がさない。守る現在地が
    動かず、逃がすと同じ場所のタブが増えるだけのため。
  - **止めない移動**: 更新（`Replace`）・新規タブの初回列挙（`Settle`）と、システム由来の退避
    ——消えたフォルダーから祖先へ（#552）・無効化された FS からホームへ・書庫のファイル名
    エンコーディングの掃き出し・暗号化書庫のパスワード入力後の再遷移。これらは
    `navigate_to_path_as_fallback` を通り、ロック中でもその場で動く（動かさないと存在しない場所・
    無効な FS に居座る）。
- **引き継ぎ**: 複製（[タブを複製](#タブを複製)）・迂回した先のタブへは引き継がない。
  並べ替えではタブと一緒に動く。再起動をまたいで保たれる（`window.left_locked_tabs` /
  `right_locked_tabs`、[設定](configuration.md)）。保存されないタブ（ネットワーク・クラウド・
  検索結果など）のロックも保存されない。
- **対象外**: シングルペインへの切り替え（`single-pane`）は右ペインのタブをまとめて閉じるが、
  明示のレイアウト操作なのでロックでは止めない。

#### タブ名を変更 / タブの色

- **動作**: 基準タブが開いている**場所**に、表示名（カスタム名）と色を付ける（#1437）。
  覚えるのはタブではなくパス（`VirtualPath::to_canonical_url()` の完全一致）で、同じ場所を
  開いているタブすべてに同じ名前・色が付き、移動すれば移動先の装飾に替わる。
- **入口**: コマンド `tab-rename`（コマンドパレット / ユーザー割当のキー。既定キーは無い）
  ——基準はアクティブタブ。タブバーの右クリックメニュー「タブ名を変更…」「タブの色 ▸」
  ——基準は**押したタブ**。色はメニュー専用（「なし」と 7 色。現在色にチェック）で、
  コマンドは持たない。
- **名前**: 入力ダイアログの初期値は今のカスタム名（無ければ今の表示名）。空欄で確定すると
  カスタム名を外してフォルダー名に戻る。キャンセルでは何も変えない。ダイアログはハンドラーから
  直接開かず、`ModalDialogKind::TabRename { path }` を投函して開く（#1940）。
- **色**: タグと同じ固定パレット（`TagColor`）。タブの下辺に色帯を描く
  （[タブコントロール仕様](../ui/tab_control.md) 6.3.1）。ハイコントラストでは描かない。
- **保存**: 変更した時点で `config.toml` の `tab_decorations` へ書く（[設定](configuration.md)）。
  書き込み口は `tab_ops::set_tab_color` と `tab_ops::rename_tab` の 2 つ。

#### 他のタブを閉じる

- **動作**: 基準タブ以外のタブをすべて閉じる（#1428）。
- **入口**: コマンド `close-other-tabs`（基準はアクティブペインのアクティブタブ）と、
  タブバーの右クリックメニュー（基準は**押したタブ**、#1734）。
- **詳細**: [ロック中のタブ](#タブをロック)は黙って残す（#1395。左 / 右を閉じるも同じ）。
  閉じるものが無ければ（タブが 1 枚しかない・残りがすべてロック中）何もしない。右クリックメニューでは
  その組み合わせを**淡色**で見せる（判定は掲載と実行で同じ `close_range_targets`）。
  基準がアクティブタブなら表示中のタブは変わらないが、**非アクティブなタブを基準にすると
  アクティブタブが閉じる**ので、そのときは切替の後始末（再列挙・監視の張り替え）が走る。

#### 左のタブをすべて閉じる

- **動作**: 基準タブより左のタブをすべて閉じる（#1428）。
- **入口**: 「他のタブを閉じる」と同じ 2 つ（コマンド `close-left-tabs` / 右クリックメニュー）。
- **詳細**: 基準が先頭なら何もしない（右クリックメニューでは淡色）。基準がアクティブタブなら
  **表示中のタブは変わらない**（閉じたぶんだけ番号が繰り上がるだけ）。

#### 右のタブをすべて閉じる

- **動作**: 基準タブより右のタブをすべて閉じる（#1428）。
- **入口**: 「他のタブを閉じる」と同じ 2 つ（コマンド `close-right-tabs` / 右クリックメニュー）。
- **詳細**: 基準が末尾なら何もしない（右クリックメニューでは淡色）。

#### 閉じたタブを開き直す

- **動作**: 直近に閉じたタブを開き直し、そのタブへ切り替える（#1343）。繰り返せば 1 枚ずつ
  さかのぼる。
- **入口**: コマンド `reopen-closed-tab`（エイリアス `undo-close-tab`。コマンドパレット /
  ユーザー割当のキー。既定キーは無い）と、
  タブバーの右クリックメニュー（余白でも出る。履歴が空なら淡色）。[タブの一覧](#タブの一覧)
  （#1392）から閉じたタブの行を選ぶ入口もある。
- **詳細**:
  - 記録されるのは**利用者がタブを閉じたとき**——`Ctrl+F4`・帯の中クリック / ×・右クリック
    メニューの「閉じる」「他 / 左 / 右を閉じる」・ペインの最後の 1 枚を閉じてペインごと畳んだ
    とき。記録しないものが 2 つある: 表示中のフォルダーが消えて自動的に閉じたタブ（#1991。
    「確かに消えている」と判定した場所なので、開き直しても同じ列挙失敗で同じ判定が走ってまた
    閉じ、同じ記録が先頭へ戻り続けて下の記録に届かなくなる）と、デュアルペインからシングル
    ペインへ切り替えて消える右ペインのタブ（モード切替であって「閉じる」ではなく、右ペインの
    枚数ぶん履歴が押し流される）。
  - 保持はセッション内で**直近 20 件**（`CLOSED_TAB_HISTORY_LIMIT`）。古いものから落ちる。
    ウィンドウを閉じた後の復元は対象外（終了時のタブはレイアウト永続化が担う）。
  - 戻る位置は**閉じたときの位置**（同じペインで閉じたものなら元の表示 index。枚数が減って
    いれば末尾へ丸める）。設定「新規タブの挿入位置」（`window.new_tab_position`, #1994）は
    **通さない**——起動時のタブ復元と同じ理由で、元の並びを戻すことに意味がある。
    別のペインで閉じたタブを開き直すと末尾へ入る（コマンドはアクティブペイン、右クリック
    メニューは押したバーのペインへ開く）。「同じペイン」はペインの同一性（`PaneId`）で判定する
    ——左ペインを畳んで右ペインが 0 番へ昇格したときや、1 ペインにしてから 2 ペインを作り直した
    ときは別のペインなので末尾へ入る。
  - 引き継ぐのはタブの複製（#1993）と同じ 3 つ——**ナビゲーション履歴（戻る / 進む）・カーソル
    位置・マーク（チェック）とスクロール位置**。表示状態は列挙完了後に復帰させるヒントとして
    持ち越す。初回列挙は複製と同じく `Replace` で投入する。
  - 履歴が空なら何もしない。

#### タブセット

- **動作**: 両ペインのタブ構成に名前を付けて保存し（`tab-set-save`）、後から一覧で選んで
  **置き換え**（`tab-set-open`）または**追記**（`tab-set-append`）で開く。不要になったものは
  `tab-set-delete` で消す（#1396）。
- **入口**: 4 つともコマンドパレット / ユーザー割当のキー（既定キーは無い）。保存と「開く
  （置き換え）」はタブバーの右クリックメニューにもある（余白でも出る）。
- **保存する内容**: 各ペインのタブ（場所とロック #1395）・各ペインのアクティブタブ・1 / 2 ペイン・
  アクティブペイン。ウィンドウの寸法・ツリーやプレビューの表示状態は含めない。
- **保存できるタブ**: 終了時のタブ保存（`left_tabs` 系）と**同じ基準**で絞る——クラウド・
  SFTP / FTP / WebDAV / S3・`search://`・シェル名前空間・UNC は落とす（開き直すときに複数タブ
  ぶんのログインや接続を待つ口が無い）。落としたタブがあれば保存後のトーストに枚数を出し（トーストは固定幅で折り返し、8 行を超えると末尾が省略されるので、
  枚数を文頭に置く）、
  1 枚も残らなければ保存しない。右ペインだけが残ったときは左ペインとして保存する（1 ペインの
  セットになる）。
- **名前**: 入力ダイアログのコンボに既存の名前が並ぶ。既存の名前と完全一致すれば上書きの確認を
  挟み、一覧の並びは変えずにその場で置き換える。前後の空白は落とし、空なら保存しない。
  保存できるのは 64 件まで（一覧のポップアップに載る数）で、超える新しい名前は断る。
- **置き換え**:
  - ペイン数をセットに合わせる（2 → 1 ペインは右ペインを畳む。単一ペイン化はロックの対象外——
    [タブをロック](#タブをロック)と同じ）。
  - 各ペインで**セットのタブを末尾へ足してから**旧タブを閉じる。ロック中の旧タブは閉じず、
    セットのタブより前に残る。閉じた旧タブは[閉じたタブを開き直す](#閉じたタブを開き直す)の
    記録に入る（2 → 1 ペインで畳んだ右ペインのタブは入らない——ペインの切り替えと同じ扱い）。
  - セットのアクティブタブ・アクティブペインへ切り替える。
- **追記**: 今のタブの後ろへ足し、アクティブタブは動かさない。2 ペインのセットはペインごとに
  足し（1 ペインの窓なら 2 ペインにする。そのとき右ペインに自動でできる 1 枚目は閉じる）、
  1 ペインのセットはアクティブペインへ足す。
- **自動でできる右タブ**: 1 → 2 ペインにしたとき右ペインに自動でできる 1 枚目（アクティブペインの
  現在地）は、置き換えでも追記でも閉じ、閉じたタブの記録にも残さない（利用者が開いたタブではない）。
- **共通**: 設定「既存のタブがあればそこへ切り替える」（#1712）と「新規タブの挿入位置」（#1994）は
  **通さない**——保存した並びを再現するためで、合流を通すと置き換えで合流先の旧タブがそのまま
  閉じられてセットのタブが欠ける。開いたタブの列挙は背景タブ（#2054）と同じく、そのタブを
  表示するまで遅らせる。場所の実在は確かめない（無くなっていれば、そのタブの一覧が失敗を出す）。
- **保存先**: exe の隣の `tab_sets.toml`（[設定仕様](configuration.md#24-tab-sets-tab_setstoml)）。

#### タブの一覧

- **動作**: 開いているタブと最近閉じたタブを 1 列のポップアップに並べ、絞り込んで選んだタブへ
  切り替える／開き直す（Total Commander の `cm_SrcTabsList`、Directory Opus の Tab Switcher
  相当。Issue #1392）。
- **トリガー**: `Ctrl+↓`、コマンドパレット（`tab-list` / `tabs` / `switch-tab`）。
- **詳細**:
  - 器は Omnibar のコマンドパレットと同じ（`OmnibarMode::Tabs`）。文字入力で絞り込み、`↑` / `↓`
    で選択、`Enter` で確定、`Esc` で解除する。COMBOBOX は選択行の文字列を編集欄へ写す。
  - 並び順は、アクティブペインのタブを最終アクティブ順（**現在表示中のタブは載せない**）→
    逆ペインのタブ（表示中のものを先頭に）→ [閉じたタブを開き直す](#閉じたタブを開き直す)の
    履歴を新しい順、の 1 列。何も打たずに `Enter` を押すと空欄のまま「直前にアクティブだった
    タブ」へ切り替わる（`Alt+Tab` 的な直前地点への往復）。
  - 1 ペイン表示では行に接頭辞を付けない。2 ペイン表示では `左:` / `右:` を付けて所属ペインを
    示す。逆ペインの行を選ぶと**アクティブペインも切り替わる**（切替本体は
    [前のタブへ移動](#前のタブへ移動) / [次のタブへ移動](#次のタブへ移動)と同じ
    `activate_tab` へ合流する）。
  - 閉じたタブの行は `閉じたタブ:` 接頭辞を付けて一覧の末尾に新しい順で並ぶ。選ぶと**その記録
    だけ**を取り出してアクティブペインへ開き直す（戻る位置・引き継ぐ内容は
    [閉じたタブを開き直す](#閉じたタブを開き直す)と同じ）。
  - 照合はタブの名前とパスの両方に対して行う（前方一致 > 部分一致 > 部分列）。
  - 行はポップアップを開いた時点の同一性で持つ。開いている間に該当タブが閉じるなどして消えて
    いれば、選んでも何もしない（[履歴の一覧](#履歴の一覧)と同じ規則）。
  - 対象は常にアクティブペイン基準で、ツリービューにフォーカスがあっても開ける。Omnibar に
    入力中は束縛表が効かないので、そこでの `Ctrl+↓` はコンボボックス既定のまま。
  - メニューバーには載せない。
  - タブが 1 枚しか無く閉じた記録も無ければ、空の一覧が開く。

#### タブを左右へ移動

- **動作**: アクティブタブをタブバー上で 1 つ左 / 右へ動かす（#1428）。マウスでのドラッグ
  並べ替えのキーボード版。
- **詳細**:
  - 移るのは**並ぶ順だけ**で、表示中のタブは変わらない（動かしたタブが選択されたまま追随する）。
  - **端では何もしない**（前後のタブ切替と違って循環しない）。末尾のタブで右を押すたびに
    先頭へ飛ぶと、並べ替えの途中で列全体が回ってしまうため。
  - 動かした先がタブバーの表示範囲の外なら、そこまでスクロールする。

#### 番号でタブを選択

- **動作**: アクティブペインの 1〜8 番目、または最後のタブへ直接切り替える（#1428）。
- **詳細**:
  - 番号は**そのペインのタブの並び順**で、1 が先頭。`select-last-tab` は枚数に依らず末尾を指す。
  - 指定した番号のタブが無ければ**何もしない**。タブが 3 枚のときに「5 番目へ」を押しても
    末尾へ寄せたりはしない（押し間違いで表示が飛ぶほうが害が大きい）。

> **既定キーについて**: #1428 で追加した 15 のコマンドと「閉じたタブを開き直す」（#1343）は
> **いずれも既定キーを持たない**。
> コマンドパレット（番号選択を除く）と `config.toml` の `[keybindings]` から実行する。
> 他のファイラーが使う `Ctrl+1`〜`Ctrl+9`（番号選択）や `Ctrl+Shift+K`（複製）を既定にできない
> のは次の理由による。
>
> - インクリメンタルサーチの起動修飾（既定は正方向 `Shift`・逆方向 `Ctrl+Shift`）+ 英字は
>   **予約帯**（`Ctrl+Shift+K` は逆方向の起動。26 文字すべて。
>   起動修飾は `[incremental_search]` で変えられる、#1380）。
> - `Ctrl+1` / `Ctrl+2` / `Ctrl+3` は**既に埋まっている**。修飾フォールバックで素の
>   `1` / `2` / `3` へ落ち、表示モード切替（シングルペイン / デュアルペイン / ツリー表示）が
>   動く。空いている `Ctrl+4`〜`Ctrl+9` だけを配ると番号と桁がずれるため配らない。
>
> 番号選択を `Ctrl` 段へ割り当てたい場合、衝突しないのは `Ctrl+4`〜`Ctrl+9` である。
> 詳細は [キーボードショートカット一覧 § `Ctrl` 段・`Alt` 段](keyboard.md#ctrl-tier-and-alt-tier) を参照。

---

### 検索 / Omnibar

`/` `S` `:` はいずれもアドレスバー行の入力欄（Omnibar）を別モードで起動する。リストビュー・
フォルダーツリーのどちらにフォーカスがあっても押せる。`Escape` でパンくず表示へ戻る。

#### インクリメンタルサーチ

詳細仕様: [incremental_search.md](incremental_search.md)

#### 即時フィルター

- **動作**: 入力欄を空にしてフィルターモードへ入り、入力した語で現在の一覧を絞り込む。
  [保持フィルター](#フィルターの保持を切り替え)（#1347）が掛かっているタブでは、入力欄に保持語を
  入れた（全選択した）状態で入る。
- **詳細**:
  - 1 文字打つごとに絞り込みが反映される。空の入力は「未フィルター」と同じ扱いとなる。
  - フィルター中は背景の自動更新でパス表示が入力を上書きしない。
  - `Enter` でリストへフォーカスを戻す（絞り込みは維持される）。`Escape` で解除する——保持中の
    タブでは全件ではなく保持語の絞り込みへ戻る。`Shift+Enter` は今の照合語を保持へ移す（空なら
    保持を解除）。
  - **モードは始めた一覧（ペインとタブ）に結びつく**（#2216）。絞り込んだまま `Tab` /
    [`F6`](#反対側のペインへフォーカス) / マウスで反対側のペインへ移っても絞り込みは残り、
    その後の `Escape` はどこにフォーカスがあっても**始めた側**を解除する（反対側の一覧には
    触らない）。反対側の再列挙（`F5`・ファイル監視）はモードに関係なく、同じフォルダーを開いて
    いても照合語が反対側へ流れることはない。反対側で `/` を押すと付け替えになる——始めた側の
    絞り込みを解除してから、今のペインを起点に空の入力で入り直す。**その間、アドレスバー行は
    始めた側の照合語を表示し続ける**（パンくず・ドライブバーは反対側の現在地に追随しない。
    追随するのはツリーとタブ帯）。反対側の現在地を帯で見たいときは `Escape` で解除する。
  - **畳まれるのは、始めた一覧が別のフォルダーへ移ったとき・そのペインでタブを切り替えたとき
    （同じフォルダーでも）・そのタブやペインを閉じたとき**。同じフォルダーの再列挙（ファイル操作
    の完了・ファイル監視・`F5`）では、始めた側が背景にいても新しい一覧へ照合語を再適用する。
  - 設定 `[filter] clear_on_go_up`（既定オフ）をオンにすると、絞り込み中の
    [「上へ」](#親ディレクトリへ移動)が**まずフィルター解除**に充てられ、もう一度押して親
    フォルダーへ移動する。`/` を押しただけで照合語が空のときは、隠れている行が無いので
    解除を挟まずそのまま移動する。保持中のタブでは、保持語から打ち直しているときだけ 1 段目を
    使って保持語へ戻し、保持語のままなら解除を挟まずに移動する。
  - `*.jpg` のようなワイルドカードマスクや `;` 区切りの複数マスクで名前を絞れるほか、
    `m/…/` と書けば正規表現で絞れる（#1444。部分一致が既定・先頭に `(?-i)` を付けると大文字
    小文字を区別する）。閉じ忘れ・本文が空・コンパイルできないなど**読めない正規表現は、書いた
    とおりの文字列の部分一致へ倒れる**（条件なしにすると全件表示に戻ってしまうため）。さらに
    `type:` / `after:` / `before:` / `size:` / `attr:` を空白で並べると AND で絞り込める
    （#1356）。書き方は[検索モード](#検索モード)と同じ。`content:` / `empty:` / `tag:` は
    一覧の再描画では評価できないため効かない。
  - **ツリーにフォーカスがあるときの `/` はツリーを絞り込む**（#1447。コマンド `tree-filter`・
    ツリー余白メニューからも入れる）。照合規則は同じで、一致したフォルダーとその祖先だけを
    出す。探すのは読み込み済みのノードだけで、未展開のフォルダーの中は探さない。`Enter` は
    絞り込んだままツリーへフォーカスを移し（`Shift+Enter` も同じ。保持は無い）、`Escape` で
    解除すると元の展開状態へ戻って現在のフォルダーを表示する。一覧の絞り込みと違って、
    ペインの切り替えや一覧のフォルダー移動では畳まれない。詳細は
    [ツリービュー仕様](../ui/treeview.md#tree-filtering-1447)。

#### 検索モード

- **動作**: 入力欄を空にして検索モードへ入り、`Enter` で `search://` のパスへ移動して検索結果を一覧表示する。既定のキーは `S` と `Ctrl+F`（#2587）。
- **詳細**:
  - 検索の起点は、**モードを始めたペイン**が開いているフォルダーで、結果もそのペインに開く
    （#2216。検索語を打っている途中で反対側のペインをクリックしていても、確定は始めた側で
    開く）。ローカルフォルダーのほか、クラウドフォルダー（Google Drive / OneDrive /
    SharePoint / Dropbox / Box）、接続型のフォルダー（SFTP / FTP / WebDAV / S3、#1388）と
    ごみ箱も起点にできる。モードが畳まれる条件・反対側で
    再度開いたときの付け替えは[即時フィルター](#即時フィルター)と同じ。
  - 入力は `report type:image after:2026-01-01` のようなトークン文法で解釈する。
    名前部分は `m/…/` と書けば正規表現（即時フィルターと同じ読み方、#1444）、それ以外で
    `*` / `?` を含めばワイルドカードマスクの全体一致（即時フィルターと同じ読み方、
    #2217）、どちらでもなければ部分一致。
  - 条件が 1 つも取れない（空白のみ等）場合は、移動せずモードを解除する。
  - クラウド起点では各サービスの検索機能を使う。結果はページ単位で表示され、途中で別の場所へ
    移動すれば打ち切られる。`content:`（内容検索）もこの経路で使える。
    検索語がマスクまたは正規表現のときはサービスの検索 API を使わず、Google Drive と同じく
    配下を辿る（各サービスのワイルドカード・正規表現の読みが仕様に無いため。正規表現の語は
    索引・サーバーへも送らず、再帰走査へ落ちる。#1444。マスクと同じ扱い）。
  - **Google Drive だけは例外**で、配下のフォルダーを 1 つずつ API で辿る。Google Drive の
    検索には配下限定の手段がなく、マイドライブ全体の検索も「共有アイテム」まで拾って起点の
    外の項目を返すため。件数と階層に応じて時間がかかり、`content:` を指定した場合は移動せず
    対応していない旨を通知する（名前・種類・更新日時の条件は使える）。
  - **Dropbox の内容検索は Professional / Business 以上のプラン限定**。Basic ではファイル名
    しか索引されないため、`content:` を指定しても本文の一致は見つからない。
  - 種類（`type:`）・更新日時（`after:`）はサービスの検索構文では正確に表せないため、
    アプリ側で結果を再度絞り込んでから表示する。
  - クラウドが未ログインのときは、そのフォルダーを直接開いたときと同じエラーになる。
  - **接続型（SFTP / FTP / WebDAV / S3）起点では配下を 1 つずつ辿る**（#1388。サーバー側に
    検索の仕組みが無いため）。結果は見つかった順に表示され、別の場所へ移動すれば打ち切られる。
    `content:` も使えるが、名前・種類・更新日時の条件を通った**候補ファイルを 1 件ずつ
    ダウンロードして読む**（8 MiB を超えるファイルは読まない。S3 では GET のリクエスト数と
    転送量がそのまま課金になる）。`in:` は「この場所では検索フォルダー（in:）を指定できません」で
    断る。起点への接続・認証に失敗したときはエラーを通知する（アドレス欄へ `sftp://` を直接
    打ったときのような接続ダイアログへの誘導は行わない）。走査の途中で接続を失った場合も、
    欠けた結果を出さずにエラーで終える。
  - **場所列**（結果の所在フォルダー）は起点直下より深い項目に表示される。区切りはローカル起点が
    `\`、クラウド・接続型の起点が `/`。
  - **ごみ箱起点では直下だけを検索する**（#1586）。削除されたフォルダーの中までは降りない——
    元の場所へ戻せるのはごみ箱直下の項目だけなので、中身まで並べると[復元](#復元)できない
    項目が結果に混ざる。結果一覧からは一覧と同じように[復元](#復元)・
    [完全削除](#完全削除)ができる。
    ごみ箱では `content:`・`after:`・`empty:folders` を指定できず（項目の中身も更新日時も
    取得できないため）、移動せずに対応していない旨を通知する。

#### 空フォルダーを検索

- **動作**: 現在フォルダー配下を再帰的に走査し、実質空のフォルダーを検索結果として一覧表示する。
- **トリガー**: メニューバーの「ツール > 空フォルダーを検索」、コマンドパレット。既定のキー割当は
  持たない。
- **詳細**:
  - 条件が固定のため Omnibar へは入らず、そのまま `search://{現在フォルダー}?empty=folders` へ移動する。
  - 現在地が既に検索結果の場合は、その検索の起点（base）を引き継ぐ（`search://` を入れ子にしない）。
  - 結果の行は実体のパスを持つため、そのまま複数選択して[削除](#削除)できる（ごみ箱送り・
    [取り消し](#取り消し)可）。

#### コマンドパレット

- **動作**: 入力欄を空にしてコマンドモードへ入り、機能名 / コマンド名 / エイリアスで絞り込んで
  選んだコマンドを実行する。
- **詳細**:
  - 起動直後は全コマンドを候補として一覧表示し、入力に応じてあいまい一致で絞り込む。照合対象と
    優先度は [コマンド名の体系 § パレットでの絞り込み](#パレットでの絞り込み) を参照。
  - 各行は機能名にコマンド名を併記する（`複製  —  duplicate`）。IME を使わずに打てる語が
    常に画面に出ている状態にするため。
  - `Enter` で選択中（未選択なら先頭）の候補を実行する。コマンド名やエイリアスを打ち切った
    ときは、そのコマンドが必ず先頭に来る（語空間が一意なため）。
  - キー割当を持たないコマンド（[フォルダーパスのコピー](#フォルダーパスのコピー)・
    [一括リネーム](#一括リネーム)・[フォルダーの同期](#フォルダーの同期)・
    [空フォルダーを検索](#空フォルダーを検索)・[ターミナルをここで開く](#ターミナルをここで開く)・
    [ファイルの検証](#ファイルの検証)・[フォルダーサイズの計算](#フォルダーサイズの計算)等）も
    ここから実行できる。
  - 現在の文脈で実行できないコマンドは候補に出ない（有効条件はメニュー・コマンドバーと共通）。

---

### ネットワーク接続

#### Microsoft 365 ログイン

- **動作**: Microsoft 365 アカウントで認証し、SharePoint および OneDrive Business へのアクセスを有効にする。
- **詳細**:
  - ネットワークメニューから実行する。
  - OAuth 認証フローが開始され、認証待機ダイアログが表示される。
  - 認証成功後、SharePoint ファイルシステムおよび OneDrive Business ファイルシステムが利用可能になる。
  - すでに認証済みの場合は認証フローをスキップし、未作成のファイルシステムのみ初期化する。

#### Microsoft 365 ログアウト

- **動作**: Microsoft 365 の認証を解除し、SharePoint および OneDrive Business への接続を切断する。
- **詳細**:
  - ネットワークメニューから実行する。
  - トークンを破棄し、SharePoint / OneDrive Business ファイルシステムを無効化する。

#### OneDrive 個人用ログイン

- **動作**: Microsoft 個人アカウントで認証し、OneDrive 個人用へのアクセスを有効にする。
- **詳細**:
  - ネットワークメニューから実行する。
  - OAuth 認証フローが開始され、認証待機ダイアログが表示される。
  - 認証成功後、OneDrive 個人用ファイルシステムが利用可能になる。
  - すでに認証済みの場合は認証フローをスキップする。

#### OneDrive 個人用ログアウト

- **動作**: OneDrive 個人用の認証を解除し、接続を切断する。
- **詳細**:
  - ネットワークメニューから実行する。
  - トークンを破棄し、OneDrive 個人用ファイルシステムを無効化する。

#### Google Drive ログイン / ログアウト

- **動作**: Google アカウントで認証し、Google Drive へのアクセスを有効化／解除する。
- **詳細**:
  - ネットワークメニューから実行する。
  - ログインは OAuth 認証フローを開始し、認証待機ダイアログを表示する。成功後に Google Drive ファイルシステムが利用可能になる。
  - ログアウトはトークンを破棄し、Google Drive ファイルシステムを無効化する。

#### Dropbox ログイン / ログアウト

- **動作**: Dropbox アカウントで認証し、Dropbox へのアクセスを有効化／解除する。
- **詳細**:
  - ネットワークメニューから実行する。
  - ログインは OAuth 認証フローを開始し、認証待機ダイアログを表示する。成功後に Dropbox ファイルシステムが利用可能になる。
  - ログアウトはトークンを破棄し、Dropbox ファイルシステムを無効化する。

#### Box ログイン / ログアウト

- **動作**: Box アカウントで認証し、Box へのアクセスを有効化／解除する。
- **詳細**:
  - ネットワークメニューから実行する。
  - Google Drive と同じく **BYO 資格情報**方式である。`client_id` / `client_secret` が未登録の場合は
    ログインを開始せず、設定を促すメッセージを表示する（登録は設定ダイアログの Box カテゴリ）。
  - ログインは OAuth 認証フローを開始し、認証待機ダイアログを表示する。成功後に Box ファイルシステムが
    利用可能になる。
  - ログアウトはトークンを破棄し、Box ファイルシステムを無効化する。

#### SMB 接続

- **動作**: SMB（ネットワーク共有）に接続する。
- **詳細**:
  - 「SMB共有に接続」はホスト/共有・認証情報を入力して接続する。接続に成功すると、その UNC パスへ
    アクティブペインが移動する。失敗したときは、エラーダイアログを出したあと、入力で直りうる失敗
    （認証エラー・アクセス拒否 5・共有名不明 67・1244・31。`needs_connect_dialog`、#2503）なら入力ダイアログを
    直前の入力値（パスワードは空）で開き直して再入力を促す。到達不能などそれ以外の失敗はエラーを出して終える。
    分類と開き直しの初期値は [smb.md §2.1](../filesystem/smb.md#21-new-connection) を正典とする。
  - 「接続済みSMB共有の管理」は保存済み接続の一覧表示・編集・削除を行う（接続情報は永続化される）。

#### SFTP 接続

- **動作**: SFTP サーバーへ接続し、`sftp://` としてブラウズできるようにする。
- **詳細**:
  - ホスト / ポート / ユーザー / 資格情報（パスワードまたは秘密鍵）を入力するダイアログが開く。
  - 認証の前に**ホスト鍵の TOFU 確認**を行う。未知のホスト、または記録済みの鍵と一致しない場合は
    フィンガープリントを提示して受理を確認する。受理した鍵は記録される。
  - 続いて資格情報を実際に接続して事前検証する。誤った資格情報のまま保存・キャッシュしないためである。
  - 成功するとサーバーのルート（`/`）へ移動する。資格情報の保存を選んだ場合は DPAPI で暗号化して
    永続化する。
  - アドレスバーに `sftp://user@host:port` を入力して未接続だった場合も、このダイアログが初期値入りで
    開く。

#### FTP / FTPS 接続

- **動作**: FTP / FTPS サーバーへ接続し、`ftp://` / `ftps://` としてブラウズできるようにする。
- **詳細**:
  - フローは [SFTP 接続](#sftp-接続)と同型である。FTPS を選んだ場合のみ、認証前に**サーバー証明書の
    TOFU 確認**を行う。
  - 資格情報の事前検証・DPAPI での永続化・接続後のルートへの移動も SFTP と同じである。
  - アドレスバーからのフォールバック起動にも対応する。

#### WebDAV 接続

- **動作**: WebDAV サーバーへ接続し、`webdav://` / `davs://` としてブラウズできるようにする。
- **詳細**:
  - フローは FTP / FTPS と同型で、HTTPS（`davs://`）を選んだ場合のみ証明書の TOFU 確認を行う。
  - 事前検証では実際に `PROPFIND` まで通し、資格情報と開始パスの両方を確かめる。
  - 成功するとダイアログで指定した開始パスへ移動する。
  - アドレスバーからのフォールバック起動にも対応する。

#### S3 / S3 互換ストレージ接続

- **動作**: S3 および S3 互換ストレージへ接続し、`s3://` / `s3http://` としてブラウズできるようにする。
- **詳細**:
  - ホスト / ポート / アクセスキー ID / シークレットアクセスキー / リージョン / 開始パスを入力する。
  - **証明書の TOFU 確認は行わない**。対象サービス（AWS / Wasabi / R2 など）は公的 CA の証明書を持つため
    通常の検証に委ね、自己署名の開発サーバーは平文の `s3http://` を使う。
  - 事前検証は、開始パスにバケットが含まれるなら**そのバケットの列挙**、含まれないなら `ListBuckets` を
    投げる。`ListBuckets` に固定すると、特定バケットにだけ権限を与えた最小権限キー（`s3:ListAllMyBuckets`
    を持たない）が登録すらできないためである。
  - 接続の identity は **(スキーム, ホスト, ポート, アクセスキー ID)** で、同じエンドポイントを複数
    アカウントで使い分けられる。
  - アドレスバーからのフォールバック起動にも対応する。

#### Seafile 接続

- **動作**: Seafile サーバーへ Web API で接続し、`seafile://`（HTTPS）/ `seafilehttp://`（平文 HTTP）として
  ブラウズできるようにする（#2537）。同期クライアント（SeaDrive / Seafile Client）は要らない。
- **トリガー**: ネットワークメニューの「Seafile に接続…」、コマンドパレット（`seafile-connect`）、
  接続の管理の「新規」、アドレスバーへの `seafile://` 入力（未接続ならダイアログへフォールバック）。
- **詳細**:
  - サーバー / ポート / ユーザー名（メールアドレス）/ パスワード / 2 段階認証コード（任意）/ HTTPS /
    資格情報を保存するかを入力する。
  - パスワードで API トークンを取得し、**保存するのはトークンだけ**（DPAPI 暗号化）。パスワードは保存しない。
    2 段階認証が有効なアカウントではパスワードだけでは再接続できないためで、トークンは利用者ごとに 1 本
    （ログインのたびに同じ値）なのでそれだけで再接続できる。
  - 2 段階認証が有効でコードが空なら、サーバーが要求してきた時点でダイアログを入力値を保ったまま
    開き直し、コード欄を指して知らせる。
  - 接続の identity は **(スキーム, ホスト, ポート, ユーザー名)**。
  - **証明書の TOFU 確認は行わない**（S3 と同じく通常の検証に委ねる。自己署名の開発サーバーは平文の
    `seafilehttp://` を使う）。
  - 接続に成功するとライブラリ一覧（ルート）へ移動する。ライブラリは**名前でなく ID で識別する**ため、
    アドレスバーには `seafile://user@host/<ライブラリ ID>/…` の形で出る（同名のライブラリが並びうるため）。
  - 接続を削除しても**サーバー側のトークンは失効させない**（同じアカウントの他のクライアントまで
    ログアウトさせてしまうため）。

#### MEGA 接続

- **動作**: MEGA（mega.nz）へ API で接続し、`mega://` としてブラウズできるようにする（#2536）。同期
  クライアント（MEGAsync）は要らない。
- **トリガー**: ネットワークメニューの「MEGA に接続…」、コマンドパレット（`mega-connect`）、
  接続の管理の「新規」、アドレスバーへの `mega://` 入力（未接続ならダイアログへフォールバック）。
- **詳細**:
  - メールアドレス / パスワード / 2 段階認証コード（任意）/ ログイン状態を保存するかを入力する。接続先は
    `mega.nz` 固定なのでサーバーの入力は無い。
  - パスワードでログインしてセッションを得て、**保存するのはセッションだけ**（DPAPI 暗号化）。パスワードは
    保存しない。MEGA はエンドツーエンド暗号で、セッションには名前と内容の復号に要るマスター鍵が入るが、
    サーバーが保持する鍵で包んだ形でしか保存しない。
  - 2 段階認証が有効でコードが空なら、サーバーが要求してきた時点でダイアログを入力値を保ったまま
    開き直す（Seafile と同じ）。
  - 接続の identity は**ログイン名**（大文字小文字を区別しない）。アドレスバーは
    `mega://<メールアドレス>/<ノードハンドル>/…` の形で、フォルダーは**名前でなくノードハンドルで識別する**
    （同じフォルダーに同名の項目が並びうるため）。
  - 接続を削除すると**サーバー側のセッションも閉じる**（MEGA のセッションはログインごとに別物で、他の
    クライアントを巻き込まない）。

#### 接続の管理

- **動作**: SFTP / FTP / WebDAV / S3 / Seafile / MEGA の**保存済み接続**を一覧し、新規・編集・切断・削除を行う。
- **トリガー**: ネットワークメニューの「接続の管理…」、コマンドパレット（`connection-manage`）。
- **対象外**: SMB は[接続済み SMB 共有の管理](#smb-接続)、クラウドは[クラウド接続の管理](#クラウド接続の管理)が
  担当する（SMB は OS の接続を張り、クラウドは登録フォルダーを編集するため、データモデルが異なる）。
- **詳細**:
  - 一覧はプロトコル / 接続先 / 状態の 3 列。**状態列の「接続中」は「アプリがこのエンドポイントの
    ファイルシステムを保持している」ことを指し、ソケットが今この瞬間張られているかではない**
    （接続型 FS はいずれも遅延接続である）。
  - 「新規」はプロトコルを選ばせたうえで、各プロトコルの接続ダイアログ（TOFU 確認・資格情報の事前検証を
    含む）をそのまま開く。接続に成功すると本ダイアログを閉じ、その接続先へ移動する。
  - 「編集」は保存済みの値を初期値にして同じ接続ダイアログを開く。**プロファイルに保存されている項目しか
    埋まらない**——接続の identity に含まない値（WebDAV の開始パス、S3 の開始バケット）は保存されていない
    ため空のままになる。接続先そのもの（スキーム / ホスト / ポート / アクセスキー ID）を変更した場合は、
    保存し直したあとに古いエントリと古い資格情報を削除する（放置すると孤児として残るため）。
  - 「切断」はファイルシステムを無効化してキャッシュから外すだけで、**保存済みの接続設定は残す**。
    次にそのパスへ移動すると保存済み資格情報で自動的に再接続する（作り直された別のファイルシステムで
    繋ぐ。無効化したものが復活するわけではない）。恒久的に切るには「削除」を使う。
  - 「削除」は切断したうえで、接続設定・保存された資格情報・ホスト鍵／サーバー証明書の信頼記録まで消す。
    元に戻せないため、消す対象を並べた確認を挟む。資格情報や信頼記録の削除に失敗した場合は接続設定を
    残して中断する（一覧から行が消えると同じ操作をやり直せなくなるため）。
  - **切断・削除した接続を開いていたタブは、アクティブ・背面を問わずホームへ移動する。**
    背面タブは表示していないので移動だけを行い、切り替えたときに読み込む。
  - **手放した接続のファイルシステムは無効化され、以後の操作はすべて失敗する。** キャッシュから
    外すだけでは、既に配ったファイルシステムを掴んでいるタブや実行中のジョブには届かない（特に
    WebDAV / S3 は HTTP クライアントが資格情報を保持したままになる）。実行中の入出力は完走しうるが、
    そのあとに同じ接続が再利用されることはない（SFTP / FTP では、転送が返した接続もプールへ戻さず
    閉じる）。
  - **クラウドのログアウトも同じ仕組みでタブへ反映する**（[クラウド接続の管理](#クラウド接続の管理)
    ではなくネットワークメニューの各ログアウト）。ファイルシステム側の無効化が要るのは接続型だけで、
    クラウドは資格情報を認証サービスが持つため、ログアウトでトークンが消えた時点で旧ファイル
    システムからは何もできなくなる。なお、背景のトークン更新が失敗しただけのときはタブを動かさない
    （利用者の意思ではなく、一時的な不調でも起こるため）。
  - 「保存された資格情報」のチェックを**外して**保存し直すと、以前保存した資格情報は削除される
    （「保存しない」は状態の宣言であり、古い資格情報を残したままにはしない）。
  - **「再接続」ボタンは置かない**。接続型 FS は遅延接続なので押しても実際には繋がらず、状態表示も
    変わらない（SMB の「再接続」は WNet が OS の接続を張るので実体がある）。

#### クラウド接続の管理

- **動作**: クラウドストレージの接続先を一覧し、有効/無効や資格情報を管理する。
- **トリガー**: ネットワークメニューの「接続先の管理…」、コマンドパレット。既定のキー割当は無い（`Shift+Q` の直書きは #2585 で撤去した）。`[keybindings]` で `cloud-manage` として割り当てられる。
- **詳細**: 変更を確定すると設定ファイルへ保存し、フォルダーツリーのクラウドセクションを作り直す。

---

### 登録フォルダー / ピン留め

#### 登録フォルダーのトグル

- **動作**: アクティブペインが開いているフォルダーを、登録フォルダーへ追加する。既に登録済みなら解除する。
- **詳細**:
  - 追加・解除のたびにトースト通知を表示する。
  - この操作の時点ではメモリ上の一覧だけが変わり、設定ファイルへはアプリ終了時（および設定ダイアログの OK 確定時）に書き出される。ピン留めの即時保存とは異なる。
  - シェル名前空間のパス（「このPC」等）は対象外で、何もしない。
  - **一覧で選択中のフォルダー**を対象にする同名の項目が、フォルダー行のコンテキストメニューにもある
    （こちらはカレントではなく選択行が対象）。
  - 登録フォルダーを宛先にしたコピー / 移動は[登録フォルダーへコピー / 移動](#登録フォルダーへコピー--移動)
    を参照すること。

#### 登録フォルダー一覧

- **動作**: 登録フォルダーの一覧ダイアログを開き、選んだパスへ移動する。
- **トリガー**: `Ctrl+B`、メニューバーの「ディレクトリ > 登録フォルダー一覧」、コマンドパレット。
- **詳細**: ダイアログの操作（`1`〜`9` での直接選択、並べ替え等）とデータモデルの詳細仕様は
  [registered_folders.md](registered_folders.md) を参照すること。

#### ピン留めのトグル

- **動作**: アクティブペインが開いているフォルダーを、フォルダーツリーの「ピン留め」セクションへ追加する。既にピン留め済みなら解除する。
- **詳細**:
  - 追加・解除のたびにトースト通知を表示し、設定ファイルへ即保存する。
  - ツリーはピン留めセクションのノードだけを差分更新するため、他セクションの展開状態と選択は保たれる。
  - シェル名前空間のパスとセクションの見出し（ピン留め一覧 / ドライブ一覧 / クラウド一覧 / WSL 一覧）は対象外で、何もしない。対象外なのは見出しそのものだけで、その配下の実体（`C:\` や `\\wsl.localhost\Ubuntu` 等）は通常どおりピン留めできる。
  - カレントではなく**対象を選んで**トグルする入口が 2 つある。一覧のフォルダー行のコンテキストメニュー
    （選択行をピン留め / 解除）と、フォルダーツリーのピンノードのコンテキストメニュー（そのピンを解除）である。

---

### ウィンドウ

#### 新しいウィンドウ

- **動作**: アクティブタブの現在地を 1 枚目のタブにした新しいトップレベルウィンドウを、元のウィンドウから
  右下へずらして開く。右ペインは設定「デュアルペイン」のときだけ、起動時と同じ判断で組む。
- **トリガー**: メニューバーの「ファイル > 新しいウィンドウ」、コマンドパレット `new-window`。既定キーは
  無し（`[keybindings]` で割り当てられる）。コマンドライン `nextfiler.exe --new-window <path…>`（`-n` も可）は
  起動中のインスタンスに新しいウィンドウを開かせる。パス無しなら起動時と同じ場所で開く。
  コマンドラインスイッチ `--tray` はサインイン時の自動起動が付ける。パス無しで起動したときに限り、
  トレイ格納が効いていれば最初のウィンドウを隠したまま起動し、起動中のインスタンスがあれば何もしない
  （パスや `--new-window` を添えた場合はスイッチ無しと同じ）。詳細は
  [設定・構成 1.32](configuration.md#132-resident-operation-resident)。
- **詳細**:
  - 各ウィンドウはタブ・ナビゲーション・ジョブ進捗・トースト・フォルダー監視・Undo を独立に持つ。
  - 設定ダイアログの OK と設定の読み込みは全ウィンドウへ反映される。
  - 履歴・登録フォルダー・ピン留め・タグ・クラウドのログイン状態・接続は全ウィンドウで共有する。
  - ウィンドウ 1 枚を閉じるのは `Escape` の終了確認・×・`Alt+F4` で、最後の 1 枚を閉じるとプロセスが
    終了する。「終了」（`exit`）は全ウィンドウを閉じる。トレイ格納
    （[設定・構成 1.32](configuration.md#132-resident-operation-resident)）が有効なときは、これらの入口は
    どれもウィンドウを壊さず**隠すだけ**で、台帳には残ったままプロセスは続く。
  - `config.toml` の `[window]`（位置・大きさ・タブ列・ペイン構成）は**最後に閉じたウィンドウ**の状態が
    保存され、次回起動の既定になる（他のウィンドウのタブ列は保存されない）。Windows のサインアウト／
    シャットダウン／再起動（`WM_ENDSESSION`）ではウィンドウは閉じられずプロセスごと終わるので、
    その時点で開いている全ウィンドウを**最後にアクティブだったウィンドウを最後に**保存し、それが
    既定になる（#2194。`WM_ENDSESSION` はウィンドウごとに届くが、保存のバッチは最初に建った
    ウィンドウ（primary）が受けた 1 回だけ走る——受けたウィンドウごとに走らせると N² 回の保存に
    なり終了通知の応答時間を食う）。
  - ログイン・ログアウト・資格情報の変更は行ったウィンドウでだけタブの退避が走る（他のウィンドウは
    次回そのクラウドを開くときに反映。派生 Issue で扱う）。
  - ジョブ一覧はプロセスで 1 枚で、開いたウィンドウのジョブを見せる。

---

### 設定 / ヘルプ

#### 設定を開く

- **動作**: 設定ダイアログを開く。
- **トリガー**: メニューバーの「設定 > 設定を開く…」、コマンドパレット。
- **詳細**: カテゴリの構成と各パネルの責務は
  [configuration.md §3 設定ダイアログ](configuration.md#3-settings-dialog)を、設定項目の詳細は
  [configuration.md](configuration.md) を参照すること（テーマの切り替えは[テーマ変更](#テーマ変更)）。

#### ショートカット一覧

- **動作**: キーボードショートカットの一覧（チートシート）をカテゴリ別に表示する。`Esc` または
  「閉じる」で閉じる。ウィンドウは広げられ、動作列が余った幅を受け取る。
- **トリガー**: `F1`、メニューバーの「ヘルプ > キーボードショートカット一覧」、コマンドパレット。
  `F1` は**フォーカスに依らず効く**（アドレスバー・Omnibar の各モードに入力中も含む）。束縛テーブルへ
  到達するのはリスト / ツリーにフォーカスがあるときだけなので、`GlobalKeyHandler` が
  `binding::FOCUS_INDEPENDENT_COMMANDS` を手前で拾っている。テキストを生まないファンクションキーに
  限っているため、`[keybindings]` で文字キーへ再割当しても入力欄の打鍵は奪わない
  （その場合はリスト / ツリーからのみ開く）。
  **例外はビュー内のインラインリネーム中（`F2`）だけ**で、ここでは `F1` も効かない。モーダルの
  生成でフォーカスが移ると EDIT が `WM_KILLFOCUS` を受けて改名の確定経路へ入り、
  **打ちかけの名前で改名が確定してしまう**ため（実測）。
- **詳細**: 一覧は**開くたびに組み立て直す**。キー表記は束縛テーブル（実効表）から機械的に導くので、
  `config.toml` の `[keybindings]` で再割当したキーがそのまま出る。動作の表示名は
  コマンドレジストリの `name_key` を引く。束縛テーブルに載らないキー（`/` `:` `S`・`Enter` /
  `Esc` / `Tab` / `Backspace`・ツリーの矢印）と、起動修飾が `[incremental_search]` で変わるインクリメンタルサーチの行だけは
  `keyboard/cheat_sheet.rs` の手書きテーブルと実効値からの組み立てが出どころで、束縛テーブルとの二重掲載はテストが防ぐ。
- **実装**: [`keyboard/cheat_sheet.rs`](../../../../src/presentation/keyboard/cheat_sheet.rs)（内容）と
  [`dialogs/shortcut_help_dialog.rs`](../../../../src/presentation/dialogs/shortcut_help_dialog.rs)（表示）。

#### バージョン情報

- **動作**: バージョン情報ダイアログを表示する。`Esc`・`Enter`（既定ボタン）・「閉じる」で閉じる。
  ウィンドウサイズは固定（中身が固定量のため広げられない）。
- **トリガー**: メニューバーの「ヘルプ > バージョン情報」。コマンドパレットには載せない。
- **詳細**: 表示するのは製品名・バージョン（`Cargo.toml` の `version`）・ビルド構成
  （`Debug` / `Release`）とターゲットアーキテクチャ（`x86_64` / `aarch64`）・リポジトリ URL・
  ライセンス（`Cargo.toml` の `license`）の 5 行。
  「リポジトリを開く」で既定のブラウザーへ渡す（失敗時はエラーダイアログで通知し、無反応にしない）。
  リポジトリ URL は[更新チェック](../../../../src/infrastructure/github_release_source.rs)が新版を探しに行く
  リポジトリと同一であることをテストで固定している。ライセンスは `env!("CARGO_PKG_LICENSE")` で
  焼き付けるので出どころは `Cargo.toml` ただ 1 つ。その綴りが `LICENSE` の見出しと `README.md` の
  ライセンス節と一致することは `tests/publishing_test.rs` が固定している（#1511 / #1838）。
- **実装**: [`dialogs/about_dialog.rs`](../../../../src/presentation/dialogs/about_dialog.rs)。
  表示する事実は `AboutFacts::current()` が持ち、ダイアログはそれを流し込む器に徹する（#906 と同じ形）。
  既存 19 種と同じ `DialogHelper` + `dialog_wnd_proc` 経路なので、ダーク（#903）／
  ハイコントラスト（#905）追随は自動で付く。
