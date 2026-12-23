# File tags (#641 / #1317)

A feature that attaches colored tags to files and folders and organizes them along a "context /
project axis" that does not depend on the folder hierarchy. It corresponds to the tags of macOS
Finder / Files (files.community).

This page is the specification of **P1 (tag definition, persistence, assigning / removing, and display
on rows)**, **P2 (the "Tags" section of the tree and the `tag://` cross-aggregation view, #1318)**,
**P3 (following moves / renames and address bar integration, #1319)**, **quick assignment from the
keyboard and removing all tags (#1410)**, **auto-tagging rules (#1455)** and
**temporary tags (#1769)**.

## Model

| Element | Content |
| --- | --- |
| `Tag` | `id` (stable ID), `name` (display name), `color` (one color of the fixed palette) |
| `TagId` | A short string such as `t1` / `t2` …. **It does not change even when renamed** |
| `TagColor` | 7 colors: red, orange, yellow, green, blue, purple and gray (fixed) |
| Assignment | The item's **canonical URL** → a set of tag IDs |

The definition is in `src/domain/tag.rs`, and it is held by `src/application/tag_manager.rs`.

### Reference by ID, not by name

What the assignment table holds is the `TagId`, not the name. If it held names, every assignment
would be lost the moment a tag is renamed. The name is an attribute only for display, so the model
does not break even if there are two tags with the same name (this is why creation does not reject a
duplicate name; rejecting it would make it impossible to swap the names of two tags).

### ID numbers are never reused

The numbering counter is held as state and saved to `tags.toml`. If it were computed each time as
"the maximum among existing tags + 1", the number would become free the moment the tag with the
largest ID is deleted, and the next tag created would inherit the old assignments.

### Colors are a fixed palette

There are two reasons for not letting users choose an arbitrary hex value. Different effective
colors can be applied for light and dark (a pale yellow vanishes on a white background and a dark
blue sinks on a dark one), and the contrast ratio against the background can be verified by a test
(`default_colors_are_visible_on_both_themes` in `tag_badges.rs` checks the 3:1 non-text criterion of
WCAG 2.1).

## Keys on the item side

The target of an assignment is the string of `VirtualPath::to_canonical_url()`. Local and cloud are
handled on the same footing.

**The only thing that builds this key from one item of the list is `item_identity_key`
(`src/application/navigator/item_location.rs`).** Because the assigning side (the context menu) and
the display side (the decorator) go through the same function, the accident of one side dropping
something cannot happen.

### "Navigable location" and "identity" are different things

What pinning (#657) wants is a **representation that lets you go there** (`item_canonical_url`), and
for Google Drive it takes a form that chains the ancestors and the display name, like
`gdrive://root:Google%20Drive/abc123:report`.

If tags used this, **the key would change after renaming a file just once, and the attached tag
would silently come off** (the same for a move). In a list of search results, items arrive in the
form `gdrive://abc123`, so a mismatch also occurs where the same file gets a different key from the
one in ordinary browsing.

So for clouds with flat IDs (Google Drive / Box), tags use **the item's own opaque ID**
(`gdrive://abc123`) as the key. The ID points to the file itself and does not depend on the name or
the location. For local and other FSes it is the same value as the "navigable location" (the path is
the identity itself), and since moving the entity there changes the key, **it is re-attached at every
operation** ([following moves / renames](#following-moves--renames-1319)).

### Exceptions to the derivation

The naive `current.join(&item.name)` is enough only for an ordinary folder, and the following 3 kinds
need separate handling (the rules held by `item_canonical_url`. `item_identity_key` builds on it):

- **Synthetic listings** (`pinned://` / `search://` / `tag://{id}`): an item points to an entity in
  another place. `item.path` is not a child of the current location, and `join` would produce a
  string that points nowhere, such as `"pinned://\name"`. **`search://` is one level deeper**
  (#1774) — what the row holds is the **boundary path** of the base FS, not the canonical URL, so it
  is restored from the base (`Search { base }`) side with `VirtualPath::sibling_from_fs_path`. The
  boundary form and the canonical URL differ for SFTP / FTP / WebDAV / S3 / archives, and if that
  were left to a plain `from_string`, `/home/alice/a.txt` would be read as a local path and get a
  different key from ordinary browsing. `pinned://` / `tag://{id}`, whose items have a different
  source FS for each item, have no base to restore from, but the value of the row is a canonical URL
  from the start.
- **Clouds with flat IDs** (Google Drive / Box): the address is not the display name but an opaque
  ID. `join(&item.name)` concatenates the display name at the position of the ID, and the API returns
  404 (the same trap as #774).
- **Section headings** (`drives://` / `cloud://` / `wsl://` / `home://`): out of scope (`None`).

## Persistence

**`tags.toml`** next to the executable (in the same directory as `config.toml`. The derivation has
`infrastructure::app_paths` as its single source).

```toml
version = 1
next_id = 3

[[tags]]
id = "t1"
name = "In progress"
color = "red"

[assignments]
"file:///C:/work/report.txt" = ["t1"]

[[rules]]
tag = "t1"
condition = "*.bak size:>1MB"
under = "file:///C:/work"
enabled = true
```

It is kept separate from `config.toml` because the settings are **written back as a whole** on exit
(#1289 / #1290). If they shared a file, a save in which the settings once fell back to the defaults
would take the tags down with it.

An original that could not be read is **copied** to `tags.toml.invalid` and kept, and when it could
not be set aside, later saves are stopped (the same convention as `ConfigRepository`). If an empty
tag set were written back, there would be no way to recover the tags that were attached by hand.

NTFS alternate data streams (ADS) are not adopted. They are lost on a move / copy and vanish on
non-NTFS.

## Display

- **Badge**: a colored dot at the **upper right** of the icon frame. The state overlay (#479) is at
  the lower right, so they do not overlap. When several come to the same corner they are shifted
  slightly and overlapped, and **only as many as fit in the frame are drawn**.
- **"Tags" column**: the names of the attached tags joined with `, ` in definition order. Hidden by
  default (shown by right-clicking the header). Not subject to sorting — rows with the same first tag
  would be ordered by the second name, which is not a meaningful order. Viewing by tag is the job of
  the cross-aggregation view (#1318).
- **Info chip** (#896): shows the tag names on one line. A tag badge cannot have a `label_key` (the
  name is given by the user, so it cannot be expressed by a static message ID), so this is the only
  route that offers a cue other than color.

The order is aligned to the **definition order**. If it were the order of assignment, even the same
set of tags would have the badges and the column ordered differently for each item, and one could not
read from a glance at the list that they are in the same state.

### The tag's own icon color

While the 3 above show "the tags **attached** to an item", the **row / node that represents a tag
itself** (`tag://{id}`) is shown with the price-tag SVG (res 116) **baked in that tag's color**
(#1771). It is the same as Finder / Files showing the tags in the sidebar as colored dots, and
**the color is a cue precisely in the scene where you choose a tag** (you look for it by color before
the name).

There are 2 targets — the children of the "Tags" section of the tree, and the rows of the list that
opened `tag://`. **Both decide the color by the same rule**: `presentation::utils::section_listing_icon`
is the only point that returns "which picture in which color", and the 2 entries of the tree (initial
construction and rebuild) and the application of the list go through it. If the decision were split,
on the day one color is added to the tags the tree and the list would show different pictures.

The color is looked up from the **same table as the badges** (`DEFAULT_COLORS` of `tag_badges`). If
it were held separately, the color of the dot on a row and of the icon would drift apart.

The baked variants are cached not by res_id but by the **pair of resource and color**
(`ItemListView::custom_icon_from_svg(res_id, tint)`). If the color were passed only to the
generation API and the key were left as res_id, the 2nd color would hit the cache of the 1st and
**different tags would get the same picture**.

**Rebake when the theme changes.** The badge dots are drawn by the decorator reading the shared color
table, so a redraw alone is enough, but the icon is an already registered iIcon and is not replaced
even if the color table is rebuilt. The entry for rebaking is placed in one place,
`LayoutController::apply_theme_all` — because changes of the theme, the accent, high contrast and the
settings all gather there. A commit that changes **only the color** of a tag also passes through the
tree side's early return "do not rebuild if the order is the same", so only the icons are reapplied
there.

**No color is shown on the tab (`tag://{id}`).** The entry for obtaining a tab icon
(`icon_helper::get_tab_icon`) accepts only a single `VirtualPath` and cannot reach the color table,
and moreover the tab name already says "which tag" as `Tag: In progress`.

### Conditions for not showing

**What stops during high-contrast display is only the "colored dot".** The tag names, the "Tags"
column, the info chip and the assign / remove menu remain. The purpose is not to mix in custom colors
(the same decision as #905 / #865 / #479), not to stop the feature — if this were folded into a single
flag, only high-contrast users would also lose the non-color cue (the tag name) and could neither
assign nor manage.

`[tags] enabled = false` (the default is true) is the user's own explicit opt-out, so this one stops
the badges, the column and the menu entirely. The assignments themselves do not vanish, so if it is
turned back on they appear as they were.

There are therefore 2 axes:

| Axis | What it decides | In high contrast |
| --- | --- | --- |
| `TagState::is_active` (the setting) | Menu, column values, chip | Does not drop |
| Whether the color table is non-empty | The colored dot at the icon corner / the tag's own icon color (#1771) | Drops |

In high contrast, the tag nodes and the rows of `tag://` also go back to the **plain price-tag icon**
(only the color is stopped, and neither the nodes nor the names are removed).

The badge and column values are both filled in by the same decorator from the same table, so the
mismatch "the badge appears but the column is empty" does not occur (the column alone remaining when
colors cannot be drawn is the intended behavior, as above).

## Assigning / removing

Right-click an item → the "Tags" submenu. The registered tags are listed, and **only the tags that
are attached to all of the selection** are checked.

The meaning of the toggle is "remove if attached to all, otherwise attach to all". From a state where
only some are attached, it **tilts toward attaching** — if it tilted toward removing, pressing to
attach would attach nothing and would even remove what was already attached. The menu's check uses
the same decision, so the visible state and the result of pressing agree.

It is not shown for items in the Recycle Bin (they are meant to go back to their original place, and
a tag attached to the current path would not remain after restoration).

The menu IDs are a dynamic band (`TAG_CMD_FIRST` = `0x3000`, 1024 slots). The index of the order is
carried in the id, and the receiving side looks up the same order with the same function
(`TagController::tags`) (the same manner as the template of #884 and the user commands of #867).

The band used to be 64 slots, and tags from the 65th onward were silently not listed. A temporary tag
(#1769) always comes at the end in creation order, so when the limit is hit, you **can no longer
attach or remove from the working set you just created** (#2251). It now lists up to 1024 slots (the
popup scrolls when it exceeds the work area), and for what still overflows, it shows "{ $count } more
not shown" at the end as a disabled item. Tags that overflow beyond 1024 (including a temporary tag
that comes at the end) cannot be attached or removed from the menu and the quick assignment — the
entry in that case is drag and drop onto a tag node of the "Tags" section of the tree (below; it
does not use the band, so there is no limit), and removing is done with "Remove All Tags" (they cannot
be removed individually). 1024 is set as a limit that is not realistically reached as a number of
tags made by hand. What is listed is always **from the head** of the order, and the order is not
changed (to preserve the convention of carrying the index in the id and the selection index of the
management dialog). The single place that stacks the tag items, common to the submenu and the quick
assignment popup, is `TagController::add_tag_items`.

### Drag and drop onto a tag node in the tree (#1770)

Dragging and dropping an item onto a tag node (`tag://{id}`) listed in the "Tags" section of the tree
assigns that tag (the same behavior as Files' "drop onto a tag in the sidebar"). The assignment is
the same **attach-only** operation as the right-click "Tags" submenu and the quick assignment popup,
not a toggle — dropping an item that is already attached does not remove it. There is neither a
confirmation dialog nor history (Undo), and if there is even one change, the same cleanup as the
right-click assignment runs (saving `tags.toml`, redrawing the badges, and following in the
cross-aggregation view and the tree).

The identity key of the assigned target is derived from the **value before it is dropped to the FS
boundary form** (`TagController::drag_source_keys`). For a selection in the list it is
`selected_targets` (`item_identity_key`), the same as the right-click "Tags"; for a node of the tree,
`location_identity_key` from the `VirtualPath` in `item_map` (the same as the in-place rename of
#1050). For external drags (`CF_HDROP` from Explorer or similar, or an OLE drag originating from the
own instance), it is the canonical URL of the dropped local path itself
(`tag_follow::source_keys(None, …)`). All of them go through the rule of
["Navigable location" and "identity" are different things](#navigable-location-and-identity-are-different-things).

**It is not derived from the transfer's item list (`TransferSource::path`).** That is the FS boundary
form, and for a Google Drive / Box node of the tree it is only the trailing ID, and for a row of a
connection file system in a cross-aggregation list (`tag://{id}` / `pinned://`) it becomes
`/home/alice/a.txt` and loses its scheme. If `identity_key_of` is looked up from there, it attaches to
a key like `file:///…` that nobody points to, and the drop is accepted but appears neither on the
badge nor in the aggregation view (PR#2068 review P2). In an ordinary local list the boundary form
and the canonical form coincide, so one cannot notice if looking only there. For the same reason, the
frozen source of spring navigation (#902) is not re-derived from `sources` but holds the **keys
themselves** (`FrozenDragSource::tag_keys`).

A place where not a single key can be derived (an item in the Recycle Bin, for example) naturally
falls out without an explicit guard, and dropping onto a tag ID with no definition does nothing.

The allowed/not-allowed cursor of the drop is always **Link** (the link picture) and is decided only
by whether at least one key can be derived. It is neither copy nor move, so the Ctrl / Shift
modifier keys are not looked at, and it does not pass through the transfer gatekeeper
(`evaluate_drop`) either. **The drag source's `dwOKEffects` needs link** — OLE masks the drop
target's answer by the source's permission, so without it the result is NONE = the not-allowed
cursor. The local `CF_HDROP` (`drag_source.rs`) includes it from the start, and it was added to the
virtual drag for clouds / archives (`virtual_data_object::ok_effects`) as well. Link is not counted
as a move in the decision to delete the source, so even if an external drop target chooses link the
source is not deleted.

The section's heading row (`tag://` itself) is not made a destination because it is not decided
which tag to attach to. Even on the route where dragging with the right button shows the drop-time
menu (copy / move / create shortcut), if the destination is a tag node the menu is not shown and it
assigns directly.

Out of scope: the tag rows listed when `tag://` is opened in a list pane (those under the section
heading are not made destinations), and a drop onto a `tag://{id}` tab on the tab strip (rejected as
before, as a synthetic view). For details, see
[treeview.md, dropping onto a tag node](treeview.md#dropping-onto-a-tag-node-assigns-the-tag-1770).

### Tag chips on the details tab (#1507)

The details tab of the preview pane lines up the tags of the shown target (the cursor row, or all the
marks if there are 2 or more marks) as chips. When there are several, **only the tags attached to all
of them**. Clicking a chip moves the active pane to that tag's aggregation (`tag://{id}`) (the same
`navigate_to_path` as the "Tags" section of the tree), and "×" removes **only the manual assignment**
from all of the target. "×" is shown only when it is the same decision as the menu's check
(`menu_state_for` is checked and pressable), and is not shown for a tag that only a rule hands out.
"+" opens the quick assignment popup (below) at the position of "+".

**When there is 1 mark and the cursor is on a different row, the tag section is not shown.** The details
tab shows the cursor row, but the target of the popup (`selected_targets`) is the marked row, so the
row being shown and the row being operated on disagree. The follow-up after attaching / removing is
in one place at the end of `refresh_tag_views` (every call of `persist_and_refresh` goes through it).

This section keeps what the chips mean in terms of tags. The full list of targets, the chip layout
(wrapping, cut-off rows, "+" always kept), the keyboard operation (#2611: `←` `→` `Home` `End`
`Enter` `Delete`) and the focus frame are in the [details pane specification](info_pane.md#7-tag-section);
the MSAA exposure (#2612) is in [Accessibility](../../development/accessibility.md).

### Quick assignment from the keyboard (#1410)

There are 2 places where tags are listed — the right-click "Tags" submenu and the **quick assignment
popup** that the command `tag-items` opens. The contents are the same, and the only differences are
how it is opened and whether "Remove All Tags" is placed at the end.

**The labels of the first 9 get number-key accelerators (`&1` to `&9`)** (both get them. The tag
label is built in one place, `TagController::menu_label`, and the numbering and the way `&` is escaped
are held by `menu_builder::numbered_label`, **common to the dynamically listed popups** — they are
lined up by the same convention as the Open With selection menu, #1919). The self-made popup draws
with `DT_HIDEPREFIX`, so the `&` does not appear on the screen and only the number is visible, as in
"`1 In progress`". If the accelerator is unique, `popup_menu` commits and closes at the moment of
pressing, so **a single keystroke decides the assignment / removal**.

- **No numbers are given from the 10th onward.** For `10`, the 1st keystroke cannot be told apart from
  `1`, and it would compete with the 1st item. The accelerator of an item without a number falls to
  the **first character of the name**, as is the default for text that has no `&` (`layout::mnemonic`).
- **An `&` in a tag name is escaped to `&&`.** If it is not escaped, part of the name disappears from
  the screen (`A&B` → `AB`), and the vanished character steals the accelerator of that item. For a
  numbered item, what `mnemonic` reads is the **first** `&`, so the number becomes invalid. The name is
  given by the user, so `&` can perfectly well appear in it.

The popup **returns the chosen id as it is to `WM_COMMAND` as a tag-band id**
(`popup_host::forward_as_command`). Passing a band that carries an order index to `WM_COMMAND` is the
form that #1440 forbade, but that does not hold here: that concerns user commands (#867), whose
**receiving side re-reads the settings**, whereas what the receiving side here looks up is the same
in-memory tag list. It also matters that the forwarding is a synchronous send, and not a single message
gets in between closing and being handled.

**There is no default key** (principle 1 of #1379, "do not hand out a key just because it is free").
If you write `tag-items` in `[keybindings]`, it can be assigned to any chord you like.

### Remove All Tags (#1410)

Drops the tags attached to the selected items in one go (`clear-tags`). It is a one-shot operation
in place of repeating the individual toggles, and the target is exactly the same as the toggle of the
tag band: "the active pane's selection".

**No confirmation is inserted and nothing is put in the history.** Like attaching / removing, it is
an edit of tag assignment itself, and repeating the same operation attaches them again.
[Sweeping missing assignments](#sweeping-missing-assignments) inserts a confirmation because what
would be dropped is not visible on the screen, whereas here the selection itself is the target.

Enabled / disabled is decided by "whether any one of the selection has a tag attached", and **the
popup and the right-click submenu go through the same function** (`TagController::add_clear_item`). If
the decision were written in 2 places, a state where only one side can be pressed would arise.

### Do not drop silently from a place where it can be pressed

The right-click submenu **does not appear** unless its conditions are met, so no reason is needed. On
the other hand, the command palette and `[keybindings]` can launch it at any time, so if nothing
happens it looks like a "key that does not work". `tag-items` / `clear-tags` return the following 3
by toast.

| Condition | Reason |
| --- | --- |
| `[tags] enabled = false` | The user's own opt-out ([conditions for not showing](#conditions-for-not-showing)) |
| Inside the Recycle Bin | A tag attached to the current path would not remain after restoration |
| No selection / a place where no identity key can be built | What to attach to is not decided |

`new-temporary-tag` ([temporary tags](#temporary-tags-1769)) also returns the same 3 with the same
wording.

## Temporary tags (#1769)

A **disposable working set** that spans multiple folders. When it was decided in #1353 not to make
`list://`, the container for a static set of entries was unified into `tag://`. What remained after
that is the handling of the "leave no remnants" lifetime, which is this, and the container (the
assignment table, the aggregation of `tag://{id}` and the tree node) uses exactly the same thing as
ordinary tags.

| Point | Decision |
| --- | --- |
| Persistence | **Not written to `tags.toml`** (memory only). All of the definition, the assignments and the auto-tagging rules that point to that tag |
| Discarding | Disappears at **process exit** (nothing needs to be done since it is not written). To remove it midway, use "Delete" in the management dialog |
| Creation | The command `new-temporary-tag` (groups the selected items into a new temporary tag) and the "Temporary" checkbox of the management dialog |
| Presentation | Mixed with ordinary tags; on the surfaces that show it as a place or a choice, " (temporary)" is added to the name |

### There is one gate that excludes it from saving

The only production route that writes `tags.toml` is `repo.save(&store.snapshot())` of
`TagController::persist_and_refresh`, so **`TagManager::snapshot()` itself returns the "form for
saving" with the temporary tags removed**. It drops the definitions of temporary tags, removes that ID
from each key of the assignment table (dropping keys that became empty), and also removes the rules
that point to that tag. The caller is not aware of whether a tag is temporary.

**The numbering counter (`next_id`) is not removed.** If the number a temporary tag used (e.g. `t7`)
were not written out, an ordinary tag created after the next startup would reuse the same number, and
the `tag://t7` left in tabs, history and bookmarks would point to an unrelated tag (the same reason as
[ID numbers are never reused](#id-numbers-are-never-reused)). The reason for also going through
`persist_and_refresh` when a temporary tag is created is to save this counter (and to follow in the
tree and the aggregation view).

The form "write it and then discard it at startup" is not adopted, to avoid remnants staying in the
file when it crashes. In resident mode (#1441) it remains as long as the process lives — "exit" means
the end of the process, not storing in the tray.

### Creation

`new-temporary-tag` (aliases `temp-tag` / `work-set`) attaches the active pane's selected items to a
new temporary tag and reports the name and the count by toast. The entries are the right-click "Tags"
submenu, "Group into New Temporary Tag" of the quick assignment popup, the command palette and
`[keybindings]`, and all of them merge into the same `IDM_TAGS_NEW_TEMPORARY` →
`TagController::handle_new_temporary_tag`. The enabled state of the menu item goes through
`TagController::add_temporary_item` for both menus. **There is no default key** (principle 1 of #1379).

- **The name is numbered automatically** (`Work set 1`, `Work set 2` …). The number is an in-process
  counter and is not persisted. Being able to create it with a single keystroke takes priority, so the
  name is not asked (renaming can be done in the management dialog).
- **The color is fixed to gray.** The color is an attribute the user chooses, so it is not used as a
  cue for whether a tag is temporary.
- If not a single identity key can be built from the selection, nothing is created (the number is not
  consumed either).

The "Temporary (discarded on exit)" checkbox of the management dialog doubles as the specification at
creation and a **switch**. Unchecking an existing temporary tag and pressing "Update" **promotes** it to
an ordinary tag, and it goes into `tags.toml` from the next save (so you need not recreate it when you
decide to keep a working set). The reverse direction (**demoting** ordinary → temporary) can be done by
the same operation, but this one inserts a confirmation — the moment it is demoted, that tag and its
assignments vanish from `tags.toml` and are discarded when the application exits. It cannot be undone,
the same as deletion, so the number of assignments is put in the text for the confirmation
(`confirm_demote`). The confirmation is taken before any change, including the name and the color, and
if the answer is "No", that whole "Update" is canceled and the input fields are returned to the current
values (if only part were reflected, the rest of the canceled operation would be saved when closing).

### Presentation

It cannot be told apart by color (the user chooses it, as in #1317), so **" (temporary)" is added to
the name**. It is added only on the surfaces that show the tag **as a place or a choice**, and the
assembly has `tag_aggregate_filesystem::tag_label` as the single source.

| Surface | Display |
| --- | --- |
| The "Tags" section of the tree and the `tag://` listing (`build_tag_children`) | `Work set 1 (temporary)` |
| Tab and breadcrumb (via `tag_display_name`) | Same as above (the tab is `Tag: Work set 1 (temporary)`) |
| The right-click "Tags" submenu and the quick assignment popup | Same as above |
| The list of the management dialog and the auto-tagging rules dialog | Same as above |
| Item side (badge, "Tags" column, info chip) and `tag:` search | The plain name (`Work set 1`) |

It is not added on the item side because a suffix repeated in a place where many are lined up on one
row is hard to read. The matching of `tag:` is done by name, so mixing in a display suffix would make
it stop matching.

The order is kept as creation order, mixed with ordinary tags. If only temporary tags were moved to the
end, the "creation order" that the menu's order index (`TAG_CMD_FIRST + index`) and the management
dialog's selection index presuppose would break.

On importing settings (the reload in `layout_controller.rs` replaces the whole content of `tags.toml`
with `load_state`), the temporary tags also vanish together. Temporary tags exist only in memory, and
the import is an operation that replaces the whole of the definitions, assignments and rules with the
original, so there is no room to exclude them.

### Out of scope

If the tabs and history that had a discarded temporary tag open are restored at the next startup, they
become an empty listing with the ID name (`t7`). It is the same behavior as when an ordinary tag is
deleted (the ID fallback of `tag_display_name`), and since numbers are not reused, it never points to a
different tag.

## Managing tags

"Tags" submenu → "Manage Tags...". It performs creation, renaming, color change and deletion.

Deletion **also drops all the assignments** of that tag, so it inserts a confirmation and puts the
number of attached items in the text (the judgment differs between deleting a tag with 0 items and
removing it from 50). If the assignments were left, IDs with no referent would keep piling up in
`tags.toml`, and the display side skips them, so there is no chance to notice the remnants.

## Auto-tagging rules (#1455)

Adds the same tag as one attached by hand **on the spot** to items that match a name pattern or a
condition. It corresponds to DOpus's Label Assignments (survey #1338). It is edited from the "Tags"
submenu → "Auto-Tagging Rules...".

A rule has 4 parts: **the tag to hand out, the condition, the location and enabled**. They are
evaluated in definition order, and multiple tags can be layered.

### Not written to the assignment table

The tags a rule hands out are a **derived value computed at every evaluation** and never appear in
`[assignments]`. There are 3 reasons for not adopting materialization (the form that writes into the
assignment table at the time of a match):

- **The only firing point is enumeration.** Merely looking once at a folder on a NAS or in the cloud
  would write thousands of rows of assignments, and `tags.toml` would grow without bound.
- **It becomes stale the moment the rule is fixed.** Written assignments do not follow a change of the
  condition, so a separate settlement pass would be needed to go around deleting "what was attached by
  the previous condition". If derived, it always matches the current condition, and it disappears
  cleanly the moment it is stopped with `enabled = false`.
- **Following and sweeping get drawn in.** [Following](#following-moves--renames-1319) duplicates the
  assignments to the copy destination as well, and [sweeping](#sweeping-missing-assignments) scans the
  assignment table. If rule-derived ones were mixed in, the tag would be burned into a copy destination
  that falls outside the condition.

**In exchange, rule-derived items do not appear in the [cross-aggregation view](#cross-aggregation-view-tag-1318).**
The supplier of the aggregation is the assignment table, and a rule has no starting point of "where to
scan to find the matching items" (the only way would be to sweep over every drive and every cloud).
On the other hand, the [`tag:` search](#address-bar-integration-tag-1319) works because it evaluates
each item as it walks.

### The condition is the search token grammar

It holds a `SearchQuery` as it is (#650 / #800 / #941). Since no grammar of its own is built, the
`type:image` and `after:2026-01-01` learned in search can be written as they are. #1356 added `size:` /
`before:` / `attr:` (the rule side did nothing and followed).

However, **tokens whose evaluation needs I/O or a scan are dropped at editing time** (the fact that
they were dropped is conveyed by a warning). The decoration of a row runs for each visible row and at
each redraw, so it cannot read the contents or count what is underneath there:

| Dropped | Reason |
| --- | --- |
| `content:` | The contents of the file would be read every time a row is drawn |
| `empty:` | A recursive scan underneath is needed |
| `tag:` | If a rule refers to a tag, the evaluation of the rule would call the evaluation of the rule, making a cycle |
| `in:` `exclude:` | The starting point and exclusion of a scan have meaning only for search (the module doc of `tag_rule.rs`) |

**Metadata conditions (`width:` / `taken:` / `artist:`, etc.) are not dropped (#2578).** The value is
not read when drawing the row; instead the **scanned value** (`SortKey.metadata`) that the list model
loaded by a full scan (`MetadataScanJob`) is received by `RowDecorator::decorate_with_metadata` and
evaluated (unscanned or no value means no match). The scan is counted as demand of
`MetadataSortController::ensure_metadata_scan` while there is a rule with a metadata condition, and
when the demand is only from rules, it reads **only the files whose tags could change if the value
were read** — those that enter the rule's location and also pass the cheap conditions other than
metadata (name, kind, date, etc.) (`TagState::metadata_rules_apply_to`, decided by the same
`scope_witness` and `matches_ignoring_metadata` as the evaluation). If there is no such file in the
list, it is treated the same as no demand, and an in-flight scan is also canceled. On completion of a
scan, the list is redrawn even when the order does not change. Editing a rule (`persist_and_refresh`,
all tabs) and applying the theme / settings that decide whether the tag feature is enabled
(`LayoutController::ensure_tag_rule_scans`. Because the enumeration of a tab restored at startup
completes before this) are also entries to the scan.

`TagRuleSet::tags_for` receives the value through a lazy provider, and **only for the rules that passed
the location, the name and the other conditions**, it pulls at most once per call. The provider differs
by route: the list's badges, the "Tags" column, the tag menu and the details tab use the scanned values
of the list model (`Pane::get_selected_file_items_with_metadata`), and the `tag:` of search reads from
the file on the spot by the same rule as the search's metadata conditions, so that it does not disagree
with the badges. That rule-derived items do not appear in the cross-aggregation view holds for
metadata conditions too.

**A rule with neither a condition nor a location is not accepted.** That is a specification that
matches every item, and the moment it is saved the list becomes a single color. A rule with only a
location (`under` alone) is a meaningful specification, "everything under here gets this tag", so this
one is let through.

### Is the name a regular expression, a wildcard or a substring

The name condition goes into `term`, and the matching is delegated to **the same `NameMatcher` as the
quick filter (#642 / #859 / #1444) and the bulk mark by pattern (#860)**. Written as `m/…/` it is a
regular expression (#1444. Substring match is the default, case is ignored, and `(?-i)` makes it
case-sensitive); otherwise, if it contains `*` / `?` it is a whole-match wildcard mask; if neither, a
substring match; and a `;` separator is OR — **the way of reading is not reimplemented on the rule
side**.

In particular, **square brackets alone do not tip it into a mask**. `NameMatcher` limits the mark for
the mode switch to `*` / `?` because, if input like `[2024]report` were arbitrarily read as a character
set, files with such names could no longer be found by substring match, and if only the rule added
marks, the same string would mean different things in the filter and in the rule.

**The `term` of search is also read by the same `NameMatcher` since #2217** (what
`SearchQuery::matcher` delegates to). `*` / `?` cannot be placed in a Windows file name, so the
meaning of the existing search does not change on a local base, and the circumstance that "marking
`*.bak`" is the main use of rules applies to search as it is.

### Limiting the location

`under` targets only the **descendants** (including itself) of that canonical URL. The decision is the
same `is_key_at_or_under` as following, and it **adds a separator** — without adding it, `C:\work2`
would look like a descendant of `C:\work`, and the rule would take effect on the neighboring folder
too.

### The material for the decision is not the identity key but the "ancestor witness"

What it is compared with is **not** the identity key of the assignment table (`item_identity_key`).
[The two are different things](#navigable-location-and-identity-are-different-things), and for clouds
with flat IDs (Google Drive / Box) the identity key becomes **the item's own opaque ID**
(`gdrive://abc123`) = a form with no ancestors. If you walk the ancestors with that, **a rule with a
limited location matches neither the direct items nor the descendants**.

So `scope_witness` (`item_location.rs`) decides in one place "a location of which one can say the item
is certainly under it":

| Listing | Witness | Reason |
| --- | --- | --- |
| An ordinary folder (including cloud) | The item's location (`item_canonical_url`) | It chains the ancestors and the display name, so it can be walked |
| **Search based on a cloud with flat IDs** | **The item's location built from the location the enumeration carried** | The ancestors cannot be restored from the row (below) |
| Search based on a hierarchical path | The item's location | The row's location is complete |
| Flat-ID rows of cross-aggregation / Pinned | **None** (`None`) | There is no base, and the row's value is an opaque ID |

**The ancestors cannot be built from the row of a search result alone.** Building the location from the
row goes through `sibling_from_fs_path`, and for a cloud with flat IDs it falls to
`from_string("gdrive://{id}")` there — because the row's `path` has no ancestors.

So **the recursive enumeration carries the "route it descended" into the result** (#1947).
`RelativeLocation` holds, apart from the segment sequence (the chain of names), the **canonical
location** of the folder it sits in. A chain of names alone cannot express the `id:name` pair that
GDrive's canonical URL requires, and one value is made per folder and shared by `Arc` (the per-item
cost does not increase). A level whose location is `None` (= the location is the starting point
itself) is built from the base.

**The form of passing a `VirtualPath` only through `walk` was not adopted.** The narrowing by `tag:`
would become exact, but what the badge decorator holds is only the search location and the row, and it
cannot build the exact location, so the reverse of the [mismatch](#division-of-judgment) "it appears in
`tag:` yet the badge is not attached" would be born. If only one side is fixed, the very property that
both go through the same entry is broken. The value placed on the location remains in the `FileItem`,
so the 3 routes of narrowing, badges and the right-click menu read the same material.

**When it could not be carried, it is represented by the base** (the conventional way of tilting). What
actually falls to this is **only a Box response lacking `path_collection`**. On the scan (`walk`) side,
every base that comes now can derive a location (only absolute local paths and clouds; the Recycle Bin
is taken over only by server-side search and does not fall to the scan), so it is not passed at present,
but it is kept as an arm so as **not to make a false location** when a base that has no derivation comes
in the future. All the items returned by the recursive enumeration are under the base, so if the base is
under the limit, all the items are too. Conversely, if the base is not under the limit, items that
could match are dropped when the limit is deeper, but that is the same way of tilting as [excluding what
cannot be confirmed](#division-of-judgment) in the modified date, and is safer than over-attaching.
The point is **not to let "could not derive" masquerade as "directly under the base"**; tilting toward
that, in turn, lies that it is inside the limit (over-attachment).

What falls to the case with no witness (`None`) is **only a rule with a location**. A rule with no
location works as usual — if this were made "match everything", a tag that was supposed to be limited
would spread to unrelated places.

#### Regressions are pinned through the producer

The case "the search base is above `under`, and only the result items are under `under`" is bound by the
route **producer (the location of `walk`) → `TagCondition`**. In the form that passes a hand-built
hierarchical location directly to `TagRuleSet`, it would pass even if the enumeration forgot to put the
location on (that was actually missed in the PR of #1455).

That is, a rule takes **both the identity and the witness** as material (this is why `TagStore::tags_for_item`
has 3 arguments) — the identity key looks up manual assignments, the witness limits the location, and
the item gives the kind and the modified date.

This is **the only identity key that the user types by hand**, so converting it to a canonical URL is
not enough. Lacking either produces a rule that looks correct in the list and in `tags.toml` yet matches
not a single item, with a cause that cannot be read from the screen:

- **Pass it through `normalize()`.** A trailing separator (`C:\work\` → `file:///C:/work/`) and slash
  separators (`C:/work` → `file:///C%3A%2Fwork`) become different strings under a plain conversion.
  Both occur normally when pasting from Explorer.
- **Drop one trailing `/`.** The canonical URL of a drive root (`C:\`) is `file:///C:/`, and with the
  decision "prefix match and the next character is `/`" a child (`file:///C:/a.txt`) **is always
  missed** — a rule targeting a whole drive would never fire. Dropping it to `file:///C:` lets it ride
  on the decision that adds a separator as it is.

**Case is not folded.** `is_key_at_or_under` is a byte comparison, and the keys of the assignment table
also keep the spelling of the route the list walked as it is (nowhere in the application is there
processing that aligns the drive letter). Aligning it only here would newly fail to match for a list
being walked in lowercase.

### Dividing the work with attaching / removing

What attaching / removing can move is **only manual assignments**, and the tags a rule hands out are not
in the assignment table, so there is no way to remove them. So the menu shows an item for which
"pressing would not change what is visible" as a **checked disabled item**:

| State of the selection | Check | Can it be pressed |
| --- | --- | --- |
| Attached to only some | × | ○ (tilts toward attaching) |
| Attached manually to all (no rule applies) | ○ | ○ (it comes off) |
| Only items where manual and rule **overlap** | ○ | **×** (removing would not change the display) |
| All of them are rule-derived only | ○ | **×** (same as above) |
| Even one manual assignment that no rule applies to is mixed in | ○ | ○ (that item's display changes) |

The check looks at the **effective assignment** (manual ∪ rule) because, if the badge is shown but the
menu is blank, it disagrees with what is visible. The decision of whether the toggle tilts toward
removing is also made by the same effective assignment — if decided by manual assignment alone, a check
would be shown, yet pressing would tilt toward "attaching" and nothing would change.

Whether it can be pressed is decided by "whether pressing **changes what is visible**". There are only 2
results of pressing: if attached to all, remove the manual assignment; otherwise attach to all. The
former changes the display only when there is a target that "is attached manually and is not handed out
by a rule". **If it could be pressed when there are only overlapping targets, the appearance would not
change at all while only the manual assignment disappeared, and from then on that tag would be
rule-derived only and could not be restored from the menu** (it would also silently come off the
cross-aggregation view).

"Remove All Tags" drops only manual assignments, and its enabled decision also counts only manual
assignments. This is the way out when you want to drop overlapping manual assignments. If you want to
stop a rule, the proper way is to fix the rule, and if a per-item operation could override the
condition, it could no longer be traced which one is in effect.

### Deleting a tag also deletes its rules

Rules that point to a deleted tag are dropped both on [deletion](#managing-tags) and on loading. Numbers
are not reused, so even if left they would never take effect again (the same decision as not leaving IDs
with no referent in the assignment table).

### Where to re-enumerate on a change

Changing a rule changes how many rows look at once. There are 3 places to make follow, and all of them
are synthetic views where file watching does not work:

| Place | Why it is needed |
| --- | --- |
| The pane that has `tag://` / `tag://{id}` open | The set of rows changes by manual assignments increasing or decreasing (since #1318) |
| **Search results that have a `tag:` condition** (`search://…&tag=…`) | The match decision of `tag:` is made at **enumeration time** of `SearchFileSystem`, so redrawing does not swap the rows |
| The "Tags" section of the tree | Increases and decreases of definitions become children as they are |

If the search results are dropped, the open `tag:cleanup` does not show newly matching items, and items
that came off remain. A rule change causes this on many rows at once, so it is visible, but **the same
happens with manual attaching / removing** (both go through the same `persist_and_refresh`).

A search with no tag condition (`search://…?q=report`) is out of scope. The set of rows does not change
by attaching / removing, so re-enumeration would be only a useless scan — if a large subtree is open, it
would freeze at every attach / remove.

### Preprocessing is done only once

The compilation of the regular expression is done only once when the rules are replaced and is held
(`TagRuleSet`). The decoration of a row runs for each visible row and at each redraw, so building it each
time would compile at every scroll. The decorator's early exit (if there is not a single assignment, it
leaves before building the canonical URL) **also counts the rules** — a tag appears from a rule alone
even with 0 assignments, so leaving by looking only at assignments would make the rules take no effect
at all.

## Following moves / renames (#1319)

The target of a tag assignment is a canonical URL, so moving the entity changes the key. Without
following, it becomes "I tidied up and all the tags came off", and the very motivation for attaching
tags is lost.

### Settled by the results

Following is **assembled at submission (`TagFollowPlan`) and applied at completion by matching it with
the results**. This is because the material for the two ends exists only at separate points in time, and
one side alone does not hold:

- **The source key can be derived only at submission, and only from the value before it is dropped to
  the boundary form.** What the completion notification returns is the FS boundary path
  (`/home/alice/a.txt`), and from it the canonical URL (`sftp://host/home/alice/a.txt`) cannot be
  restored.
- **The destination is settled only at completion.** Both the resolution of a unique name
  (`a (2).txt`) and partial failure happen on the worker side. If the submitted list were trusted as it
  is, the tag would move to a destination that was not created (the same type as #1079 / #935 / #1427).

The source key is settled by `selection_transfer_sources`, which builds the transfer's item list
(`TransferSource::path`), into the table of `(boundary path → key)` (`TagSourceKeys`) with
`TagController::transfer_tag_keys` from **the row's value before it is dropped to the boundary form /
the tree's `VirtualPath`**, and it is carried into the plan as it is (#2069). The rule is the same 2
branches as [drag and drop onto a tag node in the tree](#drag-and-drop-onto-a-tag-node-in-the-tree-1770)
— `item_identity_key` for the list and `location_identity_key` for the tree. The table is carried across
posting (destination input, delete confirmation, bookmark listing) and freezing (spring navigation,
virtual copy to the clipboard).

**It must not be re-derived from the boundary path and the list's current location.** A row of a
cross-aggregation list (`tag://{id}` / `pinned://`), once dropped to the boundary form, becomes
`/home/alice/a.txt` for a connection file system and only the trailing ID for Google Drive / Box, and
the Google Drive / Box nodes of the tree are also only the trailing ID. Looking up from there gives a key
like `file:///…` that nobody points to, and **the tag silently comes off the item after the move** (for
a copy it is not attached to the destination, and for a permanent deletion the old assignment remains
until sweeping). In an ordinary local list the boundary form and the canonical form coincide, so one
cannot notice if looking only there (an existing defect found in the review of #1770).

**The key of the table is the pair `(source FS, boundary path)`** (#2073). With the boundary path alone,
when **the same path of different connection targets** (`sftp://host-a/home/a.txt` and
`sftp://host-b/home/a.txt` are both `/home/a.txt`) is selected at the same time in a cross-aggregation
list, the items cannot be told apart, and if they are mixed up, in a move the tag of one is attached to
both destinations, and in a permanent deletion the assignment of the other remains (at the time of #2069,
colliding items were handled by tilting toward not following either). The identity of an item is the
**instance of the source FS**, the same unit the job bundles by (`is_same_filesystem`), and the
completion results carry the same FS by `TransferUndoInfo::item_src_fs` / `deleted_src_fs` (the same
order and count as `items` / `deleted_paths`). `TagFollowPlan::resolve` treats results whose 2 columns
differ in length as **entirely out of scope** — silently truncating with `zip` would break only what is
below that point. The Undo foundation tilts operations across multiple FSes to `Opaque`
(`PendingTransfer::src_fs` / `PendingDelete::fs` are `None`), so only tag following reads this column.

The children of a descent (`Descend::Flatten` / `Lift`) build the source key from
`TransferUndoInfo::descended_placements` (keyed by the child's boundary path), so children with the same
path from different connection targets are overwritten into one. Even so, the derived key is correct —
the content of `DescendedPlacement` is decided only from the structure of the boundary path and the
container before the descent (a cross-aggregation is always `Flat`), so the same path gives the same
content, and if `top_src` is looked up from the table by **the results' source FS**, it becomes a
per-host child key.

Only lists where the row's value is not dropped (extracting and duplicating from an archive) and local
physical paths that do not go through the application's list (external drop, `CF_HDROP`, retry from the
completion list) are built, as before, with `tag_follow::source_keys`. Single / batch rename was moved in
#2114 to the side that drops to the boundary form (`transfer_tag_keys`) — because rows of a
cross-aggregation list became renameable, and the row's value and the path handed to the FS became
different things. The key is settled at the moment of pressing and carried in the dialog's posting
(`ModalDialogKind::RenameItem` / `BatchRename`). A retry does not inherit the original transfer's table
(the leaves after a descent are not in the table), so it does not follow for sources of connection file
systems / flat IDs (a known remaining item).

The plan is registered at the **merge point of the verbs** (`submit_transfer` /
`submit_single_rename` / `open_batch_rename_dialog` / `submit_delete` / the submission of a duplicate),
and the application is in one place, the merge point of completion
(`UndoController::handle_completion`).

### The reverse direction is not re-derived

The submission routes of Undo / Redo (`submit_reverse` / `submit_forward`) **do not pass** the forward
merge point. If the derivation of the reverse direction were written once more, omissions would recur by
the number of routes. Instead, the pair actually moved in the forward direction is put on one step of the
history (`HistoryEntry`) as `TagKeyChange`, and Undo only applies `TagKeyChange::revert()` — the reverse
application needs no knowledge of the FS shape.

`revert()` is a total function: the reverse of `Moved` is a `Moved` with the direction swapped, the
reverse of `Copied` is `Forgotten`, and the reverse of `Forgotten` is `Copied`. The point of this form
is that the Undo side has no branch per kind.

### A folder moves with what is under it

Moving just one folder makes every assignment under it a target. It is a route that occurs more easily
than moving items one by one, and it is the main culprit of "I tidied up and all the tags came off". There
is no need to enumerate the entities; the assignment table is scanned and picked up by prefix
(`is_key_at_or_under`). **A separator is added to the decision** — without adding it, `C:\work2` would
look like a descendant of `C:\work` and would draw in the tags of the neighboring folder. The children of
a cloud with flat IDs (Google Drive / Box) are not under the parent's key and cannot be picked up by
prefix, so the key is built per child from the landings of what is under it that the job noted while
descending (`TransferUndoInfo::descendant_items`) (#2531).

**For an item whose source remains, even a move copies the top and what is under it** (#2543). Items
exported with conversion (Google Docs → `.docx`; a folder that contains a conversion is also `Converted`)
and items that were not removed by the deletion of the source still have an entity at the source. The job
notes them per item in `TransferUndoInfo::retained_sources`, and following assembles the changes of
those items as `Copied`, not `Moved`. The decision is made per item because items that actually
disappeared in the same move are transferred — if tilted by the whole job's `move_source_retained`, the
assignments of items that disappeared would become remnants of the old key. When deleting the source
fails midway, "which ones disappeared" is known from the results of `delete_items_partial`
(`DeleteOutcome::deleted`), so only the items that did not disappear remain.

**Where a folder merges into an existing one, only what arrived gets the tags** (#3446). The existing
folder can hold an unrelated file at the place of a file that did not arrive: one that was gone from the
source, was skipped, or was kept under another name. So the tags follow the pairs of source and landing
that the job noted (`TransferUndoInfo::merged_arrivals`), not the names. This holds for a copy and a move,
for the Redo of both and the Undo of a move, and for a transfer that was cancelled midway, where what arrived before the
cancellation gets its tags (the redo of a copy is the exception: after a cancellation it applies none for
what merged, #3429). A folder that a streaming transfer (between two file systems, or where the server
cannot copy or move by itself) carries and that stops midway, by a failure or a cancellation, is treated
the same way, also where it did not merge: the files that were written completely get the tags, the one
being written does not (#3449). The exception is the same: a cancelled redo of a copy applies none for
such a folder either, merged or not.

**A file that is not at the source gives no tag to the destination** (#3466). Sending a file to the
Recycle Bin keeps its key, so that restoring it brings the tag back, and a file deleted outside the
application leaves its key too. When a folder is copied or duplicated, the job asks the source about each
tagged file below it before the transfer, and the tags of those that are certainly gone are not copied (when
the answer is unknown, the tag is copied). A file restored while the job ran is carried only if its folder had
not been carried yet, so after the transfer the job looks for each of them in the copy itself: the tag is copied
where the file is there, for each copy of a numbered duplicate on its own. The keys at the source are not touched. A copy does not ask where the
keys go by ID (Google Drive, Box, pCloud, MEGA): there only what arrived is followed in the first place. On a connection or a cloud the question is one
round trip per tagged file, before the first byte is carried. A tag left out here is not in the history
either, as for a skipped file: a Redo after the file was restored brings the file without its tag.

A move asks in the same way (#3471). The tag of a file that is certainly gone from the source is not moved
but stays at its key, so that restoring the file from the Recycle Bin brings the tag back, and the destination
shows none. A move within one MEGA account asks too, because the keys below the folder are moved with it there.
NextFiler restores a file from MEGA's Rubbish Bin only while its folder is at the original place, so undoing the
move and then the deletion brings the tag back. A file restored outside the application while the folder is moved
is expected to go to the folder where it is now (its parent is an ID), and then has no tag: this follows from the
choice to keep the key at the source as elsewhere.

A rename asks in the same way, single and in a batch, and so do its Undo and Redo (#3476): the tag of a file that is
certainly gone from the renamed folder stays at its key, because the Recycle Bin restores the file to the old path. **A
change of letter case only is the exception** where the folder that holds the item does not tell names apart by case
(`Photo` to `photo`): the old path leads to the renamed folder, so a restored file is listed there with the new spelling, by
which its tag is looked up, and the tag is moved as before. A rename in Google Drive, Box, pCloud or MEGA moves no key and asks
nothing. If the job is canceled while it asks, nothing is renamed. A tag that the first rename left out is not in the
history, as for a copy and a move: a Redo after the file was restored leaves the tag at the old key. A tag that only
an Undo or a Redo left out stays in the history, and goes along in a later step once the file is back.

In the Redo of a copy that creates the folder anew, a file that has
been deleted from the source since the copy gets no tag at the destination either (#3461): the Redo asks
the source about each tagged file before copying, and leaves out those that are certainly gone (when the
answer is unknown, the tag is kept). This holds also when the Redo brings the folder only in part, because a
file was skipped or failed (#3475). The Redo of a duplicate does the same for the item it creates anew
(#3465). A Redo to MEGA does not ask: it tags only the files that the job noted as arrived (#3468). In
either case, a file that is back at the source for a later Redo gets its tag again. Details are in
[the record of Undo / Redo](../../architecture/undo_redo.md).

The Undo and the Redo of a move ask in the same way about the side they send (#3467). The tag of a file that
is certainly gone from there is not moved but stays at its key, so that restoring the file from the Recycle Bin
brings the tag back, and nothing at the other side shows it. As long as the folder stays in the history (one
that merged into an existing folder does not), the change stays too: a later Undo / Redo, after the file was
restored, takes its tag along. Here the keys that go by ID are asked about too.

**A file renamed by "Keep both" inside a new folder keeps its tag** (#3451). Two items of one transfer
can meet even in a folder created anew: `A.txt` and `a.txt` from SFTP or a ZIP meet on Windows, and one is
kept as `a~1.txt` (a folder too). The job notes those pairs of source and landing
(`TransferUndoInfo::renamed_below`), and the tag goes to the renamed file, not to the other one of the
pair. The Undo of such a move brings the file back under its new name, so the tag follows it there, and
the Redo carries it back the same way.

**A question that takes long is shown** (#3484). When asking about the tagged files takes more than 0.5 seconds, before or
after the transfer or the rename, the progress dialog appears with the number of answers. If the job is canceled while it asks before the
start, nothing is carried or renamed. Details are in [the progress dialog](dialogs/progress.md).

### Handling per operation

| Operation | Follow | Reason |
| --- | --- | --- |
| Move / rename | Re-attach (`Moved`) | The same entity has merely become a different place / a different name |
| Copy / duplicate | Also attach to the copy (`Copied`). The source remains | The same behavior as Finder (xattr) and DOpus (ADS) |
| A move whose source remains (including items exported with conversion / those not removed by the deletion of the source) | **Copy (`Copied`)**. Both the top and what is under it | An entity still exists at the source. If transferred, the tag would be stripped from the entity that remains and attached only to the copy at the destination (#2543) |
| Send to the Recycle Bin | **Do nothing** | The Recycle Bin is a "set aside". It can be restored by Undo or from Explorer |
| Permanent deletion | Drop (`Forgotten`) | There is nowhere to return to. **Only on success** — if the tags of files that remained after a partial failure were also dropped, the entity would exist but only the tag would vanish |

**It does not follow if the destination is a cloud with flat IDs (Google Drive / Box).** The ID cannot
be built from the destination directory and the name, and if mistaken, the tag is attached to a key that
does not exist (it vanishes from the original file and appears nowhere). The actual harm is almost nil —
a move or rename **within** an FS with flat IDs does not change the ID = does not change the key, so
following is not needed in the first place (the very reason P1 chose the ID as the key).

### Sweeping missing assignments

Keys of items that were deleted or moved outside the application cannot be picked up by following. From
the "Tags" submenu → "Sweep Missing Assignments...", assignments whose entity cannot be found are
dropped. It shows the count and confirms before dropping, and it is not put on the history (Undo) (like
attaching / removing, it is an edit of tag assignment itself, not a kind of change to mix into the strict
reverse order of file operations).

**A form that drops automatically at every enumeration is not adopted.** On a disconnected drive or a
cloud that is not signed in, the existence of the entity cannot be confirmed, and reading that as "not
there" would make the tags of that place vanish all at once. For the same reason, **keys whose FS cannot
be resolved are excluded from the target** (the same decision as the aggregation view's enumeration
silently dropping such a key).

Both the resolution from key to FS and the scan of entities (`FileSystem::try_exists`) are done on a
background thread, and the result is received with `AppMessage::TagSweepFinished`. What is taken on the
UI thread is only the list of assignment keys and the resolution entry (`Navigator::location_resolver`,
`LocationFileSystemResolver`). On an unreachable NAS, one item can block for tens of seconds (#881 /
#1192), so running it on the UI thread would freeze the window merely from choosing the sweep. **The
resolution also involves I/O** — the resolution of `archive://` opens the archive, and for a nested
archive it writes the inside out from the parent to a temporary file (#2138. It used to be on the UI
thread side as "resolution involves no I/O").

The resolution is done with `resolve_location_unverified`, which has no existence gatekeeper (#2138).
The ordinary resolution (`resolve_fs` / `resolve_location`) checks "whether that path exists" for
archives and the shell and returns `PathNotFound` if not, so reading that as "cannot be resolved" would
mean **only the keys inside an archive that certainly do not exist are never swept**. The existence of
the entity is checked with a single `try_exists`, and only `Ok(false)` is the target (`Err` = a failure
of the reader, or a key being required, is "unknown", so it is left, #2127 / #2140). Connection types
(SFTP / FTP), REST (Google Drive / Dropbox / Box), Graph (OneDrive / SharePoint), S3 and WebDAV also
override `try_exists` by the same rule (#2139) — of the failures of `stat` / `HEAD` / `get_metadata`,
only `PathNotFound` (404 / `NoSuchKey` / `NoSuchFile`; Dropbox's 409 `path/not_found`; of FTP's 550,
those that match an idiom for absence, and those where the parent's `LIST` could be parsed in every row
and the name is not there; for Google Drive, in the trash = 200 + `trashed: true`, #2165) is `Ok(false)`,
and communication loss, expired authentication, permissions, unrecognizable responses, and a mixture of
unparseable `LIST` rows are `Err` (#2139 / #2162). The `bool` `exists` is a compatibility form that
folds to `false` as before, so it must not be used for sweeping.

Keys of the same archive (`archive_path`) share the archive FS within one scan (`ScopedLocationResolver`,
#2146). The sweep scans all assignment keys in one go, so they are shared within that scan — this works
for tags attached in bulk to files inside a nested archive (it used to open the parent for each item
and write the inside out to a temporary file). That `try_exists` of a physical archive opens the archive
for each item does not change even when shared (the same as [resolving the contents](#contents-are-resolved-each-time)).

## Address bar integration (`tag:`, #1319)

Adds `tag:` to the search token grammar (#650). It can be used in the search mode of `S` and in the
`search://` URL.

```text
report tag:in-progress,read-later tag:important
```

- **Comma separation is OR, and a repeated token is AND** (the same convention as GitHub's `label:`).
  Files' comma-separated multiple specification (`tag:Photos,Important`) also passes in this form.
- The value is the **tag name**, not the ID. `tag://{id}` carries the ID because it is restored at the
  next startup, whereas `search://` is **a one-off condition** that is not restored, so the situation
  differs. If held by name, the grammar that was typed appears in the tab name as it is (the same
  round-trip convention as `type:` / `after:`).
- In the URL, the same key is repeated per group (`&tag=a,b&tag=c`).
- An empty value (`tag:`) or only a separator (`tag:,`) is treated as no condition. Stacking an empty
  group would mean "matches no tag", and a mere typo would give 0 results.

### Division of roles

| Entry | Token grammar | Target |
| --- | --- | --- |
| Search mode (`S`, #649) | Usable (including `tag:`) | Recursive under the current folder |
| Quick filter (`/`, #642) | Usable (in addition to name matching, `type:` / `after:` / `before:` / `size:` / `attr:` [#1356] and metadata conditions [#2572]). Dropped are `content:` / `empty:` / `tag:` / `in:` / `exclude:` | The list being shown |
| The "Tags" section of the tree (`tag://{id}`, #1318) | — | Every place (cross-aggregation) |

`tag:` is not put into the quick filter because it needs a lookup of the assignment table and
re-evaluation. The roles split: "things under this that have this tag" is search, and "everything
regardless of location" is the aggregation view.

### Division of judgment

The condition is held by `SearchQuery`, and the matching is done by infrastructure
(`SearchFileSystem`) (the same division as `content:`). In addition to needing the assignment table,
the derivation from item → identity key is in the application layer's single source (`item_location`)
and cannot be called from domain.

The key derivation goes through the **same function** as the list's badges (`item_identity_key`). If
built with a different expression, the mismatch "the badge is shown, yet it vanishes when narrowed by
`tag:`" would occur. This is why `SearchFileSystem` holds the base `VirtualPath` — the row's `path`
alone cannot do the restoration that requires the base ([exceptions to the derivation](#exceptions-to-the-derivation)).

**When there is a `tag:` but no assignment table, it tilts toward no match at all.** If the condition
were silently dropped, every item would line up in a list that was supposed to be narrowed — the same
way of tilting as excluding items whose modified date cannot be obtained.

## Cross-aggregation view (`tag://`, #1318)

When a tag is chosen from the "Tags" section of the tree, the **items in every place** that have that
tag line up in one list. It is the exit of the "location-independent axis of organization" that crosses
the folder hierarchy.

### One scheme expresses 2 levels

| Location | What it is | `VirtualPath` | Supplying FS |
| --- | --- | --- | --- |
| `tag://` | The heading of the "Tags" section of the tree. The children are the **defined tags** | `Physical` (pseudo root) | `SectionRootFileSystem` + `build_tag_children` |
| `tag://{id}` | The cross-aggregation of that tag. The children are the **entities of the attached items** | `TagQuery { id }` | `TagAggregateFileSystem` |

The spelling is not split between the heading and the aggregation (they are not made a pair like
`tags://` and `tag://`) so that the relation "the heading's children = the aggregations" can be read
straight from the shape of the URL. If split, the decision, the generation and the documentation would
all have to hold a correspondence table of the two spellings.

`from_string` makes a `TagQuery` **only when the id is non-empty**, and `tag://` itself falls to
`Physical("tag://")` by the trailing fallback. This makes the heading exactly isomorphic to `pinned://`.

What is put on the destination is the **ID, not the name**. If held by name, merely renaming a tag would
leave the locations remaining in tabs, history and bookmarks lost (the same reason as making the
assignment table reference IDs).

### Contents are resolved each time

The canonical URL returned by `TagManager::items_with(tag)` is restored with `VirtualPath::from_string`,
the **source FS is resolved per item** (`LocationFileSystemResolver`), and the entity is pulled with
`get_item`. The kind, size and date are not copied into `tags.toml` because an update by another process
would make the values stale and the screen would lie. In the first place, the requirement "drop keys
whose entity has vanished from the enumeration" requires `get_item`, so copying would not reduce the
round trips.

The resolution entry is `resolve_location_unverified`, which has no existence gatekeeper (#2142. The
decision to use the entry without a gatekeeper is the same as [sweeping missing assignments](#sweeping-missing-assignments)).
`resolve_location` first checks "whether that path exists" for archives and the shell, so if that is
used, a key of `archive://` reads the archive twice per item (1 for the gatekeeper + 1 for `get_item`).
The existence of the entity is answered by `get_item` alone.

Within one enumeration, keys of the same archive (`archive_path`) share the archive FS
(`ScopedLocationResolver`, #2146). Without sharing, N items of the same archive would create the archive
FS N times, and for a nested archive the parent would be opened per item and the inside written out to a
temporary file. What it affects is that nested archive and the number of creations, and **for a physical
archive, that `get_item` opens the archive per item and enumerates the parent does not change**
(`ArchiveFileSystem` has no memory of entries and goes through the provider every time). **It is not held
across enumerations** — even if the archive is replaced, the next enumeration opens it anew.

There are 3 ways of **silently dropping** from the enumeration. All of them are decisions so that one
item does not turn the whole list into an error:

- The entity does not exist (moved or deleted outside the application). The sweeping from `tags.toml` is
  taken on by [sweeping missing assignments](#sweeping-missing-assignments) (which the user starts
  explicitly).
- The source FS cannot be resolved (a cloud not signed in, a connection target not configured). The
  local tags must not become invisible as well.
- The key is `tag://…` itself (a hand-edited `tags.toml`). It is **the entrance of recursion**, so it is
  not let in.

A cloud takes round trips proportional to the count, so it is supplied sequentially 32 at a time with
`sink.push_batch` and can be interrupted with `cancel`.

### Dispatch convention for the path argument

The same form as `SearchFileSystem`. If the given path is **its own aggregation location**, a synthetic
response; otherwise (the entity path of a result item), it is **delegated to the FS of that path
itself**. Without delegating, it would "return the whole aggregation for any path", and the recursive
enumeration (`collect_directory`) would recurse infinitely.

The decision is not a prefix match. If it accepted another tag (`tag://t2`) that merely starts with
`tag://`, the contents of a tag different from the open one would be returned.

The resolution of the delegation target is also done with the same entry without a gatekeeper as
[resolving the contents](#contents-are-resolved-each-time) (#2142). The answer about existence comes
from the delegation target's method — `try_exists` on a nonexistent entry in an archive becomes
`Ok(false)` rather than the gatekeeper's `Err(PathNotFound)`, and the distinction between "certainly
not there" and "unknown" (a failure of the reader, a key being required) (#2127) reaches the caller.

**The capability accessors are all `None`.** `as_writable()` / `as_shell_actionable()` take no path as an
argument, so in a list where each item has a different FS there is no way to decide "whose FS's
capability" (if the first item's FS were returned, the 2nd and later items would be silently handled by
another FS's implementation). Operations that need per-item resolution are done by the caller:

| Operation | Where it is resolved per item |
| --- | --- |
| Copy / move | The cross-aggregation route of `selection_transfer_sources` (`is_cross_fs_listing`, #1644) |
| Open / external open / link resolution | `FileExecuteController::open_target` |
| Delete | Resolved per row by the same cross-aggregation route and submitted to the container of cross-FS deletion (#1757). Only the rows of `pinned://` are unpinned (#1755) |
| Compress | `cross_fs_listing_compress_target` (#2106). Only when the parent folders of all rows are the same one, the archive is placed there |
| Extract | `cross_fs_listing_extract_target` (#2113). The default extraction destination is the folder where the archive is placed |
| Rename (single / in-place edit / batch) | `cross_fs_listing_rename_target` / `cross_fs_listing_row_fs` (#2114). Batch only when all rows are on the same FS. Rows of `pinned://` are pins and are not renamed |

Pasting and creating new items "into" the aggregation view are rejected beforehand by the presentation
layer because it is a place with no entity (`VirtualPath::is_synthetic_view` → `CommandContext::has_real_dest`).

### The "Location" column

While the location of a search result is **relative to the starting point**, the location of a tag
aggregation is **absolute** (the display of the parent location). There is no starting point, so it
cannot be made relative, and showing only the `docs` of `C:\work\docs` could not be told apart from a
folder of the same name on another drive.

For that reason it is **not made a target of hierarchy-preserving copy / move (#1645)**. Reproducing an
absolute location under the destination is meaningless, so a cross-aggregation list tilts to the plain
copy / move. **This is made to hold by the declaration that `placement_segments` drops a location that
has `RelativeLocation::root`** (#1772). Previously it fell to the real-name check thanks to the head of
the segment sequence being `C:`, but that was an accident and not a rule — the moment the head is taken
outside by the decomposition below, the rest passes as the real names `work` / `docs` (#1757's "if what
was working as a guard was an accident, the accident disappears the moment the shape changes").

**A head that cannot be split back is placed outside the segments** (#1772). `RelativeLocation` treats
the segment sequence as the truth and derives the display by joining them with separators (#1645. A
design so as not to mistake the destination of hierarchy preservation on an FS where names can contain
separators). A notation that does not return to the original by concatenation therefore cannot be a
segment — the URL-form `sftp://host/…` has `://` as a double separator, and splitting it drops the empty
segment and turns it into `sftp:/host/…`. The same applies to a local `C:` and a UNC `\\server\share`,
which are not "folder names" in the first place.

So **the string is not split; it is built by tracing back with `parent()` / `file_name()`**. The trace
stops one before the section heading (`drives://` / `cloud://` …), and there — the drive root `C:\`, the
server root `sftp://alice@host:22/`, the library root of SharePoint — goes into `RelativeLocation::root`
(display only), and what is below it goes in as a sequence of true folder names. The display is derived
from `(root, segments)` in one place, so it does not take the form in which the two are updated
separately (#1727's "count the pairs").

Whether the derived display agrees with `address_bar_path()` is checked at the end, and what deviates is
left blank. **No allow-list per variant is kept** — even if schemes increase, it tilts to the correct
side on its own.

As a result, a location appears for local, inside an archive and UNC, connection types (SFTP / FTP /
WebDAV / S3), URL-form clouds (SharePoint / OneDrive / Dropbox), and clouds with flat IDs (Google Drive /
Box; below). The display is the same complete URL as the address bar, and even in a mixed list which
service and where is uniquely determined.

#### Assignment keys that have no ancestors are supplemented by the FS (#1778)

The assignment key of a cloud with flat IDs is the **item's own opaque ID** (`gdrive://{id}`) and has no
ancestors. Looking up the parent jumps not to the place where the entity is but to the "cloud drive"
heading, so even tracing back along the key alone cannot produce a location. So only when
`item_location_of` returned empty, it asks `FileSystem::resolve_virtual_path` to procure the chain, and
**passes the return value through the same `item_location_of`**. The point is not to hold two derivations
of the location; if a different assembly were written per FS, the spelling would split (#1645 / #1757).
Because the dropping decision is **"whether the parent is a section heading", not the variant name**, the
supplemented chain moves to the displayed side as it is.

The supplement is requested **only when it could not be produced from the key alone** (because round
trips increase per item). The cost differs by service:

| | Round trips | Notes |
| --- | --- | --- |
| Box | Once regardless of depth | `path_collection` returns from the root to the direct parent in one response. **Kept separate from the list's `ITEM_FIELDS`** (a response of 1000 items per page would swell with the array of ancestors). The retrieval was moved to the fallback `/folders` → 404 → `/files` — when it was fixed to `/folders`, files passed straight through and the main target of tags went unfilled |
| Google Drive | As many as the levels (ancestors are shared) | `parents` returns **only the id** of the direct parent, so the name is re-fetched one level at a time. The provider remembers id → (name, parent) for **60 seconds**, and items that came into the same folder share the ancestors. The lifetime is not extended because the folder name is a value that changes from outside, and the longer it is held, the more only the "Location" column keeps showing a stale spelling |

**If it does not come together, the input is returned as it is.** A chain that failed midway or hit the
limit (64 levels) is not returned — a partial absolute location becomes a "path that starts partway", and
moreover it is self-consistent, so the check below cannot notice it.

**The supplemented chain must not be put on the row's path (`FileItem.path`).** The identity key of a
synthetic listing is derived from the row's path (`child_location_of` does a `from_string`), so if
`gdrive://{id}` changed into `gdrive://root:Google%20Drive/…/{id}:report`, it would no longer match the
key of the assignment table, and **only on the aggregation view** the badge would vanish and the tag
removal would flow to a key that points nowhere. The location is confined to `relative_dir`, which is
display-only.

What remains blank:

- **Items whose ancestors cannot be supplemented.** Items of Google Drive that have no parent at all
  (those placed in "Shared with me") are this, and since there is no place where the entity sits, not
  showing is correct. When the supplement fails because of expired authentication or communication loss,
  it likewise tilts to blank.
- **Chains containing an ID segment that has no display name** (the form restored from `gdrive://{id}`
  with `from_string`, the `(child, "")` that `join(child)` stacks). `address_bar_path()` concatenates the
  names, so the empty piece drops and it becomes `Google Drive/`, whereas `file_name()` fills an empty
  name with the ID, so the spelling of the same place becomes two kinds and falls out of the check above.
  This is the correct behavior for not showing different spellings on different screens.

> [!NOTE]
> **Dropbox names containing spaces or non-ASCII** used to line up here. `address_bar_path()` returned
> the URL still encoded while `file_name()` decoded it, so almost every folder with a Japanese name was
> blank. The check guard was only dropping them correctly, and what had to be fixed was the spelling (in
> #1779 `address_bar_path()` was aligned to decoding, and Dropbox moved to the displayed side).

### How the section is shown

- **The heading is shown even with 0 tags** (the same handling as Pinned). `cloud://` / `wsl://`
  disappear when empty because "there is no usable configuration", whereas 0 tags means "not used yet"
  — the meaning differs.
- When `[tags] enabled = false`, the **whole section is not shown**. Badges, the column and the menu are
  all stopped, and tags remaining only in the tree could not be explained.
- The node's icon is the same price-tag SVG (res 116) as the heading, **baked in that tag's color**
  (#1771). The color is decided by the same rule as the rows of the `tag://` list
  ([the tag's own icon color](#the-tags-own-icon-color)).
- A tag node is a **leaf** (no expand toggle is shown). Its kind is directory, so if left alone a
  triangle would appear, but what lies beyond is not an entity but a view, and the tree's expansion
  (`load_tree_children`) flows to the local FS and is always empty. It is made "loaded, 0 children" by
  attaching empty children, and so removed. In the sidebar of Finder / Files as well, a tag is a leaf to
  merely select, not something to descend into.

### Following changes

A synthetic view is outside file watching (pseudo paths are not on the watcher), so at every attach /
remove and every create / rename / delete of a tag, `TagController` makes it follow explicitly (the same
type as the Pinned `refresh_pinned_listings`). The targets are the panes that have `tag://` /
`tag://{id}` open and the children of the "Tags" section of the tree.

The tree side is **rebuilt in bulk**. The management dialog can mix creation, renaming, color change and
deletion in one commit, so assembling a diff would rather miss things. The children are pseudo nodes with
no content, so there is no state lost by rebuilding (`rebuild_tree_roots` is not used — it would drop the
expansion state, selection and scroll position of the whole tree).

### Tabs, history, restoration

Handled as an ordinary location. `tag://{id}` is **restored at the next startup too** — it is not
`Physical`, but the criterion is the same: no sign-in or connection is needed, and the assignment table
is in the local `tags.toml`. This differs from dropping `search://`, which is a one-off condition; a tag
is a saved definition.

`..` (up) returns to the heading (`tag://`). The breadcrumb and the tree synchronization also ride on
this parent-child relation.

### Where and how the name is shown

The URL holds only the stable ID, so the name is looked up from the definition table (`tag_display_name`
is the single source). **It is written differently depending on whether the context needs to be
indicated by itself**:

| Place | Display | Reason |
| --- | --- | --- |
| Tab | `Tag: In progress` | One tab represents the place, so the name alone could not be told apart from an ordinary folder |
| Breadcrumb | `Tags > In progress` | The parent segment is already "Tags" — if the leaf repeated the context it would be "Tags > Tag: In progress" |
| Tree | `In progress` | Same as above (the parent is the heading) |
| Address bar | `tag://t1` | A form that can be retyped to go to the same place (the name changes on renaming) |

## Related

- [Columns and roles system](../../development/columns_and_roles.md) — extension points for badges and columns (#887)
- [ListView](listview.md) — drawing the list and submitting resolution
- [Tree view](treeview.md) — the composition of the section headings
- [Search backends](../../development/search_backends.md) — the token grammar and taking over conditions
- #1338 (Directory Opus survey) — the origin of the auto-tagging rules
- #1356 (adding `size:` / `before:` / `attr:`) — as many conditions as were added become available to rules too
- #1757 (the container of cross-FS deletion from `tag://`)
- [Command spec § Tag items (pick with number keys)](../operations/commands.md#tag-items-pick-with-number-keys) — the command
  definitions of quick assignment and remove-all
