//! MSAA (`IAccessible`) provider of the owner-draw list view (#802).
//!
//! [`ItemListView`] is a custom window class that serves both the file list (List / Grid) and the
//! folder tree (Tree); its rows are drawn by hand and it has no child windows at all. The client
//! object that the default `DefWindowProcW` returns is therefore nothing more than a "rectangle
//! with neither a name nor children", which to a screen reader is the same as having no content.
//! Here we answer `WM_GETOBJECT` and expose the rows as elements.
//!
//! # Relation to the UIA native provider
//!
//! UIA needs one provider object (`IRawElementProviderFragment`) per element, whereas a child of
//! `IAccessible` can be expressed by an **integer ID (child id) alone**. This view is a virtual
//! view that draws tens of thousands of items without materializing all of them, so #802 first
//! implemented MSAA, which does not need a COM object per row.
//!
//! Through the bridge, however, the information of patterns such as the selection set, expand /
//! collapse and columns is lost, so #1223 added the UIA native provider ([`uia`](super::uia)).
//! The two **coexist**: `OBJID_CLIENT` of `WM_GETOBJECT` goes here, `UiaRootObjectId` goes there.
//! How MSAA clients (including `tools/dump_accessibility_tree.ps1`) see the view is decided by
//! this module.
//!
//! # The child id convention
//!
//! `CHILDID_SELF` (0) is the view itself (the container). A row uses its **display index + 1** as
//! its child id (MSAA child IDs start at 1, and 0 is reserved for the object itself). The
//! conversion has a single source of definition in [`target_of`] / [`child_id_of`], and the tests
//! check the mapping by matching the two directions against each other.
//!
//! # Lifetime and re-entrancy
//!
//! The COM objects we expose hold **only the HWND** and re-read [`ViewState`] from
//! `GWLP_USERDATA` on every call. `WM_DESTROY` releases the `ViewState` and sets `GWLP_USERDATA`
//! to 0, so a call on an object that outlived the view only has to return `E_FAIL` as "no state",
//! and the lifetime of the view is not tied to the COM reference count.
//!
//! # Threads
//!
//! The objects here are **not agile** (`#[implement(..., Agile = false)]`, #3361). An agile object
//! (the `#[implement]` default) aggregates the free-threaded marshaler, and when
//! `LresultFromObject` hands it to a client in another process, the calls are served on an RPC
//! worker thread in the neutral apartment — measured with `tools/dump_accessibility_tree.ps1` and
//! with STA / MTA clients of our own: `get_acc*`, `accSelect` and the `IEnumVARIANT` of
//! `accSelection` all arrived off the UI thread, touching the `ViewState` while the UI thread may
//! be using it. Without agility, COM marshals the object in the apartment that created it (the UI
//! thread's STA, where `WM_GETOBJECT` is handled), and the same clients saw every call arrive on
//! the UI thread with identical results.
//!
//! # Event notification
//!
//! Changes of the focus row, the selection set, the checks (#2237) and the **order** are captured
//! by [`pending_events`] by **deriving them after every message and comparing with the previous
//! ones** (the same shape as `ILVN_COMMAND_TARGET_CHANGED`). If the side that made the change had
//! to remember the notification, it would be missed every time a route is added; this approach
//! needs no state on the sending side.
//! The difference ([`PendingEvents`]) is handed to both MSAA ([`notify_changes`]) and UIA
//! ([`uia::notify_changes`](super::uia::notify_changes)) — it is a description of "what
//! changed" and does not depend on the means of sending.
//! The order is watched by `SelectionManager::structure_epoch`, not by the count (even with the
//! same count, a sort or a move to a folder with the same number of items changes what a child id
//! points at).
//! Routes that change state from outside the view (`set_model` and the like) also go through
//! `invalidate()` for repainting, so the following `WM_PAINT` hooks into this.

use super::*;
use crate::presentation::itemviews::controller::AccessibleSelect;
use std::sync::{Mutex, MutexGuard};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, POINT, RECT, S_FALSE};
use windows::Win32::System::Com::{
    DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Impl, ITypeInfo,
};
use windows::Win32::System::Ole::{IEnumVARIANT, IEnumVARIANT_Impl};
use windows::Win32::System::Variant::{VARIANT, VT_EMPTY, VT_I4};
use windows::Win32::UI::Accessibility::{
    IAccessible, IAccessible_Impl, LresultFromObject, NAVDIR_DOWN, NAVDIR_FIRSTCHILD,
    NAVDIR_LASTCHILD, NAVDIR_LEFT, NAVDIR_NEXT, NAVDIR_PREVIOUS, NAVDIR_RIGHT, NAVDIR_UP,
    NotifyWinEvent, ROLE_SYSTEM_GROUPING, ROLE_SYSTEM_LIST, ROLE_SYSTEM_LISTITEM,
    ROLE_SYSTEM_OUTLINE, ROLE_SYSTEM_OUTLINEITEM, SELFLAG_ADDSELECTION, SELFLAG_EXTENDSELECTION,
    SELFLAG_REMOVESELECTION, SELFLAG_TAKEFOCUS, SELFLAG_TAKESELECTION,
};
// Only `STATE_SYSTEM_FOCUSABLE` / `_INVISIBLE` / `_OFFSCREEN` are placed in `UI::Controls` as the
// `COMBOBOXINFO_BUTTON_STATE` type in the windows-rs metadata (the values are identical to
// STATE_SYSTEM_* of winuser.h and are not specific to combo boxes). We take `.0` to use them as
// plain u32.
use windows::Win32::UI::Controls::{
    STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_FOCUS, EVENT_OBJECT_REORDER, EVENT_OBJECT_SELECTION,
    EVENT_OBJECT_SELECTIONWITHIN, EVENT_OBJECT_STATECHANGE, IsWindowVisible, OBJID_CLIENT,
    STATE_SYSTEM_CHECKED, STATE_SYSTEM_COLLAPSED, STATE_SYSTEM_EXPANDED,
    STATE_SYSTEM_EXTSELECTABLE, STATE_SYSTEM_FOCUSED, STATE_SYSTEM_MULTISELECTABLE,
    STATE_SYSTEM_READONLY, STATE_SYSTEM_SELECTABLE, STATE_SYSTEM_SELECTED,
};
use windows::core::{BSTR, GUID, HRESULT, Interface, PCWSTR, implement};

// ============================================================
// Pure logic (the part that needs no HWND; the target of unit tests)
// ============================================================

/// What the `varChild` received by the methods of `IAccessible` points at.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Target {
    /// The view itself (`CHILDID_SELF`).
    Container,
    /// The row at display index `index`.
    Item(usize),
    /// A group heading (#1292). The value is the group position in [`GroupLayout`].
    Header(usize),
}

/// Maps a child id to a [`Target`]. A negative value is invalid (`None`).
///
/// `groups` is the view's current group row layout (`None` when the view is not grouped).
pub(super) fn target_of(child_id: i32, groups: Option<&GroupLayout>) -> Option<Target> {
    let row = match child_id {
        0 => return Some(Target::Container),
        n if n > 0 => (n - 1) as usize,
        _ => return None,
    };
    match groups {
        // Without grouping, the row number = the display index (the mapping since #802).
        None => Some(Target::Item(row)),
        Some(groups) => match groups.row_kind(row)? {
            RowKind::Item(index) => Some(Target::Item(index)),
            RowKind::Header(g) => Some(Target::Header(g)),
        },
    }
}

/// Maps a [`Target`] to a child id (the inverse of [`target_of`]). A view that is not grouped has
/// no headings, so that gives `None`.
pub(super) fn child_id_of(target: Target, groups: Option<&GroupLayout>) -> Option<i32> {
    let row = match (target, groups) {
        (Target::Container, _) => return Some(CHILDID_SELF as i32),
        (Target::Item(index), None) => index,
        (Target::Item(index), Some(groups)) => groups.row_of_index(index),
        (Target::Header(_), None) => return None,
        (Target::Header(g), Some(groups)) => groups.header_row(g)?,
    };
    Some(row as i32 + 1)
}

/// The child id of a display index. The row version of [`child_id_of`]; a row always has a child
/// id.
fn item_child_id(index: usize, groups: Option<&GroupLayout>) -> i32 {
    child_id_of(Target::Item(index), groups).unwrap_or_else(|| index as i32 + 1)
}

/// The role of the container itself: outline for the tree, list for the file list (List / Grid).
pub(super) fn container_role(mode: ViewMode) -> u32 {
    match mode {
        ViewMode::Tree => ROLE_SYSTEM_OUTLINE,
        ViewMode::List | ViewMode::Grid => ROLE_SYSTEM_LIST,
    }
}

/// The role of a row. It is decided as a pair with the container's role.
pub(super) fn item_role(mode: ViewMode) -> u32 {
    match mode {
        ViewMode::Tree => ROLE_SYSTEM_OUTLINEITEM,
        ViewMode::List | ViewMode::Grid => ROLE_SYSTEM_LISTITEM,
    }
}

/// The role of a group heading (#1292). It does not depend on the display mode (the same for the
/// Details view and the grid, #1291).
///
/// A simple MSAA element (a child expressed by a child id) **cannot have children of its own**,
/// so a heading cannot be a container that holds the rows under it; it is exposed as a sibling
/// that sits next to the rows. `ROLE_SYSTEM_GROUPING` is the role for "a divider with a name and
/// an expanded state", and the groups of Explorer's list view claim it too.
pub(super) fn header_role() -> u32 {
    ROLE_SYSTEM_GROUPING
}

/// The state bits of the container itself.
///
/// The file list allows multiple selection (`MULTISELECTABLE` / `EXTSELECTABLE`), but the tree
/// always has exactly one selection, so it does not set them ([`ViewMode::selects_multiple`]. An
/// `accSelect` that violates this contract is refused by [`ViewMode::accepts_accessible_select`],
/// #2238). `FOCUSED` is set only while the view itself holds the keyboard focus.
pub(super) fn container_state(mode: ViewMode, view_focused: bool, visible: bool) -> u32 {
    let mut state = STATE_SYSTEM_FOCUSABLE.0;
    if view_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if !visible {
        state |= STATE_SYSTEM_INVISIBLE.0;
    }
    if mode.selects_multiple() {
        state |= STATE_SYSTEM_MULTISELECTABLE | STATE_SYSTEM_EXTSELECTABLE;
    }
    state
}

/// The material for building the state bits of a row. The values collected from various places in
/// the view are gathered here and then passed to [`item_state`] (to make it a pure function that
/// can be tested).
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct ItemStateInput {
    /// Whether it is in the highlighted selection.
    pub selected: bool,
    /// Whether it is the focus row (the current row).
    pub focused: bool,
    /// Whether the view itself holds the keyboard focus.
    pub view_focused: bool,
    /// Whether it is on screen at the current scroll position.
    pub on_screen: bool,
    /// Whether the view itself is visible (the rows of a hidden pane are invisible as a whole).
    pub view_visible: bool,
    /// Whether it is a node that can have children (meaningful only for the tree).
    pub expandable: bool,
    /// Whether it is expanded (meaningful only when `expandable`).
    pub expanded: bool,
    /// Whether the checkbox is on (the target set of file operations, #480).
    pub checked: bool,
}

/// The state bits of a row.
///
/// `FOCUSED` is set only when "the view itself holds the focus and that row is the focus row".
/// If a row claims `FOCUSED` while the view is inactive, assistive technology loses track of the
/// actual keyboard focus position.
pub(super) fn item_state(input: ItemStateInput) -> u32 {
    let mut state = STATE_SYSTEM_FOCUSABLE.0 | STATE_SYSTEM_SELECTABLE;
    if input.selected {
        state |= STATE_SYSTEM_SELECTED;
    }
    if input.focused && input.view_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if input.checked {
        state |= STATE_SYSTEM_CHECKED;
    }
    if input.expandable {
        state |= if input.expanded {
            STATE_SYSTEM_EXPANDED
        } else {
            STATE_SYSTEM_COLLAPSED
        };
    }
    if !input.view_visible {
        // The whole view is hidden (a hidden pane, a collapsed tree area).
        state |= STATE_SYSTEM_INVISIBLE.0;
    } else if !input.on_screen {
        // The view is visible but this row is off screen by scrolling. This differs in meaning
        // from `INVISIBLE`: it expresses "visible if you scroll".
        state |= STATE_SYSTEM_OFFSCREEN.0;
    }
    state
}

/// The material for building the state bits of a group heading (#1292). The heading version of
/// [`ItemStateInput`].
#[derive(Copy, Clone, Default, Debug)]
pub(super) struct HeaderStateInput {
    /// Whether this heading holds the keyboard focus (`ViewState::focus_group`).
    pub focused: bool,
    /// Whether the view itself holds the keyboard focus.
    pub view_focused: bool,
    /// Whether it is collapsed.
    pub collapsed: bool,
    /// Whether it is on screen at the current scroll position.
    pub on_screen: bool,
    /// Whether the view itself is visible.
    pub view_visible: bool,
}

/// The state bits of a group heading.
///
/// **`SELECTABLE` is not set.** A heading does not enter the selection set (it does not appear in
/// `accSelection` either), so setting it would make assistive technology think "it can be
/// selected". `FOCUSABLE` is set — it can actually be reached with ←.
pub(super) fn header_state(input: HeaderStateInput) -> u32 {
    let mut state = STATE_SYSTEM_FOCUSABLE.0;
    if input.focused && input.view_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    state |= if input.collapsed {
        STATE_SYSTEM_COLLAPSED
    } else {
        STATE_SYSTEM_EXPANDED
    };
    if !input.view_visible {
        state |= STATE_SYSTEM_INVISIBLE.0;
    } else if !input.on_screen {
        state |= STATE_SYSTEM_OFFSCREEN.0;
    }
    state
}

/// Joins the supplementary information (type, size, modified time) into one line for reading
/// aloud.
///
/// Empty elements are dropped. `..` (the parent directory) has an empty type and an empty
/// modified time, so the result is empty too. The separating punctuation differs by language, so
/// `separator` is passed in from the i18n catalog.
pub(super) fn join_details(parts: &[&str], separator: &str) -> String {
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// The result of interpreting the `flagsSelect` of `accSelect`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct SelectRequest {
    /// Whether to move the keyboard focus to this row (`SELFLAG_TAKEFOCUS`).
    pub take_focus: bool,
    /// The change to the selection set. `None` means "only move the focus".
    pub change: Option<AccessibleSelect>,
}

/// Interprets the flags of `accSelect` into a [`SelectRequest`]. An invalid combination gives
/// `None`.
///
/// By the MSAA convention the selection flags are mutually exclusive, and only
/// `SELFLAG_TAKEFOCUS` can be combined with the others. The exception is
/// `SELFLAG_EXTENDSELECTION`: combined with `ADDSELECTION` / `REMOVESELECTION` it means "**add**
/// the range to the selection / remove the range **from** the selection". Reducing these two to
/// a plain range selection would replace the existing selection (the selection the user built up
/// silently disappears), so they are handled as separate operations.
pub(super) fn resolve_select(flags: u32) -> Option<SelectRequest> {
    let take = flags & SELFLAG_TAKESELECTION != 0;
    let extend = flags & SELFLAG_EXTENDSELECTION != 0;
    let add = flags & SELFLAG_ADDSELECTION != 0;
    let remove = flags & SELFLAG_REMOVESELECTION != 0;
    // "Replace" and "add / remove / extend" cannot hold at the same time. Neither can add and
    // remove.
    if (take && (extend || add || remove)) || (add && remove) {
        return None;
    }
    let change = match (take, extend, add, remove) {
        (true, ..) => Some(AccessibleSelect::Take),
        (_, true, true, _) => Some(AccessibleSelect::ExtendAdd),
        (_, true, _, true) => Some(AccessibleSelect::ExtendRemove),
        (_, true, ..) => Some(AccessibleSelect::Extend),
        (_, _, true, _) => Some(AccessibleSelect::Add),
        (.., true) => Some(AccessibleSelect::Remove),
        _ => None,
    };
    let take_focus = flags & SELFLAG_TAKEFOCUS != 0;
    // A call with no flag set (`SELFLAG_NONE`) has no meaning.
    if !take_focus && change.is_none() {
        return None;
    }
    Some(SelectRequest { take_focus, change })
}

/// The snapshot that [`notify_changes`] remembers as the values of the previous send.
///
/// This itself is the definition of "what counts as a change"; the comparison is done by
/// [`Snapshot::events_since`].
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
pub(super) struct Snapshot {
    /// The focus position: a row (display order) or a group heading (#1292). `None` if neither.
    pub focus: Option<Target>,
    /// The version number of the selection set (`SelectionManager::epoch`).
    pub selection_epoch: u64,
    /// The version number of the order (`SelectionManager::structure_epoch`).
    ///
    /// It watches the **version number, not the count**. Even with the same count, once the order
    /// changes a child id points at a different item (moved to another folder where the count
    /// happens to match / sorted / filtered). A count comparison misses these, and assistive
    /// technology keeps caching the old item structure.
    pub structure_epoch: u64,
    /// The version number of the column layout (`column_signature`).
    ///
    /// MSAA does not expose columns so it does not use this, but UIA exposes column headers and
    /// cells as elements, so switching the visible columns (#836) or adding or removing the
    /// "Location" column (#653) makes **the same column number point at a different column**.
    /// Like the order, this is "the correspondence between elements and entities changed", so it
    /// is watched here together.
    pub column_signature: u64,
    /// Whether the view itself holds the keyboard focus.
    pub view_focused: bool,
}

/// The change of the check (operation target) set, narrowed down to the units that should be
/// sent to assistive technology (#2237).
///
/// The record of
/// [`SelectionManager::take_check_changes`](crate::presentation::itemviews::selection_manager::SelectionManager::take_check_changes)
/// is an always-on log of "the rows that actually flipped since the start of the interval" (net
/// of back-and-forth; the cap is the same as #1695), but translating it as is into per-row
/// events would send a huge number of `NotifyWinEvent` /
/// `UiaRaiseAutomationPropertyChangedEvent` for a check-all operation over tens of thousands of
/// items. Here we separate the case "it can be sent per row" from the case "it cannot be sent so
/// it degrades" — **exceeding the cap is not left silent** (at least the focus row is sent).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum CheckEvents {
    /// There is nothing to send.
    #[default]
    None,
    /// The rows at these display indexes changed (reliably recorded flips, excluding `protected`
    /// rows).
    Rows(Vec<usize>),
    /// Which rows changed cannot be determined (the cap was exceeded). Only the focus row gets a
    /// degraded notification. If the focus does not point at a row or it is `protected`, nothing
    /// can be sent ([`CheckEvents::None`]).
    FocusRow(usize),
}

/// A pure function that computes [`CheckEvents`].
///
/// - If `reorder` is true, the whole tree is re-fetched anyway, so no per-row notification is
///   needed (none is sent). The state of a protected row such as `..` does not change itself, so
///   assistive technology's cache does not go stale even if nothing is sent.
/// - [`ItemChanges::Items`] is the result of `SelectionManager::take_check_changes` netting the
///   "value at first touch" against the current value, so it contains only reliably recorded
///   flips. It can be sent per row as is — except for `protected` rows (such as `..` right after
///   entering a folder). If the result after removal is 0 rows, it is `None`.
/// - [`ItemChanges::Full`] (the cap was exceeded; by design a degradation caused by a forgotten
///   write no longer happens, see `SelectionManager::CheckLog` for details) is **not left
///   silent**. If the focus points at a row that is not `protected`, only that row gets the
///   degraded notification; nothing is sent to a heading, no focus, the container, or a
///   protected row.
/// - [`ItemChanges::None`] had no change in the first place, so nothing is sent.
pub(super) fn check_events(
    reorder: bool,
    log: ItemChanges,
    focus: Option<Target>,
    protected: impl Fn(usize) -> bool,
) -> CheckEvents {
    if reorder {
        return CheckEvents::None;
    }
    match log {
        ItemChanges::Items(items) => {
            let rows: Vec<usize> = items.into_iter().filter(|&i| !protected(i)).collect();
            if rows.is_empty() {
                CheckEvents::None
            } else {
                CheckEvents::Rows(rows)
            }
        }
        ItemChanges::Full => match focus {
            Some(Target::Item(index)) if !protected(index) => CheckEvents::FocusRow(index),
            _ => CheckEvents::None,
        },
        ItemChanges::None => CheckEvents::None,
    }
}

/// The changes that happened since the previous notification.
///
/// **It is a description of what changed and does not depend on the means of sending.** Both MSAA
/// (WinEvent, [`notify_changes`]) and UIA ([`uia::notify_changes`](super::uia::notify_changes))
/// receive this and translate it into their own vocabulary. The difference is taken just once
/// and handed to both ([`pending_events`]).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(super) struct PendingEvents {
    /// The order changed, i.e. the correspondence between elements and items changed.
    pub reorder: bool,
    /// The column layout changed, i.e. the correspondence between column numbers and actual
    /// columns changed.
    ///
    /// MSAA does not expose columns so it does not use this. Only UIA looks at it and has the
    /// tree re-fetched.
    pub columns: bool,
    /// The selection set changed.
    pub selection: bool,
    /// The focus row moved, or the view gained the focus. The value is the element to notify.
    pub focus: Option<Target>,
    /// The change of the check set (#2237).
    pub checks: CheckEvents,
}

impl PendingEvents {
    /// Whether there is anything at all to send.
    pub(super) fn any(&self) -> bool {
        self.reorder
            || self.columns
            || self.selection
            || self.focus.is_some()
            || self.checks != CheckEvents::None
    }
}

impl Snapshot {
    /// Computes the events to send for the change from `prev` to `self`.
    ///
    /// The focus notification is needed not only "when the row moved" but also "when the view
    /// gained the focus" (on a pane switch only the focus moves while the row stays the same, so
    /// looking at the row alone would stay silent). Conversely, nothing is sent when the focus is
    /// lost (the control that receives the focus sends it by itself).
    pub(super) fn events_since(&self, prev: &Snapshot) -> PendingEvents {
        let reorder = self.structure_epoch != prev.structure_epoch;
        let columns = self.column_signature != prev.column_signature;
        let selection = self.selection_epoch != prev.selection_epoch;
        let gained_focus = self.view_focused && !prev.view_focused;
        let moved = self.focus != prev.focus;
        // When there is no focus target, the container itself holds it (the MSAA convention).
        let focus = if self.view_focused && (gained_focus || moved) {
            Some(self.focus.unwrap_or(Target::Container))
        } else {
            None
        };
        PendingEvents {
            reorder,
            columns,
            selection,
            focus,
            // `checks` is filled in separately by `pending_events` after it receives this result,
            // by looking at the check log (`events_since` only does the `Snapshot` comparison and
            // holds no log).
            checks: CheckEvents::None,
        }
    }
}

// ============================================================
// Reading from ViewState (depends on the HWND)
// ============================================================

/// Turns the view's rectangle into a `RECT`. An element that does not exist gives `E_INVALIDARG`.
fn rect_of(rect: Option<Rect>) -> windows::core::Result<RECT> {
    let r = rect.ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    Ok(RECT {
        left: r.x,
        top: r.y,
        right: r.x + r.width,
        bottom: r.y + r.height,
    })
}

/// The rectangle of a row (client coordinates): a row for List / Tree, a cell for Grid.
///
/// The decision is left to [`renderer::item_rect`] (#1933). Rewriting the same branch here would
/// make them diverge, in the form where the list looks right but only the bounding rect for
/// reading aloud points at a different place.
fn item_rect(state: &ViewState, index: usize) -> Option<Rect> {
    renderer::item_rect(state.mode, &state.layouter, index)
}

/// Whether this view holds the keyboard focus.
fn view_has_focus(hwnd: HWND) -> bool {
    unsafe { GetFocus() == hwnd }
}

/// Expresses the current focus position as a [`Target`] (#1292). A heading takes priority.
pub(super) fn focus_target(state: &ViewState) -> Option<Target> {
    match group_focus::spot(state) {
        group_focus::FocusSpot::Header(g) => Some(Target::Header(g)),
        group_focus::FocusSpot::Item(index) => Some(Target::Item(index)),
        group_focus::FocusSpot::Nowhere => None,
    }
}

/// The definition of group `g`. Out of range or not grouped gives `E_INVALIDARG`.
fn span_at(
    state: &ViewState,
    g: usize,
) -> windows::core::Result<&crate::application::item_model::GroupSpan> {
    state
        .model
        .as_deref()
        .and_then(|m| m.group_spans().get(g))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

/// Builds the state bits of the heading of group `g` from the current `ViewState`.
fn header_state_of(hwnd: HWND, state: &ViewState, g: usize) -> windows::core::Result<u32> {
    let collapsed = span_at(state, g)?.collapsed;
    let (first, last) = state.layouter.visible_group_range();
    Ok(header_state(HeaderStateInput {
        focused: group_focus::focused(state) == Some(g),
        view_focused: view_has_focus(hwnd),
        collapsed,
        on_screen: g >= first && g < last,
        view_visible: unsafe { IsWindowVisible(hwnd).as_bool() },
    }))
}

/// Builds the state bits of a row from the current `ViewState`.
fn item_state_of(hwnd: HWND, state: &ViewState, index: usize) -> Option<u32> {
    let roles = state.model.as_deref()?.data(index)?;
    let (first, last) = state.layouter.visible_range();
    Some(item_state(ItemStateInput {
        selected: state.selection.is_selected(index),
        focused: state.selection.current() == Some(index),
        view_focused: view_has_focus(hwnd),
        on_screen: index >= first && index < last,
        view_visible: unsafe { IsWindowVisible(hwnd).as_bool() },
        expandable: state.mode == ViewMode::Tree && roles.expandable,
        expanded: roles.expanded,
        checked: state.selection.is_checked(index),
    }))
}

// ============================================================
// VARIANT helpers
// ============================================================

/// Creates a `VARIANT` of `VT_I4`.
fn variant_i4(value: i32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    variant
}

/// A `VARIANT` of `VT_EMPTY` ("not applicable").
fn variant_empty() -> VARIANT {
    VARIANT::default()
}

/// Extracts the child id from `varChild`.
///
/// By the convention it is `VT_I4`, but some clients send `VT_EMPTY` to mean "itself", so it is
/// accepted. Any other type is invalid.
fn child_id_from(variant: &VARIANT) -> Option<i32> {
    unsafe {
        let inner = &*variant.Anonymous.Anonymous;
        match inner.vt {
            VT_I4 => Some(inner.Anonymous.lVal),
            VT_EMPTY => Some(CHILDID_SELF as i32),
            _ => None,
        }
    }
}

/// Resolves `varChild` into a [`Target`]. An invalid type, a negative value, or a row that does
/// not exist gives `E_INVALIDARG`.
fn target_from(variant: &VARIANT, state: &ViewState) -> windows::core::Result<Target> {
    child_id_from(variant)
        .and_then(|id| target_of(id, state.layouter.group_layout()))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// ============================================================
// IAccessible implementation
// ============================================================

/// The MSAA provider corresponding to one [`ItemListView`].
///
/// It holds no state and keeps only the HWND (see "Lifetime and re-entrancy" at the top of the
/// module). It is created anew on every `WM_GETOBJECT` and released when the client lets go of
/// it.
#[implement(IAccessible, Agile = false)]
struct ItemListAccessible {
    hwnd: HWND,
}

// SAFETY: windows-rs 0.101 requires `#[implement]` types to be `Send + Sync`. The only field is an
// `HWND` fixed at construction — an opaque handle value that is `!Send` only because it wraps a raw
// pointer — but the `&self` methods read and write the `ViewState` through it (`with_state_mut`),
// which is written for a single UI thread without re-entrancy. So these impls rely on every MSAA
// call arriving on the UI thread, which the object being non-agile provides (see "Threads" at the
// top of the module; measured in #3361).
unsafe impl Send for ItemListAccessible {}
// SAFETY: See `Send` above.
unsafe impl Sync for ItemListAccessible {}

impl ItemListAccessible {
    /// Reads the `ViewState` and applies `f`. If the view no longer exists, `E_FAIL`.
    ///
    /// A client (screen reader) may hold this object beyond the lifetime of a tab or a window.
    /// `WM_DESTROY` resets `GWLP_USERDATA` to 0 so that can be detected, but **the `HWND` value
    /// itself is reused for another window**, so that alone is not enough. The class is checked
    /// before reading.
    fn with_state<R>(
        &self,
        f: impl FnOnce(&ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        f(unsafe { live_state(self.hwnd) }?)
    }

    /// Reads the `ViewState` mutably and applies `f`. The liveness check is the same as
    /// [`Self::with_state`].
    fn with_state_mut<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        f(unsafe { live_state(self.hwnd) }?)
    }

    /// Resolves `varChild` into a [`Target`] with the current group row layout (#1292).
    ///
    /// A child id is the **row number + 1**, and whether the row number points at an item or at a
    /// heading depends on the view's state. Resolution needs the `ViewState`, so go through here
    /// instead of calling `target_from` directly.
    fn target(&self, variant: &VARIANT) -> windows::core::Result<Target> {
        self.with_state(|state| target_from(variant, state))
    }

    /// Moves the keyboard focus to a group heading from assistive technology (#1292).
    ///
    /// A heading does not enter the selection set, so a request that carries any flag other than
    /// `SELFLAG_TAKEFOCUS` is refused.
    fn take_header_focus(&self, g: usize, flags: u32) -> windows::core::Result<()> {
        let invalid = || windows::core::Error::from(E_INVALIDARG);
        let request = resolve_select(flags).ok_or_else(invalid)?;
        if !request.take_focus || request.change.is_some() {
            return Err(invalid());
        }
        let hwnd = self.hwnd;
        self.with_state_mut(|state| {
            span_at(state, g)?;
            group_focus::set(state, g);
            Ok(())
        })?;
        unsafe {
            let _ = SetFocus(Some(hwnd));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
        Ok(())
    }

    /// Flips the collapsed state of group `g` (the default action of a heading, #1292).
    ///
    /// Collapsing goes through [`view_ops::reorder_with_selection`], the same as a user operation
    /// (mouse, keyboard). Copying the practice of dropping the items of a collapsed group from the
    /// selection into here would leave only one of the two fixed.
    fn toggle_header(&self, g: usize) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        // Do not silently make an out-of-range heading a no-op (the client interprets it as
        // executed).
        self.with_state(|state| span_at(state, g).map(|_| ()))?;
        view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(g));
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
        Ok(())
    }
}

/// Takes out the `ViewState` of a live view. If it no longer exists, `E_FAIL`.
///
/// # Safety
///
/// Like `state_mut`, use it only in a short scope, on the premise of a single UI thread and no
/// re-entrancy.
unsafe fn live_state<'a>(hwnd: HWND) -> windows::core::Result<&'a mut ViewState> {
    if !is_item_list_view(hwnd) {
        return Err(windows::core::Error::from(E_FAIL));
    }
    unsafe { state_mut(hwnd) }.ok_or_else(|| windows::core::Error::from(E_FAIL))
}

/// Takes out the display roles of the row at display index `index`. Out of range gives
/// `E_INVALIDARG`.
///
/// The `ItemListAccessible_Impl` generated by `#[implement]` only exposes the body type through
/// Deref and does not carry over associated functions, so this is a free function rather than an
/// inherent method.
fn roles_at(
    state: &ViewState,
    index: usize,
) -> windows::core::Result<crate::application::item_model::ItemRoles> {
    state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// `IAccessible` inherits from `IDispatch`, so an implementation is required. MSAA clients call the
// vtable of `IAccessible` directly and do not use late binding (`Invoke`), so by convention these
// return `E_NOTIMPL` (a declaration that there is no type information).
impl IDispatch_Impl for ItemListAccessible_Impl {
    fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }

    fn GetTypeInfo(&self, _itinfo: u32, _lcid: u32) -> windows::core::Result<ITypeInfo> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn GetIDsOfNames(
        &self,
        _riid: *const GUID,
        _rgsznames: *const PCWSTR,
        _cnames: u32,
        _lcid: u32,
        _rgdispid: *mut i32,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn Invoke(
        &self,
        _dispidmember: i32,
        _riid: *const GUID,
        _lcid: u32,
        _wflags: DISPATCH_FLAGS,
        _pdispparams: *const DISPPARAMS,
        _pvarresult: *mut VARIANT,
        _pexcepinfo: *mut EXCEPINFO,
        _puargerr: *mut u32,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }
}

impl IAccessible_Impl for ItemListAccessible_Impl {
    /// The parent is the window object (`OBJID_WINDOW`). The standard implementation is returned
    /// as is.
    fn accParent(&self) -> windows::core::Result<IDispatch> {
        unsafe {
            let mut ptr = std::ptr::null_mut();
            windows::Win32::UI::Accessibility::CreateStdAccessibleObject(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::OBJID_WINDOW.0,
                &IDispatch::IID,
                &mut ptr,
            )?;
            // The requested IID comes back as is. The contract is that null does not come on
            // success, but `from_raw` is undefined behavior when given null, so reject it to be
            // safe.
            if ptr.is_null() {
                return Err(windows::core::Error::from(E_FAIL));
            }
            Ok(IDispatch::from_raw(ptr))
        }
    }

    /// The child count is the **row count** (#1292). A group heading occupies one row too, so it
    /// is counted as a child. Without grouping, the row count = the item count, the same value as
    /// since #802.
    fn accChildCount(&self) -> windows::core::Result<i32> {
        self.with_state(|state| Ok(state.layouter.total_rows() as i32))
    }

    /// Every row is a "simple element" (a child id without its own `IDispatch`), so by convention
    /// `S_FALSE` is returned. The client handles a row as the pair of parent + child id.
    fn get_accChild(&self, _varchild: &VARIANT) -> windows::core::Result<IDispatch> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// The container is the window text (the i18n accessible name), a row is the file name, and a
    /// group heading is "label (count)", the same as drawn on screen (#1292).
    ///
    /// The name of a row is the **spelling shown on screen** (`display_name`, #1987), with
    /// bidirectional control characters spelled out as `<U+202E>`. If only the reading used the
    /// real name, what is seen and what is heard would diverge, and the essential fact that "the
    /// order is reversed" would not reach only the users of assistive technology. The UIA side
    /// (`uia::row` / `uia::cell`) is aligned to the same spelling.
    fn get_accName(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        match self.target(varchild)? {
            Target::Container => Ok(BSTR::from(
                crate::presentation::accessibility::accessible_name(self.hwnd),
            )),
            Target::Item(index) => self.with_state(|state| {
                Ok(BSTR::from(
                    super::display_name(&roles_at(state, index)?).as_ref(),
                ))
            }),
            Target::Header(g) => {
                self.with_state(|state| Ok(BSTR::from(group_header_text(span_at(state, g)?))))
            }
        }
    }

    /// There is no value (the name is everything). Even in the tree, the hierarchy is expressed
    /// by `accNavigate` and the state.
    fn get_accValue(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// The supplementary information of a row (type, size, modified time). It is read aloud after
    /// the name.
    fn get_accDescription(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        let Target::Item(index) = self.target(varchild)? else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        self.with_state(|state| {
            let roles = roles_at(state, index)?;
            let separator = crate::fl!("acc-detail-separator");
            let text = join_details(
                &[&roles.type_text, &roles.size_text, &roles.modified_text],
                &separator,
            );
            if text.is_empty() {
                Err(windows::core::Error::from(S_FALSE))
            } else {
                Ok(BSTR::from(text))
            }
        })
    }

    fn get_accRole(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = self.target(varchild)?;
        self.with_state(|state| {
            Ok(variant_i4(match target {
                Target::Container => container_role(state.mode) as i32,
                Target::Item(_) => item_role(state.mode) as i32,
                Target::Header(_) => header_role() as i32,
            }))
        })
    }

    fn get_accState(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = self.target(varchild)?;
        let hwnd = self.hwnd;
        self.with_state(|state| match target {
            Target::Header(g) => header_state_of(hwnd, state, g).map(|s| variant_i4(s as i32)),
            Target::Container => {
                // The list itself is not a target of text input, so READONLY is set (the same
                // declaration as Explorer's list view). Rows can be selected and executed, but that
                // is compatible with READONLY.
                let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
                Ok(variant_i4(
                    (container_state(state.mode, view_has_focus(hwnd), visible)
                        | STATE_SYSTEM_READONLY) as i32,
                ))
            }
            Target::Item(index) => item_state_of(hwnd, state, index)
                .map(|s| variant_i4(s as i32))
                .ok_or_else(|| windows::core::Error::from(E_INVALIDARG)),
        })
    }

    fn get_accHelp(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    fn get_accHelpTopic(
        &self,
        _pszhelpfile: *mut BSTR,
        _varchild: &VARIANT,
    ) -> windows::core::Result<i32> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn get_accKeyboardShortcut(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// The row that holds the keyboard focus, or a group heading (#1292).
    /// If the view itself does not have the focus, "not applicable".
    fn accFocus(&self) -> windows::core::Result<VARIANT> {
        if !view_has_focus(self.hwnd) {
            return Ok(variant_empty());
        }
        self.with_state(|state| {
            let groups = state.layouter.group_layout();
            Ok(focus_target(state)
                .and_then(|target| child_id_of(target, groups))
                .map_or_else(variant_empty, variant_i4))
        })
    }

    /// The selection set. 0 items is `VT_EMPTY`, 1 item is `VT_I4`, several items are
    /// `IEnumVARIANT` (the MSAA convention).
    fn accSelection(&self) -> windows::core::Result<VARIANT> {
        let selected: Vec<i32> = self.with_state(|state| {
            let groups = state.layouter.group_layout();
            Ok(state
                .selection
                .selected_iter()
                .map(|index| item_child_id(index, groups))
                .collect::<Vec<_>>())
        })?;
        match selected.len() {
            0 => Ok(variant_empty()),
            1 => Ok(variant_i4(selected[0])),
            _ => {
                let enumerator: IEnumVARIANT = SelectionEnum::new(selected).into();
                let mut variant = VARIANT::default();
                unsafe {
                    let inner = &mut *variant.Anonymous.Anonymous;
                    inner.vt = windows::Win32::System::Variant::VT_UNKNOWN;
                    inner.Anonymous.punkVal = std::mem::ManuallyDrop::new(Some(enumerator.cast()?));
                }
                Ok(variant)
            }
        }
    }

    /// The default action of a row is "open" (enter for a folder, execute for a file).
    /// A group heading is collapse / expand, so its name changes with the current state (#1292).
    fn get_accDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        match self.target(varchild)? {
            Target::Container => Err(windows::core::Error::from(S_FALSE)),
            Target::Item(_) => Ok(BSTR::from(crate::fl!("acc-action-open"))),
            Target::Header(g) => self.with_state(|state| {
                Ok(BSTR::from(if span_at(state, g)?.collapsed {
                    crate::fl!("acc-action-expand")
                } else {
                    crate::fl!("acc-action-collapse")
                }))
            }),
        }
    }

    /// A selection operation from assistive technology. It is routed to the same
    /// [`ItemListController::on_accessible_select`] as a user's click, and the checks (operation
    /// targets) are linked by the same convention (#2231. Touching `SelectionManager` directly
    /// would move only the highlight and would not make it an operation target).
    ///
    /// A group heading (#1292) does not enter the selection set, so the only thing accepted is
    /// `SELFLAG_TAKEFOCUS`. A request with a selection flag gets `E_INVALIDARG` (if it were
    /// silently ignored, the client would go on believing that "the heading was selected").
    ///
    /// In the tree, a request whose result would not fit a single selection (`ADDSELECTION` while
    /// another node is selected, or `EXTENDSELECTION` to a node other than the anchor) also gets
    /// `E_INVALIDARG` (#2238. The same predicate as UIA's `AddToSelection`).
    fn accSelect(&self, flagsselect: i32, varchild: &VARIANT) -> windows::core::Result<()> {
        let target = self.target(varchild)?;
        if let Target::Header(g) = target {
            return self.take_header_focus(g, flagsselect as u32);
        }
        let Target::Item(index) = target else {
            return Err(windows::core::Error::from(E_INVALIDARG));
        };
        let request = resolve_select(flagsselect as u32)
            .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
        let hwnd = self.hwnd;
        self.with_state_mut(|state| {
            let Some(model) = state.model.as_deref().filter(|m| index < m.count()) else {
                return Err(windows::core::Error::from(E_INVALIDARG));
            };
            // The tree always has exactly one selection (`MULTISELECTABLE` is not set). A request
            // whose result would not fit a single selection is refused without changing anything,
            // focus request included (the same predicate as UIA, #2238).
            if request.change.is_some_and(|c| {
                !state
                    .mode
                    .accepts_accessible_select(&state.selection, index, c)
            }) {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            // Apply it by the same convention as a user operation (check linking, protection of
            // `..`) (#2231). The tree has no checks, so they are not linked.
            if let Some(change) = request.change {
                let link_checks = state.mode != ViewMode::Tree;
                ItemListController::on_accessible_select(
                    &mut state.selection,
                    model,
                    index,
                    change,
                    link_checks,
                );
            }
            // The focus request comes after the selection change. `deselect` drops the focus too,
            // so with the order reversed a "deselect and also focus" request would not end up
            // focused.
            if request.take_focus {
                state.selection.set_focus(index);
                // If the row takes the focus, the heading lets go of it (#1292).
                let _ = group_focus::clear(state);
            }
            Ok(())
        })?;
        if request.take_focus {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
        Ok(())
    }

    /// The position in screen coordinates. The container is the client rectangle, a row is the
    /// rectangle of the row (the cell for Grid), and a group heading is the rectangle of the
    /// heading row (#1292).
    fn accLocation(
        &self,
        pxleft: *mut i32,
        pytop: *mut i32,
        pcxwidth: *mut i32,
        pcyheight: *mut i32,
        varchild: &VARIANT,
    ) -> windows::core::Result<()> {
        let target = self.target(varchild)?;
        let hwnd = self.hwnd;
        let rect = match target {
            Target::Container => {
                let mut rc = RECT::default();
                unsafe { GetClientRect(hwnd, &mut rc)? };
                rc
            }
            Target::Item(index) => self.with_state(|state| rect_of(item_rect(state, index)))?,
            Target::Header(g) => self.with_state(|state| rect_of(state.layouter.header_rect(g)))?,
        };
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        unsafe {
            let _ = ClientToScreen(hwnd, &mut top_left);
            pxleft.write(top_left.x);
            pytop.write(top_left.y);
            pcxwidth.write(rect.right - rect.left);
            pcyheight.write(rect.bottom - rect.top);
        }
        Ok(())
    }

    /// Spatial and logical navigation.
    ///
    /// It walks the **one-dimensional sequence of row numbers (headings included)** (#1292). A
    /// child id is simply `row number + 1`, so the walk needs only addition and subtraction on the
    /// child id without decoding the group row layout (Grid is also walked in display order, as
    /// before).
    fn accNavigate(&self, navdir: i32, varstart: &VARIANT) -> windows::core::Result<VARIANT> {
        let (start, rows) = self
            .with_state(|state| Ok((target_from(varstart, state)?, state.layouter.total_rows())))?;
        // The walk is done in the child id space (1-based). `Container` is 0 and is not a child.
        let row = match start {
            Target::Container => None,
            Target::Item(_) | Target::Header(_) => self.with_state(|state| {
                Ok(child_id_of(start, state.layouter.group_layout()).map(|id| id - 1))
            })?,
        };
        let dir = navdir as u32;
        let next = match (row, dir) {
            (None, NAVDIR_FIRSTCHILD) if rows > 0 => Some(0),
            (None, NAVDIR_LASTCHILD) if rows > 0 => Some(rows as i32 - 1),
            (Some(r), NAVDIR_NEXT | NAVDIR_DOWN | NAVDIR_RIGHT) if (r + 1) < rows as i32 => {
                Some(r + 1)
            }
            (Some(r), NAVDIR_PREVIOUS | NAVDIR_UP | NAVDIR_LEFT) if r > 0 => Some(r - 1),
            _ => None,
        };
        // When there is no destination, return `VT_EMPTY` with S_OK (the client reads it as "there
        // is nothing further").
        Ok(next.map_or_else(variant_empty, |row| variant_i4(row + 1)))
    }

    /// Hit test in screen coordinates. Over a row or a group heading it gives the child id, in the
    /// margin inside the view it gives itself, outside it gives "not applicable".
    fn accHitTest(&self, xleft: i32, ytop: i32) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        let mut point = POINT { x: xleft, y: ytop };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut point);
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            if point.x < rc.left || point.x >= rc.right || point.y < rc.top || point.y >= rc.bottom
            {
                return Ok(variant_empty());
            }
        }
        self.with_state(|state| {
            let groups = state.layouter.group_layout();
            // Heading rows do not show up in the item hit test (#880), so query them separately.
            let target = match state.layouter.hit_test(point.x, point.y) {
                Some(index) => Some(Target::Item(index)),
                None => state
                    .layouter
                    .hit_test_group_header(point.x, point.y)
                    .map(Target::Header),
            };
            let child = target
                .and_then(|target| child_id_of(target, groups))
                .unwrap_or(CHILDID_SELF as i32);
            Ok(variant_i4(child))
        })
    }

    /// Executes the default action. A row is "open" (move the focus, then the same activation
    /// notification as Enter), and a group heading is flipping collapse / expand (#1292).
    fn accDoDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<()> {
        let target = self.target(varchild)?;
        if let Target::Header(g) = target {
            return self.toggle_header(g);
        }
        let Target::Item(index) = target else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        let hwnd = self.hwnd;
        self.with_state_mut(|state| {
            let count = state.model.as_deref().map_or(0, |m| m.count());
            if index >= count {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            state.selection.select_single(index);
            Ok(())
        })?;
        // Release the borrow, then send synchronously to the parent (the parent reads this view
        // back).
        notify_activated(hwnd);
        Ok(())
    }

    fn put_accName(&self, _varchild: &VARIANT, _szname: &BSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }

    fn put_accValue(&self, _varchild: &VARIANT, _szvalue: &BSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_NOTIMPL,
        ))
    }
}

/// The `IEnumVARIANT` for returning a multiple selection from `accSelection`.
///
/// A snapshot of the child ids is taken at creation. Even if the selection changes during
/// enumeration, that enumeration returns a consistent set (MSAA clients call Next in several
/// separate calls).
///
/// The enumerator is non-agile, so its calls arrive on the UI thread (#3361), but it does not rely
/// on that: each method holds the `cursor` lock for its whole read-and-advance (#3362), so a
/// concurrent `Next` / `Skip` / `Reset` / `Clone` can neither hand out the same child twice nor
/// overwrite another call's position with a stale value.
#[implement(IEnumVARIANT, Agile = false)]
struct SelectionEnum {
    child_ids: Vec<i32>,
    cursor: Mutex<usize>,
}

impl SelectionEnum {
    fn new(child_ids: Vec<i32>) -> Self {
        Self::at(child_ids, 0)
    }

    fn at(child_ids: Vec<i32>, cursor: usize) -> Self {
        Self {
            child_ids,
            cursor: Mutex::new(cursor),
        }
    }

    /// Locks the cursor. A poisoned lock is taken over rather than unwrapped: the value is a
    /// single `usize` that is always written whole, so it cannot be half-updated, and a panic must
    /// not unwind across the COM boundary.
    fn cursor(&self) -> MutexGuard<'_, usize> {
        self.cursor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl IEnumVARIANT_Impl for SelectionEnum_Impl {
    fn Next(&self, celt: u32, rgvar: *mut VARIANT, pceltfetched: *mut u32) -> HRESULT {
        let mut cursor = self.cursor();
        let remaining = self.child_ids.len().saturating_sub(*cursor);
        let fetched = remaining.min(celt as usize);
        for offset in 0..fetched {
            unsafe {
                rgvar
                    .add(offset)
                    .write(variant_i4(self.child_ids[*cursor + offset]))
            };
        }
        *cursor += fetched;
        if !pceltfetched.is_null() {
            unsafe { pceltfetched.write(fetched as u32) };
        }
        if fetched == celt as usize {
            windows::Win32::Foundation::S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> HRESULT {
        let mut cursor = self.cursor();
        let remaining = self.child_ids.len().saturating_sub(*cursor);
        *cursor += remaining.min(celt as usize);
        if remaining >= celt as usize {
            windows::Win32::Foundation::S_OK
        } else {
            S_FALSE
        }
    }

    fn Reset(&self) -> windows::core::Result<()> {
        *self.cursor() = 0;
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumVARIANT> {
        let position = *self.cursor();
        Ok(SelectionEnum::at(self.child_ids.clone(), position).into())
    }
}

// ============================================================
// Entry points from the view
// ============================================================

/// The response to `WM_GETOBJECT` (`OBJID_CLIENT`). Object ids other than the client are
/// rejected by the caller.
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    let accessible: IAccessible = ItemListAccessible { hwnd }.into();
    unsafe { LresultFromObject(&IAccessible::IID, wparam, &accessible) }
}

/// Takes the check change log out of [`SelectionManager`] and passes it to [`check_events`].
///
/// It does not depend on an HWND (a unit test can build a [`SelectionManager`] directly and call
/// it). **The log is always taken out even when `reorder`** — if it were left in place, the
/// record of the previous round would be carried over into the log of the next message, after the
/// order stopped changing (exceeding the cap and falling early to `Full`).
fn take_check_events(
    selection: &mut SelectionManager,
    reorder: bool,
    focus: Option<Target>,
    protected: impl Fn(usize) -> bool,
) -> CheckEvents {
    let log = selection.take_check_changes();
    check_events(reorder, log, focus, protected)
}

/// Compares the snapshot at the previous notification with the current values and takes out the
/// changes (the snapshot is updated too).
///
/// The premise is that it is called once after every message (see "Event notification" at the top
/// of the module). Being a difference approach, an extra call is harmless and a missed call is
/// recovered at the next message. **Calling it twice makes the second result empty**, so hand the
/// result to the sending of both MSAA and UIA.
pub(super) fn pending_events(hwnd: HWND) -> PendingEvents {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return PendingEvents::default();
    };
    let current = Snapshot {
        focus: focus_target(state),
        selection_epoch: state.selection.epoch(),
        structure_epoch: state.selection.structure_epoch(),
        column_signature: column_signature(state),
        view_focused: view_has_focus(hwnd),
    };
    let mut events = current.events_since(&state.last_a11y);
    let model = state.model.as_deref();
    events.checks = take_check_events(&mut state.selection, events.reorder, current.focus, |i| {
        model.is_some_and(|m| crate::presentation::itemviews::controller::is_protected(m, i))
    });
    state.last_a11y = current;
    events
}

/// Sends the changes as MSAA WinEvents.
///
/// Call it after releasing the borrow of `ViewState`. A WinEvent hook can run synchronously
/// in-process, so this makes sure `ViewState` is not borrowed twice even if the client reads this
/// view back.
pub(super) fn notify_changes(hwnd: HWND, events: &PendingEvents) {
    let client = OBJID_CLIENT.0;
    // A child id is row-number based (#1292), so resolving the focus target needs the current
    // group row layout. The borrow closes inside this expression and is not carried into the
    // synchronous hook of `NotifyWinEvent`.
    let focus_child = events.focus.and_then(|target| {
        let state = unsafe { state_mut(hwnd) }?;
        child_id_of(target, state.layouter.group_layout())
    });
    // For the same reason, the child ids of the check changes are gathered into a Vec with the
    // borrow confined here (#2237).
    let check_children: Vec<i32> = {
        let rows: &[usize] = match &events.checks {
            CheckEvents::None => &[],
            CheckEvents::Rows(rows) => rows.as_slice(),
            CheckEvents::FocusRow(index) => std::slice::from_ref(index),
        };
        match unsafe { state_mut(hwnd) } {
            Some(state) => {
                let groups = state.layouter.group_layout();
                rows.iter()
                    // Skip a row that no longer exists, e.g. through collapsing (`None`).
                    .filter_map(|&index| child_id_of(Target::Item(index), groups))
                    .collect()
            }
            None => Vec::new(),
        }
    };
    unsafe {
        if events.reorder {
            NotifyWinEvent(EVENT_OBJECT_REORDER, hwnd, client, CHILDID_SELF as i32);
        }
        if events.selection {
            NotifyWinEvent(
                EVENT_OBJECT_SELECTIONWITHIN,
                hwnd,
                client,
                CHILDID_SELF as i32,
            );
        }
        if let Some(child) = focus_child {
            NotifyWinEvent(EVENT_OBJECT_FOCUS, hwnd, client, child);
            // As in Explorer, the focus row is also the origin of the selection. Even when only the
            // focus moved, a selection event is attached too so that assistive technology can
            // follow "which one is the target now". A heading does not enter the selection set, so
            // it is not attached (#1292).
            if matches!(events.focus, Some(Target::Item(_))) {
                NotifyWinEvent(EVENT_OBJECT_SELECTION, hwnd, client, child);
            }
        }
        // Do not send it with `CHILDID_SELF` (see "Notification" at the top of the module). The
        // container's `get_accState` does not contain the availability or state of the children,
        // and `idChild` only points at the event source (where to re-read), so even if it were sent
        // to the container the cached state of the children would stay stale.
        for child in check_children {
            NotifyWinEvent(EVENT_OBJECT_STATECHANGE, hwnd, client, child);
        }
    }
}

/// Sets the accessible name right after the view is created (#802).
///
/// This class does not draw the window text, so it has no effect on the appearance. MSAA/UIA read
/// the window text as the control's name, so this alone makes the "client area without a name"
/// get called "File list" / "Folder tree".
pub(super) fn apply_accessible_name(hwnd: HWND, mode: ViewMode) {
    let name = match mode {
        ViewMode::Tree => crate::fl!("acc-name-folder-tree"),
        ViewMode::List | ViewMode::Grid => crate::fl!("acc-name-file-list"),
    };
    crate::presentation::accessibility::set_accessible_name(hwnd, &name);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The MSAA objects must not be agile (#3361, "Threads" at the top of the module). An agile
    /// object answers `IAgileObject`, and that is what let out-of-process clients call it on an
    /// RPC worker thread. Removing `Agile = false` from any of them fails here.
    #[test]
    fn msaa_objects_are_not_agile() {
        use windows::Win32::System::Com::IAgileObject;
        use windows::core::IUnknown;

        // Positive control: the `#[implement]` default does answer `IAgileObject`, so the checks
        // below cannot pass merely because the query never succeeds.
        #[windows::core::implement]
        struct AgileByDefault;
        let agile: IUnknown = AgileByDefault.into();
        assert!(agile.cast::<IAgileObject>().is_ok());

        let accessible: IAccessible = ItemListAccessible {
            hwnd: HWND::default(),
        }
        .into();
        assert!(accessible.cast::<IAgileObject>().is_err());

        let selection: IEnumVARIANT = SelectionEnum::new(vec![1, 2]).into();
        assert!(selection.cast::<IAgileObject>().is_err());
        // `Clone` builds a new enumerator; it must not come back agile either.
        let clone = unsafe { selection.Clone() }.expect("Clone");
        assert!(clone.cast::<IAgileObject>().is_err());
    }

    /// Calls `IEnumVARIANT::Next` and returns the HRESULT and the child ids it wrote.
    fn next_ids(enumerator: &IEnumVARIANT, celt: u32) -> (HRESULT, Vec<i32>) {
        let mut out = vec![VARIANT::default(); celt as usize];
        let mut fetched = 0u32;
        let hr = unsafe { enumerator.Next(&mut out, &mut fetched) };
        let ids = out[..fetched as usize]
            .iter()
            .map(|v| child_id_from(v).expect("VT_I4"))
            .collect();
        (hr, ids)
    }

    #[test]
    fn selection_enum_next_skip_reset_follow_the_cursor() {
        use windows::Win32::Foundation::S_OK;
        let e: IEnumVARIANT = SelectionEnum::new(vec![10, 20, 30, 40]).into();
        assert_eq!(next_ids(&e, 2), (S_OK, vec![10, 20]));
        // Fewer remain than asked for: what is left, and S_FALSE.
        assert_eq!(next_ids(&e, 3), (S_FALSE, vec![30, 40]));
        assert_eq!(next_ids(&e, 1), (S_FALSE, vec![]));

        unsafe { e.Reset() }.expect("Reset");
        assert_eq!(unsafe { e.Skip(1) }, S_OK);
        assert_eq!(next_ids(&e, 1), (S_OK, vec![20]));
        // Skipping past the end stops at the end.
        assert_eq!(unsafe { e.Skip(5) }, S_FALSE);
        assert_eq!(next_ids(&e, 1), (S_FALSE, vec![]));
    }

    #[test]
    fn selection_enum_clone_keeps_an_independent_position() {
        use windows::Win32::Foundation::S_OK;
        let e: IEnumVARIANT = SelectionEnum::new(vec![1, 2, 3]).into();
        assert_eq!(next_ids(&e, 1), (S_OK, vec![1]));
        let copy = unsafe { e.Clone() }.expect("Clone");
        // The copy starts where the original was ...
        assert_eq!(next_ids(&copy, 1), (S_OK, vec![2]));
        assert_eq!(next_ids(&copy, 1), (S_OK, vec![3]));
        // ... and advancing it does not move the original.
        assert_eq!(next_ids(&e, 2), (S_OK, vec![2, 3]));
    }

    /// The cursor is read and advanced under one lock (#3362): threads pulling one child at a
    /// time from a shared enumerator together receive every child exactly once. A split
    /// read-then-advance hands some child out twice; a `RefCell` cursor panics on the overlap.
    #[test]
    fn selection_enum_concurrent_next_hands_out_each_child_once() {
        use std::collections::HashSet;
        use windows::core::ComObject;

        const CHILDREN: i32 = 20_000;
        const THREADS: usize = 8;
        let object = ComObject::new(SelectionEnum::new((1..=CHILDREN).collect()));

        let taken: Vec<i32> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..THREADS)
                .map(|_| {
                    let object = &object;
                    scope.spawn(move || {
                        let mut mine = Vec::new();
                        loop {
                            let mut variant = VARIANT::default();
                            let mut fetched = 0u32;
                            let _ =
                                IEnumVARIANT_Impl::Next(&**object, 1, &mut variant, &mut fetched);
                            if fetched == 0 {
                                return mine;
                            }
                            mine.push(child_id_from(&variant).expect("VT_I4"));
                        }
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().expect("worker"))
                .collect()
        });

        assert_eq!(
            taken.len(),
            CHILDREN as usize,
            "a child was handed out twice or lost"
        );
        let distinct: HashSet<i32> = taken.iter().copied().collect();
        assert_eq!(distinct, (1..=CHILDREN).collect::<HashSet<_>>());
    }

    /// The row layout of the grouped display (#1292): one `..` row, 3 groups (2 items / collapsed /
    /// 1 item).
    ///
    /// The row order: `0=..` `1=heading 0` `2,3=items` `4=heading 1 (collapsed)` `5=heading 2`
    /// `6=item`.
    fn grouped() -> GroupLayout {
        GroupLayout::new(1, vec![2, 0, 1])
    }

    /// The correspondence between every row of [`grouped`] and its child id. **Both directions
    /// are matched against this one table** (to prevent the accident of fixing only one side).
    const GROUPED_ROWS: &[(i32, Target)] = &[
        (1, Target::Item(0)),   // `..`
        (2, Target::Header(0)), // heading (2 items)
        (3, Target::Item(1)),
        (4, Target::Item(2)),
        (5, Target::Header(1)), // collapsed = no item rows under it
        (6, Target::Header(2)), // right after the collapsed one the next heading comes
        (7, Target::Item(3)),
    ];

    #[test]
    fn child_id_and_target_round_trip_without_groups() {
        for index in [0usize, 1, 41, 99_999] {
            let id = child_id_of(Target::Item(index), None).expect("a row has a child id");
            // Without grouping it stays "display index + 1" as since #802.
            assert_eq!(id, index as i32 + 1);
            assert_eq!(
                target_of(id, None),
                Some(Target::Item(index)),
                "child id {id}"
            );
        }
        // Headings do not exist in a view that is not grouped.
        assert_eq!(child_id_of(Target::Header(0), None), None);
    }

    #[test]
    fn child_id_and_target_round_trip_across_group_headers() {
        let groups = grouped();
        for (id, target) in GROUPED_ROWS {
            assert_eq!(
                target_of(*id, Some(&groups)),
                Some(*target),
                "resolution of child id {id}"
            );
            assert_eq!(
                child_id_of(*target, Some(&groups)),
                Some(*id),
                "child id of {target:?}"
            );
        }
        // The table misses no row (the row count and the table length match).
        assert_eq!(groups.total_rows(), GROUPED_ROWS.len());
        // A child id past the end cannot be resolved.
        assert_eq!(
            target_of(GROUPED_ROWS.len() as i32 + 1, Some(&groups)),
            None
        );
    }

    #[test]
    fn child_id_zero_is_the_container_and_negatives_are_rejected() {
        let groups = grouped();
        for g in [None, Some(&groups)] {
            assert_eq!(target_of(0, g), Some(Target::Container));
            assert_eq!(target_of(-1, g), None);
            assert_eq!(target_of(i32::MIN, g), None);
            assert_eq!(child_id_of(Target::Container, g), Some(CHILDID_SELF as i32));
        }
    }

    /// A heading cannot be selected, but it can be reached with ←, so it can receive the focus.
    #[test]
    fn group_headers_are_focusable_but_not_selectable() {
        let state = header_state(HeaderStateInput {
            collapsed: false,
            on_screen: true,
            view_visible: true,
            ..Default::default()
        });
        assert_ne!(state & STATE_SYSTEM_FOCUSABLE.0, 0);
        assert_eq!(state & STATE_SYSTEM_SELECTABLE, 0);
        assert_eq!(state & STATE_SYSTEM_SELECTED, 0);
    }

    /// The collapsed state shows up as is in `EXPANDED` / `COLLAPSED`. Exactly one of them is set.
    #[test]
    fn group_headers_report_exactly_one_of_expanded_and_collapsed() {
        let base = HeaderStateInput {
            on_screen: true,
            view_visible: true,
            ..Default::default()
        };
        let expanded = header_state(HeaderStateInput {
            collapsed: false,
            ..base
        });
        assert_ne!(expanded & STATE_SYSTEM_EXPANDED, 0);
        assert_eq!(expanded & STATE_SYSTEM_COLLAPSED, 0);
        let collapsed = header_state(HeaderStateInput {
            collapsed: true,
            ..base
        });
        assert_ne!(collapsed & STATE_SYSTEM_COLLAPSED, 0);
        assert_eq!(collapsed & STATE_SYSTEM_EXPANDED, 0);
    }

    /// As with rows, a heading does not claim `FOCUSED` either while the view is inactive.
    #[test]
    fn group_headers_only_claim_focus_while_the_view_has_it() {
        let base = HeaderStateInput {
            focused: true,
            on_screen: true,
            view_visible: true,
            ..Default::default()
        };
        assert_ne!(
            header_state(HeaderStateInput {
                view_focused: true,
                ..base
            }) & STATE_SYSTEM_FOCUSED,
            0
        );
        assert_eq!(
            header_state(HeaderStateInput {
                view_focused: false,
                ..base
            }) & STATE_SYSTEM_FOCUSED,
            0
        );
    }

    /// Off screen (by scrolling) and the whole view being invisible are different things. The same
    /// distinction as for the state bits of a row is made.
    #[test]
    fn group_headers_distinguish_offscreen_from_invisible() {
        let offscreen = header_state(HeaderStateInput {
            on_screen: false,
            view_visible: true,
            ..Default::default()
        });
        assert_ne!(offscreen & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(offscreen & STATE_SYSTEM_INVISIBLE.0, 0);
        let hidden = header_state(HeaderStateInput {
            on_screen: true,
            view_visible: false,
            ..Default::default()
        });
        assert_ne!(hidden & STATE_SYSTEM_INVISIBLE.0, 0);
    }

    #[test]
    fn roles_pair_container_and_item_per_mode() {
        assert_eq!(container_role(ViewMode::Tree), ROLE_SYSTEM_OUTLINE);
        assert_eq!(item_role(ViewMode::Tree), ROLE_SYSTEM_OUTLINEITEM);
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(container_role(mode), ROLE_SYSTEM_LIST);
            assert_eq!(item_role(mode), ROLE_SYSTEM_LISTITEM);
        }
    }

    #[test]
    fn only_the_flat_list_advertises_multi_selection() {
        let tree = container_state(ViewMode::Tree, false, true);
        assert_eq!(tree & STATE_SYSTEM_MULTISELECTABLE, 0);
        assert_eq!(tree & STATE_SYSTEM_EXTSELECTABLE, 0);
        let list = container_state(ViewMode::List, false, true);
        assert_ne!(list & STATE_SYSTEM_MULTISELECTABLE, 0);
        assert_ne!(list & STATE_SYSTEM_EXTSELECTABLE, 0);
    }

    #[test]
    fn container_reports_focus_and_visibility() {
        let focused = container_state(ViewMode::List, true, true);
        assert_ne!(focused & STATE_SYSTEM_FOCUSED, 0);
        assert_eq!(focused & STATE_SYSTEM_INVISIBLE.0, 0);
        let hidden = container_state(ViewMode::List, false, false);
        assert_eq!(hidden & STATE_SYSTEM_FOCUSED, 0);
        assert_ne!(hidden & STATE_SYSTEM_INVISIBLE.0, 0);
    }

    /// The default material (visible, the view has the focus, nothing selected). Each test
    /// overrides only what it needs.
    fn base_input() -> ItemStateInput {
        ItemStateInput {
            view_focused: true,
            on_screen: true,
            view_visible: true,
            ..Default::default()
        }
    }

    #[test]
    fn item_is_always_focusable_and_selectable() {
        let state = item_state(base_input());
        assert_ne!(state & STATE_SYSTEM_FOCUSABLE.0, 0);
        assert_ne!(state & STATE_SYSTEM_SELECTABLE, 0);
        assert_eq!(state & STATE_SYSTEM_SELECTED, 0);
    }

    #[test]
    fn focused_row_is_not_focused_while_the_view_is_inactive() {
        let active = item_state(ItemStateInput {
            focused: true,
            ..base_input()
        });
        assert_ne!(active & STATE_SYSTEM_FOCUSED, 0);
        // If the pane is inactive, FOCUSED is not set even when the row is the focus row.
        let inactive = item_state(ItemStateInput {
            focused: true,
            view_focused: false,
            ..base_input()
        });
        assert_eq!(inactive & STATE_SYSTEM_FOCUSED, 0);
    }

    #[test]
    fn offscreen_and_invisible_are_distinct() {
        // Off screen by scrolling = OFFSCREEN only ("visible if you scroll").
        let scrolled_away = item_state(ItemStateInput {
            on_screen: false,
            ..base_input()
        });
        assert_ne!(scrolled_away & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(scrolled_away & STATE_SYSTEM_INVISIBLE.0, 0);
        // The whole view hidden = INVISIBLE only (OFFSCREEN is not layered on top).
        let hidden_view = item_state(ItemStateInput {
            on_screen: false,
            view_visible: false,
            ..base_input()
        });
        assert_ne!(hidden_view & STATE_SYSTEM_INVISIBLE.0, 0);
        assert_eq!(hidden_view & STATE_SYSTEM_OFFSCREEN.0, 0);
    }

    #[test]
    fn expandable_rows_report_expanded_or_collapsed_but_leaves_report_neither() {
        let expanded = item_state(ItemStateInput {
            expandable: true,
            expanded: true,
            ..base_input()
        });
        assert_ne!(expanded & STATE_SYSTEM_EXPANDED, 0);
        assert_eq!(expanded & STATE_SYSTEM_COLLAPSED, 0);
        let collapsed = item_state(ItemStateInput {
            expandable: true,
            ..base_input()
        });
        assert_ne!(collapsed & STATE_SYSTEM_COLLAPSED, 0);
        assert_eq!(collapsed & STATE_SYSTEM_EXPANDED, 0);
        // A node that does not expand (a file) sets neither = it is not misread as "collapsed".
        let leaf = item_state(base_input());
        assert_eq!(leaf & (STATE_SYSTEM_EXPANDED | STATE_SYSTEM_COLLAPSED), 0);
    }

    #[test]
    fn checked_rows_report_checked() {
        let checked = item_state(ItemStateInput {
            checked: true,
            ..base_input()
        });
        assert_ne!(checked & STATE_SYSTEM_CHECKED, 0);
        assert_eq!(item_state(base_input()) & STATE_SYSTEM_CHECKED, 0);
    }

    #[test]
    fn variant_round_trips_the_child_id() {
        // Building and reading a `VARIANT` are unsafe union operations, so both directions are
        // matched against each other.
        for id in [0i32, 1, 42, i32::MAX] {
            assert_eq!(child_id_from(&variant_i4(id)), Some(id), "child id {id}");
        }
        // Some clients send "itself" as VT_EMPTY.
        assert_eq!(child_id_from(&variant_empty()), Some(CHILDID_SELF as i32));
    }

    #[test]
    fn select_flags_map_to_one_operation() {
        let take = resolve_select(SELFLAG_TAKESELECTION).unwrap();
        assert_eq!(take.change, Some(AccessibleSelect::Take));
        assert!(!take.take_focus);

        let focus_and_take = resolve_select(SELFLAG_TAKESELECTION | SELFLAG_TAKEFOCUS).unwrap();
        assert_eq!(focus_and_take.change, Some(AccessibleSelect::Take));
        assert!(focus_and_take.take_focus);

        assert_eq!(
            resolve_select(SELFLAG_ADDSELECTION).unwrap().change,
            Some(AccessibleSelect::Add)
        );
        assert_eq!(
            resolve_select(SELFLAG_REMOVESELECTION).unwrap().change,
            Some(AccessibleSelect::Remove)
        );
        assert_eq!(
            resolve_select(SELFLAG_EXTENDSELECTION).unwrap().change,
            Some(AccessibleSelect::Extend)
        );
    }

    #[test]
    fn extend_combined_with_add_or_remove_is_a_distinct_operation() {
        // Reducing it to a plain range selection would replace the existing selection (the user's
        // selection silently disappears).
        assert_eq!(
            resolve_select(SELFLAG_EXTENDSELECTION | SELFLAG_ADDSELECTION)
                .unwrap()
                .change,
            Some(AccessibleSelect::ExtendAdd)
        );
        assert_eq!(
            resolve_select(SELFLAG_EXTENDSELECTION | SELFLAG_REMOVESELECTION)
                .unwrap()
                .change,
            Some(AccessibleSelect::ExtendRemove)
        );
        // Adding a focus request does not change the kind of operation.
        let with_focus =
            resolve_select(SELFLAG_EXTENDSELECTION | SELFLAG_ADDSELECTION | SELFLAG_TAKEFOCUS)
                .unwrap();
        assert_eq!(with_focus.change, Some(AccessibleSelect::ExtendAdd));
        assert!(with_focus.take_focus);
    }

    #[test]
    fn take_focus_alone_moves_focus_without_touching_the_selection() {
        let request = resolve_select(SELFLAG_TAKEFOCUS).unwrap();
        assert!(request.take_focus);
        assert_eq!(request.change, None);
    }

    #[test]
    fn contradictory_select_flags_are_rejected() {
        // "Replace" and "add / remove / extend" cannot hold at the same time.
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_ADDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_REMOVESELECTION).is_none());
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_EXTENDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_ADDSELECTION | SELFLAG_REMOVESELECTION).is_none());
        assert!(
            resolve_select(
                SELFLAG_EXTENDSELECTION | SELFLAG_ADDSELECTION | SELFLAG_REMOVESELECTION
            )
            .is_none()
        );
        // SELFLAG_NONE (requesting nothing) is not an operation.
        assert!(resolve_select(0).is_none());
    }

    #[test]
    fn details_drop_empty_parts() {
        assert_eq!(
            join_details(&["Folder", "", "2026/08/02"], ", "),
            "Folder, 2026/08/02"
        );
        // `..` (the parent directory) has an empty type and an empty modified time, so the result
        // is empty too.
        assert_eq!(join_details(&["", "", ""], ", "), "");
        assert_eq!(join_details(&["  ", "12 KB"], ", "), "12 KB");
        assert_eq!(join_details(&["Text", "12 KB"], "、"), "Text、12 KB");
    }

    /// A snapshot for tests. The 3rd argument is the version number of the order, the 4th is the
    /// version number of the column layout.
    fn snap(
        focus: Option<Target>,
        epoch: u64,
        structure: u64,
        columns: u64,
        view_focused: bool,
    ) -> Snapshot {
        Snapshot {
            focus,
            selection_epoch: epoch,
            structure_epoch: structure,
            column_signature: columns,
            view_focused,
        }
    }

    #[test]
    fn no_change_emits_nothing() {
        let s = snap(Some(Target::Item(3)), 7, 100, 0, true);
        assert_eq!(s.events_since(&s), PendingEvents::default());
    }

    #[test]
    fn moving_the_focus_row_emits_focus_for_that_row() {
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, true);
        let next = snap(Some(Target::Item(4)), 7, 100, 0, true);
        let events = next.events_since(&prev);
        assert_eq!(events.focus, Some(Target::Item(4)));
        assert!(!events.reorder && !events.selection);
    }

    #[test]
    fn gaining_focus_emits_even_when_the_row_did_not_move() {
        // On a pane switch only the focus moves while the row stays the same. Looking only at the
        // row difference would stay silent.
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, false);
        let next = snap(Some(Target::Item(3)), 7, 100, 0, true);
        assert_eq!(next.events_since(&prev).focus, Some(Target::Item(3)));
    }

    #[test]
    fn losing_focus_emits_nothing() {
        // The control that receives the focus sends it by itself, so the side that lost it stays
        // silent.
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, true);
        let next = snap(Some(Target::Item(3)), 7, 100, 0, false);
        assert_eq!(next.events_since(&prev).focus, None);
    }

    #[test]
    fn selection_and_structure_map_to_their_own_events() {
        let prev = snap(Some(Target::Item(0)), 7, 100, 0, true);
        let selection_changed = snap(Some(Target::Item(0)), 8, 100, 0, true);
        let events = selection_changed.events_since(&prev);
        assert!(events.selection && !events.reorder);

        // Only the version number of the order advances = the order changed while the count and
        // the selection stayed the same (a sort, a move to a folder with the same count). When the
        // count was being watched, this was missed.
        let reordered = snap(Some(Target::Item(0)), 7, 101, 0, true);
        let events = reordered.events_since(&prev);
        assert!(events.reorder && !events.selection);
    }

    #[test]
    fn a_column_change_is_its_own_event() {
        // Switching the visible columns (#836) or adding or removing the "Location" column (#653)
        // does not change the order of rows. Watching only the version number of the order cannot
        // tell assistive technology that the correspondence between column numbers and actual
        // columns changed.
        let prev = snap(Some(Target::Item(0)), 7, 100, 0x12, true);
        let columns_changed = snap(Some(Target::Item(0)), 7, 100, 0x13, true);
        let events = columns_changed.events_since(&prev);
        assert!(events.columns);
        assert!(!events.reorder && !events.selection);
        assert!(events.any());
    }

    #[test]
    fn focus_falls_back_to_the_container_when_no_row_is_current() {
        let prev = snap(Some(Target::Item(3)), 7, 100, 0, false);
        let next = snap(None, 7, 100, 0, true);
        assert_eq!(next.events_since(&prev).focus, Some(Target::Container));
    }

    #[test]
    fn any_is_true_exactly_when_something_must_be_sent() {
        assert!(!PendingEvents::default().any());
        for events in [
            PendingEvents {
                reorder: true,
                ..Default::default()
            },
            PendingEvents {
                selection: true,
                ..Default::default()
            },
            PendingEvents {
                focus: Some(Target::Container),
                ..Default::default()
            },
        ] {
            assert!(events.any(), "{events:?}");
        }
    }

    /// `any()` is true even when only `checks` is set (#2237).
    #[test]
    fn any_is_true_when_only_checks_changed() {
        let events = PendingEvents {
            checks: CheckEvents::Rows(vec![3]),
            ..Default::default()
        };
        assert!(events.any());
    }

    #[test]
    fn check_rows_emit_per_row() {
        let events = check_events(
            false,
            ItemChanges::Items(vec![2, 5]),
            Some(Target::Item(0)),
            |_| false,
        );
        assert_eq!(events, CheckEvents::Rows(vec![2, 5]));
    }

    /// Exceeding the cap (`Full`) is not left silent; it degrades to the focus row.
    #[test]
    fn overflow_falls_back_to_the_focus_row() {
        let events = check_events(false, ItemChanges::Full, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::FocusRow(3));
    }

    #[test]
    fn no_change_emits_no_check_events() {
        let events = check_events(false, ItemChanges::None, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::None);
    }

    #[test]
    fn reorder_suppresses_check_events() {
        let events = check_events(
            true,
            ItemChanges::Items(vec![1, 2]),
            Some(Target::Item(0)),
            |_| false,
        );
        assert_eq!(events, CheckEvents::None);
    }

    #[test]
    fn fallback_without_a_focused_item_emits_nothing() {
        for focus in [Some(Target::Header(0)), None, Some(Target::Container)] {
            let events = check_events(false, ItemChanges::Full, focus, |_| false);
            assert_eq!(events, CheckEvents::None, "{focus:?}");
        }
    }

    /// A protected row (`..`) is not used for the degraded notification as a focus row either
    /// (#2237 self-review).
    #[test]
    fn fallback_skips_a_protected_focus_row() {
        let events = check_events(false, ItemChanges::Full, Some(Target::Item(0)), |i| i == 0);
        assert_eq!(events, CheckEvents::None);
    }

    /// Protected rows are removed from `Items` too. If the result after removal is empty, `None`.
    #[test]
    fn rows_exclude_protected_indices() {
        let events = check_events(
            false,
            ItemChanges::Items(vec![0, 3]),
            Some(Target::Item(0)),
            |i| i == 0,
        );
        assert_eq!(events, CheckEvents::Rows(vec![3]));

        let all_protected = check_events(
            false,
            ItemChanges::Items(vec![0]),
            Some(Target::Item(0)),
            |i| i == 0,
        );
        assert_eq!(all_protected, CheckEvents::None);
    }

    /// `take_check_events` always takes the log out even when `reorder`. If it were left in
    /// place, the previous round would be carried over into the log of the next call (after the
    /// order stopped changing).
    #[test]
    fn reorder_still_drains_the_check_log() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.take_check_changes(); // Discard the `Full` caused by `set_count`.
        m.set_checked(3, true);

        let events = take_check_events(&mut m, true, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::None, "nothing is sent during reorder");
        // The log should already be empty (nothing was carried over).
        let events = take_check_events(&mut m, false, Some(Target::Item(3)), |_| false);
        assert_eq!(
            events,
            CheckEvents::None,
            "the previous round is not carried over"
        );
    }

    #[test]
    fn check_events_come_from_the_log() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.take_check_changes(); // Discard the `Full` caused by `set_count`.
        m.set_checked(3, true);

        let events = take_check_events(&mut m, false, Some(Target::Item(3)), |_| false);
        assert_eq!(events, CheckEvents::Rows(vec![3]));
    }
}
