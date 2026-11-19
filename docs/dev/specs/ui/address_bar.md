# AddressBar Specification

## 1. Overview

`AddressBar` is an editable combo box. It was originally dedicated to displaying and editing paths, but with the Omnibar conversion (#644) it became a form in which **the single COMBOBOX of the address bar row is shared by multiple input modes**. The default appearance is not the COMBOBOX but the breadcrumbs (#676), and the `BreadcrumbBar` overlapping the same rectangle is visible in alternation with it.

| Mode ([`OmnibarMode`](../../../../src/presentation/components/omnibar.rs)) | COMBOBOX | Start | Confirm (Enter) |
| --- | :---: | --- | --- |
| `Breadcrumb` (default, #676) | Hidden | — | — |
| `Edit` (path editing) | Visible | Click on a blank part of the breadcrumbs / `Tab` cycling (#1532) / palette `focus-address-bar` | Navigates as a path (only an exact match of a registered alias launches the user command, §10 / #1538. An input that starts with `/name` `/$label` `~` is expanded as a folder alias and then navigated, §12 / #1461). Shows subfolder completion candidates according to the input in progress (§11 / #1377). For an empty field or a partially typed scheme name, shows the remote schemes that can be typed by hand, with descriptions (§11.9 / #1493) |
| `Filter` (instant filter, #642) | Visible | `/` (when the focus is anywhere other than the tree) | Applied on every keystroke (Enter moves to the list). `Shift+Enter` moves the current matching word to the held state (held filter, #1347). While held, folders are exempted from the matching and always shown (while typing, folders are also narrowed as before, #2229. The hold spans folder navigation, so if folders were not visible one could not descend into them) |
| `TreeFilter` (tree filtering, #1447) | Visible | `/` (when the tree is shown and has the focus. The dispatch is `OmnibarController::activate_for_focus`) / command `IDM_TREE_FILTER` (from the menu and the palette it enters directly without going through the focus dispatch) | Narrows the nodes of the tree on every keystroke (shows only the matching nodes and their ancestors). The matching rule, the container and the handling of keystrokes are the same as `Filter`. `Enter` / `Shift+Enter` move the focus to the tree while keeping the filtering (no hold). It has no origin of the list (`omnibar_origin`) — the tree is one shared view per window and is not folded even when moving between panes |
| `Command` (command palette, #42) | Visible | `:` | Sends the `WM_COMMAND` of the selected candidate (the first if none is selected) |
| `Search` (search, #649) | Visible | `S` | Interprets the input word with `SearchQuery::parse_omnibar_text` and navigates to `VirtualPath::Search` (#482) |
| `Mark` (pattern batch marking, #860) | Visible | `G` | Marks the matching rows together |
| `Tabs` (tab list, #1392) | Visible | `Ctrl+↓` / palette `tab-list` | Switches to the tab of the selected candidate (the first if none is selected) / reopens a closed tab |
| `Go` (go to place, #1425) | Visible | Palette `go-to-place` (no default key) | Moves the active pane to the place of the selected candidate (the first if none is selected) (§13) |

Which one is made visible is decided solely by `OmnibarMode::uses_edit_control()`, and mode transitions go through the one place `OmnibarController::set_mode`. The mediation logic for each mode is the responsibility of [`omnibar_controller.rs`](../../../../src/presentation/windows/window_state/omnibar_controller.rs), and this component provides only "the means of operating the COMBOBOX".

- **Window class:** `COMBOBOX` (`WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | CBS_DROPDOWN`)
- **Implementation file:** [`src/presentation/components/address_bar.rs`](../../../../src/presentation/components/address_bar.rs)
- **Public interface:** the `AddressBarOperation` trait ([`src/presentation/components/specs.rs`](../../../../src/presentation/components/specs.rs))

`CBS_DROPDOWN` gives it both an edit field and a drop-down list (unlike `CBS_DROPDOWNLIST`, direct input is possible). The contents of the drop-down are normally the path history + bookmarks, and are replaced with candidates only while in the `Command` / `Tabs` modes, and are rebuilt with `rebuild_history_items()` when leaving the mode. The same drop-down is also replaced with candidates while subfolder completion candidates are shown in `Edit` mode (§11 / #1377).

The confirmation of the search mode takes the form `search://{base}?q={word}`, but the tokens `type:` / `after:` / `before:` / `size:` / `attr:` / `content:` / `empty:` / `tag:`, plus `in:` / `exclude:` that decide the search scope (#1400) and the metadata conditions (`width:` / `taken:` / `title:` and the like, #2572) (#650 / #1356 and others. For the list see [features.md §3](../features.md#3-search-and-filtering)) are also carried as additional query arguments. `base` is the current folder, and if the current location is already a search result it carries over the original `base` (avoiding nesting of `search://`).

---

## 2. Structure

```rust
pub struct AddressBar {
    handle: HWND,
    theme: *mut ComboTheme, // dark color data (passed to the subclass as dwRefData. #833)
    pending_set_text: RefCell<Option<String>>, // the unmatched record of set_path (#1377)
}
```

| Field | Type | Description |
| --- | --- | --- |
| `handle` | `HWND` | The `COMBOBOX` handle with the `CBS_DROPDOWN` style |
| `theme` | `*mut ComboTheme` | The background brush and text / background colors in dark mode (#833). It is held as a raw pointer whose lifetime is stable, in order to pass it to the COMBOBOX subclass as `dwRefData`. Application lifetime = control lifetime, so it is not freed explicitly and is left to the OS |
| `pending_set_text` | `RefCell<Option<String>>` | A string that was written by `set_path()` but has not yet been matched by `edit_changed_by_user()` (§11.5). It is used up by one match |

---

## 3. Public methods

All of them are methods of `AddressBarOperation` (`components/specs.rs`). `UIComponents` holds this as a trait object of this trait, so every call from the UI layer goes through here.

The methods that were added later by the Omnibar conversion have a **default implementation on the trait side** (mostly no-ops; `get_cur_sel` returns `None`, and `add_history_display` delegates to `add_history`). For most modes the test `MockAddressBar` can stay with the default implementation, and a mode can be added without extending or rebuilding the mock. The exception is path completion (§11), where the mock overrides `get_cur_sel` / `show_dropdown_keeping_text` / `is_dropdown_open` / `edit_changed_by_user` with the same handling of the record as the real one (because without aligning them, tests would miss a regression of the matching of the record).

### 3.1 Path display and input

| Method | Description |
| --- | --- |
| `get_handle()` | Returns the `HWND`. Used for focus judgment (including the EDIT child by `IsChild`) and placement |
| `set_focus()` | Moves the focus |
| `set_path(path)` | Sets the text of the edit field (`SetWindowTextW`). The synchronization of the current path is done by `StatusUiController::refresh_address_drive_bar`, and overwriting during input is suppressed with the `force` argument (#531) |
| `get_path()` | Returns the current text of the edit field (`GetWindowTextW`). In the `Filter` / `TreeFilter` / `Command` / `Search` / `Mark` / `Tabs` modes, **the matching word, not a path,** is returned |
| `select_all()` | Selects all the text in the edit field. Sends `EM_SETSEL(0, -1)` to the EDIT child (the same destination as §4.3. #1547) |
| `set_caret_to_end()` | Releases the selection and puts the caret at the end. Sends `EM_SETSEL(len, len)` to the EDIT child. It is called after the preset of the instant filter (#1356) adds a token, so that the next single keystroke does not erase the added part together with it as the select-all of `activate` would |
| `delete_word_backwards()` | Deletes the preceding path segment (Ctrl+Backspace, §4) |

**The pair of displayed text and destination (#2420).** The text that `refresh_address_drive_bar` writes does not necessarily return to the original place by `VirtualPath::from_string` (the Shell "Desktop", the localized name of a section, `OneDrive` / `SharePoint`, and so on). So the text written and the place it points to are recorded as a pair in `UIComponents::address_text_origin`. For Enter in `Edit`, if the raw text exactly matches the recorded text, it moves to the recorded place (`KeyboardHandler::address_input_target`). If even one character differs, it is interpreted as manual input by `from_string` as before. An unchanged Enter is also excluded from the target of the immediate execution of an alias on keystroke (§10) (so that it does not hit an alias with the same name as the displayed name and fail to be a reload and instead launch a command). It is the same idea as `add_history_display` (§3.2), in which a history item holds the display and the destination separately. There is no name resolution that moves by typing a display name **from another place** (typing "Desktop" as in Explorer).

### 3.2 Drop-down items

| Method | Description |
| --- | --- |
| `add_history(path)` | Adds a history entry. The implementation delegates to `add_history_display(path, path)` |
| `add_history_display(display, nav)` | Adds to the head, **separating the display text and the destination**. `display` is the string shown in the drop-down (for the Home / section nodes #656, the localized name), `nav` is a string that can be parsed by `VirtualPath::from_string()`, and is held as a `Box<String>` in `CB_SETITEMDATA`. Duplicate removal is based on `nav` (so that items with the same display name but different destinations are not deleted by mistake) |
| `add_plain_item(text)` | Adds a plain item that has no itemdata **to the end** (#42 command candidates) |
| `clear_items()` | Clears all items. The `Box<String>` of the itemdata is also freed here |
| `get_selected_history()` | Returns the **destination** of the selected item. If the itemdata has `nav` it returns that, and otherwise falls back to the item text |
| `get_cur_sel()` | The current selection index (`None` if unselected). Used to decide the command to execute in `Command` mode |
| `show_dropdown()` | Opens the drop-down (showing the #42 command candidates) |
| `close_dropdown()` | Closes the drop-down. During `Filter` / `TreeFilter` / `Search` / `Mark`, it is suppressed because showing the history would semantically collide with typing a matching word. **The EDIT string and selection stay as they were** (#3045): on close-up the COMBOBOX also copies the row that prefix-matches the EDIT into it (measured: `C:\x\col` became `C:\x\colors`, and `C:\` became the first row), so the string and the selection saved with `EM_GETSEL` are put back afterwards. Every caller closes the list to get it out of the way, never to pick a row |
| `show_dropdown_keeping_text()` | Opens the drop-down while keeping the EDIT string (subfolder completion, §11 / #1377). At the moment of opening, `CB_SHOWDROPDOWN` selects the row that prefix-matches the EDIT string and overwrites the EDIT with the string of that row, so after removing the automatic selection with `CB_SETCURSEL(-1)`, it restores the string from before opening and the selection saved with `EM_GETSEL`. The default implementation is `show_dropdown()` itself |
| `is_dropdown_open()` | Whether the drop-down is open (`CB_GETDROPPEDSTATE`). Default `false` |
| `edit_changed_by_user()` | Whether the immediately preceding `CBN_EDITCHANGE` was caused by the user's keystroke (`true`) or by a programmatic rewrite (cycling through history / bookmarks, restoring by `Esc`) (`false`). It compares the unmatched record `pending_set_text` written by `set_path()` with the current string, and the record is used up by one match (it compares by string and not by the presence of a notification, so it does not depend on whether `SetWindowTextW` emits a notification. If it were not used up, even the case where the user happened to return to the same string by keystrokes would be mistaken for a rewrite). Default `true` |

### 3.3 Mode display, appearance and layout

| Method | Description |
| --- | --- |
| `set_visible(visible)` | Switches visible / invisible (#676). It switches exclusively with the `BreadcrumbBar` by the value of `OmnibarMode::uses_edit_control()`. **The core of turning it into breadcrumbs** |
| `set_cue_banner(text)` | Sets / clears the placeholder (cue banner) (the mode display of #644). The COMBOBOX itself does not receive `EM_SETCUEBANNER`, so the implementation forwards it to the EDIT child (`hwndItem`) obtained with `GetComboBoxInfo`. The wording is Fluent's `omnibar-*-placeholder` |
| `apply_font(font)` | Applies the font |
| `set_item_height(index, height)` | Sets the height of the drop-down items. With `index = -1` it decides the height of the edit field |
| `apply_field_theme(is_dark, field)` | Makes the system COMBOBOX follow the theme (#833). `is_dark` is the darkening of the non-client area, and `field: Option<(text color, background color)>` is the color scheme of the EDIT / list. Even in light mode `Some` is passed, so that the background when editing matches the color of the breadcrumb island (#2609). `None` (high contrast) is left to the system default drawing. The default does nothing. For details see §8 |
| `visible_height()` | The actual height (px, #2609) of the selection field (visible part). A COMBOBOX after `CB_SETITEMHEIGHT` does not have the height as specified, so the height of the overlapping breadcrumbs is matched to this, so that it does not jump when switching to edit mode. `None` when it cannot be obtained (default) |
| `apply_accessible_name()` | Reapplies the name for assistive technology in the current locale (#1667). The default is a no-op. The name is held not by `SetWindowTextW` (the window text is the displayed path itself) but by a dynamic annotation (`IAccPropServices`) |
| `invalidate()` | Schedules a repaint. **There is currently no caller** |

Placement is done by `main_window_layout` passing `get_handle()` to `DeferWindowPos` (`resize()` has no caller and was abolished in #1194).

---

## 4. Word deletion (Ctrl+Backspace)

The Windows default of EDIT does not make Ctrl+Backspace a word deletion, so `delete_word_backwards()` implements it on its own (#1139).

### 4.1 Key route

`AddressBarKeyHandler` (`keyboard/handlers/address_bar.rs`) **handles Ctrl+Backspace to the end on the spot**. If history / bookmark cycling is in progress, it returns the mode to normal, then calls `delete_word_backwards()` and returns `true` to consume the key. It is passed neither to the main window nor to the COMBOBOX default processing.

Therefore this key arrives only when `KeyEventFilter` judges `ActiveControl::AddressBar` = only when the Omnibar is in `Edit` / `Breadcrumb` mode (for the dispatch see [keybindings_guide.md](../../development/keybindings_guide.md)). The `Filter` / `TreeFilter` / `Search` / `Mark` / `Command` / `Tabs` modes are passed to other handlers, so no word deletion happens.

### 4.2 Deletion range

The calculation of the range is held by the pure function `word_delete_range(text, sel_start, sel_end) -> Option<(from, to)>` (`components/address_bar.rs`). Both the production `AddressBar` and `MockAddressBar` call it, so the rule exists in only this one place.

- **When there is a selection** (`sel_start != sel_end`), only the selected part is deleted. If it also pulled in the preceding word, the text being typed would be chopped here and there.
- **When there is no selection**, it skips the delimiters just before the caret and then goes back to the head of the segment before that. The delimiters are `\`, `/`, `:`, space and tab. `C:\Users\user\` → `C:\Users\` → `C:\` becomes shallower one level at a time.
- If the caret is at the head, or the text is empty, it returns `None` and does nothing. Even if the position returned by `EM_GETSEL` exceeds the text length, it is clamped by the length.

### 4.3 Destination (forwarding to the EDIT child)

`EM_GETSEL` / `EM_SETSEL` are messages for EDIT, and the COMBOBOX itself does not receive them. The acquisition of the EDIT child (`hwndItem`) is concentrated in the private helper `AddressBar::edit_child()` (`GetComboBoxInfo`), shared by `set_cue_banner()` / `delete_word_backwards()` / `select_all()` and the private helper `keep_text_across()` behind `close_dropdown()` / `show_dropdown_keeping_text()`. If the acquisition fails, it does nothing.

`select_all()` is included here because of the fix of #1547. Previously it passed `LPARAM(-1)` to `CB_SETEDITSEL` on the COMBOBOX itself, but this message uses LOWORD = start position and HIWORD = end position, and **when LOWORD is `-1` the selection is released**. `LPARAM(-1)` has both words as `0xFFFF`, so it went the opposite way from the intent: even on entering edit mode nothing was selected (`EM_GETSEL` returned the caret at the end like `10..10`), and typing as it was appended to the current path. `EM_SETSEL` has 32-bit positions and `-1` unambiguously means the end.

Only the write-back of the text is done, the same as `set_path()`, by `SetWindowTextW` to the COMBOBOX itself (it is reflected in the EDIT child). This rewrite returns the caret to the head, so afterwards it is put back at the deletion start position with `EM_SETSEL`.

---

## 5. Win32 messages

| Message | Purpose |
| --- | --- |
| `CB_INSERTSTRING` | Inserts history / bookmark items **at the head** (`add_history_display`) |
| `CB_ADDSTRING` | Adds a plain item **to the end** (`add_plain_item` = command candidates) |
| `CB_SETITEMDATA` / `CB_GETITEMDATA` | Storing and fetching the destination string of a history item (the raw pointer of a `Box<String>`) |
| `CB_GETCOUNT` | Getting the item count (scanning for duplicate removal and clearing) |
| `CB_DELETESTRING` | Deleting an item (duplicate removal and `clear_items`) |
| `CB_GETCURSEL` | Getting the drop-down selection index |
| `CB_SETCURSEL` | Removes the automatic selection at the moment of opening the completion candidates (`-1`. It also empties the EDIT, so the string is restored right afterwards. §11.5) |
| `WM_COMMAND` (posting of `CBN_EDITCHANGE`) | Tells the completion about the change of the input after word deletion (to the parent with `PostMessageW`. §11.5) |
| `CB_GETLBTEXTLEN` / `CB_GETLBTEXT` | Getting the item text (the fallback when there is no itemdata) |
| `CB_SETITEMHEIGHT` | Setting the item height |
| `CB_SHOWDROPDOWN` | Opening and closing the drop-down (`show_dropdown` / `close_dropdown` / `show_dropdown_keeping_text`) |
| `CB_GETDROPPEDSTATE` | Whether the drop-down is open (`is_dropdown_open`. Used for the judgment of opening and closing the candidates in §11) |
| `EM_SETCUEBANNER` | Setting the placeholder. Sent not to the COMBOBOX but to the EDIT child (`hwndItem`) |
| `EM_GETSEL` / `EM_SETSEL` | Getting the selection range and repositioning the caret for word deletion (§4), select all (`select_all` = `EM_SETSEL(0, -1)`), and restoring the selection when the drop-down is opened for the completion candidates or closed (`show_dropdown_keeping_text` / `close_dropdown`, §11). All are sent to the EDIT child (`hwndItem`) |
| `WM_SETFONT` | Applying the font |
| `WM_CTLCOLOREDIT` / `WM_CTLCOLORLISTBOX` | Received in the subclass, and returns the brush and text color of the colors passed by `apply_field_theme` (light / dark. Not held in high contrast) (#833, §8) |
| `WM_NCDESTROY` | Removes the subclass (`RemoveWindowSubclass`) |

Supplement:

- `CB_RESETCONTENT` is **not used**. It clears both the list and the EDIT, so the rebuild of the candidates in command mode would lose even the matching word being typed. `clear_items()` repeats `CB_DELETESTRING` from the end.
- `set_path` / `get_path` use `SetWindowTextW` / `GetWindowTextLengthW` + `GetWindowTextW`, not messages (sent to the COMBOBOX, the edit field is the target).
- The `HWND`s of the EDIT child and the drop-down list are obtained with `GetComboBoxInfo` (`hwndItem` / `hwndList`).

---

## 6. Dependencies

| Depends on | Purpose |
| --- | --- |
| `window_state/ui_components.rs` | Held in `UIComponents` as `Option<Box<dyn AddressBarOperation>>` (#983. The real one requires a real HWND, so tests plug in `MockAddressBar`) |
| `window_state/omnibar_controller.rs` | The only entrance of mode transitions (#644 / #676). Visibility switching, the cue banner, candidate injection and history restoration are called from here |
| `window_state/status_ui_controller.rs` | Synchronization of the current path by `set_path`. Overwriting during input is suppressed with the `force` argument (#531) |
| `command_handler/control.rs` | Receives the COMBOBOX notifications (`CBN_EDITCHANGE` / `CBN_DROPDOWN` / `CBN_KILLFOCUS` and so on) and dispatches them to `OmnibarController` |
| `keyboard/handlers/address_bar.rs` | Preprocessing of ↑/↓ (cycling through history / bookmarks; while the subfolder completion candidates are open they pass through to the COMBOBOX. §11 / #1377) and Enter/Esc while the address bar has the focus. Ctrl+Backspace is not forwarded, and `delete_word_backwards()` is called from here (§4) |
| `window_state/omnibar_path_completion.rs` | The state and the asynchronous enumeration of subfolder completion (§11 / #1377) and the scheme input assistance (§11.9 / #1493). Implemented as an `impl` for `OmnibarController`, and runs only in `Edit` mode |
| `components/path_completion.rs` | The pure rules of completion (splitting the input, judging the parents that may be completed, ranking the candidates, §11 / #1377). Has no I/O |
| `components/scheme_completion.rs` | The pure rules of the scheme input assistance (§11.9 / #1493) (judging the input to show for, the row strings, the confirmation strings). The candidates are drawn from `REMOTE_SCHEMES` |
| `windows/main_window_layout.rs` | Placement (`get_handle()` + `DeferWindowPos`) and the decision of the item height |
| `presentation/dark_mode` | `allow_dark_mode_for_window` (#833) |
| `presentation/theme` | The supplier of fonts and colors (`text_primary` / `BreadcrumbColors::field_bg` = `input_field_fill`, the same as the breadcrumb island). It passes via `layout_controller` |

---

## 7. Resource management

- `handle` is destroyed automatically with the destruction of the parent window.
- `theme` (`ComboTheme`) is held as a raw pointer and is not explicitly freed (application lifetime = control lifetime, and the OS reclaims it at process exit). It is a compromise to avoid the double free between the subclass's `WM_NCDESTROY` and Drop. The background brush is destroyed and recreated by `apply_field_theme` on every theme change.
- The itemdata of a history item is a raw pointer from `Box::into_raw` of a `Box<String>`. The only places that free it are the duplicate removal of `add_history_display` and `clear_items()`, and it is not reclaimed at window destruction (a compromise of leaving it to process exit, the same as `theme`). When adding a route that deletes items, you must always follow the procedure of taking it out with `CB_GETITEMDATA` before `CB_DELETESTRING` and doing `Box::from_raw`.

---

## 8. Edit mode on the Mica header band and dark-mode following (#822 / #833)

The `AddressBar` (the system COMBOBOX) overlaps the same rectangle as the default breadcrumb display (#676), and is visible only in the edit-type modes (`Edit` / `Filter` / `TreeFilter` / `Command` / `Search` / `Mark` / `Tabs`). Extending Mica over the header band (#822) created 2 problems for this editing COMBOBOX, which were dealt with in #833.

### 8.1 Fading (plan A: fold the frame extension to 0 while editing)

On the glass surface of an extended frame, the places the system COMBOBOX draws with GDI remain at alpha 0 and fade. The parent (`WS_CLIPCHILDREN`) clips the child combo rectangle, so an opaque back plate cannot be drawn behind it. So **only while in the edit-type modes, the frame extension of the header band is folded to 0 and the band is made opaque** (Mica is given up while editing).

- The effective value is `WindowState::header_mica_effective()` = `header_mica_active && !omnibar_mode.uses_edit_control()`. The frame extension amount, the band clearing of the parent WM_PAINT and the switching of the glass drawing of the children (breadcrumbs / command bar / drive bar) are derived from this one place.
- From `OmnibarController::set_mode`, through which all mode transitions pass, it calls `LayoutController::apply_header_backdrop`, which applies in one go the frame extension (0↔band height), the glass switching of the children and the band repaint on entering and leaving editing. It does not change the dark / backdrop attributes, so it is light and no flicker occurs.
- On an unsupported OS (`header_mica_active == false`) the effective value is always false, so the extension stays 0 and opaque and does not change, keeping the conventional display.

### 8.2 Dark following (A': subclass the COMBOBOX and return a dark color with WM_CTLCOLOR)

Even if the band is made opaque by plan A, if dark mode is not applied to the system COMBOBOX itself, it stands out with a white background and black text on a dark theme. It is made to follow with `apply_field_theme(is_dark, field)`.

- To the COMBOBOX itself and the drop-down list, `AllowDarkModeForWindow` + `SetWindowTheme(DarkMode_CFD)` are applied, darkening the non-client area (the drop-down button / border / scroll bar).
- **No theme is applied to the EDIT child.** Applying `DarkMode_CFD` makes the theme drawing suppress the sending of `WM_CTLCOLOREDIT`, so a dark brush can no longer be returned (measured). The background and text color of the EDIT are given by the dark brush that `WM_CTLCOLOREDIT` returns.
- The system COMBOBOX handles the `WM_CTLCOLOREDIT` / `WM_CTLCOLORLISTBOX` sent by the internal EDIT / list itself and does not forward them to the parent, so **the COMBOBOX itself is subclassed with `SetWindowSubclass`** to catch them (they cannot be received in the main window).
- The colors are the same `BreadcrumbColors::field_bg` (= `input_field_fill`, the background) / `text_color` (the text) as the breadcrumb island (#2609). `LayoutController::apply_theme_all` passes them from the same derivation as the breadcrumbs (`Theme::breadcrumb_colors()`), so the color of the surface does not jump when switching to edit mode. They are also the same tokens as the island of the DriveBar ([drive_bar.md](drive_bar.md) §7).
- **It is painted even in light mode.** `field` is passed as `Some`, and the brush is made even in light mode. Only high contrast (`BreadcrumbColors::high_contrast`) gives `None`, and only then is no brush held and drawing left to the system default.

---

## 9. Breadcrumb hit-testing and flyouts (#676 / #825)

`BreadcrumbBar` is own-drawn with no child windows, so the meaning of a click position
is decided by the 4 values of `HitZone` (`breadcrumb_bar/state.rs`).

| Zone | Position | Behavior |
| --- | --- | --- |
| `Segment(i)` | On the label / back plate of a segment | Moves to that level (`BreadcrumbSegmentClicked`). **A right-click is a context menu** (#1714, §9.3) |
| `Chevron(i)` | On the chevron **right after** segment `i` | Flies out the child folders of `i` (#825) |
| `Overflow` | On the "…" that indicates folding for lack of width | Flies out the folded ancestors (#825) |
| `Blank` | Anything else | To edit mode (`BreadcrumbEditRequested`) |

- **A chevron is placed right after every segment** (including the last = current). The chevron of the
  current shows the children of the current folder, and the one before it shows the **siblings** of the
  current folder (the same as Explorer).
- Zones must not be mixed. If the chevron were included in `Blank`, every press would enter
  edit mode (a review comment on #676).
- Hover back plates enter and leave with a short fade (#682. Enter 167ms / leave 83ms). On the Mica band (#822) no background is painted and the glass shows through, so, as with the command bar, they are overlaid with an ARGB fill by `AaCanvas::fill_round_rect_alpha`. A press does not fade, because it is a tactile response. For details see [Theme 5.5](theme.md)
- Hover / pressed back plates are held by all three of the segment, the chevron and the "…" (what can be
  pressed is made to look pressable). The corner radius and the border drawing in high contrast are in the one place `draw_backplate`.

### 9.1 Fetching the child list is asynchronous

Enumerating the child folders is I/O to the FS (HTTP for the cloud), so if run on the UI thread, it
freezes the moment it is pressed. It rides on **the same job, the same Concurrent lane and the same
notification route** as the tree expansion, and only the destination is distinguished with
`ExpansionTarget::BreadcrumbFlyout` ([async_message_flow.md](../../architecture/async_message_flow.md) §2).

1. Chevron press → **post** `BreadcrumbFlyoutRequested { segment_index: Some(i), x, y }`
   (unlike notifications that originate from other child windows, it is not sent synchronously. The parent
   rewrites the state of the bar to show the waiting chevron, so a synchronous send would double-borrow
   with the `&mut BreadcrumbState` of `wnd_proc`)
2. `OmnibarController` resolves the FS with `Navigator::resolve_fs` (= `FileSystemRouter`) and submits
   `request_tree_expansion`. **While waiting, that chevron is drawn in the pressed state** (the UI does not
   stop, so this is the only clue)
3. Completion → after confirming the 3 points that the `job_id` matches, the same segment points to the same place, and it is still in breadcrumb mode,
   it opens the own popup (#853) (the `MenuBuilder` is assembled inside `popup_host::with_state`.
   `show_flyout_menu` of `omnibar_controller.rs`). That it is a modal loop that does not return until closed, and therefore synchronous,
   does not change, and the borrow of `WindowState` is split into the 3 sections before opening / during the menu / after closing
   (#1725; [popup_menu.md §1.1](popup_menu.md#11-only-popup_host-opens-it-1725))
4. Selection → `NavigationController::navigate_to_path`

- Leaving the FS resolution to `Navigator` is because section pseudo roots (`drives://` and the like), the cloud, archives and
  connection file systems are covered by one route. The tree side's `populate_tree_children` is a branch that presupposes a node handle, so it
  cannot be used. A cloud that is not signed in is guided to the same sign-in confirmation as the tree.
- The flyout of "…" is **synchronous**. The folded ancestors have both their labels and their destinations in the segment list, so
  no enumeration is needed.
- Items are at most 100 (`FLYOUT_ITEM_LIMIT`). The excess is shown as a disabled item indicating the remaining count (silently cutting would be
  misread as "everything is shown"). When there are 0 items, a disabled item also says "No subfolders".
- **When the enumeration fails, it is not opened as an empty list.** Showing access denied or a communication break as "No
  subfolders" would falsely tell the user that a folder that merely could not be read is empty, so it is sent to
  `ErrorPresenter`.
- The icon of an item is the Fluent `Folder` glyph put on with `MenuBuilder::add_icon_item` (the same route as #678.
  No icon in high contrast, #1110).
- The item names of known folders (Desktop, Downloads and the like) are listed with the same localized names as the breadcrumbs
  (#2429. `known_folder_names::localized_name` is passed to `flyout_children`).

### 9.2 Exposure to assistive technology (#1222 / #825)

The chevrons are also exposed as items alternating with the segments (the exposure order `2i` is segment `i`, and `2i+1` is its
chevron. The definition of the mapping is `item_kind_of` of `accessible.rs`). If they were not exposed, there would be no means
for assistive technology to reach the flyout.

- The role of a chevron is `ROLE_SYSTEM_BUTTONMENU` + `STATE_SYSTEM_HASPOPUP`, and the default action is
  "Expand".
- **A chevron that has no rectangle (a folded ancestor, or the part squeezed at the right edge) is disabled** and is not given
  a default action either. This is because the position to open at cannot be decided and nothing would happen even if executed (the ancestor
  itself can be moved to from the segment item).
- Availability changes with the width of the band, so the availability list of the chevrons is put into `BarSignature.states` and
  `EVENT_OBJECT_STATECHANGE` is emitted. If this were a fixed value, a chevron that says "can be pressed" would remain on the
  assistive technology side.
- "…" is not made an item. Its role (moving to the folded ancestors) is fulfilled by the segment items lined up as
  `OFFSCREEN`.

### 9.3 Right-click menu of a segment (#1714)

Right-clicking a segment shows a menu whose target is **the folder that segment points to**.
It follows the breadcrumb right-click of Files v4.1.5, and lets you send an ancestor or the current folder to
another place without moving to the current location.

| Item | Behavior |
| :--- | :--- |
| Open in New Tab | A background tab of the active pane. It joins `tab_ops::open_path_in_background_tab` of #1418 (the setting `window.new_tab_find_existing` (#1712) also takes effect as it is) |
| Open in Other Pane | `NavigationController::open_path_in_other_pane`. **In single-pane display, it makes two panes and then opens** (#1496. The first version stopped with a warning toast following the sync of #869 and the swap of #1393, but whereas those take the contents of the opposite pane as material, here the target is passed by the caller and what is missing is only the container, so it can be made). A right-click on the list / tree and the command `open-in-other-pane` are also the same merge point |

- **It is shown only over `Segment(i)`.** The chevron, "…" and blank each have a meaning specific to the left click, and
  the target folder is not decided either. Looking even at whether the press and the release are on the same segment is
  the same discipline as the left click, and the judgment is in the one place `event_handler::context_menu_segment`.
- The pressed back plate is not drawn (invoking a context menu gives no tactile response). The record of the press position is
  also a separate `right_pressed` from the left, and mixing them into one would match zones for a pair pressed with the left and released with the right,
  and run the action of a button that was not pressed.
- The notification **posts** `BreadcrumbContextMenuRequested` (the popup is a modal loop that
  does not return until closed, so making it synchronous would make it run inside the bar's `wnd_proc` while holding the mouse capture).
  What opens it is, as with the flyout, the own popup (#853) of `popup_host::with_state`.
- Execution does not route `WM_COMMAND` to the parent, but **branches directly on the return value after the menu closes** (the same form as the
  chevron's flyout). The target is in the scope of `OmnibarController::on_breadcrumb_context_menu_requested`,
  so putting it on `IDM_TAB_OPEN_IN_NEW_TAB` (which picks the target from `last_focused_pane`) would
  open the focused row rather than the segment that was pressed.
- The breadcrumbs are mouse-only with no `set_focus`, so there is no invocation from the keyboard (`Shift+F10` / the menu key).
  The exposure to assistive technology (§9.2) also keeps the default action as move / expand.

### 9.4 The breadcrumb island (#2609)

The breadcrumbs overlap the same rectangle as the COMBOBOX of edit mode, so that the appearance does not jump on entering and leaving editing,
the whole band is drawn as **an island that looks the same as the input field** (`draw_field` of `breadcrumb_bar/renderer.rs`).

- **The rectangle and shape of the island.** Over the whole client area (the same rectangle as the COMBOBOX of edit mode, `field_layout`), the face is drawn with
  `BreadcrumbColors::field_bg` (= `input_field_fill`) and the edge with a 1px border of `field_border` (= `control_stroke_default`).
  The corner radius is `BREADCRUMB_FIELD_RADIUS` (4px, DPI-scaled), and 0 in high contrast (#905).
  The rectangles of the segments and so on are moved inward vertically by border 1px + margin 1px (`field_inset`, at least 2px).
  So that it is placed with alpha 255 even on the Mica band (#822), the rounded fill of GDI+ is used, and after drawing the rounded area is made opaque with
  `opacify_round_rect`.
- **Aligning with the face of edit mode.** The background of the COMBOBOX when editing is passed by `LayoutController::apply_theme_all` from the same derivation
  (`field_bg` of `Theme::breadcrumb_colors()`) to `apply_field_theme` (§8.2). If chosen separately,
  fixing only one would make the color of the face jump on switching.
- **Hover of the whole band.** While the cursor is over the band, the face of the island is moved toward the hover color regardless of the position
  (`BreadcrumbState::field_hover`. Entering and leaving are a short fade, `WM_TIMER` ID 2 = `FIELD_HOVER_FADE_TIMER_ID`).
  The timer is kept separate from the per-segment hover (ID 1). In non-high contrast the face is interpolated from `field_bg` to
  `field_hover_bg` (the middle of `input_field_fill` and `input_field_hover_fill`), and in high contrast the face is not
  changed and only while hovering the border is made `hover_stroke` (because an intermediate color of the face cannot be made. The same rule as the DriveBar).
  The back plates of the segment, chevron and "…" sit on the face of the island, so `hover_bg` (= `input_field_hover_fill`) and
  `pressed_bg` (= `input_field_pressed_fill`) are values composited onto the face of the island.
- **The hit test looks at the vertical direction over the whole band.** The rectangles of the segments and so on are moved inward vertically, but the vertical of `hit_test` is judged not by
  the rectangle but by the whole client (`0..client_height`). This is so that a click at the position of the border does not fall into `Blank` (= entering edit mode).
  Outside the band (a position released outside during `SetCapture`) is `Blank` as before.

---

## 10. Immediate execution of a user command on keystroke (#1538)

When the string confirmed in `Edit` mode matches the `alias` of `[[user_commands]]` (#1344), that registration is
launched. It is the equivalent of Total Commander's Alias: typing `np` and pressing `Enter` opens the editor
(it is confirmed by keystroke rather than chosen from a list. The rules of aliases are in
[user_commands.md](../operations/user_commands.md#4-aliases-1344)).

### 10.1 Conditions for launching (suppressing misfires)

So that arbitrary input does not lead to an external process launch, the condition is only when all 3 are satisfied. The judgment is in the one place
`command_registry::user_entries::address_input_command`.

| Condition | Content |
| :--- | :--- |
| Word form | It matches `is_well_formed_word` (`^[a-z0-9]+(-[a-z0-9]+)*$`). An input that contains `\` `/` `:` `.` `%` `~`, spaces or uppercase letters is structurally excluded |
| Exact match | The lookup is `find_by_alias` = the same rule as the palette and `[keybindings]`. It does not go through the palette's prefix match / partial-match scoring |
| Registered | Writing an alias is itself the consent to this feature (`alias` is an optional field). If it is not written, nothing happens |

The point is that it launches **"because it is not in the shape of a path", not "because it could not be resolved as a path"**.
If a failure of resolution were taken as the material, a mistyped path would fall straight into an external process launch.

The judgment **does not tidy up** the passed string (it does not even drop leading and trailing spaces). If the input were reshaped before the gate,
the set of "excluded" would disagree with the caller's normalization (review P2 of PR #1647). `np ` is treated not as a word but as
a path.

The judgment "if a folder with the same name actually exists, that one takes priority" is **not included**. Confirming existence
(`Path::exists` and the like) stops the UI thread for tens of seconds on an unreachable network drive
(#881 / #1192). Path priority is decided by the form.

### 10.2 Order and entry points

The judgment is placed **after** `handle_return_key` has passed the input through `normalize_address_input`. A one-character input
first receives drive-letter completion (`n` → `N:\`) and thereby leaves the word form, so the conventional operation of typing a drive letter is not
eaten by an alias (`a_single_letter_alias_loses_to_the_drive_letter` pins the order).

**Dropping leading and trailing spaces comes after the judgment** (#1894). `handle_return_key` receives from `address_bar_inputs()` the two values
"the value to pass to the word-form judgment (unshaped)" and "the value to resolve as a place (with leading and trailing spaces dropped)", and
passes the former to the gate. If the dropped one were passed, `np ` would enter the word form and **the branch of external process launch would
widen depending on the presence of a space**. The order is split by the return value rather than left to the order of statements, because if it were placed inside `handle_return_key`, which needs a `WindowState`,
it could not be measured from tests (#1538 confirmed this by running a control build on the real machine). The reason for dropping the spaces itself is on the side of
[path_handling.md](../filesystem/path_handling.md#43-drive-letter-completion-issue-102).

**The only entry that allows immediate execution on keystroke is this one (the Omnibar's `Edit`).** The Goto dialog, argv / IPC and
the history drop-down are entries that receive a "place", so they are not passed through. When an entry is added, the direction in which it fails
(not launching) is the safe side.

Before executing, it folds the mode and returns the focus to the pane (the same order as the palette's `execute_selected_command`), and
the launch itself is left to `UserCommandController::run_by_alias`. The toast for when the macro values are not all available
is also shared. It does not navigate, so it does not remain in the path history.

The loading of the settings (`ConfigRepository::load` has no cache) runs only once after passing the gate of the word form.
That is why `address_input_command` receives the settings as a closure, and `config.toml` is not parsed
every time a path is typed.

---

## 11. Subfolder input completion (#1377)

While a path is being typed in `Edit` mode, candidates of child folder names according to the last segment being typed are shown in the
drop-down. The pure rules are in
[`components/path_completion.rs`](../../../../src/presentation/components/path_completion.rs),
and the state and asynchronous enumeration are held by
[`window_state/omnibar_path_completion.rs`](../../../../src/presentation/windows/window_state/omnibar_path_completion.rs)
(an `impl` for `OmnibarController`). The same pure rules
(`components/path_completion.rs`) have been extended as they are to other input fields such as the move-destination dialog (§11.7, #2317).

### 11.1 How the input is split and the parent to complete

The input is split at the last separator (`\` / `/`) into "the spelling of the parent" and "the part being typed" (`split_input`).
The inside of `scheme://` (such as while typing a host name) is not split — splitting would try to enumerate a
non-existent parent.

What is completed is **only places that can be reached by appending a name** (`parent_location`).

| Target | Judgment |
| --- | --- |
| Absolute physical path | Under a drive root (`C:\`), or a UNC whose share name is complete (`\\nas\share\`). Relative paths and one that stops at `\\server\` (enumeration of shares) are excluded |
| SFTP / FTP / WebDAV / S3 | The host must be filled in (`sftp://host/`). While the host is being typed it is excluded |
| Seafile | Only when the host is filled in and it is **inside a library** (the path is not empty). The children of the root (the library list) have the library name as the display name, while the segment of the boundary path is the repo_id, so appending a name would build a segment that is not a repo_id and give a 404 (#2537). Inside a library the name and the segment match |
| MEGA | **Excluded at every level**. For `mega://<email address>/<node handle>/…` the whole authority is the email address and the segment is always a node handle (not a display name. Because the same name can line up in the same folder). Appending a name would build a segment that is not a handle (#2536) |
| WPD (`wpd://`) | Excluded from completion (the device name is a friendly name and is opened from the list of `devices://`. The path inside a device is `wpd://<device name>/<storage>/…`, and the parent of the root is the `devices://` heading. #1401) |
| Excluded | ID-based clouds (Google Drive / Box. Appending a name points nowhere, for the same reason as #1366), URL-type clouds, the shell, search results, archives (`archive://`) |

Archives are excluded because the FS of an archive has **resolution itself** open the archive (for a nested one, extracting the inner one to a temporary file), which is
synchronous processing. Resolution is done on the UI thread, so the screen would stop every time a separator is typed.

### 11.2 Order of candidates

The child folder names are matched against the part being typed (`rank`. Case is ignored).

- The part being typed is empty … everything.
- 1 character … prefix match only (a partial match of 1 character hits almost everything and does not narrow).
- 2 or more characters … prefix matches first, followed by partial matches.

Within a group they are ordered ignoring the case of the name, and cut at `CANDIDATE_LIMIT` (500) at most.
A row of "N more" indicating the excess is not placed. A row of the COMBOBOX, when selected, is copied as it is into the EDIT,
so such a row would be a fake candidate that can be selected. Typing more can narrow it down, so just showing it
as it reaches the upper limit is enough.

The string of a candidate is made from **the spelling of the parent the user typed + the folder name** (`candidate_text`).
It is not reassembled into the display form (the look that `address_bar_path` builds) because that avoids rewriting the user's spelling.
However, for a URL-type parent (`sftp://` and the like), the parsing percent-decodes the segments, so the name is
encoded with `encode_segment`, the same as the display form's writing out, before being appended. If appended raw, a folder
named `a%20b` would point to `a b`. A physical path is appended raw.

### 11.3 Asynchronous enumeration and matching

The enumeration of children is I/O to the FS (HTTP for the cloud), so it rides on
**the same job, the same Concurrent lane and the same notification route** as the breadcrumb chevron flyout (#825), and only the destination is distinguished with
`ExpansionTarget::PathCompletion` ([async_message_flow.md](../../architecture/async_message_flow.md) §2).

- Keystrokes to the same parent only re-narrow the already fetched list and do not re-enumerate (the enumeration is thrown again only when `PathCompletionState::parent_text`
  changes). What was typed further while fetching is narrowed with the input at the time of arrival.
- A parent whose enumeration failed (access denied, a communication break) is also **held as an empty list**. There is no need to interrupt the input field being typed in
  with an error, and when moving with `Enter` it appears there as a normal error.
- As with the flyout, the resolution of the FS is left to `Navigator::resolve_fs` of the active pane. Even when resolution fails, such as for a cloud
  that is not signed in or a connection target that is not connected, it **silently does not complete** (because a sign-in
  confirmation cannot be shown at every keystroke).
- On arrival (`on_path_completion_ready`), it confirms the 3 points of whether it is the request it submitted (`job_id` matches), whether it is still in `Edit` mode, and
  whether the parent of the current input has the same spelling, and then shows the candidates. If they do not match, it discards them.
- The handling of hidden folders is the same resolution as the list, tree and flyout (`DirectoryListingController::resolve_visibility`,
  #835 / #1457).

### 11.4 Keys and notifications

While the candidates are open (`OmnibarController::path_completion_open`), the meaning of the following keys and notifications changes.

| Key / notification | While the candidates are open | When the candidates are closed |
| --- | --- | --- |
| `↑` / `↓` | Passes through to the COMBOBOX and selects a candidate (does not move) | Cycling through history / bookmarks (as before) |
| `Tab` | Confirms the selected candidate (the first if none) (`accept_path_completion`). Appends the same separator as the parent to the end and starts the completion of the next level in succession | Focus cycling (as before) |
| Click (`CBN_SELENDOK`) | The same confirmation as `Tab` | Does nothing (the move to history / bookmarks is on the `CBN_SELCHANGE` side below, as before) |
| `Esc` | Closes only the candidates (path editing continues). Pressing again ends the path editing itself as before | As before (folds the mode and returns to the breadcrumbs) |
| `Enter` | Remains the existing route (navigates to the EDIT string, = the string of the selected candidate if there is one) | As before |
| `CBN_SELCHANGE` (selection change by arrows) | Swallows it (does not fall to history navigation) | History navigation (as before) |

"The selected candidate" is taken **only when the EDIT string matches that row**. The COMBOBOX automatically selects a row that prefix-matches the
EDIT string at the moment of opening, so looking only at the selected row would confirm with a candidate that was not typed
(`show_dropdown_keeping_text` also undoes this automatic selection right after opening for the same reason).

### 11.5 Distinguishing from programmatic rewrites

Rewrites by `set_path()` (cycling through history / bookmarks, restoring by `Esc`) do not start completion.
`edit_changed_by_user()` judges it by comparing the unmatched record that `set_path()` wrote with the current string
(it compares by string and not by the presence of a notification, so it does not depend on whether `SetWindowTextW` emits `CBN_EDITCHANGE`). The record is **used up by one match**. If it were left, even the case where the string
right after confirming with `Tab` is returned to by keystrokes (typing `zz`, the candidates close with no match, and returning with Backspace) would be mistaken for a rewrite.

Word deletion (`Ctrl+Backspace`, §4) is the user's edit that does not go through `set_path()`, so after the deletion it **posts**
`CBN_EDITCHANGE` to the parent by itself. The completion follows regardless of whether `SetWindowTextW` emits a notification, and if the real notification also comes,
it only re-narrows the same input twice and does no harm (it is a post because a send would make the key processing enter the parent's `wnd_proc`
while holding `&WindowState`).

When opening the candidates (`show_dropdown_keeping_text`), it removes the automatic selection at the moment of opening with `CB_SETCURSEL(-1)` and
then restores the string and the selection. If the selection remained, the first `↓` would advance to the 2nd row and skip the first candidate.

Closing (`close_dropdown`) is protected the same way (#3045). On close-up the COMBOBOX copies the row that prefix-matches the EDIT into it,
so without the protection `Esc` replaced `…\col` with the candidate `…\colors`, and `Ctrl+Backspace` — whose shortened text (`…\nf3026\`) is a prefix of every row
under the old parent, and whose change of parent closes the candidates — replaced it with the first row. Both routes reach the one `close_dropdown`
(`hide_path_candidates`), which puts the string and the selection back. Only the bounds of the selection come back: once the COMBOBOX has rewritten the EDIT, a selection made leftward with `Shift+←` returns with the caret on its upper end, because `EM_SETSEL` cannot make a leftward selection (measured: `EM_SETSEL(8, 5)` leaves the caret at 8). When the close-up leaves the EDIT alone, the selection is kept as it is, direction included. Close-ups the COMBOBOX makes on its own — for example `F4`, `Alt+↑` / `Alt+↓` or the arrow button — do not go through it and are not covered.

All the routes that leave `Edit` mode (confirmation, `Esc`, loss of focus, transition to another mode) pass through the one place
`OmnibarController::set_mode`, so calling `cancel_path_completion` here
(canceling the enumeration in progress, closing the candidates, and returning the drop-down to the history with `rebuild_history_items()`)
leaves no cleanup undone.

### 11.6 Entries not supported

What has completion is only the Omnibar's `Edit` and the input fields of the move-destination and destination dialogs (§11.7). It has not been extended to
input fields that do not type the place of a folder, such as rename, new creation and name input.

### 11.7 Extension to the move-destination and destination dialogs (#2317)

The same completion is also attached to the move-destination (Goto, `L`) dialog, the copy / move destination dialogs (single pane, the 2-pane confirmation of #1403, and
copy / move under another name), the extraction destination dialog, and the link creation destination dialog (all of them in
[`dialogs/file_operation_dialog.rs`](../../../../src/presentation/dialogs/file_operation_dialog.rs),
opted in with `FileOperationDialog::with_path_completion`).
Uses that do not type the place of a folder, such as rename and name input, are out of scope.

The Omnibar can use the COMBOBOX drop-down as it is, but the input fields of these dialogs are a single
`EDIT` (§4), so the configuration is split.

- **The rules** share the same
  [`components/path_completion.rs`](../../../../src/presentation/components/path_completion.rs)
  as §11.1 to 11.3. The judgment of the parent to complete (an absolute physical path, a UNC with a share name, SFTP/FTP/WebDAV/S3, Seafile inside a library. MEGA is excluded at every level.
  Google Drive/Box, archives, the shell and so on are excluded) is also unchanged.
- **The state machine** is the new Win32-free
  [`components/path_completion_session.rs`](../../../../src/presentation/components/path_completion_session.rs)
  (`PathCompletionSession`), which manages keystrokes, candidates and selection, and returns the effects to be reflected on the screen as values.
- **The candidate window** is handled by the `CandidatePopup` of the new
  [`dialogs/path_completion_popup.rs`](../../../../src/presentation/dialogs/path_completion_popup.rs)
  (a `WS_POPUP` of `WS_EX_NOACTIVATE` + a single `LISTBOX`). It shows at most 10 rows directly below the input field
  (above if it does not fit) and matches the color scheme of the dialog. **It does not take the focus**
  — the input field must keep receiving keystrokes, and if the candidate window activated it would collide with the rule of closing the candidates by the input field's `WM_KILLFOCUS`.
  Confirmation by a click does not go through the default focus movement, and tells the dialog the pointed row with
  `WM_NF_PATH_COMPLETION_PICK`.
- **The submission of the enumeration and the receipt of completion** are held by the `DialogPathCompletionController` of the new
  [`windows/window_state/dialog_path_completion.rs`](../../../../src/presentation/windows/window_state/dialog_path_completion.rs)
  on the main window side. The dialog is modal and does not hold the state of the main window, so it
  requests with `AppMessage::DialogPathCompletion` (`Start` / `Cancel`, a synchronous send), and throws the enumeration with the same `request_completion_listing` as the address bar's completion
  (#1377) (the `TreeExpansionJob` of `ExpansionTarget::DialogPathCompletion`). The completion reaches the main window as `TreeExpandComplete`, and after matching with the record
  (`UIComponents::dialog_path_completion`. A modal is one at a time, so one), and
  closing the borrow, it is forwarded to the dialog by `WM_NF_PATH_COMPLETION_LISTING` (a synchronous send with `SendMessageW`, with `LPARAM` a pointer to
  `DialogPathListing`). For details see
  [async_message_flow.md](../../architecture/async_message_flow.md) §2.
- **Keys**, only while the candidates are open: ↑↓ = candidate selection (copies the string of the selected row to the input field),
  `Tab` = confirm and start the completion of the next level in succession, `Esc` = close only the candidates (the dialog is not closed),
  `Enter` = OK with the displayed string as it is. For `Tab` and `Esc`, because the modal dialog's message pump
  (`IsDialogMessageW`) preempts these 2 keys, `WM_GETDLGCODE` returns `DLGC_WANTMESSAGE` only while the candidates are open,
  and they are received on our own. If the candidates are closed, as before ↑ = cycling through history,
  ↓ = cycling through bookmarks (`DialogMode`), `Tab` = focus cycling, `Esc` = cancel of the dialog.
- **The triggers for closing** are the input field's loss of focus (`WM_KILLFOCUS`), the movement of the dialog (`WM_MOVE`),
  deactivation (`WA_INACTIVE` of `WM_ACTIVATE`), and the destruction of the dialog (an enumeration in progress is also canceled).
- The user's keystroke (an `EN_CHANGE` that is not a programmatic rewrite) returns the cycling mode of history / bookmarks
  (`DialogMode::History` / `DialogMode::RegisteredFolder`) to `DialogMode::Normal`.
  The confirmation during cycling returns the place of the history / bookmark chosen by the cycling and not the string of the input field, so
  without returning, the string typed (confirmed by completion) would be thrown away (for the bookmark cycling see also
  [registered_folders.md](../operations/registered_folders.md) §3.1).

### 11.8 Parent of a folder alias (#1461)

**Only the entries that expand an alias at confirmation too (`Edit`, the move-destination dialog, and the destination dialogs of copy / move / extract / link, §12.4)**:
when the parent is in the form `/name\`, `/name/sub/` or `~\` (`is_alias_parent_form`), the place expanded by the rule of §12 is made
the parent of the enumeration (`path_completion::resolve_parent`. It tries the expansion only when the ordinary parent judgment `parent_location` did not decide).
The string of a candidate is made **not after the expansion but in the user's spelling** (`/proj\src`).
The expansion is used only to decide the place to enumerate, and it is expanded once more at confirmation (Enter).

- `/$label\` is **not completed**. Matching a label involves a query to the drives (enumeration of volumes), and
  it would hit the drives triggered by a keystroke.
  `//srv\` (UNC-like), `/` alone and `~user\` are also excluded.
- A parent that cannot be expanded (an unregistered name, a place where the rest cannot be appended) just shows no candidates without showing an error.
  The policy of not interrupting the input field being typed in with an error is the same as §11.3.
- **What completion expands is limited to the entries that also expand at confirmation.** If completion alone expanded at an entry that does not expand an alias at confirmation,
  the candidate `C:\p\src` shown and the `\proj\src` (root-relative) opened at confirmation would be different places.
  The per-entry switch is carried as `FileOperationDialog::with_location_aliases`
  (attached by the move-destination dialog and the 4 kinds of destination dialogs. Extended to the destinations in #2706) → `PathCompletionSession::with_location_aliases` → the request's
  `location_aliases` → the argument of `request_completion_listing` (the Omnibar is always true).
- The state machine of the move-destination and destination dialogs (`PathCompletionSession`) has no list of registrations, so
  if `is_alias_parent_form` is true it asks the main window to enumerate **by the form alone**. Whether it can be expanded is decided on the main window side, and
  if it cannot, no enumeration is thrown (the request is left without a response and no candidates appear).

### 11.9 Scheme input assistance (#1493)

When an empty field or a partially typed scheme name is entered in `Edit` mode, the connection file system schemes that can be typed by hand
(`sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` /
`seafilehttp://` / `mega://`) are lined up with descriptions in the same drop-down. The rules are held by
[`components/scheme_completion.rs`](../../../../src/presentation/components/scheme_completion.rs).

- **The source of the candidates** is `domain::virtual_path::REMOTE_SCHEMES`. The parser (`VirtualPath::from_string`), the
  display writing out and the protocol display name of the connection list also draw from the same table, so adding a scheme also lines it up in the candidates.
  Only the wording of the descriptions is drawn per kind (`address-scheme-*`) because `fl!` can take only literal keys, and
  an exhaustive `match` stops the addition of a kind at compile time.
- **The input to show for** is only when, after removing leading and trailing spaces, it is empty or in the form `letter alphanumeric* (":" "/"?)?`.
  An empty field gives all of them, and `s` is a prefix match on the name (case is not distinguished). Once `:` has been typed it becomes
  only an exact match of the name, so it does not appear for `d:` (a partially typed drive letter). Once `sftp://` has been typed it is excluded,
  and from the separator after the host it switches to the subfolder completion of §11.1. `C:\`, `/name` and `~` do not
  fit the form, so they do not appear. `sftp:/` is split at `/` by `split_input`, so the judgment of the scheme is made
  before the subfolder completion.
- **It narrows synchronously from a table**, so there is no enumeration job (`PathListing::Schemes`). If one returns to
  scheme input during the enumeration of subfolders, the enumeration in progress is canceled.
- **The row string and the confirmation string are held separately** (`CompletionRow`). A row is `sftp://  —  description`
  (the separator is the same as the rows of command mode, #1355), and when selected with the arrows this string is copied into the EDIT.
  On confirmation (`Tab`, click), `sftp://` is written, the caret is put at the end, and the user moves on to typing the host name.
- **`Enter`** confirms, without navigating, only when the EDIT string matches a scheme row (when selected with the arrows)
  (`OmnibarController::accept_scheme_on_enter`). This is because the copied row string is not a place that can be opened.
  The judgment is made by the EDIT string alone (`scheme_completion::accept_for_row`) and does not look at whether the candidates are currently
  lined up. Even if the candidates alone are closed with `Esc` after selecting with the arrows, the COMBOBOX leaves the copied row in
  the EDIT. An input that does not match a row (just typing `c`, etc.) navigates as before, so
  drive-letter completion (`c` → `C:\`) is not robbed by the candidates. For a folder row the copied string is a path that can be opened as it is, so `Enter` moves as before.
- The handling of `↑` / `↓`, `Esc` and `CBN_SELCHANGE`, and the cleanup when leaving `Edit`, are the same as §11.4 / §11.5.
  That while the candidates are open `↑` / `↓` select a candidate instead of cycling through history, and `Tab` confirms instead of
  cycling the focus, is also the same. The candidates open even for an empty field or a single character of a scheme name (`s` / `d` and so on), so `Tab` during that time does not move to the next stop
  and writes `sftp://` and the like (if the candidates are closed with `Esc`, the conventional cycling).
- Out of scope: the roots of clouds (`gdrive://root` and the like) and the pseudo roots of sections (places, not schemes, that
  can be reached from the tree or Home), the `\\` of UNC, and the input fields of the move-destination and destination dialogs (§11.7).

---

## 12. Folder aliases (#1461)

What was typed in `Edit` mode, the move-destination (Goto, `L`) dialog, and the destination dialogs of copy / move / extract / link (#2706)
is expanded to an **alias of a bookmark, a built-in folder name, a volume label or Home** and then opened
(in the destination dialogs it is used as the destination). It is an operation of jumping to a fixed place with a short name. The rule (the conversion of the string)
is in [`application/location_alias.rs`](../../../../src/application/location_alias.rs)
(`expand` / `is_valid_alias` / `BuiltinFolder`), and the injection of real-machine information is in
[`presentation/location_alias_sources.rs`](../../../../src/presentation/location_alias_sources.rs)
(`AppAliasSources`). The rule is a pure function that receives the registration list, the known folders and the volume enumeration through the
`AliasSources` trait, and the application layer does not depend on infrastructure
(the substance of the enumeration is injected by the presentation side).

### 12.1 Format and resolution order

| Input | Expands to |
| --- | --- |
| `/name[\rest]` | The `alias` of a bookmark, or a built-in name if there is none |
| `/$label[\rest]` | The root of the drive whose label matches (§12.2) |
| `~[\rest]` | The home folder (`FOLDERID_Profile`) |

- Both `\` and `/` are accepted as separators, and the matching of names and labels ignores case.
- The resolution order of `/name` is **the `alias` of a bookmark (the first in registration order) → a built-in name → not an alias**.
  The built-in names are `home` `desktop` `documents` `downloads` `music` `pictures` `videos` (known folders.
  `home` is the same home as `~`), and the user definition takes priority over the built-in (giving a bookmark the same `alias`
  overrides the built-in).
- If it is neither, it is **the input as it is** (`AliasOutcome::NotAlias`). `/foo` is interpreted as root-relative as before. However, the destination dialogs make it an error here
  (§12.4. The judgment of the form is `alias_form_name`).
- **A built-in name and a registered `alias` take priority over a root-relative path with the same spelling.** For example, even if the working tree is
  at `C:\home\…`, `/home/workspace` is expanded not to `C:\home\workspace` but to under Home.
  When you want to write it root-relative, start with `\` as in `\home\workspace` (only those starting with `/` are subject to expansion).
- Forms that are not made candidates: `//srv/share` (UNC-like), `/` alone, `/\x`, `/$` alone, and `~user` (Home only when `~` is immediately followed by
  the end or a separator).
- The real path of a built-in folder is not checked for existence. This is so that confirmation does not stop on a known folder
  redirected to a NAS, and the check of existence is done by the ordinary navigation after the expansion (the same as the reason §10.1 does not use `Path::exists`, #881 / #1192).

### 12.2 Volume label (`/$label`)

Only when it starts with `/$` are the labels of local drives enumerated and looked up
(`local_volumes` of [`infrastructure/volume_labels.rs`](../../../../src/infrastructure/volume_labels.rs)).

| Match | Result |
| --- | --- |
| 1 | The rest is appended to the root of that drive (`E:\`) |
| 0 | `AppError::VolumeLabelNotFound` (`error-volume-label-not-found`) |
| 2 or more | `AppError::VolumeLabelAmbiguous` (`error-volume-label-ambiguous`). It lists the candidate drives to tell the user, and does not silently choose the first |

What is enumerated is only fixed disks, removable drives, CD-ROMs and RAM disks, and the following are **left out**.

- **Network drives**: because getting the label (`GetVolumeInformationW`) touches the share destination and stops the
  UI thread for tens of seconds on an unreachable NAS (47 seconds at worst on the development machine's `L:`). The judgment of the kind (`GetDriveTypeW`) involves no
  I/O, so it is looked at first, and the label is not queried for drives that are left out. Therefore
  **they cannot be looked up by the label of a network drive**.
- **subst drives**: because they return the label of the underlying volume as it is, the characters with the same label increase and `/$` becomes
  always "there are several".
- Removable drives and CDs with no media are queried under `SEM_FAILCRITICALERRORS` to fail immediately,
  and are dropped from the column without showing "Please insert a disk". The immediate failure is **only when there is no media**, and
  for an optical drive with a disc in it or a sleeping USB HDD it waits for the spin-up (a few seconds on the UI thread).
  It is a wait per confirmation, so it is accepted.

The enumeration is **only when `/$label` is confirmed** and does not run on every keystroke (the reason for not completing in §11.8 is also the same).
For inputs other than `/$`, `AliasSources::volumes()` is not called.

### 12.3 Appending the rest

When `\rest` follows the expansion target, the way of appending differs by the kind of the expansion target (`join_rest`). If the rest is empty
(`/proj` `/proj\` `/proj/`), it is the expansion target itself.

| Expansion target | How it is appended |
| --- | --- |
| Physical path, UNC | Joined with `\` (`/` of the rest is changed to `\`). Even for a drive root `E:\` it becomes `E:\sub` |
| SFTP / FTP / WebDAV / S3 / Seafile (inside a library only) | Segments are encoded with `encode_segment` and joined with `/` (because the parsing percent-decodes. The same as §11.2). For the server root of Seafile (the library list), the section directly below is not the library name but the repo_id (#2537), so, the same as the completion of §11.1, it falls into "others" |
| Others (including MEGA. The section is a node handle, so a name cannot be appended) | `AppError::AliasSubpathUnsupported` (`error-alias-subpath-unsupported`) |

"Others" are ID-based and URL-type clouds such as Google Drive / Box / https (a child cannot be pointed to from a name, for the same reason as #1366),
pseudo roots (`home://` and the like. Joining with `\` gives a different thing, `home:\sub`), and the parse names of `shell:`.
Joining silently would open a different place, so it is made an error only when a rest is attached (if there is no rest, the expansion target can be
opened as it is).

### 12.4 Entry points and order

Expansion is done at only the following 3 kinds of entries. All of them pass the **value with leading and trailing spaces dropped** (#1894) to the expansion.

| Entry point | Position |
| --- | --- |
| Enter of the Omnibar `Edit` | Inside `handle_return_key`, **after** the user command judgment of §10 and **before** the UNC pre-check (`preflight_unc`) |
| Move-destination (Goto, `L`) dialog | Inside `open_goto`, **right after** `normalize_goto_input`. The expansion result is an absolute place, so it does not fall into the branch that `join`s a relative name to the current location (a `/foo` that does not match is treated as relative as before) |
| Destination dialogs of copy / move, link creation and extraction (a whole archive, and from inside an archive) (#2706) | The 4 confirmation routes (`open_transfer_destination` / `open_create_links` / `open_whole_archive_extract` / `open_partial_extract`) go through the common `dest_location_or_warn`. In the order of expansion → dropping whitespace before a non-name form → parsing into `VirtualPath` → anchoring a relative input to the dialog's initial value (`PathResolver::anchor_dest_input`, #3035 / #3099) → rejection of synthetic views |

The destination dialogs differ from the move-destination in the following 3 points (the rule is `expand_dest_input`).

- **An alias form that does not match is stopped with an error** (`AppError::LocationAliasNotFound`,
  `error-location-alias-not-found`). The targets are `/name…` (the form that becomes a candidate in §12.1) and, when Home cannot be resolved,
  `~` and `~\…`. A destination involves writing, and the jobs of copy / move and archive extraction create a nonexistent destination together with its parents, so if it fell back to
  root-relative, `/nosuch` would be silently created at the root of the process's current drive, and `~` under the current directory.
  When you want to write it root-relative, start with `\`. A lone `/$` is reported as a forgotten label with
  `VolumeLabelNotFound`, and for `~` the guidance "start with `\`" is not attached (`error-location-alias-not-found`.
  For `/name` it is `error-location-alias-not-found-root-hint`).
  The side that matched has the same property too: "a built-in name takes priority over root-relative" of §12.1 is the same for destinations,
  so `/home/work` points under Home, and if it does not exist it is created there.
- **Dropping spaces is only for the judgment of expansion, with one exception (#3099).** The destination field keeps the contract of not dropping leading and trailing spaces (a destination name
  can have spaces), so if it is not an alias the input is passed to parsing as it is. The exception is leading whitespace before something that
  cannot be a name: a `\` or `/`, a drive letter `X:`, a URL, or a shell name (`::{`, `shell:`). There it is dropped
  (`drop_whitespace_before_an_anchor`), so ` \foo` acts like `\foo` and ` E:\y` like `E:\y`; before a name (` foo`) the space stays part of the name.
- **A relative input is anchored to the dialog's initial value, never to the process's working directory (#3035 / #3099).**
  `\foo` goes to the drive (or UNC share) of the place the dialog first showed; a name (`foo`, `sub\foo`, `..\foo`) goes under that place with `.` / `..`
  resolved (`PathResolver::anchor_dest_input`, called from `resolve_dest_location`); a bare `D:` becomes `D:\`; `D:foo` is refused
  (`error-dest-drive-relative`). A name is refused (`error-dest-relative-no-folder`) when the place is not a folder on a drive or a UNC share
  (cloud, This PC / Network, search results, tag view, inside an archive, an empty initial value). Before, such input reached the jobs as a relative path and resolved against the process's
  working directory. This differs from Goto, which `join`s a relative name under any location: a destination is written to and may be created,
  so a name off a physical folder is refused instead of being placed somewhere unintended.

- **The command judgment of §10 comes first.** The aliases of commands fit only the word form (`^[a-z0-9]+(-[a-z0-9]+)*$`) and
  do not overlap the format of folder aliases that contain `/` `~` `$`, so they do not compete. For the command judgment, as before, the value **before** dropping spaces
  continues to be passed (#1894. To avoid `np ` entering the word form and widening the branch of external process launch), and the value **after** dropping is passed to the expansion.
- **The expansion comes before the branches of UNC, connection targets and archives.** The expansion result (a UNC if the bookmark is `\\nas\share\x`) passes
  the rest the same as ordinary input, so the pre-check of SMB and the resolution of archives also take effect as they are.
- **An unchanged Enter (#2420) is out of scope.** An Enter that does not change the text is a route that resolves with the recorded place (`address_text_origin`), and expands
  only under the same condition (`typed`) as the command judgment of §10.2.
- **On an error the address field is not folded.** It is reported with `show_navigation_error` and the spelling is left in the input field so that it can be
  corrected.
- **On an error**, a destination dialog reports without submitting and closes (the dialog has already been closed by the confirmation).
- **Entries out of scope**: argv / IPC, and the history drop-down.

### 12.5 Registration and the settings UI

An alias is the optional item `RegisteredFolder.alias: Option<String>` of a bookmark ([registered_folders.md](../operations/registered_folders.md)). `None` omits the key itself when saving, so the appearance of an existing
`config.toml` does not change.

- The setting is `RegisteredFolderManager::set_alias`. **A spelling that cannot be used** and **a duplicate with another row ignoring case**
  are rejected (`AliasRejection::Invalid` / `Duplicate`). `/name` takes the first in registration order, so allowing duplicates would
  make the later rows silently unreachable. A name equal to a built-in name is **allowed** (the user definition takes priority, so
  that is the means of overriding the built-in). `None` and whitespace alone are release.
- The rule of spelling (`is_valid_alias`): not empty, 64 characters or fewer, no whitespace / control characters / `\` / `/` / `:`, and does not start with
  `$` or `~`. A separator and `:` collide with the splitting on the input side and the drive notation, and a start with `$` or `~` collides with the notation of
  a volume label and Home. Whitespace cannot be held in a name because the entry drops the leading and trailing ones.
  Characters such as Japanese can be used.
- The "Navigation › Bookmarks" panel of the settings dialog has an [Alias:] field. During typing (`EN_CHANGE`) it
  **only validates**, and tells an unusable spelling or a duplicate with a balloon. Saving is **when the focus is lost**
  (`EN_KILLFOCUS`) and at OK (because an OK with `Enter` does not take the focus off the field), and a partially typed
  spelling (the `my` in the middle of typing `my docs`) does not remain. A spelling that is not accepted is not saved and the field is returned to the saved value, so
  what remains on the screen is always the saved value. A row of the list gets ` /alias` appended.
- A value edited by hand in the settings file is also put through the same rules at loading (`RegisteredFolderManager::load_state`).
  Leading and trailing spaces are dropped, and unusable spellings and names that duplicate an earlier row are discarded (a warning is output to the log). For details see
  [registered_folders.md §3.4](../operations/registered_folders.md#34-bookmarks-panel-of-the-settings-dialog).

---

## 13. Go to place (#1425)

`OmnibarMode::Go`, opened by the command `go-to-place` (alias `places` / `jump`, Navigation, listed in the palette). It merges bookmarks, Pinned, drives, standard folders and visit history into a single candidate list, and narrows it down to move. The container is the same Omnibar drop-down as the tab list (`Tabs`, #1392), the pure model is [`goto_list.rs`](../../../../src/presentation/windows/window_state/goto_list.rs), and the collection of candidate sources and the confirmation are handled by `activate_go` / `gather_go_sources` / `on_go_query_changed` / `execute_selected_go` / `deactivate_go` of `omnibar_controller.rs`. The description of the command is in [commands.md](../operations/commands.md#go-to-place).

### 13.1 Candidate sources and order

- The group order is "bookmarks → Pinned → drives → standard folders → visit history". Within a group it is the order of each candidate source (bookmarks and pins in the order the user arranged them, drives in letter order, standard folders in the order of `BuiltinFolder::ALL` = home / desktop / documents / downloads / music / pictures / videos, and history newest first).
- A row is `prefix: name  —  display path`. The prefixes are, in the English catalog, Bookmarks / Pinned / Drive / Folder / History.
- The display name of a standard folder is the localized name of Explorer. It can also be looked up by the English name (the same spelling as `/downloads`). A bookmark can also be looked up by its alias (§12 / #1461).

### 13.2 Duplicates

Of rows with the same place (canonical URL), only the earlier group is kept (if a bookmarked folder is also in the history, the row of the bookmark that has a name wins). The names and keywords of the dropped candidate (the localized name and English name of a standard folder, the label and alias of a bookmark) are carried over to the search words of the remaining row, so even if Home is pinned it can be looked up by `home`. A drive row is a different action that "enters the place where you were last on that drive" (#1350, `navigate_to_drive`), so it is not dropped even if it overlaps a path row pointing to the same root. The last visited place is shown alongside as the display path.

### 13.3 Matching

It is ordered in descending order of the maximum of the `fuzzy_score` against each of the name, the display path and the keywords (aliases, the English names of standard folders). It is a stable sort, so ties stay in group order. Rows are built only once when opened and are not recollected on every keystroke. Queries that would cause a wait for a response on the UI thread (volume labels, the shell display name of a pin) are not made.

### 13.4 Confirmation and the conditions for folding

- With `Enter` / click, it folds the mode and then moves the active pane to that place. `Esc` folds it.
- The way of opening is aligned with the existing entries. A Pinned row is the same `open_pinned_listing_item` as the Pinned list of Home (the sign-in confirmation of a service root, and the #1350 entry into a drive root). For a row of any other path, if it is an ID-based cloud and not signed in, a sign-in confirmation is inserted with `KeyboardHandler::confirm_id_based_login` (shared with Enter in the address field). The place shown alongside a drive row is obtained with the same `drive_entry_target` as at confirmation (when the memory is disabled, or when currently on that drive, it is the root and so is not shown alongside).
- It folds when moving between panes (`ModeBinding::Pane`. The same as `Command` / `Tabs`).
- The handling of keystrokes shares `CommandInputKeyHandler` (the same as `Tabs`).
- The bookmark list of `Ctrl+B` doubles as a management UI and the selection of a transfer destination, so it is left in place rather than replaced.

### 13.5 Out of scope

The integration of confirming a free-input path with subfolder completion (path input is handled by `L` and the `Edit` mode), making the back / forward stack of each tab a candidate source, and the display of volume labels.
