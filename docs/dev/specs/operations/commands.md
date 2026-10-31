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

## Detailed Command Specification

### File Operations

#### Operation Target

The target of [Delete](#削除) / [Delete Permanently](#完全削除) / [Rename](#リネーム) /
[Batch Rename](#一括リネーム) / [Copy](#コピー) / [Move](#移動) is decided by **the side that last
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
[Copy](#コピー) / [Move](#移動), [Create Link](#リンク作成),
[Copy / Move to Bookmarked Folder](#登録フォルダーへコピー--移動), [Delete](#削除),
[Compress](#圧縮) and [Rename](#リネーム) it comes from, the user is told with the **same single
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
  permanent deletion). A delete inside an archive is not covered by [Undo](#取り消し), and a copy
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

**The creating commands that write into the current folder** ([New Folder](#新規フォルダー作成),
[New File](#新規ファイル作成)) additionally reject **synthetic views that have no entity**, such as
search results and tag lists (including the case where the current `as_writable()` can return true,
because the base file system delegated to is writable) (#2256). The decision checks whether it is a
synthetic view first and then looks at `as_writable()` — search results delegate to the base and
return true, so `as_writable()` alone cannot tell them apart, and tag aggregation returns `None`, so
checking it later would produce the "read-only" message (so that both synthetic views show the same
message).

**[Duplicate](#複製) is an exception** (#2261). In search results the destination is the original
parent folder of each item rather than the current folder, so a synthetic view is not rejected across
the board — only the tag list (where the source file system differs per item) is still rejected.

The target commands are the following.

- Those that write into the current folder: [New Folder](#新規フォルダー作成),
  [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動), [New File](#新規ファイル作成),
  [Paste from Clipboard](#クリップボードから貼り付け)
- Those that write into a chosen **subfolder**: [Paste into Selected Folder](#選択フォルダーへ貼り付け)
  (the decision is made not on the current folder but on the file system resolved from the chosen row)
- Those that delete or rewrite the target itself: [Delete](#削除), [Delete Permanently](#完全削除),
  [Rename](#リネーム) (including [edit in place](#その場編集)), [Batch Rename](#一括リネーム),
  [Duplicate](#複製), [Change Timestamp](#タイムスタンプ変更), [Move](#移動),
  [Move Keeping Folders](#階層を保ってコピー--階層を保って移動),
  [Move Flattening Folders](#階層を畳んでコピー--階層を畳んで移動)

**Only in the Recycle Bin list, the delete commands are outside this restriction.** Items in the
Recycle Bin do not pass through the write capability, but they can be permanently deleted with the
shell's `delete` verb (the verbs of a Recycle Bin item that can be confirmed on a real machine are
the four `undelete` / `cut` / `delete` / `properties`). [Delete](#削除) and
[Delete Permanently](#完全削除) are enabled in the Recycle Bin, and both are in fact permanent
deletion through the shell. **[Rename](#リネーム) and [Batch Rename](#一括リネーム) stay grayed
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
results of [Find Duplicate Files](#重複ファイルの検索).

Only the first stage (grayed-out display) is an exception: **it does not decide when the target is a
tree node**. Resolving the node's file system requires going through the router, and for an archive
that would mean opening the entity. This decision runs every time the menu opens and every time the
selection changes, so it cannot be put there. The result is that the item is not grayed out and the
command runs and returns with a warning toast.

[Copy](#コピー) and [Copy to Clipboard](#クリップボードにコピー) are not subject to the restriction.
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
  [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動)**. It does not appear for the
  restoring transfer of [Undo](#取り消し). The confirmation for deleting an item in the Recycle Bin
  and the one for [Empty Recycle Bin](#ごみ箱を空にする) are shown by Windows, so this setting cannot
  turn them off. [Compress](#圧縮) and [Extract](#展開) have no dedicated toggle — a destination input
  dialog is always shown before either runs, so layering one on top would ask the same question twice
  (the route that takes items out of an archive goes through a transfer, so the copy toggle applies).
  It also does not appear for [Synchronize folders](#フォルダーの同期) (that is a separate mechanism
  that shows the differences as a list and gets approval before running; **decided to be a permanent
  exception**, #1916). [Duplicate](#複製) does not go through the merge point of transfers, but
  **`before_copy` does apply** — for one item the name input dialog doubles as the approval, so it is
  not layered, and only for several items the user is asked `Duplicate { $count } item(s)?` (#1924;
  duplicate is also listed on the unattended-mode side, but that is a separate matter).
  **Only [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動) asks after the folder is
  created** — because it submits the transfer after receiving the completion notification of the
  creation. If the user declines, an empty folder is left.
- **Default behavior when nothing is marked** (`unmarked_action`). The default `"operate"` is exactly
  what each command describes as "if not even one item is selected, the item at the cursor position is
  the target". `"mark"` only marks the cursor position and does not start the operation (pressing
  again executes it), and `"nothing"` does nothing. It applies only to **file operations that consume
  the mark set as their target**; commands that look only at the one item at the cursor position, such
  as [Execute](#ファイルの実行), [Edit](#編集) and [Show Properties](#プロパティ表示), do not change.
  **Even when the folder tree has focus, only the commands whose target is a tree node pass through**;
  [Duplicate](#複製), [Split File](#ファイルの分割), [Join Files](#ファイルの結合),
  [Change Attributes](#属性変更) and [Change Timestamp](#タイムスタンプ変更) have the file list fixed as
  their target, so they apply regardless of focus. [Extract](#展開) is fixed to the file list **only
  while inside an archive** (taking items out of an archive targets only the selection in the list).
  When the cursor is on `..`, nothing is marked either (`..` is not a target of operations).
- **Confirmation of the destination** (`ask_transfer_destination`; #1403). Off by default. When on,
  the destination input dialog is also shown for two-pane [Copy](#コピー) / [Move](#移動) (including
  the keeping-folders / flattening variants). The initial value is the opposite pane. **It applies
  only to this entry point** — drag & drop, paste,
  [Copy / Move to Bookmarked Folder](#登録フォルダーへコピー--移動) and
  [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動) do not show it, because the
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
[Read-Only Locations](#読み取り専用の場所).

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
  - When the dialog is opened from [Copy As](#別名でコピー--別名で移動), a "Name" row is also added to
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
    - **It applies only to copy and move and to their [redo](#やり直し)**. The restoring transfer of
      [Undo](#取り消し) asks for confirmation regardless of the setting (silently handling an existing
      item at the restore destination would make Undo a second destruction). It does not apply to
      [Duplicate](#複製), [Synchronize folders](#フォルダーの同期) or [Extract](#展開).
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
    [Calculate folder size](#フォルダーサイズの計算); creating only an empty folder for "I want to copy
    this junction" is not an answer).
  - **However, a reparse point whose contents can be read transparently is not skipped but carried as
    an entity** (#2402). The target is Windows Server deduplication (tag `0x80000013`) files; OneDrive
    and other cloud placeholders and WOF-compressed files do not appear to be reparse points in the
    first place in this application's default placeholder compatibility mode. Other reparse points
    that are not name surrogates (DFS link, HSM, AppExecLink, AF_UNIX socket, etc.) are skipped like
    links. In an environment without the filter responsible for deduplication (for example a
    deduplicated volume was re-attached), that file cannot be read and stops as a failure — a visible
    failure is chosen over silently skipping. The same rule also applies to [Move](#移動),
    [Copy / Move Flattening Folders](#階層を畳んでコピー--階層を畳んで移動),
    [Synchronize folders](#フォルダーの同期), [Find Duplicate Files](#重複ファイルの検索) and sending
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
    destination, so the owner becomes the user who operated, and a [Move](#移動) re-links the same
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
    - It does not apply to [Duplicate](#複製). [Synchronize folders](#フォルダーの同期) is out of scope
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
    is the same as [Copy](#コピー) (including the "Conflict" combo, #2017). The "Name" row (#1473) when
    opened from [Move As](#別名でコピー--別名で移動) is also the same as [Copy](#コピー).
  - While moving, a progress dialog is shown and canceling is possible.
  - If the destination folder does not exist, the folder is created automatically.
  - If a file with the same name exists in the destination folder, the same overwrite confirmation
    dialog as [Copy](#コピー) is shown. The handling of unattended mode (`[file_operations]
    unattended`) is also the same as [Copy](#コピー).
  - **In a move within the same volume, a reparse point is carried as a link** (the destination also
    stays a junction / symbolic link, and the entity at the link target remains in its original
    place). The handling of a move across volumes is left to the OS shell transfer and is not
    specified.
  - **When moving to a destination that does not go through the OS shell transfer, such as
    cloud / SFTP / FTP / WebDAV, reparse points underneath are skipped, the same as
    [Copy](#コピー). If even one link was skipped, the source of that top-level item is left
    undeleted.** This is because if the source were deleted without carrying the link, the junction
    itself would silently disappear even though the entity at the link target is unharmed (handled the
    same as when files that were "skipped" in the overwrite confirmation remain underneath). An item
    whose underlying folder could not be enumerated also keeps its source (as with copy, the job stops
    as a failure; #2625).
  - **In a move within the same volume, the times of a folder are carried as they are as well** (the OS
    re-links the same object; measured). In a move across volumes / file systems, as with
    [Copy](#コピー), the modified time of a folder becomes the transfer time, and it is covered by the
    setting `[file_operations] preserve_dir_timestamps` (the rules are the same as
    [Copy](#コピー)).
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
    same as [Copy](#コピー).
  - **A move whose permissions were adjusted with this setting also gets its permissions restored by
    [Undo](#取り消し)**. A move is a re-linking of the same object, so restoring only the position and
    leaving the permissions would leave "the blocking of the private folder released even though it was
    undone". What is written back is the explicit ACEs and the blocking of the adjusted item, and the
    values recorded at transfer time are used (even if the setting is changed later, that move is
    restored as recorded). [Copy](#コピー) sends the destination to the Recycle Bin on Undo, so the
    adjustment disappears with it.
  - The handling of the owner and the scope for which the ACL is specified (limited to local NTFS to
    local NTFS on the same volume) are the same as [Copy](#コピー).
  - If the destination folder is the same as the current folder, nothing is done.
  - It cannot be executed when the source is a [read-only location](#読み取り専用の場所) (because a
    move involves deleting the source). [Copy](#コピー) can still be done in the same situation.

#### Copy Keeping Folders / Move Keeping Folders

- **Behavior**: Carries to the same target and the same destination as [Copy](#コピー) /
  [Move](#移動), but instead of lining them up directly under the destination, it **creates a
  subfolder for each location that the list shows** and places the items there.
- **Details**:
  - The location is **the folder of that file as seen from the origin of the search**, shown in the
    "Location" column of [Search](#検索モード) results. If you select `src\a\x.rs` and `src\b\x.rs` from
    the results of a search originating at `C:\proj` and copy them keeping folders to `D:\out`, they
    become `D:\out\src\a\x.rs` and `D:\out\src\b\x.rs`. A plain [Copy](#コピー) would give
    `D:\out\x.rs` as the destination for both, so the one carried later would go through the
    overwrite confirmation.
  - **The list side decides the location** (it uses the same value as the "Location" column of
    [Search](#検索モード) results). The approach of working out a common parent folder from the paths of
    the selected items is not taken — in Google Drive / Box the path of an item is an ID and the parent
    cannot be followed, and if drives or file systems are mixed, the common parent itself does not
    exist.
  - Therefore **a list that has no location gives the same result as a plain [Copy](#コピー) /
    [Move](#移動)**. An ordinary folder list and a `pinned://` list fall under this (each item of
    `pinned://` is its own origin, so there is no subfolder to create under the destination).
  - **The cross-aggregated tag list (`tag://{id}`) also falls back to a plain [Copy](#コピー) /
    [Move](#移動).** What the "Location" column shows here is not relative to an origin but **an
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
    destination are the same as [Copy](#コピー) / [Move](#移動). Only the place where things are created
    differs; the way of carrying does not change.
  - What [Undo](#取り消し) restores is **only the carried items**. The intermediate folders created along
    the way remain (they remain as folders with empty contents, and deleting them is left to the
    user's operation). [Redo](#やり直し) carries again **with the same placement** (it does not line
    them up directly under the destination again).
  - It appears in the command palette under the same condition as [Copy](#コピー) / [Move](#移動) (when
    there is a target). It also appears when the tree has focus, but a tree selection has no location,
    so the result is the same as a plain [Copy](#コピー) / [Move](#移動).
  - It has no default key assignment. To use it, call it from the command palette or `[keybindings]`.
    When assigned in `[keybindings]`, the assignment works only when the file list has focus.

#### Copy Flattening Folders / Move Flattening Folders

- **Behavior**: Carries to **the same target and the same destination** as
  [Copy Keeping Folders / Move Keeping Folders](#階層を保ってコピー--階層を保って移動), but instead of
  creating subfolders, it **joins the location with a separator and puts it at the head of the file
  name**, and lines the files up directly under the destination. It gathers scattered files in one
  place while keeping the hierarchy they came from as a name.
- **Details**:
  - The definition of the location is the same as [Copy Keeping Folders](#階層を保ってコピー--階層を保って移動).
    If you select `src\a\x.rs` and `src\b\x.rs` from the results of a search originating at `C:\proj`
    and copy them flattening folders to `D:\out`, they become `D:\out\src_a_x.rs` and
    `D:\out\src_b_x.rs`. A plain [Copy](#コピー) would give `D:\out\x.rs` as the destination for both,
    so the one carried later would go through the overwrite confirmation.
  - **The separator can be set** (`file_operations.flatten_separator`, `_` by default). It must be a
    single character that can be used in a file name, and any other spelling returns to the default.
  - **In a list that has no location, the selected files give the same result as a plain
    [Copy](#コピー) / [Move](#移動)**. An ordinary folder list, a `pinned://` list and a tree selection
    fall under this, because there is no hierarchy to flatten. **However, when a folder is selected, it
    descends underneath** (see "When a folder is selected" below) — having no location is a matter of
    the list side, and the hierarchy inside the folder exists separately from it.
  - **The cross-aggregated tag list (`tag://{id}`) also falls back to a plain [Copy](#コピー) /
    [Move](#移動)**. The reason is the same as [Copy Keeping Folders](#階層を保ってコピー--階層を保って移動):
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
    deduplicated files, are carried; the same rule as [Copy](#コピー)). To lift **only one level, without
    changing the name**, rather than all levels underneath, use
    [Lift Folder Contents](#フォルダーの中身を引き上げ).
  - **When moving flattening folders, source folders that became empty are deleted** (#2029). Files
    underneath are moved one by one, so after carrying, the marked folder and the subfolders
    underneath are cleaned up in **deepest-first order with a "delete only when empty" deletion**.
    A folder that is not empty (a child that the enumeration did not return, a skipped child, or a
    child that could not be carried remains) stays — it rides on a deletion that always fails unless
    empty, so it never drags in the children that remain. Subfolders whose contents were empty are also
    deleted (the operation gathers the files underneath, so the container disappearing as well is the
    expected result). On file systems that do not have this deletion (Google Drive / Dropbox / OneDrive
    / SharePoint / WebDAV / Seafile / MEGA, which only have an API that deletes everything underneath),
    the container remains, and the user [deletes](#削除) the no-longer-needed container. It is also left
    when the origin is a junction / symbolic link (a link would disappear even if the link target is not
    empty). It is not deleted for a move that was undone or interrupted.
  - When flattened results end up with the same name (`a\b_c.txt` and `a_b\c.txt`), they go through the
    ordinary overwrite confirmation.
  - The overwrite confirmation, progress, canceling and the handling of reparse points at the
    destination are the same as [Copy](#コピー) / [Move](#移動). Only the name placed differs; the way
    of carrying does not change.
  - [Undo](#取り消し) restores the carried items, and [Redo](#やり直し) carries again **under the same
    name** (it does not return to the source's name).
  - When gathering by selecting a folder, the tags attached to the files underneath follow to the
    destination under the flattened name (#1319). At submission only the folder is known, so the
    following is done by rebuilding the source key from the placement the job recorded at expansion
    time (from the real name of the folder, the real-name sequence of the location and the real name).
    Under a folder for which the list carried a location (search results), the original hierarchy
    cannot be built, so it does not follow.
  - **[Move Flattening Folders](#階層を畳んでコピー--階層を畳んで移動) with a folder selected can also be
    undone** (#2030 / #2033). Undo restores each file **to its original name in its original
    hierarchy**, and a container that had disappeared is recreated when restoring (#2029). However,
    an empty subfolder that had no file underneath is not restored, and if [Redo](#やり直し) is done
    after the Undo, the recreated container remains (Redo only carries the files again and does not
    clean up containers). When the list carries a location (search results / tag aggregation), and when
    the original name contains a spelling that cannot be interpreted as a one-level child, the original
    hierarchy cannot be built, so it cannot be undone (the record remains but has no reverse
    operation). **[Copy Flattening Folders](#階層を畳んでコピー--階層を畳んで移動) can always be
    undone** — its Undo only sends what was created at the destination to the Recycle Bin, so it can be
    undone correctly even after gathering what is underneath.
  - It appears in the command palette under the same condition as [Copy](#コピー) / [Move](#移動) (when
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
    [Copy](#コピー) / [Move](#移動) (a use that changes only the destination). A spelling that cannot be
    a name in Windows (`* ? " < > |`, reserved device names, a trailing dot or space) is refused with
    "Invalid file name: {$name}" without being submitted.
  - If only the name is changed with the destination being the current folder, the result is the same as
    [Duplicate](#複製) (placing it under another name in the same place).
  - The change of name is carried by `TransferSource::dest_name` of the job layer (the same entry as the
    flatten copy of #1479), so the confirmation of same-name conflicts, [Undo](#取り消し) /
    [Redo](#やり直し), tag following (#1319) and retry from the completion list (#1904) are the same as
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
    [held filter](#フィルターの保持を切り替え) is also applied to operations, #2229). **Files selected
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
    read-only location are the same as [Copy](#コピー) / [Move](#移動).
  - Deletion is handled separately by [Delete with Saved Filter](#条件付き削除) (the way the confirmation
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
    read-only location are the same as [Copy](#コピー) / [Move](#移動). In addition, a transfer whose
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
  [Move Flattening Folders](#階層を畳んでコピー--階層を畳んで移動), it does not descend through every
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
    [read-only location](#読み取り専用の場所) (a nested archive, inside an archive other than ZIP,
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
    [deletes](#削除) the no-longer-needed container. When the container is a junction / symbolic link,
    it is not deleted. The container is not deleted even for an interrupted lift. [Copy](#コピー) has no
    lift (it is a move-only operation).
  - [Undo](#取り消し) returns each carried child into the original container. A container that had
    disappeared is recreated when restoring, by the same route (#2030 / #2033) as
    [Move Flattening Folders](#階層を畳んでコピー--階層を畳んで移動). However, [Redo](#やり直し) only
    carries the children again, and does not remove the container that Undo recreated (the same
    constraint as #2029).
  - A retry from the completion list (#1904) resubmits a row for which the container itself could not be
    read as a "lift", and for a row for which a child under the container could not be read
    individually, resubmits only that child as a plain [Move](#移動).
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
    [Delete](#削除)). `..` is not a target.
  - The initial value of the new file name is the name with `~1` inserted before the extension
    (`report.txt` → `report~1.txt`).
  - If the initial value already exists, the numeric part is incremented to make a file name that does
    not collide. If the original name already ends in `~N`, it starts from `N+1`. **Names do not collide
    even among items duplicated at the same time** — if `foo.txt` and `foo~1.txt` are selected together,
    the numbering becomes `foo~2.txt` and `foo~3.txt`.
  - **The dialog that asks for the name is shown only when the target is one item.** With several, no
    dialog is shown and the items are duplicated as they are under the names decided by the rule above
    (the question is not repeated for each item, and a single name is not asked for all of them either;
    just as [Rename](#リネーム) switches to [Batch Rename](#一括リネーム) with a multiple selection, the
    number of targets decides the mode).
  - **When `[confirmations] before_copy` is enabled, duplicating several items asks for confirmation
    before starting** (#1924). For one item, the dialog that asks for the name doubles as the approval,
    so it is not layered ([Confirmation Policy](#操作確認ポリシー)). With the default (disabled), nothing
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
    - The N copies can be [undone](#取り消し) and redone as one operation.
    - **When one of the serial numbers could not be created, the rest for the same duplication source
      are not created** (the cause should be common to the source and the destination, so the same
      failure is not repeated). What could be created remains, and what could not be created is reported
      by listing the names that were to be generated.
  - If the destination file name is the same as the source, nothing is done (this happens only when the
    dialog was shown with one target).
  - **One failure does not stop the rest.** A duplication of a multiple selection is N independent
    generations, so even if one name that the shell cannot address (a trailing period, etc.) is mixed
    in, the others are duplicated. Items that could not be created are reported by name, and those that
    could be created can be [undone](#取り消し) as one operation. When not even one could be created, the
    cause is reported as it is, without rounding it off.
  - **The modified time of a file becomes the source's value** (#1835). Locally, the OS shell transfer
    preserves it, and a duplicate within the same cloud puts the source's time on it as with
    [Copy](#コピー) (only when the destination's `timestamp_change_support()` is other than `None`; the
    one that puts the value on is Google Drive, and Box does not because the server inherits it — in both
    cases the result is the source's time). The modified time of a folder is not affected by a duplicate
    even if the setting `preserve_dir_timestamps` is enabled.
  - The handling of the ACL is the same as [Copy](#コピー). The duplicate is a new object in the same
    folder, so it has only the inheritance from that folder, and the source's explicit ACEs are not
    carried over. **The `copy_acl` setting applies likewise** — the destination is the same parent
    folder, so what it inherits does not change, but duplicating a folder with inheritance blocked
    releases the blocking and makes the contents readable with the parent's permissions, the same as a
    copy.
  - In an ordinary view the destination is the same folder as the target, so it cannot be executed in a
    [read-only location](#読み取り専用の場所). It returns with a warning toast before the dialog asking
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
    file symbolic link, and also for [Delete Permanently](#完全削除). The same goes for the recursive
    deletion of a folder: if there is a reparse point underneath, only the link is removed and it does
    not descend to the link target.
  - A delete confirmation dialog is shown.
  - While deleting, a progress dialog is shown and interrupting (canceling) is possible.
  - **For items that require administrator permission, the shell's elevation prompt (UAC) is shown
    after the rest has been deleted** (#1450). Items for which the user did not continue are reported as
    "administrator permission is required to delete". The same applies to
    [Delete Permanently](#完全削除). For details, see [UAC elevation](elevation.md#4-delete).
  - **Items that could not be deleted because another app is using them are skipped, the rest is
    deleted, and then they are reported** (#1348). A local deletion does not show the OS error UI
    (`FOF_NOERRORUI`), so items in use are skipped automatically. After completion a modal "These items
    were not deleted" is shown, and when Restart Manager could look up the holder, "file name: app name
    (PID n)" is added (if it could not, the conventional wording "may be in use"). The ones that
    disappeared go into the Recycle Bin as usual.
    - Only local files are queried, and network paths are not (RM answers only for processes on this
      machine, and it can stall waiting to reach the share). RM answers only per file, so whether the
      holder can be named depends on in what unit the shell returns the failure (measurement):
      [Delete Permanently](#完全削除) deletes what is underneath one by one, so the **file underneath**
      that failed can be queried. Sending to the Recycle Bin fails without doing anything to the whole
      folder if even one file underneath is in use, so the failure is the folder itself and cannot be
      named (the conventional wording results). At most 10 paths are queried per operation. A folder
      with a name the shell cannot address (a trailing period, etc.) does not go through this route, so
      what is underneath is not queried and not named.
  - **What [Undo](#取り消し) can restore is items that went into the shell's Recycle Bin and items that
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
      and [Delete with Saved Filter](#条件付き削除)); it is not set aside when Undo removes products (the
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
      record (to restore by hand, go through [Open Virtual Trash](#仮想ごみ箱を開く)). If not even one
      item could be set aside, the container is deleted as well.
    - **Limit**: Before setting aside, the total size is measured (per source file system), and if it
      exceeds `virtual_trash_max_mb` (default 1024 MiB, clamped to 1 to 1048576), **nothing is deleted**
      and a modal points to [Delete Permanently](#完全削除) (`Shift+Delete`). The same when the size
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
      through [Open Virtual Trash](#仮想ごみ箱を開く).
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
  - To explicitly delete without going through the Recycle Bin, use [Delete Permanently](#完全削除).
  - **When the Recycle Bin is open, it is executed as [Delete Permanently](#完全削除).** An item that is
    already in the Recycle Bin cannot be sent to the Recycle Bin, so it has no meaning as a normal
    deletion (Explorer is the same).
  - It cannot be executed in a [read-only location](#読み取り専用の場所). It returns with a warning
    toast **before the delete confirmation dialog is shown**. The Recycle Bin list is an exception, where
    only the delete commands are enabled.

#### Delete Permanently

- **Behavior**: Deletes the selected items without going through the Recycle Bin.
- **Trigger**: `Ctrl+D` / `Shift+Delete`, *Edit > Delete Permanently* in the menu bar, the command
  palette.
- **Details**:
  - The way the target is chosen is the same as [Delete](#削除) (the checked ones if any, otherwise the
    cursor position). However, `..` (the parent directory) is excluded from the target at the entry
    point. Because it cannot be taken back, this closes the route by which merely having the cursor on
    `..` could delete the current folder's parent.
  - Because it cannot be undone, a **confirmation dialog with different wording** from a normal delete
    is shown.
  - **It does not go through the Virtual Trash (#1434).** Even in a location without a Recycle Bin, it
    deletes permanently without setting aside (see "Undo" in [Delete](#削除)).
  - **Only a record is put** in the [Undo](#取り消し) history (it cannot be undone). If
    [Undo](#取り消し) is run right afterwards, it says "The last operation cannot be undone" and **does
    not go back to the operation before it**.
  - The handling of reparse points is the same as [Delete](#削除): **only the link itself is deleted**.
  - On file systems that cannot guarantee permanent deletion it is **executed as a normal delete** (the
    confirmation dialog also uses the wording of a normal delete). This is so that it does not say
    "This cannot be undone" for OneDrive / SharePoint / Box / Dropbox, whose deletion goes to the
    server-side trash and can be restored. For the correspondence table, see
    [Key Bindings](keyboard.md#file-operations).
  - In a [read-only location](#読み取り専用の場所), as with [Delete](#削除), it returns with a warning
    toast before the confirmation dialog is shown.
  - **For items in the Recycle Bin, it deletes with the shell's `delete` verb.** The same route is also
    entered when run with [Delete](#削除) (`D` / `Delete`). Only in this case does the behavior change as
    follows.
    - The substance is the shell's `delete` verb, which can run only on items in the Recycle Bin
      namespace. The entity path of an item (`C:\$Recycle.Bin\…\$R…`) must not be deleted as a file — the
      paired `$I…` (metadata of the original path and deletion date-time) would be left behind. As with
      [Restore](#復元), the Recycle Bin is enumerated, the entity paths are matched, and it runs on the
      namespace item that was found.
    - **The app does not show a confirmation dialog.** This is because the shell shows this verb's own
      confirmation (`完全に削除しますか?`, with the count for a multiple selection), the same handling as
      [Empty Recycle Bin](#ごみ箱を空にする). This confirmation cannot be suppressed (it appears even
      with `CMIC_MASK_FLAG_NO_UI` set).
    - **Even with a multiple selection, it is combined into one call.** Running per item would show the
      confirmation as many times as there are selected items.
    - Choosing "No" in the shell's confirmation still returns success. What is notified as an error is
      only when running the verb itself failed and when the selected item was not found in the Recycle
      Bin (when another app deleted it first).
    - In the [Undo](#取り消し) history, **a record is put only when it was actually deleted** (it cannot be
      undone). This route calls the shell API directly, so it has no completion notification, and the
      record is also put here. Whether to put it is decided not by the return value but by **checking
      whether the target's entity (`$R…`) disappeared** — canceling the shell's confirmation also returns
      success, so deciding by the return value would block Undo with an operation that did nothing. The
      decision is an existence check for the selected count and does not re-enumerate the Recycle Bin
      (it can be thousands of items).
    - **The same applies to the result list of a [Search](#検索モード) based on the Recycle Bin** (it
      rides on the same decision as [Restore](#復元)).
    - It does not enter this route when the folder tree has focus. The target then is the tree's selected
      node (the Recycle Bin itself), not an item inside the Recycle Bin.
    - The file list context menu shows **"Delete Permanently"** instead of "Delete" in the Recycle Bin
      (so that it does not look like a reversible operation).

#### Delete with Saved Filter

- **Behavior**: Chooses a condition registered in `[[saved_filters]]` from the list of "name —
  condition", and sends **only the selected files that match the condition** to the Recycle Bin
  (#2240). The folder itself is not deleted.
- **Details**:
  - The way the target is narrowed is the same as [Copy Filtered / Move Filtered](#条件付きコピー--条件付き移動).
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
    with [Delete](#削除) deleting only the link itself. Copy Filtered / Move Filtered descend once into a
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
    cannot be sent to the Recycle Bin are, as with a normal [Delete](#削除), removed from the target
    before the confirmation and the user is told by a toast.
  - Folders that became empty are also left. To delete a branch from which the files are gone, [delete](#削除)
    the folder separately.
  - One [Undo](#取り消し) returns all the files deleted by this operation to their original places (the
    conditions under which they can be restored are the same as [Delete](#削除)).
  - The conditions for refusing are shared with [Copy Filtered / Move Filtered](#条件付きコピー--条件付き移動)
    (a registration containing `content:` / `empty:` / `tag:`, an empty registration, an unreadable
    regular expression, a token whose value cannot be read). In addition, a selection that includes a
    root, the Recycle Bin list, the pinned list, and a [read-only location](#読み取り専用の場所) are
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
  - **It is also enabled in the result list of a [Search](#検索モード) based on the Recycle Bin**
    (#1586). The current location of search results is `search://`, but the decision looks as far as the
    base — the entity path of an item (`C:\$Recycle.Bin\…`) is a local physical path, so it cannot be
    told from the item side to be the Recycle Bin. "Restore All" and "Empty Recycle Bin" also appear in
    the blank-area context menu under the same condition.
  - To permanently delete the selected items individually, use [Delete Permanently](#完全削除) (in the
    Recycle Bin, [Delete](#削除) gives the same result).
  - In the [Undo](#取り消し) history, **a record is put only when it was actually restored** (it cannot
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
    [Undo](#取り消し) history, as with [Restore](#復元), **a record is put only when something was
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
  - In the [Undo](#取り消し) history, **a record is put only when it was actually emptied** (it cannot be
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
  - **If two or more items are selected, it branches to the [Batch Rename](#一括リネーム) dialog.**
  - A name input dialog is shown. It is shown with the current name prefilled.
  - **The name input dialog comes with assist** (#2676; only at this entry point, and it does not
    appear in input dialogs such as the duplicate name, tab name or destination). The menu of the
    "Assist" button at the left end of the button strip, and the `Alt` keys in the input field:
    - Insertion of a date (`%Y-%m-%d`) / date-time (the default format of the date-time token of batch
      rename, `%Y%m%d_%H%M%S`).
    - Pasting the name at the time of opening: whole `Alt+F` / except the extension `Alt+W` / extension
      only (without `.`) `Alt+E` (the same assignment as the extension rename of Afxw. They work only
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
  - It cannot be executed in a [read-only location](#読み取り専用の場所). It returns with a warning
    toast before the name input dialog is shown.
  - **A row of a cross-aggregated list (`tag://{id}`) renames the entity the row points to, on its real
    file system** (#2114). The rows are entities in different places, so looking at feasibility on the
    pane's current file system (the read-only section pseudo file system) would always refuse. Even when
    renamed, [the tag follows the entity](../ui/tags.md#following-moves--renames-1319). When the row's
    file system cannot be resolved, it refuses with the same single message as
    [Operation Target](#操作の対象).
    - **A row of `pinned://` cannot be renamed.** The row is a registration record called a pin, and the
      meaning differs from the operation of renaming the referenced entity (the same handling as the
      tree's pinned node). It returns with a toast "Pinned items cannot be renamed".
    - [Batch Rename](#一括リネーム) of a multiple selection is opened **only when all rows are on the
      same file system (connection target)**. Being in different folders or on different drives (the
      same local file system) is fine (the new name is attached under each row's parent), but if file
      systems are mixed it refuses with "Items on different services or connections cannot be renamed
      together" — because the batch rename job and [Undo](#取り消し) assume "one batch = one file
      system".

#### Rename (edit in place)

- **Behavior**: Edits a row's label directly in the view to change the name (inline rename).
- **Trigger**: `F2`. The standard Windows rename key, which coexists with the dialog route of
  [Rename](#リネーム).
- **Details**:
  - The target is a single selection in the list view / grid display (the cursor row if nothing is
    checked), or a real directory node of the folder tree.
  - `..` and pseudo nodes of the tree **do nothing** (they do not fall through to the dialog either).
  - When edit in place cannot be started (multiple selection, no view), it falls back to the same dialog
    behavior as [Rename](#リネーム). Therefore `F2` with a multiple selection becomes the
    [Batch Rename](#一括リネーム) dialog.
  - After confirming, submitting the rename job and registering with [Undo](#取り消し) merge into the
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
      mechanism as [New from Template](#テンプレートからの新規作成).
    - **In the tree, `Tab` is the same confirming end as `Enter`**, and does not move to the adjacent node.
      The visible order of the tree is mixed with pseudo nodes that cannot be renamed, such as section
      headings, drives, cloud roots and pinned items, but the view has no way to decide which they are
      (the view knows neither the file system nor the section structure).
  - In [New from Template](#テンプレートからの新規作成), this edit in place starts automatically at the
    point the created item appears in the list.
  - It cannot be executed in a [read-only location](#読み取り専用の場所). It returns with a warning
    toast **before starting** the edit (it does not report a failure after the user has retyped).
  - In a cross-aggregated list (`tag://{id}`), both the writability and the submission destination after
    confirming are decided by **the file system of the entity the cursor row points to** (#2114, the same
    rule as [Rename](#リネーム)). A row of `pinned://` does not start editing ("Pinned items cannot be
    renamed").

#### Batch Rename

- **Behavior**: Changes the names of the selected items all at once according to rules.
- **Trigger**: *Edit > Batch Rename...* in the menu bar, the command palette, and a multiple selection
  with [Rename](#リネーム) (`R` / `F2`). It has no default key assignment. When called from the menu /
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
    [Rename](#リネーム) (#2129). A pinned item has the path of a real folder, so if it were not rejected
    here, the referenced target of the pin itself could be renamed from the menu bar /
    `[keybindings]`.
  - Locally, all items are renamed in **one shell operation** (#2346). When an item partway cannot be
    renamed (in use, a place that needs administrator permission, etc.), the shell shows a confirmation,
    and choosing "Skip" continues with the rest. The confirmation has "Do this for all current items",
    and even in a place that needs administrator permission the confirmation and UAC are needed only once
    ([Elevation §2](elevation.md#2-one-prompt-per-operation)). A skipped item is not renamed, and the
    completion is treated as a partial completion (cancel). Servers of cloud and connection types rename
    per item and stop at the first failure.
  - [Undo](#取り消し) treats **1 batch = 1 operation**. Even for a cancel partway or a partial failure,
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
  - It cannot be executed in a [read-only location](#読み取り専用の場所). It returns with a warning toast
    before the dialog is opened.
  - The rows of a cross-aggregated list (`tag://{id}`) are renamed on each row's real file system
    (#2114). The dialog is opened **only when all rows are on the same file system**, and if they are
    mixed it returns with "Items on different services or connections cannot be renamed together". Rows
    in different folders can be renamed together. A row of `pinned://` is not a target. For details, see
    [Rename](#リネーム).

#### New Folder

- **Behavior**: Creates a new folder in the current folder.
- **Details**:
  - A dialog for entering the folder name is shown.
  - If the folder name is empty, nothing is done.
  - If the folder name already exists, an error message is shown.
  - **Multiple folders can be created at once** (#1365). For details, see [Bulk Creation](#一括作成).
  - In a place that requires administrator permission, the folder can be created by elevating with UAC
    after Windows' "Access to the destination folder was denied [Continue]" (#2344). For details, see
    [UAC elevation](elevation.md#7-new-folder--new-file).
  - **When the list has a selection**, one row with the checkbox "Move the selected items into it"
    appears. For details, see [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動).
  - One row with the checkbox "Open the new folder after creating it" appears **always**. For details,
    see [Enter the Created Folder](#作成したフォルダーへ進入).
  - It cannot be executed in a [read-only location](#読み取り専用の場所). The menu item is grayed out,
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
  local creation can be undone (the same as [New Folder](#新規フォルダー作成)).
- **Combination with the other checkboxes**:
  - If there is one item (including a hierarchy such as `a\b\c`), "Move" and "Open" take effect, and
    the destination is the **leaf** folder (it may already exist). The way of creating is the same as
    above, level by level, and Undo covers only the newly created levels.
  - If there are two or more items, "Open the new folder after creating it" is ignored (where to enter
    is not determined). If "Move the selected items" is checked, the destination is not determined, so
    a warning toast reports it **without creating anything**.
- **Duplicating a structure**: When the text copied by
  [Copy Folder Structure (Relative Paths)](#フォルダー構造のコピー) is pasted into this input field at
  another location, the same folder structure is created.

#### Enter the Created Folder

- **Behavior**: Right after a folder is created by [New Folder](#新規フォルダー作成), opens that
  folder. The flow of creating and starting work inside it right away becomes one step shorter.
- **Entry point**: Only the checkbox "Open the new folder after creating it" in the dialog of
  [New Folder](#新規フォルダー作成). It has no dedicated command and no key assignment.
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
    same as in [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動).
  - When the creation fails (a folder of the same name already exists, etc.), it does not enter.
  - **It opens only when the active tab of the pane that submitted the creation is still at the
    destination of the creation.** The creation is a job, so on the cloud it takes time to complete.
    For a user who has moved to another folder or switched tabs in the meantime, having that tab jump
    afterwards is an accident. The check is "is that pane currently opening the destination of the
    creation", so if the user has switched to another tab that opens the same place, that one opens.
    Nothing is reported when it did not enter — it is conveyed by the screen staying as it is.
  - It is **independent** of [Move Selection to New Folder](#選択項目を新しいフォルダーへ移動), and if
    both are chosen, both happen (the move is submitted and then the folder is entered, so the
    completion of the move is seen inside).

#### Move Selection to New Folder

- **Behavior**: Creates a new folder and moves the items that were selected at the moment the command
  was invoked into it together. The operation of gathering scattered files into one folder finishes
  in one step.
- **Entry points**: There are three, and all lead to the same dialog and the same result.
  - Press **`Shift+Enter`** in the dialog of [New Folder](#新規フォルダー作成) (`K`). The checkbox is
    checked and then the dialog is confirmed.
  - Check the checkbox in the same dialog and press `Enter` / OK.
  - The "Directory" menu, or `new-folder-with-selection` in the command palette. The checkbox is
    already checked when the dialog opens.
- **Details**:
  - The checkbox appears only **when the list has focus and there is a selection**. The selection in
    the tree is "that place itself", and it could end up putting the folder itself or its ancestor
    into a folder created directly under the current one, so it is out of scope.
  - The move is done by the same job as the ordinary [Move](#移動), so it can be [undone](#取り消し).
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
    creating it" in the same dialog** ([Enter the Created Folder](#作成したフォルダーへ進入), #1483),
    the extraction destination dialog ("Skip the top folder if the archive contains only one" of
    [Extract](#展開), #1364) and the compression dialog ("Create a separate archive for each selected
    item" of [Compress](#圧縮), #1478) also have checkboxes, but the meaning of `Shift+Enter` exists
    **only for this checkbox**, so `Shift+Enter` there is the same as a plain `Enter`. The side that
    looks up the modifier looks at the kind of row by name (`move_selection_row`), so even if the
    number of rows having a checkbox increases, the meaning does not move. Rename and Split have no
    checkbox at all.

#### New File

- **Behavior**: Creates a new empty file in the current folder.
- **Details**:
  - **No dialog is shown.** The name is fixed to `New File`, and if it already exists, a
    non-duplicate name such as `New File (2)`, `New File (3)` … is decided automatically.
  - The name is decided before the creation, so [Undo](#取り消し) can identify the created item and
    delete it.
  - In a place that requires administrator permission, it can be created after the confirmation and
    UAC, the same as [New Folder](#新規フォルダー作成) (#2344).
  - To create one with a name of your choice, use [New from Template](#テンプレートからの新規作成)
    (it enters [in-place editing](#その場編集) right after the creation).
  - It cannot be executed in a [read-only location](#読み取り専用の場所) (the same treatment as
    [New Folder](#新規フォルダー作成)). It likewise cannot be executed in a synthetic view that has no
    entity of its own, such as search results or a tag list (#2256).
- **Future implementation candidate**:
  - Show a file name input dialog. The initial value of the file name would be the same as for the
    Duplicate command.

#### New from Template

- **Behavior**: Creates a file in the current folder from the per-extension templates (ShellNew)
  registered with the shell.
- **Entry point**: **Right-click on the margin of the file list (a place with no row)** → the "New"
  submenu. The same submenu also lists "Folder" (`K`) and "Empty File" (`N`), and at the end lists
  [Create Multiple Files](#ファイル一括作成) (#2678). A right-click on a row is the item-oriented menu
  as before, and on a column header it is the "Columns to Show" menu.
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
    The old attributes used for [Undo](#取り消し) are re-read from the file system, so if they cannot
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
    the old values for [Undo](#取り消し) are likewise read from the link itself. The modified date-time
    shown in the list is also that of the link itself, so the targets of display, change and Undo line
    up.
  - It cannot be executed in a [read-only location](#読み取り専用の場所). As before, it returns with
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
  - It is out of scope for [Undo](#取り消し). The inverse operation of recreating a stream has no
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
  even if it is forwarded). This is where it differs from [Execute](#ファイルの実行) (`X`) and
  [Open in Viewer](#閲覧) (`V`), which do not depend on focus.
- **Details**:
  - **The application to open** is decided by the setting `[editor] command` (#1490). The value is
    exactly the same **command-line prefix** as for [Open in Viewer](#閲覧) (`V`): arguments can be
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
  - [Open in Viewer](#閲覧) (`V`) is left **not supporting multiple selection**. A viewer is a tool for
    looking at one file, and there is no point in handing it several together. `E` was made to support
    it because an editor is a tool that handles several files in one window (opening them in tabs), and
    since the default is `"focused"`, **only users who set it reach it**. Whether to add the same
    setting to `V` is within the domain of #1384 (routing the viewer to external apps).
  - The execution target is decided by **the file system of the active pane** (#1886). It also goes
    through the merge point to which [Execute](#ファイルの実行) moved in #857, so in a cross-aggregated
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
      the editor**. The wording and the route are shared with [Execute](#ファイルの実行).
    - The file system of the location cannot hand the target to the outside. **The judgment changes
      with the way of opening** — the `edit` verb is executed by the file system itself, so "can the
      path be handed to the OS shell" is enough, but an explicitly specified editor hands the OS path
      directly to an external process, so it also checks "is it a local-entity file system". What
      remains here is only the namespace of the OS shell that is not a local entity, and cloud /
      connection / S3 / archive go to [Editing Remote Files](#リモートファイルの編集) below. The hit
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
    [Delete](#削除) and others, **decided together by the side that decided the target** (#1545 /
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
      [Extract](#展開)). ZIP has a password verification value, so a wrong key is clearly recognized.
    - **The key that was entered is not kept anywhere.** It is not written to the settings file or the
      history, and is only carried as the specification for one job (only the format and the level
      remain). When the created archive is later browsed or extracted, the password is asked for again,
      the same as in [Extract](#展開).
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
      (the compression itself is only recorded and cannot be [undone](#取り消し). This is the same as the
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
    Archive](#書庫の中から取り出す)" below).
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
        through [the check of entries pointing outside the extraction destination](#展開)**, so it is
        not peeled here.
    - The judgment of whether to peel is made with **the same name that is used for writing**. The entry
      names of a ZIP look at the spelling after decoding with
      [`zip_filename_encoding`](configuration.md#13-initial-determination-of-zip_filename_encoding) (and
      [the per-archive override](#書庫の文字コードを指定)), so a Japanese folder name is peeled in the
      same way.
    - Even when peeled, **the denominator of the progress remains the total number of entries in the
      archive**, and the count also advances for the entry of the root that is not written.
    - The state of the check is remembered in the setting
      [`last_extract_skip_single_root`](configuration.md) and becomes the initial value the next time
      an extraction is done. The default is "create" (the previous behavior).
    - **The check of entries pointing outside the extraction destination works on the name after
      peeling.** An entry such as `root/../../x.txt` is rejected at the point where it becomes
      `../../x.txt` after peeling.
  - **What can be extracted are the same 7 formats as can be created by [Compress](#圧縮)** (#1275). The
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
    [Pick Archive File Name Encoding](#書庫の文字コードを指定), the extraction also uses that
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
    written up to then remain as they are (the same convention as [Split File](#ファイルの分割)). The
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
- The substance is the same job as the ordinary [Copy](#コピー), so the progress, the overwrite
  confirmation, [Undo](#取り消し) and the following of tags all work by the same rules as Copy.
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
    `report.pdf.002`, …). The extension is not dropped, so [Join Files](#ファイルの結合) can restore the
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

- **Behavior**: Restores the numbered parts made by [Split File](#ファイルの分割) into a single file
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
  - The conditions for the target file system are the same as [Split File](#ファイルの分割).

#### Execute

- **Behavior**: Executes the one item under the cursor in the active pane.
- **Trigger**: `X` (the same even when the tree has focus) and the command palette. It is not placed in
  the menu bar.
- **Details**:
  - In a context similar to Windows' "Run", it launches with arguments specified as needed.
  - The target is **only the one item under the cursor in the active pane**. A checked multiple
    selection is not a target (for the same reason as [Open in Viewer](#閲覧)). Even when the tree has
    focus, the target is the cursor row of the active pane, not the selected node of the tree (which is
    always a folder).
  - When the cursor row is a folder, it moves into it at the same merge point as
    [Execute and Go to Directory](#実行とディレクトリ移動) (`..` is "up", and an archive remains an
    association execution — entering an archive is the job of the activation side).
  - **The application to open can be overridden by file name** (#1358). `[[open_rules]]` is looked at
    **from the top in order**, it launches with the prefix of the first row that matches, and if none
    matches it falls back to the Windows association as before. **The association itself is not
    rewritten** — this table is merely laid over it. The way of writing the pattern is the same as
    [Instant Filter](#即時フィルター) and [Open in Viewer](#閲覧), and multiple `;`-separated masks are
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
      effect (the same convention as [Open in Viewer](#閲覧) and [Edit](#編集)). On a row with 2 or more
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

- **Behavior**: Opens the same place as [Open terminal here](#ターミナルをここで開く) in a terminal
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
    `\tools`) are dropped. The [terminal](#ターミナルをここで開く) and
    [File Explorer](#エクスプローラーで開く) of the normal version also go through the same resolution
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
    as [Open terminal here](#ターミナルをここで開く).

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
    one. The naming in `[keybindings]` ([User-Defined Commands](#ユーザー定義コマンド1344)) can go through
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
    - The spelling `$~` as `$` + a symbol is modeled on Daina Filer (`だいなファイラー`). `~` is not a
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
      launch of [Edit](#編集)). The toast reports **only the first failure** — only one is shown, so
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
    the target, which is the same shape as the mix-up (#1103 / #1113) that [Operation Target](#操作の対象)
    avoids. Reducing `$MF` to the one node is the application of the same rule as the list side's "if
    nothing is checked, the one cursor row" (making it valueless would mean only registrations that have
    `$MF` silently do not work in the tree). Which node it is is decided by **the selected node of the
    tree** (the same rule as [Operation Target](#操作の対象)). On a right-click on a row, `WM_RBUTTONDOWN`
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
    parent folder (the same treatment as [Duplicate](#複製) / [Properties](#プロパティ表示)).
  - It launches by calling `CreateProcessW` directly (for the same reason as [Open in Viewer](#閲覧)). What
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
    [conditions under which it does not launch](#タグを付ける) are also the same.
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
  [quick assignment popup](#タグを付ける), and the command palette (`new-temporary-tag`). **It has no
  default key.**
- **Details**:
  - The name is auto-numbered (`Work set 1` …), and the color is gray. Renaming, changing the color and
    promoting to a normal tag are done in "Manage Tags..." (uncheck "Temporary (discarded on exit)" and
    press "Update").
  - The target and the [conditions under which it does not launch](#タグを付ける) are the same as the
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
    [Verify Files](#ファイルの検証)). If there is no file, a toast reports it and the dialog is not shown.
  - When the selection contains a **file link** (a symbolic link, an SFTP / FTP link, or a reparse point
    whose contents cannot be read transparently), it is refused before the dialog is shown with "Links
    can't be included: <name>" (#2634). [Verify with Checksum File](#チェックサムファイルで検証) does not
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
    of deleting the file made. The same treatment as [Split File](#ファイルの分割)).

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
    distinguished (the same idea as "Not a recognizable hash value" of [Verify Files](#ファイルの検証)). If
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
