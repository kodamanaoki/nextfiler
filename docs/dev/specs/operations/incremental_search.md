# Incremental Search Specification

---

## Overview

A feature that searches the currently displayed list for items that start with the typed characters (in substring match mode, items that contain the typed characters) and jumps the cursor to them. While searching, the matched part is highlighted (#1469).

---

## Operations

The "forward modifier" and "backward modifier" below are by default `Shift` / `Ctrl+Shift` respectively (the forward one was moved from `Ctrl` in #2585).
They can be changed in `[incremental_search]` of `config.toml` (below, "[Setting the start modifier keys](#setting-the-start-modifier-keys-1380)").

- **Start**: forward modifier + `[A-Z]` (default `Shift+[A-Z]`. With focus on the list / tree)
- **Extend the query**: keep typing `[A-Z]` keys (no modifier) during a search (a `Shift`-only combination does not add, because with the default where the forward modifier is `Shift` it is the start key itself)
- **Delete from the query**: pressing the `Backspace` key during a search deletes the last 1 character of the query and searches again
- **Next-item search**: during a search, type again the same character as the end of the query with the forward modifier
- **Previous-item search**: during a search, type again the same character as the end of the query with the backward modifier (default `Ctrl+Shift`)
- **New backward search**: when not searching, or when typing a different character with the backward modifier (searches backward from before the current cursor)
- **Operations only while searching** (#2293. Below, "[Operations while searching](#operations-while-searching-2293)"): `↓` / `↑` go to the next / previous match,
  `Ctrl+Space` marks all matching items, `Tab` switches the match mode (prefix match / substring match),
  and `Shift+Space` switches mark search (target only the marked items). All of them keep the search going
- **End**: key input other than `A-Z` / `Backspace` and the operations while searching above, `Backspace` when the query is 1 character, or the timeout.
  A letter with `Ctrl` that is not a start key (for example `Ctrl+Alt+K` in the default settings) also ends it.
  When a start key (`Shift` + letter) is pressed during a search, as before, the same character advances to the next candidate and a different character restarts the search with that 1 character.
  Use letters without a modifier for continued input.
  A letter with `Alt` (without `Ctrl`) arrives as `WM_SYSKEYDOWN`, and since it is not intercepted unless it is a start key or a key with an `Alt` binding,
  the search does not end and it flows to the menu mnemonics (the behavior since before #1380)

---

## Behavior details

### Search target

- **Target**: the file name (the `name` field) only
- **Matching method**: the default is prefix match (`starts_with`). `[incremental_search] match_mode = "substring"`
  switches to substring match (contained anywhere in the name) (below, "[Setting the match mode](#setting-the-match-mode-1469)").
  When a migemo dictionary is configured, matches of candidates derived from romaji (kanji, hiragana,
  katakana) are added, and the same method (prefix / substring) applies to the candidates too (below,
  "migemo")
- **Case**: not distinguished (the query and the file name are both NFC-normalized and then lowercased before comparing. `migemo::normalize_for_match`. Decomposed voiced-sound marks and the like are composed and then matched)
- **Regular expressions are not supported.** Regular expressions (`m/…/`) can be used in the name part of
  the instant filter (`/`) and search (`S`) (#1444), but incremental search stays with the prefix /
  substring match of `IncrementalMatcher` plus migemo.

The matching decision is held in **one place**, `IncrementalMatcher` (`src/application/incremental_matcher.rs`),
and the 3 entry points — the forward scan, the backward scan, and the search-start check "does the current item
already match?" — all go through it. If the decision were written directly into each entry point, the same
omission would recur every time an entry point is added.
The switching of the match mode (#1469) is also done only inside this type, and the 3 entry points do not change.

### Starting a search

Typing the forward modifier + `[A-Z]` enters search mode, and the cursor moves to an item that starts with the typed character. If the item that currently has focus already starts with that character, the cursor moves to the next matching item after it.

### Extending the query

Continuing to type `[A-Z]` keys during a search extends the query and updates the search.

If no item matches the extended query, the query is reset to the 1 character that was typed, and a search with that 1 character is made. For example, when "C" is typed while the query is "AB" and nothing matches "ABC", the query is replaced with "C".

A query that [migemo](#migemo-searching-japanese-file-names-with-romaji) has too many candidates for is reset in the same way, but it is also remembered, and the next character is tried on the remembered query first (#3063). If that hits, it becomes the query: `ka` is reset to `a`, and `i` then makes `kai`, which reaches `会議資料.txt`. If it does not hit, the search goes on from the reset query as above (`sh` is reset to `h`, and `e` makes `he`). Without a migemo dictionary nothing is remembered.

### Next-item search

When all of the following 2 conditions are met, the cursor moves to the item that matches after the item where the cursor currently is:

1. Search mode is already active
2. The typed character is the same as the last character of the query (regardless of the length of the query)

Beyond the end of the list it wraps around to the beginning (wraparound).

### Previous-item search

When all of the following 2 conditions are met, the cursor moves to the item that matches before the item where the cursor currently is:

1. Search mode is already active
2. The character typed while holding the backward modifier is the same as the last character of the query

Beyond the beginning of the list it wraps around to the end (wraparound).

### New backward search

Typing the backward modifier + `[A-Z]` when not searching, or typing a character different from the end of the query with the backward modifier during a search, starts a backward search with the new query. It searches in reverse order from the item just before the one where the cursor currently is, and if nothing is found it wraps around to the end of the list and continues.

### Timeout

When **3 seconds** have passed since the last key input, the search query is reset automatically and search mode ends.

### Deleting from the query

Pressing `Backspace` during a search deletes the last 1 character of the query and searches again with the shortened query. Pressing `Backspace` when the query is 1 character ends search mode.

### Ending search mode

Pressing a key other than `A-Z`, `Backspace` and the [operations while searching](#operations-while-searching-2293) (`↑` `↓` `Tab` `Ctrl+Space` `Shift+Space`) (`Enter`, `Space`, `Escape`, `Delete`, file operation command keys and the like) ends search mode. `←` `→` `PageUp` `PageDown` and `↑` `↓` with a modifier (such as range selection with `Shift+↓`) are passed as they are to the default behavior of the list, and the search continues until the timeout. `Backspace` when the query is 1 character is also an end trigger. A file operation command key ends search mode and then runs the command. Only `Escape` consumes the keystroke by ending search mode and does not show the exit confirmation dialog (#2276. `Escape` when not searching is the exit confirmation as before). Even when a held filter (#1347) is applied, what this `Escape` closes is only the search, and releasing the hold is for the next `Escape`. As an exception, while an internal drag & drop or a rectangle selection is in progress, the same `Escape` also aborts the drag.

Also when switching to another tab or another pane (including the Home view) with the mouse, search mode ends at the moment the active view changes from the view where the search started (#2296. This aligns it with the keyboard, where the keystroke has already ended it). The decision is made on the identity of the view (tab), so it does not end when the re-enumeration of the same view completes. The merge points are 2 places: `PanelHost::url_changed` (all switching on the list side goes through here) and `HVN_GOT_FOCUS` of the Home view.

### Status bar display

While searching, the current query is shown in status bar Part 0. The wording is the message ID `status-search`
(ja: `検索: {$query}` / en: `Search: {$query}`). When the match mode is substring match, or only the marked
items are targeted, it becomes `status-search-tagged` (ja: `検索 [{$tags}]: {$query}` /
en: `Search [{$tags}]: {$query}`), which adds a tag saying so. The tags are `status-search-tag-substring` (ja: 部分一致 /
en: substring) and `status-search-tag-marked` (ja: マークのみ / en: marked only), and when both apply they are
joined with `status-search-tag-separator` (ja: `・` / en: `, `) (`SearchController::search_status_text`). When search mode ends, it returns to the normal display (item count and so on).

- **The query is shown for the whole search** (#2315). Even when the status bar is rewritten from a route unrelated to keystrokes — the selection-change notification when the cursor moves to a matching item, the completion of a disk-space query, the completion of a background job, a language change — it stays on the query display. Even when the selection is moved during a search with `Shift+↓` and the like, the query is shown instead of the selection count (the count display returns when the search ends). It takes precedence over the count display while processing (`status-processing`).
- Implementation: the composition of status bar Part 0 (`StatusUiController::status_part0_text`) returns `SearchController::search_status_text` while searching. The search side does not write directly but calls `update_status_info`, and `end_search` also calls `update_status_info` itself to return to the count display (for the details, see [status_bar.md](../ui/status_bar.md#display-during-an-incremental-search-2315)).

### Highlighting the matched part (#1469)

While searching, for all the rows that match the query among the rows visible on screen in the **list of the
active tab of the active pane**, the background of the matched part of the name is painted with a marker
color. Not only the cursor row but also the candidates to jump to next are visible. It appears in any of
the details view, the list, and the grid (large icons / thumbnails).

- **Range**: for prefix match, the length of the query from the beginning of the name; for substring match,
  the leftmost match. When matched by a migemo candidate, the length of the candidate word (for example:
  `kessan` → the 2 characters of `決算`). When both ASCII and a candidate match at the same position the
  longer one is taken, and when they match at different positions the left one is taken.
- **Color**: the text color is not changed, and the background is painted with an opaque marker color (a
  pale yellow in light, a dark amber in dark. The token `search_match_fill`). In high contrast it is not
  painted, and a 2px underline in the text color is drawn under the matched part (#905's "distinguish by
  shape, not by color").
- **Correspondence with the displayed name**: the matching is done on the normalized (NFC + lowercased)
  name, so the match range is mapped back to the position in the original name before drawing (the
  position does not shift with decomposed voiced-sound marks and the like). It is mapped also onto display
  names where Bidi control characters are opened as `<U+XXXX>` and onto display names with middle
  truncation that keeps the extension (`stem…extension`). When only the part that disappeared by the
  truncation matched, it is not painted, and a match that straddles the ellipsis is painted up to the
  visible leading part.
- **When it disappears**: when search mode ends (every end route: key input, `Esc`, timeout, navigation,
  switching the tab / pane with the mouse, and so on) the highlight disappears too.
- The matcher is handed from the search state to the view by sharing (`Arc`), and a redraw is done only when
  the matcher is rebuilt because the query, the dictionary or the mode changed. The place that distributes it
  is the one place `SearchController::sync_highlight`, and it is called from 6 places: 4 places — the
  2 scans (`perform_search_and_jump` / `_backward`), `end_search`, and the branch at the completion of
  loading the dictionary that does not rescan — plus the case where the match mode changed on re-applying
  the settings, and the switching by `Tab` / `Shift+Space` during a search (#2293). Whether mark search is
  active is also distributed together with the matcher, and the view does not paint unmarked rows.

### Match markers at the scroll position (#2294)

While searching, in a band 4 DIP wide at the right edge of the list (just left of the vertical scroll
bar), the positions of the matching rows in the **whole list** are drawn as marks. You can see roughly where
and how many matches are off screen.

- **Position**: the position of each matching row in the content is mapped, by its ratio to the whole
  height, onto the scroll bar's groove (the range excluding the up and down arrows). It corresponds to the
  approximate position of the thumb (the thumb moves in a range shorter by its own length, so it does not
  match exactly). Overlapping marks are merged into one, and even when the count squeezes one row below
  2 DIP, a mark is drawn with a height of 2 DIP. The same rule (the position of the row / cell in the
  content) applies to the details view, the group view and the grid.
- **When it appears**: like the highlight, only for the **active tab of the active pane**. It is not drawn
  when the query is empty (everything matches) or when everything fits on the screen and cannot scroll.
  During mark search, only the matching rows that are marked (the matching rule is the one place
  `IncrementalMatcher::is_hit`, shared with the scan).
- **Color**: the token `search_marker_fill` (a deep amber in light, a bright amber in dark). Because the
  mark is thin, it is darker than `search_match_fill`, the background color of the matched range. In high
  contrast, the background of the band is painted with the background color (`COLOR_WINDOW`) and the marks
  are drawn on it with the text color (`COLOR_WINDOWTEXT`). This is so that the mark does not melt into the
  selection surface (`COLOR_HIGHLIGHT`) even when an unrelated row at the mark's height is selected.
- **Why it is not drawn onto the standard scroll bar**: the scroll bar of the list is the standard
  non-client scroll bar, and the redraw by `SetScrollInfo`, dragging the thumb and hover are redrawn by the
  system without going through `WM_NCPAINT`, so a mark painted over it would disappear each time. The width
  of the list is also not shrunk by the band (to avoid the number of grid columns changing during a search
  and the layout being reshuffled). The band overlaps the right 4 DIP of the rows.
- **Cost**: the indexes of the matching rows are cached in the view, and all items are matched again only
  when any of these change: the matcher (rebuilt when the query, the mode or the dictionary changes), mark
  search on/off, the version of the order (`SelectionManager::structure_epoch`), and, only during mark
  search, the version of the check set (`check_epoch`). The re-matching is done in one place before drawing
  in `WM_PAINT`, and the band is redrawn when the set of matches changes — the side that changes the order
  or the checks does not need to know the marker exists. For a frame where pixels are shifted by scrolling
  (`ScrollWindowEx`), only the marks' proper positions and the positions of the shifted afterimages are
  made to redraw (invalidating the whole band would put every visible row into the redraw and defeat the
  partial redraw during scrolling).

### No hit

When no matching item exists, the cursor does not move.

### Operations while searching (#2293)

Operations that work only while searching (when the list or tree has focus). All of them keep search mode
and re-arm the reset timer (3 seconds). They are not on the binding table (`[keybindings]`), and the
function of each key when not searching (`Tab` = switch panes, `Space` family = toggle the mark, `↑` `↓` =
move the cursor) does not change. Letters are not used so as not to overlap the reserved band of start
modifier + letter (#1379 / #1380).

| Key | Behavior |
|---|---|
| `↓` / `↑` | Go to the next / previous match (the same as next-item search and previous-item search. At the ends it goes around to the opposite side). With a modifier it is out of scope |
| `Ctrl+Space` | Marks all the items that match under the current condition. Existing marks are kept (additive). `..` and items hidden by the instant filter are excluded. A toast if nothing matches |
| `Tab` | Switches the match mode (prefix match ⇔ substring match) |
| `Shift+Space` | Switches mark search. While on, only the marked items count as matches. When there is not a single mark it cannot be turned on and is refused with a toast |

- **The switching lasts only for that search.** When search mode ends (by any end route), the match mode
  returns to the value of `[incremental_search] match_mode` and mark search returns to off.
- **Right after switching**: if the cursor row also matches under the new condition, it does not move. If
  it does not match, it searches forward from after the cursor and moves. If nothing matches, it does not
  move and keeps the query too (it does not reset to 1 character).
- **Status bar**: when it is other than the default (prefix match, all items), the current mode is
  appended, as in `Search [substring, marked only]: kes`.
- **The matching decision of mark search**: "marked" is layered over the name match (`IncrementalMatcher`).
  The 4 entry points — the 2 scans, the current-item check at search start, and `Ctrl+Space` — all go
  through `SearchController::is_hit`. The highlight of the matched part also does not attach to unmarked
  rows during mark search.

---

## Setting the start modifier keys (#1380)

```toml
[incremental_search]
forward  = "Shift"       # forward (default)
backward = "Ctrl+Shift"  # backward (default)
```

- **Values**: the 7 non-empty combinations of `Ctrl` / `Alt` / `Shift` (written the same way as the
  modifiers of `[keybindings]`; case and order are free), or `"none"` / `""` to disable it. Unset
  means the default. A value that cannot be interpreted is returned to the default with a warning log. It is
  re-read at startup and at OK in the settings dialog (#1409. The file is not watched, so when rewritten
  by hand it takes effect at OK in the settings dialog or on restart).
- **Forward and backward are decided independently.** If the same combination is written, the backward one
  is disabled and a warning log is written.
- **The decision is an exact match of the modifiers.** `Shift` and `Ctrl+Shift`, `Ctrl` and `Ctrl+Shift`,
  and `Ctrl` and `Ctrl+Alt` are different combinations.
- **Reservation**: the chosen combination + `A` to `Z`, 26 keys each, is reserved as a whole (the principle
  of #1379. Part of it is not given up). The 26 keys of a direction set to `"none"` are released from
  the reservation and can be assigned in `[keybindings]`. Default commands are not redistributed into the
  freed letter band.
  `Ctrl+Alt` + letter (AltGr) is always reserved regardless of the settings. `Ctrl+Alt` can also be chosen
  as the start modifier, but on international layouts (such as the German one) the symbols typed with
  AltGr become starts of the search in the meantime.
- **Collision with default bindings**: default bindings that fall into the reserved band are removed. For
  example, with `forward = "Ctrl"`, the default `Ctrl+K` / `Ctrl+M` / `Ctrl+D` / `Ctrl+B` / `Ctrl+O` /
  `Ctrl+U` lose their keys (they can still be run from the menu and the command palette).
  The keyboard shortcuts list (F1) and the toolbar notation follow.
- **Migration for users of the old start modifier** (#2585): users who have not written `forward` move to
  the new default `Shift`. Users who explicitly wrote `forward = "Ctrl"` keep the reservation of `Ctrl` +
  letter, so the evacuation targets `Ctrl+K/M/D/B/O/U` cannot be used. Instead, the pre-evacuation
  `Shift+C` / `Shift+M` / `Shift+D` / `Shift+L` / `Shift+O` / `Shift+X` are returned to the effective table
  (`binding::LEGACY_SHIFT_FALLBACKS`. They are not returned in a setting where the return target hits the
  reservation). The hard-coded `Shift+Q` (cloud management) was removed and does not come back (run it from
  the Network menu and the command palette, and it can be reassigned in `[keybindings]` as `cloud-manage`).
  For an old config that did not write `forward` and set only `backward` to `"Shift"`, the same as the new
  default forward, the forward at the time of writing was the old default `Ctrl`, so `Ctrl` is applied to
  `forward` (applying the new default would collide forward and backward and silently erase backward, and
  would also flip the meaning of `Shift` + letter from backward to forward). In this case too the defaults of
  the `Shift` tier do not come back (they hit the backward reservation).
- **Combinations including `Alt`**: a key with `Alt` arrives as `WM_SYSKEYDOWN`, so the syskey branch of
  `KeyEventFilter` intercepts it only when the list / tree has focus. In the meantime the menu bar
  mnemonics (such as `Alt+F`) do not work (the menu can still be opened with `Alt` alone or `F10`). In the
  default settings `Alt` + letter is not intercepted.

---

## Setting the match mode (#1469)

```toml
[incremental_search]
match_mode = "substring"  # substring match (the default is "prefix" = prefix match)
```

- **Values**: `"prefix"` (prefix match, the default) or `"substring"` (substring match). Case does not
  matter. Unset means prefix match. A value that cannot be interpreted is returned to prefix match with a
  warning log (only that item falls to the default; the whole settings are not dragged along).
- **Applying**: it is re-read at startup and at OK or Apply in the settings dialog (re-applying the settings). It
  can also be switched from the "Match anywhere in the file name (substring match)" check box in "Search ›
  Incremental search" of the settings dialog (#2295). Unchecking it does not write the `match_mode` key
  itself (it returns to the default = prefix match). During a search it can be switched temporarily with
  `Tab` (#2293, only for that search. "[Operations while searching](#operations-while-searching-2293)").
- **With substring match**, it hits items that contain the query anywhere in the name (`port` hits
  `report.txt`). The search-start check "does the current item already match?", next / previous-item
  search, and the reset to 1 character when nothing matches after extending all work with the same
  decision (the rules are the same as for prefix match).
- The same method applies to migemo candidates too. With substring match, `kessan` also hits `2026年決算.xlsx`.

---

## migemo (searching Japanese file names with romaji)

When a migemo dictionary is configured, you can jump to Japanese file names while typing romaji (#864).
Typing `kessan` hits `決算資料.xlsx`. Because **the dictionary is not bundled**, by default the behavior of
this section does not occur, and it works with only the ASCII match above (prefix / substring match).

- Settings: `enabled` / `dict_path` of `[migemo]` ([configuration specification](configuration.md#110-migemo-migemo))
- Getting the dictionary: [Getting the migemo dictionary](../../development/migemo_dictionary.md)

### How it matches

The typed romaji is converted to a reading (hiragana), and the words of the dictionary entries that start
with that reading become the candidates. The candidates include, besides the dictionary words (kanji and
so on), the reading itself (hiragana) and its katakana. In the default prefix match mode, an item matches
when the display name **starts with** any of them. In substring match mode (`match_mode = "substring"`, #1469),
it matches when the display name contains any of them anywhere — so as not to create a mismatch in
which only ASCII hits in the middle and Japanese names hit only at the beginning.

- `kessan` → reading `けっさん` → candidates `決算``けっさん``ケッサン`
- An input whose end does not finish on a vowel (the `s` of `kes`) is treated as undetermined, and it is
  looked up supplementing the kana that may follow (the sa row) and the **sokuon** (the small っ). Without
  supplementing the sokuon, `決算(けっさん)` would not appear until `kessa` is typed
- A trailing `n` is looked up both as a reading that ends with `ん` and as being on the way to continue
  into the na row (`sin` hits both `新` and `品`). When `nn` is typed explicitly, it is settled as `ん`

### Relation to the ASCII match

The candidate match of migemo is **added to** the ASCII match (whichever of prefix / substring match is
set). Names that matched until now keep matching even with a dictionary. When there is no dictionary, it
is disabled, it is loading, or there are too many candidates, only the ASCII match applies.

Too many candidates (over 5,000) means an input whose reading spreads over a whole row, such as a single
consonant (over 14,000 entries in the real dictionary), or a single common syllable (`ka` → `か` has 12,268
in yet-another-migemo-dict). Jumping with candidates that are not narrowed down moves the cursor to items
that look unrelated to the user, so migemo is not used for such input. It usually starts to work at the
2nd character, and for a common first syllable at the 3rd (`kai`).

Such a query is **undecided, not a miss** (#3063): when nothing matches it by ASCII, it is reset to the last
character as usual, but it is remembered, and the next character is tried on it first (see
[Extending the query](#extending-the-query)). So `kaigi` reaches `会議資料.txt`, while `Shift+S` → `help`
still jumps to `help.txt` at `h`. When the dictionary arrives late and the keys typed during the loading
form such a query, it is remembered in the same way; the current query is not replaced.
