# Accessibility (Exposure to Assistive Technology)

The mechanism that lets screen readers (Narrator / NVDA) read the contents of NextFiler.
It exposes **the rows of the file list and the folder tree** (#802 / #1223), **the items of the owner-drawn bars** (#1222), and
**the items of the owner-drawn popup menu** (#853) as elements, and gives each control a name.

There are two exposure routes, distinguished by the object id of `WM_GETOBJECT`.

| object id | Implementation | Target |
| --- | --- | --- |
| `OBJID_CLIENT` | MSAA (`IAccessible`) | The rows of the list and tree, the items of the four bars, the tabs and tags of the details pane (#2612), and the items of the owner-drawn popup menu (#853) |
| `UiaRootObjectId` | UI Automation native provider | The list and tree (rows, column cells, column headers) |

The two **coexist**. The four bars, the details pane and the popup menu have only MSAA, and UIA clients see them through the OS's MSAA-UIA bridge.

## Why dedicated support is needed

NextFiler's main controls are not standard Win32 controls but custom window classes that it draws itself.
With standard controls, the OS exposes the contents (items and states) to assistive technology; a custom class has no such thing.

| Display | What it is | Class |
| --- | --- | --- |
| File list / folder tree | Owner-drawn; rows have no child windows | `NextFilerItemListView` |
| Command bar | Owner-drawn; buttons have no child windows | `NextFilerCommandBar` |
| Tab bar | Same as above | `NextFilerTabBar` |
| Breadcrumbs | Same as above | `NextFilerBreadcrumbBar` |
| Drive bar | Same as above (the dropdown is an owner-drawn popup) | `NextFilerDriveBar` |
| Folder bar (#1431) | Same as above | `NextFilerFolderBar` |
| Details pane (the [Details] tab of the preview host) | Same as above (the tab strip and tag chips are owner-drawn) | `NextFilerPreviewHost` |
| Popup menu (#853) | Owner-drawn; items have no child windows. `WS_EX_NOACTIVATE` | `NextFilerPopupMenu` |
| Home view (#681) | Owner-drawn cards. It has no `WM_GETOBJECT` and does not expose the cards (only the window name, via `set_accessible_name`) | `NextFilerHomeView` |
| Address bar | Standard `COMBOBOX` | — |
| Status bar | Standard `msctls_statusbar32` | — |
| Dialogs | Standard `BUTTON` / `EDIT` / `STATIC` / `SysListView32` | — |

Where standard controls are used (the address bar, status bar and dialogs), the contents are exposed by the OS's default implementation.
**No work is needed for the label association in dialogs either**: `ControlBuilder` generates them in the order
"STATIC label → input field", so MSAA's default rule of "use the immediately preceding sibling STATIC as the name"
holds as is. This order decides the name of the input field, so do not break it.

## MSAA versus UIA

MSAA's `IAccessible` can represent a child by an **integer ID (child id)** alone. It can expose rows without adding a single object,
so it fits a virtual view that draws tens of thousands of items without materializing all of them. That is why #802 implemented this one first, and
the five bars (the four of #1222, plus the folder bar #1431) and the details pane (#2612) still have only this.

However, what the MSAA-UIA bridge can carry is only the name, role and state, and **information expressed by "patterns", such as the selection set, expand/collapse and columns,
is lost**. Narrator / NVDA are UIA clients, so for the list and tree we added a native provider in #1223. UIA's premise that one provider object is needed per element is
reconciled with the virtual view by **creating only the requested element on the spot**
(see "UIA native provider" below).

## Implementation

### Exposing rows (`item_list_view/accessible.rs`)

It returns an `IAccessible` in response to `WM_GETOBJECT` (`OBJID_CLIENT`).

- **Child id convention**: `CHILDID_SELF` (0) is the view itself. A child is **row number + 1**. When not in group view (#880),
  the row number equals the display-order index, so the value is the same as "display-order index + 1".
  The conversion has a single definition in `target_of` / `child_id_of`.
- **Role**: the container is List / Outline, a row is ListItem / OutlineItem (decided by `ViewMode`), and
  a group header is `Grouping`.
- **Name**: `ItemRoles.name` (the file name). A group header is the same
  "label (count)" as drawn on screen, passed through the same `group_header_text` as drawing.
- **Description**: the kind, size and modification time concatenated. The separator is i18n (`acc-detail-separator`).
- **State**: selected / focused / checked / expanded or collapsed / offscreen / invisible.
  A group header has `FOCUSABLE` and `EXPANDED` / `COLLAPSED`, and **does not have `SELECTABLE`**
  (it is not in the selection set, so setting it would make assistive technology misunderstand that it "can be selected").
- **Operations**: `accSelect` (changing the focus and selection; in the list the check follows too, #2231) and `accDoDefaultAction` (the "open" equivalent to Enter /
  for a group header, toggling the collapsed state).

**A group header is a sibling of the rows** (#1292). A simple MSAA element (a child represented by a child id) cannot have children of its own, so
a header cannot be made a "container that contains the rows under it". The header is interleaved in the same sequence as the rows. The UIA side is also made the same shape
(so that the same header in the same view does not look like a different structure depending on the assistive technology).

The COM object that is exposed holds **only an HWND**, and rereads
`ViewState` from `GWLP_USERDATA` on every call. `WM_DESTROY` releases `ViewState` and sets `GWLP_USERDATA` to 0, so
a call to an object that outlived the view only needs to return `E_FAIL`, and **the view's lifetime is not tied to the
COM reference count**.

### UIA native provider (`item_list_view/uia.rs` + `uia/`)

It returns `IRawElementProviderSimple` / `IRawElementProviderFragment` / `IRawElementProviderFragmentRoot` in response to
`WM_GETOBJECT` (`UiaRootObjectId`). The tree it exposes is tabular only in details view (List).

```text
Root (List / Tree)
├─ Header            ← details view only
│  └─ HeaderItem × number of columns
├─ GroupHeader       ← only during group view (#880). Interleaved in the sequence of rows
└─ Row × number of items
   └─ Cell × number of columns     ← details view only
```

| Element | Control type | Patterns |
| --- | --- | --- |
| Root | `List` (`Tree` for the tree) | Selection / Scroll + Grid and Table (details view only) |
| Header / HeaderItem | `Header` / `HeaderItem` | None |
| GroupHeader | `Group` | ExpandCollapse / Invoke / ScrollItem |
| Row | `ListItem` (`TreeItem` for the tree) | SelectionItem / Invoke / ScrollItem + ExpandCollapse (tree) and Toggle (list; excluding `..`) |
| Cell | `Text` | GridItem / TableItem / Value (read-only) |

- **Elements are created only as many as are requested.** All each provider holds is the HWND and the element identifier (row number, column number),
  and the values are reread from `ViewState` on every call. The tree is not retained, so even in a folder of 30,000 items
  the cost per element does not differ between the first and the last element (measured 0.19 ms/element, direct
  access to the last row 2.9 ms).
- **Stale elements are invalidated by generation.** An element points to itself by a display-order index and a column number, but what that index
  points to changes with **the order of rows** and **the column configuration**. The values at creation are baked in and compared on every call, and
  if they disagree it becomes `UIA_E_ELEMENTNOTAVAILABLE`. If it were passed through, operating an element the client still holds would
  **open a different file** or **read the value of a different column**.

  | Axis | Origin | When it moves | Elements that depend on it |
  | --- | --- | --- | --- |
  | Row order | `SelectionManager::structure_epoch` | Sorting, filtering, replacement, switching the group criterion, toggling collapse | Row / GroupHeader / Cell |
  | Column configuration | `column_signature` (derived from `metrics.columns`) | Switching visible columns (#836), adding or removing the Location column (#653), switching the display mode | Header / HeaderItem / Cell |

  An axis that is not depended on is not looked at (to avoid rebuilding every row just because one column was hidden). Which element looks at which axis is
  decided by `Element::depends_on`, the single definition, and it is tested against how runtime IDs are built.

  We do not adopt a form in which "the side that changed it advances the column-configuration version". There are seven routes that replace the columns, and
  a scheme that has people remember them leaks whenever one is added. As with the row-order version, it is **derived from the current state**.

  We do not adopt re-resolution by stable ID — `ItemModel::visible_index_of` is a linear scan, so for tens of thousands of items it costs O(n) per element
  (O(n²) over a whole walk), and the tree model does not override
  `ItemModel::stable_id`.
- The **runtime ID** is `[UiaAppendRuntimeId, kind, generation…, index…]`. If the leading reserved value is dropped, it collides with the same row in another
  window. The generations are mixed in only for the axes the element depends on, so that if what it points to changes it is treated as a different
  element. The root has no ID of its own and uses the HWND-based ID of the host provider
  (`UiaHostProviderFromHwnd`).
- **Column headers are also exposed as elements.** `ITableProvider::GetColumnHeaders` /
  `ITableItemProvider::GetColumnHeaderItems` have a contract to return **the header elements themselves**, and if these are left empty,
  even though it claims the Table pattern, assistive technology cannot give names to columns, and "12 KB" is read aloud without saying
  which column the value belongs to.
- **A group header does not contain the rows under it** (#1292). The general UIA representation of groups is the nesting
  `List → Group → ListItem`, but in this view a header is, in both geometry and input, merely "a kind of row"
  (#880: collapsing is a projection that drops items from the visible index, and a header is an additional row known only to `Layouter`), and
  if nested, a Row's parent would change dynamically as "the leading `..` is Root, and any other is a header".
  On the MSAA side a simple element cannot have children, so it **cannot be nested at all** — if the shape of the tree differed between the two,
  the same header would look like a different structure depending on the assistive technology.
- **Supplementary information for a row (kind, size, modification time) goes into `FullDescription` only in modes without cells.**
  In details view the same values are also lined up as cells, so including it would make them be read aloud twice.
- **Operations are routed to the same route as the user's operations.** Expand goes through the same `input::on_tree_toggle` as the key operation (if the children are not
  loaded yet, lazy loading is needed, and `expand_node`, which changes only the visible state, would open with the contents empty),
  execute goes through the same `ILVN_ITEM_ACTIVATED` as Enter, check goes through `ItemListController::on_toggle_check`, and
  selection (MSAA's `accSelect` too) goes through `ItemListController::on_accessible_select`, which makes the check follow by the same convention as a click
  (#2231; for the correspondence table, see "Selection from assistive technology" in listview.md).
  There is no execution route dedicated to assistive technology. In particular for checks, touching `SelectionManager` directly would bypass
  the protection convention for `..` (the parent folder) (`controller::is_protected`) and would make it possible to operate on the parent folder
  from assistive technology alone.
- **Do not let the exposed contract and the operations disagree.** The tree's root has `CanSelectMultiple` false, so `AddToSelection` while
  another node is selected is refused with `UIA_E_INVALIDOPERATION` (it is accepted only when the result
  matches a single selection). If it were passed through, `GetSelection` would return two items while claiming single selection.
- **Threads**: UIA by default calls providers from a worker thread. `ViewState` is UI-thread-only and
  non-reentrant, so we set `ProviderOptions_UseComThreading` and have the calls moved to the COM apartment (the UI thread's
  STA). If this is dropped, it becomes a data race: measured with an out-of-process UIA client (`tools/dump_uia_tree.ps1`, #3361),
  every call arrived on the UI thread with the option and on an MTA worker thread without it.
- **The COM objects are not agile** (`#[implement(..., Agile = false)]`, #3361), for both the UIA providers and the MSAA objects
  (`ItemListAccessible`, its `accSelection` enumerator, and the bars' `BarAccessible`). An agile object (the `#[implement]` default)
  aggregates the free-threaded marshaler, which lets any thread call it directly. For MSAA this was a real defect: an out-of-process
  client (`tools/dump_accessibility_tree.ps1`, or STA / MTA clients of our own) was served on an RPC worker thread in the neutral
  apartment, reading the `ViewState` and the bars' state off the UI thread. Without agility COM marshals the objects in the UI thread's
  STA, where `WM_GETOBJECT` is handled, and the same clients saw every call there with identical output. UIA was already right through
  `UseComThreading`; being non-agile puts the same guarantee at the COM boundary instead of relying on how UIAutomationCore moves the call.
- **"Not applicable" is returned as a failure HRESULT.** By the UIA convention, "does not have that pattern" and "there is no element in that direction"
  should properly be S_OK + output NULL, but the `#[implement]` of windows-rs 0.62.2 had a return value of `Result<I>`, which could not
  express NULL, and on `Err` it returned that HRESULT **without writing anything to the output**. If we had returned an
  `Error::empty()` with code 0 there, it would have become "S_OK but the output is uninitialized", which violates the COM convention that assumes the caller does not initialize [out]
  (the caller could use a garbage pointer as a COM interface). Since windows-rs 0.101 the generated shim zeroes the output on `Err`,
  so S_OK + NULL has become expressible; we still return `E_NOTIMPL` (switching is a separate change) — reading [out] on failure is forbidden by the convention,
  so this errs on the safe side, and the result as seen from
  UIAutomationCore is the same as S_OK + NULL (confirmed by measurement).
- **Providers must be `Send + Sync`.** windows-rs 0.101 requires it of `#[implement]` types; the providers satisfy it with
  `unsafe impl`. Their fields (including the `HWND`) are fixed at construction, but the methods reach the `ViewState` through the `HWND`,
  so the impls rest on the "Threads" and "not agile" bullets above — every call arriving on the UI thread.

### Exposing the items of the bars (`accessibility/bar.rs` + each bar's `accessible.rs`)

The command bar, tab bar, breadcrumbs, drive bar, folder bar, details pane and owner-drawn popup menu also respond to
`WM_GETOBJECT` and expose their items by child id, like the rows. The technique is the same for all of them, so the COM manners, the child id convention and the sending of WinEvents are held in
`accessibility/bar.rs`, and each bar's `accessible.rs` only counts up "what items are lined up now and in what state" as a
`BarSnapshot`.

| Bar | Container | Items | Default action |
| --- | --- | --- | --- |
| Command bar | `TOOLBAR` | `PUSHBUTTON` ("…" is `BUTTONDROPDOWN`) | Press |
| Tab bar | `PAGETABLIST` | `PAGETAB` | Switch |
| Breadcrumbs | `TOOLBAR` | A segment is `PUSHBUTTON`, a chevron is `BUTTONMENU` (`HASPOPUP`, #825) | Navigate / expand |
| Drive bar | `COMBOBOX` (`HASPOPUP`) | `LISTITEM` | Navigate |
| Folder bar (#1431) | `TOOLBAR` | A bookmark is `PUSHBUTTON`, the trailing "»" is `BUTTONMENU` (`HASPOPUP`) | Navigate / expand |
| Details pane (#2612) | `PANE` | A tab is `PAGETAB`; tag chips, "×" and "+" are `PUSHBUTTON` | Switch / open / press |
| Popup menu (#853) | `MENUPOPUP` | `MENUITEM` (a separator is `SEPARATOR`, an item with a submenu is `HASPOPUP`, a checked one is `CHECKED`) | Press / expand (items with a submenu) |

Execution is just routed to the existing routes (`WM_COMMAND(IDM_*)` / `AppMessage::TabSelected` /
`AppMessage::BreadcrumbSegmentClicked` / `AppMessage::BreadcrumbFlyoutRequested` /
`AppMessage::FolderBarActivated` /
`WM_COMMAND(id, CBN_SELCHANGE)`), and there is no execution route dedicated to assistive technology.

Unlike rows, the items of a bar number about 20 at most, so instead of reading `ViewState` directly **a snapshot is made on every call**.
Since no borrow of state is handed to the COM object, the room for borrows to conflict on reentry disappears.

**Items that are not shown on screen are also listed**, which is the key point, and it means two things.

- A command bar button that was dropped for lack of width is `OFFSCREEN` + `UNAVAILABLE`. What goes on the "…" overflow
  menu is the `overflow` column of the effective configuration, and a dropped main button is not included there
  = **it cannot be executed from anywhere**, so no action is reported either.
- A bookmark on the folder bar that did not fit and went to "»" is also `OFFSCREEN` (execution is sent by the bookmark's index, so it can be opened. "»" is enabled only when there is overflow).
- A breadcrumb ancestor that was omitted due to overflow, and a drive inside a closed dropdown, are `OFFSCREEN` only.
  Navigation is sent by absolute index, so **it can be executed even when it is not shown on screen**. If this is dropped, it becomes a limitation for assistive technology of
  "you cannot go back to an ancestor only when the screen is narrow".
- **Even in the same strip it splits by element.** A breadcrumb chevron (#825) derives the position at which to open the flyout from its rectangle, so
  the chevron of a collapsed ancestor is `OFFSCREEN` + `UNAVAILABLE` and reports no action
  (the ancestor itself can be navigated to from the segment item). Availability moves with the width of the strip, so
  the availability column must be put in `BarSignature.states` and `EVENT_OBJECT_STATECHANGE` sent.

The child id of every bar is display order + 1, but **the command bar alone goes by "declaration order" rather than "placement order"**
(the order of the main buttons of the effective configuration = the declaration order of `state.buttons` + "…"). The index of the placement (`layouts`) moves with the strip's width, so
if it were used as the child id, merely changing the window width would make assistive technology's cache point to a different button. The
correspondence with placement is mapped by `layout_index_of` / `item_index_of`, and the two match only when the width is sufficient
(the same reason `overflow_index` drifts from `buttons.len()`).

**Breadcrumbs expose two items per segment** (the segment body and the chevron right after it, #825),
in the order `2i` / `2i+1`. The definition of the mapping is the single `item_kind_of` in `breadcrumb_bar/accessible.rs`, and
both counting (`snapshot`) and execution (`do_default_action`) go through it. If only one is fixed, a flyout opens
when "navigate" was intended.

**The details pane (#2612, [specification](../specs/ui/info_pane.md)) is drawn on the same HWND as the preview host**, so it returns its own provider
**only while the [Details] tab is shown**. The host of the [Preview] tab has the body EDIT, the search bar, and the
handler's holder as child windows, and if it returned `OBJID_CLIENT` itself they would vanish from the MSAA tree. If it appended children itself,
a query to the holder owned by a worker thread would run on the UI thread, and if the handler froze the UI would stop too (the isolation of #1363 would break). So during [Preview] it leaves it to
`DefWindowProcW`, and on a tab switch it sends only `EVENT_OBJECT_REORDER` to make the tree be re-fetched
(during [Preview] the two tabs of the tab strip are not exposed. You can return to Details with `toggle-info-pane`).

The pane's own name **switches to match the tab it shows** (#2618). [Details] is `acc-name-info-pane`
("Details Pane") and [Preview] is `acc-name-preview-pane` ("Preview"). During [Preview] the
tab strip is not exposed, so this name is the only thing that conveys which one is being shown. The three paths — creation, `set_tab`, and
locale switching (#1667) — go through the single point `PreviewHost::apply_accessible_name_to`, and it sends `EVENT_OBJECT_NAMECHANGE` (`OBJID_CLIENT` / `CHILDID_SELF`) only when the name has actually
changed. If the locale switch were to reapply a fixed key, merely changing the language while [Details] is shown would flip it back to "Preview".

- The child id is in **declaration order** (2 tabs → a chip per tag, with the "×" for a removable tag right after it → "+").
  The placement of chips wraps with the pane's width, so using placement order would cause the same drift as the command bar.
- A chip and "×" that did not fit and dropped out of the placement are `OFFSCREEN` only. Opening and removing are posted by tag ID, so
  they can be executed even when not shown on screen (the same classification as breadcrumb ancestors).
- `FOCUSABLE` is set only on the key stop points (the chip body and "+", #2611). "×" is removed with `Delete`,
  so it is not a stop point. Moving the chip selection with the arrow keys emits `EVENT_OBJECT_FOCUS`.
- Assistive technology's `accSelect(SELFLAG_TAKEFOCUS)` moves the selection position to the specified chip / "+" and then hands
  the focus to the host (`BarAccess::focus_item`). Items that are not stop points (tabs, "×", dropped chips) give
  `E_INVALIDARG`. Other bars, which have no per-item selection position, use `None` and, as before, just move the focus to the bar.

The **owner-drawn popup menu (#853)** is `components/popup_menu/accessible.rs`. What the OS exposed when it was the standard `TrackPopupMenu`
is now exposed by ourselves because we replaced it with owner drawing. The container is `MENUPOPUP` and the items are
`MENUITEM` (a separator is `SEPARATOR`). An item with a submenu gets `HASPOPUP` + "expand", a checked one gets
`CHECKED`, and an item that cannot be executed is given no action. Execution posts `WM_POPUP_INVOKE` to its own window and has the
modal loop pick it up. The popup does not take Win32 focus because of `WS_EX_NOACTIVATE`, so
`bar::has_focus` is always false, but the one receiving input while it is open is this popup, so
it reports the container as "has focus" with `focus_authority: Some(true)` (if it stayed false, the selected item
could not claim `FOCUSED`, and the reading position would not be conveyed).

### Notification of changes

Even if the exposed contents are correct, no reading aloud happens unless the change is notified. Both the rows and the bars send events by
**deriving the current value after every message and comparing it with the previous one**
(the same type as `ILVN_COMMAND_TARGET_CHANGED`).

The list and tree have two exposure routes, so **the difference is taken only once and distributed to both**
(`accessible::pending_events` → `accessible::notify_changes` + `uia::notify_changes`).
The difference (`PendingEvents`) is a description of "what changed" and does not depend on the means of sending.

| Change | MSAA (WinEvent) | UIA |
| --- | --- | --- |
| Order (replacement, sorting, filtering, tree structure / the item sequence of a bar) | `EVENT_OBJECT_REORDER` | `StructureChanged(ChildrenInvalidated)` |
| Column configuration (switching visible columns, adding or removing the Location column, switching the display mode) | — (MSAA does not expose columns) | `StructureChanged(ChildrenInvalidated)` |
| Selection set (rows) | `EVENT_OBJECT_SELECTIONWITHIN` | `Selection_Invalidated` |
| Check (a list row's operation target, #2237) | `EVENT_OBJECT_STATECHANGE` for each changed row | A property change of `ToggleState` for each changed row |
| Selection (tabs, drives) | `EVENT_OBJECT_SELECTION` | — (the bars are MSAA only) |
| Availability of an item (command bar buttons, breadcrumb chevrons) | `EVENT_OBJECT_STATECHANGE` | Same as left |
| The focused row / item, or a control gained focus | `EVENT_OBJECT_FOCUS` (for a row, also `EVENT_OBJECT_SELECTION`) | `AutomationFocusChanged` (for a row, also `SelectionItem_ElementSelected`) |

On the UIA side, if `UiaClientsAreListening()` is false it returns without creating anything. In a view with tens of thousands of rows, the cost of creating
COM objects on every message is not negligible.

The selection of a bar is sent **independently of focus**. Tabs also switch through operations in another pane, and the drive follows
navigation, so tying it to focus would make those changes silent.

The availability of command bar buttons swaps without changing the names or the order, so it cannot be captured by `REORDER`. Availability alone is
watched with a separate version (`BarSignature::states`) and `STATECHANGE` is sent. Mixing it into `REORDER` would give it a different meaning,
"the items were reordered".

`STATECHANGE` is sent **per child id**, not for `CHILDID_SELF`. The `idChild` of `NotifyWinEvent` points to
the element that caused the event, so sending it pointing at the container makes the client reread the container as well,
but the container's `get_accState` does not include the availability of its items. A screen reader that has already cached the children's state
would keep the stale "can press / cannot press". We do not keep which item changed, and send to
all items on a change — identifying it would require making the version a bitmask and creating the premise "up to 64 items",
which does not pay off against the number of items on a bar (about 20 at most).

The check of the list is a set separate from selection, so it is not conveyed by `SELECTIONWITHIN`. Since **the state of a row**
(`STATE_SYSTEM_CHECKED` / `ToggleState`) changed, it is sent pointing at the row (#2237). The decision uses
the **log that always records** the changed rows (`SelectionManager::take_check_changes`, with the same limit as #1695,
64 entries) (`accessible::check_events`).

The log returns not "the rows that were touched" but only "**the rows that actually flipped**". It keeps **the value at the time of first touch** for each row
and subtracts the current value when it is taken out — a design to avoid wrongly notifying rows whose final value did not change after being touched many times within the same message, as in
a rubber band that redoes `clear_checks` → `set_checked` on every mouse move, or a Shift range selection that re-extends with `clear_checks` → `extend_checks_over_range`
(we do not rely on degrading by version. That recording omissions cannot structurally occur is pinned by the test `check_changes_are_exact_under_random_ops`, which matches against
exhaustive sequences of operations).

- When the order also changed, it is not sent (let the whole tree be re-fetched with `REORDER` / `ChildrenInvalidated`).
- If rows are in the log, it is sent for each row, excluding protected rows such as `..`. UIA's old value is the inverse of the new value
  (a row in the log has always flipped).
- Only when the limit is exceeded (check all, pattern mark, wholesale replacement) does it degrade to **one row, the focused row**
  (not sent if it is a protected row). UIA's old value is `VT_EMPTY` (unknown). Even when tens of thousands are all checked,
  it avoids sending a large number of per-row events.
- UIA does not send to rows that do not claim the Toggle pattern (the tree, `..`). Rows that disappeared from the display order because they were collapsed in group view (`accessible::child_id_of` is `None`)
  are also skipped, in line with the narrowing on the MSAA side.

The key point is **not making the side that made the change remember to notify**. This structurally prevents omissions in sending from arising whenever a route is added. Routes that change the state from outside the view (`set_model` and so on) also
go through `invalidate()` for repainting, so
they ride this hook at the following `WM_PAINT`.

A change in the order of rows is watched with **`SelectionManager::structure_epoch`, not the count**. Merely comparing counts would miss
the case of moving to a folder with the same count, the case of sorting, and the case where the filter's count happens to match, and
assistive technology would keep caching the child id-to-item correspondence in a stale state. This version is advanced only by `set_count` / `remap`. Routes that change the order always go through one of the two in order to make the selection follow, so **without
making the side that changes the structure remember to notify**, omissions are prevented.

It is not sent when focus is **lost**, because the control that receives the focus sends it itself.

### Naming (`presentation/accessibility.rs`)

There are two ways to put on a name, used according to **whether the window text is drawn on screen**.

- `set_accessible_name`: for owner-drawn controls. It just calls `SetWindowTextW`. The
  window procedures of these do not draw the window text, so the appearance does not change and only the name is added.
- `annotate_accessible_name`: for standard controls. The address bar's `COMBOBOX` has window
  text that is the visible content (the current path) itself, so `SetWindowTextW` cannot be used. A dynamic annotation
  (`IAccPropServices`) replaces only the name property without touching the display.

Names are placed in the i18n catalog under `acc-name-*`. They do not appear on screen but are subject to translation. The names of items' default actions
(`acc-action-*`) are treated the same way.

## Verification

There are two exposure routes, so **there are two tools too**. Looking at only one does not catch a regression.

### MSAA (`tools/dump_accessibility_tree.ps1`)

```bash
pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -Detail
```

```bash
pwsh -NoProfile -File tools/dump_accessibility_tree.ps1 -WatchEvents 10
```

The former prints the name, role, state and children of each control, and the latter prints the sending of WinEvents. The four bars and the details pane have
only MSAA, so check them with this.

### UIA (`tools/dump_uia_tree.ps1`)

```bash
pwsh -NoProfile -File tools/dump_uia_tree.ps1 -Detail -MaxChildren 3
```

```bash
pwsh -NoProfile -File tools/dump_uia_tree.ps1 -Measure
```

The former prints the control type, name and supported patterns of the list and tree, and the actual values of the Selection / Grid / Table / Scroll
patterns. The latter measures the cost of a walk (run it on a folder with tens of thousands of items).

**"It cannot be verified with a UI Automation client" is a statement from the time of #802.** At that time, .NET's
`UIAutomationClient` (`AutomationElement`) **flattened even a real `msctls_statusbar32` or `ComboBox` into a
`Pane` with no children**, because the MSAA-UIA bridge did not work in this environment. A native
provider does not go through the bridge, so this constraint does not apply (measured 2026-08-02). Conversely,
**MSAA-only elements (the four bars, the details pane and the popup menu) still do not look right from a UIA client**.

## Current scope and what is not yet supported

What is exposed is as in the table above.

The focus cycle with the Tab key is "address bar → command bar → folder bar (only while shown; #1431) → tree → pane group → preview"
(#827 / #1532 / #1362), and `Shift+Tab` goes the reverse way. An element that is not shown is just dropped from the sequence, and
it wraps from the end to the start. The main loop has no `IsDialogMessageW`, so `WS_TABSTOP` has no effect, and `TabCycle` in
`keyboard/navigation.rs` does the cycling on its own. **`FOCUSABLE` may be set only on the elements listed here**; if it is set, assistive technology interprets it as
being able to move the focus there.

The following are **not yet supported** (follow-up Issues).

- **The remaining three bars (breadcrumbs, drive, tabs) cannot be reached by keyboard.** For that reason breadcrumb and
  drive items do not have `FOCUSABLE` (command bar buttons are in the cycle now, so they have it).
- The tab's × button is not exposed as an item (only the tab body).
- The command bar's "…" and the drive bar's dropdown are owner-drawn popups (#853), so the items **while they are open** are exposed by our own MSAA (the above "Exposing the items of the bars") rather than by the OS. The contents while closed are
  lined up as children of the `COMBOBOX` for the drive only.
- **The cards of the home view (`NextFilerHomeView`, #681) are not exposed.** It has no `WM_GETOBJECT`, and
  only the window name is given with `set_accessible_name`.
- **Making the four bars native UIA.** They have at most 20 items and no motivation for lazy creation, so they were excluded from #1223.
  UIA clients see them through the MSAA bridge, so in an environment where the bridge does not work
  they cannot be read (see "Verification" above).
- The sort direction of a column header is not exposed. There is no corresponding standard UIA property, and a click on a header is
  not "press" but "toggle ascending / descending", so it does not claim the Invoke pattern either.
