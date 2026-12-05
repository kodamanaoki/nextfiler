//! A shared provider that exposes the items of custom-drawn bars to assistive technology (#1222).
//!
//! The command bar, tab bar, breadcrumb and drive bar each draw their items themselves on a
//! single HWND and have no child windows. #802 gave the bar itself a name, but **what buttons are
//! there and which tab is currently selected** remained invisible to assistive technology. Here
//! we respond to `WM_GETOBJECT` and expose the items as elements.
//!
//! # Why the 4 bars share one implementation
//!
//! The technique is the same for all four (`WM_GETOBJECT` → `IAccessible`, children are child
//! ids, changes go through `NotifyWinEvent`), and the only difference is "where the items are
//! taken from". If the COM conventions (building a `VARIANT`, the empty implementation of
//! `IDispatch`, the handling of lifetime) were copied four times, fixes would also be scattered
//! over four places. Here the bar side hands over a [`BarSnapshot`], and each bar is made to
//! write only "a function that enumerates the current items".
//!
//! # Why a snapshot is built every time
//!
//! [`ItemListView`](crate::presentation::itemviews::item_list_view) is a virtual view that does
//! not materialize tens of thousands of entries in full, so it reads `ViewState` directly. The
//! items of a bar, on the other hand, are about 20 at most, and building a `Vec` of [`BarItem`]
//! on every call is affordable. Since no borrow of state has to be handed to the COM object, the
//! room for borrow conflicts on re-entry (a WinEvent hook runs in-process and the client reads
//! the bar back) disappears.
//!
//! # The child id convention
//!
//! `CHILDID_SELF` (0) is the bar itself (the container). An item is **display-order index + 1**.
//! [`target_of`] / [`child_id_of`] are the single source of definition, and the mappings in both
//! directions are tested against each other.
//!
//! # Lifetime
//!
//! The exposed COM object holds **only an HWND and function pointers**. Even if a surviving
//! object is called after the bar has been destroyed, the snapshot function decides "this is not
//! a living window of that class" and returns `None`, so it can be answered with `E_FAIL`. The
//! check of the class name is done by [`is_class`] (the **value of a destroyed HWND can be
//! reused for another window**, so always check the class before reading `GWLP_USERDATA`).
//!
//! # Threads
//!
//! The provider is **not agile** (`#[implement(IAccessible, Agile = false)]`, #3361). As an agile
//! object (the `#[implement]` default) it was called on an RPC worker thread in the neutral
//! apartment by out-of-process MSAA clients (measured with `tools/dump_accessibility_tree.ps1`),
//! so the snapshot functions borrowed the bars' UI-thread `RefCell`s from another thread. Without
//! agility, COM marshals it in the UI thread's STA, where `WM_GETOBJECT` is handled, and every
//! call arrives there. The same applies to the list view's provider
//! (`item_list_view/accessible.rs`).

use std::hash::{Hash, Hasher};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, HWND, LPARAM, LRESULT, POINT, RECT, S_FALSE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, PtInRect, ScreenToClient};
use windows::Win32::System::Com::{
    DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IDispatch, IDispatch_Impl, ITypeInfo,
};
use windows::Win32::System::Variant::{VARIANT, VT_EMPTY, VT_I4};
use windows::Win32::UI::Accessibility::{
    IAccessible, IAccessible_Impl, LresultFromObject, NAVDIR_DOWN, NAVDIR_FIRSTCHILD,
    NAVDIR_LASTCHILD, NAVDIR_LEFT, NAVDIR_NEXT, NAVDIR_PREVIOUS, NAVDIR_RIGHT, NAVDIR_UP,
    NotifyWinEvent, SELFLAG_ADDSELECTION, SELFLAG_EXTENDSELECTION, SELFLAG_REMOVESELECTION,
    SELFLAG_TAKEFOCUS, SELFLAG_TAKESELECTION,
};
// `STATE_SYSTEM_FOCUSABLE` / `_INVISIBLE` / `_OFFSCREEN` / `_PRESSED` / `_UNAVAILABLE` are
// placed in `UI::Controls` as the `COMBOBOXINFO_BUTTON_STATE` type in the metadata of windows-rs
// (the values are the same as STATE_SYSTEM_* of winuser.h, and are not specific to combo
// boxes). `.0` is taken to use them as a plain u32.
use windows::Win32::UI::Controls::{
    STATE_SYSTEM_FOCUSABLE, STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN, STATE_SYSTEM_PRESSED,
    STATE_SYSTEM_UNAVAILABLE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_FOCUS, EVENT_OBJECT_REORDER, EVENT_OBJECT_SELECTION,
    EVENT_OBJECT_STATECHANGE, GetClassNameW, GetClientRect, IsWindowVisible, OBJID_CLIENT,
    STATE_SYSTEM_FOCUSED, STATE_SYSTEM_SELECTABLE, STATE_SYSTEM_SELECTED,
};
use windows::core::{BSTR, GUID, Interface, PCWSTR, implement};

// ============================================================
// The current values that the bar side hands over
// ============================================================

/// One item shown to assistive technology.
pub(crate) struct BarItem {
    /// The name that is read aloud.
    pub name: String,
    /// `ROLE_SYSTEM_*`.
    pub role: u32,
    /// A combination of `STATE_SYSTEM_*`. Built with [`item_state`].
    pub state: u32,
    /// The rectangle in **the client coordinates of the bar**. `None` for an item that is not on
    /// the screen (a button dropped for lack of width, the contents of a closed drop-down, a
    /// segment omitted because of overflow).
    pub rect: Option<RECT>,
    /// The name of the default action ("Press", "Go", etc.). `None` for an item that has none.
    pub action: Option<String>,
}

/// The current contents of one bar.
pub(crate) struct BarSnapshot {
    /// The role of the container itself (`ROLE_SYSTEM_TOOLBAR`, etc.).
    pub role: u32,
    /// The **additional** state of the container itself. Focus and visibility are added in common
    /// by [`container_state`], so only what is specific to the bar (`STATE_SYSTEM_HASPOPUP`,
    /// etc.) goes here.
    pub extra_state: u32,
    /// Whether the bar side takes over the decision of "does this bar have the keyboard focus".
    ///
    /// With `None`, it follows the Win32 focus ([`has_focus`] = `GetFocus() == hwnd`). A bar
    /// receives the focus by a click, so that is enough.
    ///
    /// `Some(_)` exists for the custom popup menu (#853), which **receives input without taking
    /// the Win32 focus, through `WS_EX_NOACTIVATE`**. There `GetFocus()` never matches, and even
    /// if only the items claim `STATE_SYSTEM_FOCUSED`, the state of the container and
    /// [`accFocus`] disagree, and assistive technology cannot re-query the current item even
    /// after receiving a notification. It is the hook for **aligning the authority of the focus
    /// in one place**.
    ///
    /// [`accFocus`]: IAccessible
    pub focus_authority: Option<bool>,
    /// The items in display order. The child id is the index in this sequence + 1.
    pub items: Vec<BarItem>,
}

impl BarSnapshot {
    /// Whether this bar has the keyboard focus. If there is a
    /// [`focus_authority`](Self::focus_authority) it is that, otherwise the Win32 focus.
    fn bar_focused(&self, hwnd: HWND) -> bool {
        self.focus_authority.unwrap_or_else(|| has_focus(hwnd))
    }
}

/// The hook that plugs in the per-bar implementation. It is a function pointer, so the exposed
/// object can do without holding state.
#[derive(Copy, Clone)]
pub(crate) struct BarAccess {
    /// Enumerates the current contents. `None` if the bar is already gone.
    pub snapshot: fn(HWND) -> Option<BarSnapshot>,
    /// Executes the default action of the item at display order `index`. `true` on success.
    pub invoke: fn(HWND, usize) -> bool,
    /// Moves the keyboard focus inside the bar (the selection position) to the item at display
    /// order `index`. `false` for an item it cannot move to (`accSelect(TAKEFOCUS)` answers with
    /// `E_INVALIDARG`).
    ///
    /// A bar that has no per-item focus (tabs, drives, the command bar, etc.) has `None`, and
    /// `TAKEFOCUS` goes only as far as moving the focus to the bar. For a bar that has a per-item
    /// selection position (the tag chips of the details pane, #2612), without this, even if
    /// assistive technology sends `TAKEFOCUS` to another item and success is returned,
    /// `accFocus` stays at the original item, and Enter / Delete also act on the original item.
    pub focus_item: Option<fn(HWND, usize) -> bool>,
}

// ============================================================
// Pure logic (the part that does not need an HWND. The target of unit tests)
// ============================================================

/// What the `varChild` received by a method of `IAccessible` points at.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    /// The bar itself (`CHILDID_SELF`).
    Container,
    /// The item at display order `index`.
    Item(usize),
}

/// Maps a child id to a [`Target`]. A negative value is invalid (`None`).
pub(crate) fn target_of(child_id: i32) -> Option<Target> {
    match child_id {
        0 => Some(Target::Container),
        n if n > 0 => Some(Target::Item((n - 1) as usize)),
        _ => None,
    }
}

/// Maps a display order index to a child id (the inverse of [`target_of`]).
pub(crate) fn child_id_of(index: usize) -> i32 {
    index as i32 + 1
}

/// The material for building the state bits of an item.
///
/// The values gathered from various places in the bar are consolidated here before being passed
/// to [`item_state`] (to make it a pure function and testable).
#[derive(Copy, Clone, Default, Debug)]
pub(crate) struct ItemStateInput {
    /// Whether the item is selectable (tabs, drives). Not set for buttons.
    pub selectable: bool,
    /// Whether it is selected.
    pub selected: bool,
    /// Whether the item can receive the keyboard focus.
    pub focusable: bool,
    /// Whether the item is the focused one in the bar.
    pub focused: bool,
    /// Whether the bar itself has the keyboard focus.
    pub bar_focused: bool,
    /// Whether it can be executed. With false, `UNAVAILABLE` (grayed out).
    pub available: bool,
    /// Whether it is pressed.
    pub pressed: bool,
    /// Whether it is on the screen in the current layout (whether it has a rectangle).
    pub on_screen: bool,
    /// Whether the bar itself is visible.
    pub bar_visible: bool,
}

/// The state bits of an item.
///
/// `FOCUSED` is set only when "the bar itself has the focus and that item is the focused item".
/// If an item claims `FOCUSED` while the bar is inactive, assistive technology loses track of
/// the actual keyboard focus position (the same convention as the rows of #802).
pub(crate) fn item_state(input: ItemStateInput) -> u32 {
    let mut state = 0u32;
    if input.focusable {
        state |= STATE_SYSTEM_FOCUSABLE.0;
    }
    if input.selectable {
        state |= STATE_SYSTEM_SELECTABLE;
    }
    if input.selected {
        state |= STATE_SYSTEM_SELECTED;
    }
    if input.focused && input.bar_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if !input.available {
        state |= STATE_SYSTEM_UNAVAILABLE.0;
    }
    if input.pressed {
        state |= STATE_SYSTEM_PRESSED.0;
    }
    if !input.bar_visible {
        // The whole bar is hidden (the breadcrumb is hidden entirely in edit mode).
        state |= STATE_SYSTEM_INVISIBLE.0;
    } else if !input.on_screen {
        // The bar is visible, but only this item is not on the screen. The meaning differs from
        // `INVISIBLE`; it expresses "it can be reached by operating (the overflow menu, the
        // contents of a drop-down)".
        state |= STATE_SYSTEM_OFFSCREEN.0;
    }
    state
}

/// The state bits of the container itself. Adds the common part to the bar-specific `extra`.
pub(crate) fn container_state(extra: u32, bar_focused: bool, visible: bool) -> u32 {
    let mut state = extra | STATE_SYSTEM_FOCUSABLE.0;
    if bar_focused {
        state |= STATE_SYSTEM_FOCUSED;
    }
    if !visible {
        state |= STATE_SYSTEM_INVISIBLE.0;
    }
    state
}

/// The snapshot that [`events_for`] remembers as the value of the previous emission.
///
/// This itself is the definition of "what counts as a change", and the comparison is done by
/// [`BarSignature::events_since`].
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
pub(crate) struct BarSignature {
    /// The version of the **order** of the items. [`digest`] builds it from the sequence of
    /// values that decide "what a child id points at" (the name, or a command id as in the
    /// command bar).
    ///
    /// It looks at **the order, not the count**. Even with the same count, sorting, moving to
    /// another folder or swapping commands changes what a child id points at, and a count
    /// comparison would miss that (the same as the review finding of #802). The items of a bar
    /// are 20 at most, so a hash of the sequence is cheap enough.
    pub structure: u64,
    /// The version of the **state** that affects reading aloud. [`digest`] builds it from the
    /// sequence of availability.
    ///
    /// The buttons of the command bar swap their availability depending on the selection. Neither
    /// the names nor the order change, so [`Self::structure`] cannot catch it, and without a
    /// notification the client keeps the old availability ("it can be pressed" is announced, and
    /// pressing it does nothing).
    pub states: u64,
    /// The current item count. Used to decide up to which child id to notify when availability
    /// changes.
    pub item_count: usize,
    /// The item that is focused in the bar.
    pub focused: Option<usize>,
    /// The selected item.
    pub selected: Option<usize>,
    /// Whether the bar itself has the keyboard focus.
    pub bar_focused: bool,
}

/// The WinEvents that should be emitted.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct PendingEvents {
    /// The order of the items changed = what a child id points at changed
    /// (`EVENT_OBJECT_REORDER`).
    pub reorder: bool,
    /// The availability of the items changed (`EVENT_OBJECT_STATECHANGE`). The value is **the
    /// number of items to emit for**, and it is sent to each of child ids 1..=count.
    ///
    /// It does not carry which item changed. [`BarSignature::states`] is the version of the whole
    /// sequence, so it cannot be pinpointed, and pinpointing would mean making it a bit mask and
    /// creating the premise "up to 64 items". The items of a bar are about 20 at most, so sending
    /// to all items on a change avoids adding a premise.
    pub state_change: Option<usize>,
    /// The selection moved (`EVENT_OBJECT_SELECTION`). The value is the child id to notify.
    pub selection: Option<i32>,
    /// The focused item moved, or the bar gained the focus (`EVENT_OBJECT_FOCUS`).
    pub focus: Option<i32>,
}

/// Builds a version from the **sequence** of values. If the order changes, the value changes.
///
/// Used to build [`BarSignature::structure`] from the sequence of names and
/// [`BarSignature::states`] from the sequence of availability. The count is also mixed in, so a
/// sequence in which only empty strings or `false` values were added or removed is not missed.
pub(crate) fn digest<T: Hash>(values: impl Iterator<Item = T>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut count = 0usize;
    for value in values {
        value.hash(&mut hasher);
        count += 1;
    }
    count.hash(&mut hasher);
    hasher.finish()
}

impl BarSignature {
    /// Finds the events that should be sent for the change from `prev` to `self`.
    ///
    /// The focus notification is needed not only "when an item moved" but also "when the bar
    /// gained the focus" (when the focus moved over from another control, the item stays the same
    /// and only the focus moves). Conversely, nothing is sent when the focus is lost (the control
    /// that receives the focus sends it itself).
    ///
    /// The selection is sent **independently of the focus**. For tabs and drives, the selection
    /// moves even when the bar does not have the keyboard focus (a tab is switched by an
    /// operation in the other pane, the drive follows by navigation).
    pub(crate) fn events_since(&self, prev: &BarSignature) -> PendingEvents {
        let reorder = self.structure != prev.structure;
        let state_change = (self.states != prev.states).then_some(self.item_count);
        let selection = (self.selected != prev.selected)
            .then(|| self.selected.map_or(CHILDID_SELF as i32, child_id_of));
        let gained_focus = self.bar_focused && !prev.bar_focused;
        let moved = self.focused != prev.focused;
        let focus = (self.bar_focused && (gained_focus || moved))
            .then(|| self.focused.map_or(CHILDID_SELF as i32, child_id_of));
        PendingEvents {
            reorder,
            state_change,
            selection,
            focus,
        }
    }
}

/// The result of interpreting the `flagsSelect` of `accSelect`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum SelectRequest {
    /// Choose this item (= execute the default action).
    Take,
    /// Only move the keyboard focus to the bar.
    Focus,
}

/// Interprets the flags of `accSelect` into a [`SelectRequest`]. `None` for a combination it
/// cannot handle.
///
/// The items of a bar are **single-select** (tabs, drives) or buttons (no concept of selection),
/// and have neither range selection nor accumulating a selection. Rounding `ADDSELECTION` /
/// `REMOVESELECTION` / `EXTENDSELECTION` to "something close" would give an operation different
/// from the user's intent, so they are plainly rejected.
///
/// `TAKEFOCUS` **moves the focus to the bar**. A bar that has a per-item selection position first
/// moves the selection position to the specified item with [`BarAccess::focus_item`].
pub(crate) fn resolve_select(flags: u32) -> Option<SelectRequest> {
    if flags & (SELFLAG_ADDSELECTION | SELFLAG_REMOVESELECTION | SELFLAG_EXTENDSELECTION) != 0 {
        return None;
    }
    if flags & SELFLAG_TAKESELECTION != 0 {
        return Some(SelectRequest::Take);
    }
    if flags & SELFLAG_TAKEFOCUS != 0 {
        return Some(SelectRequest::Focus);
    }
    // `SELFLAG_NONE` (requests nothing) does not amount to an operation.
    None
}

// ============================================================
// HWND-dependent helpers
// ============================================================

/// Whether `hwnd` is of the window class `class`.
///
/// Always use it before reading the `GWLP_USERDATA` of an `HWND` received from outside the bar as
/// your own state. The value of a destroyed `HWND` can be reused for another window, so reading
/// without checking the class would misinterpret the state that another class placed in the same
/// spot (the same trap as the self-review finding of #802).
pub(crate) fn is_class(hwnd: HWND, class: PCWSTR) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return false;
    }
    let expected = unsafe { class.as_wide() };
    expected == &buf[..len as usize]
}

/// Whether this bar has the keyboard focus.
pub(crate) fn has_focus(hwnd: HWND) -> bool {
    unsafe { GetFocus() == hwnd }
}

/// Whether this bar is visible.
pub(crate) fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

// ============================================================
// VARIANT helpers
// ============================================================

/// Builds a `VARIANT` of `VT_I4`.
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
/// By convention it is `VT_I4`, but some clients send `VT_EMPTY` to mean "itself", so it is
/// accepted.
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

/// Resolves `varChild` to a [`Target`]. An invalid type or a negative value gives
/// `E_INVALIDARG`.
fn target_from(variant: &VARIANT) -> windows::core::Result<Target> {
    child_id_from(variant)
        .and_then(target_of)
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// ============================================================
// The IAccessible implementation
// ============================================================

/// The MSAA provider that corresponds to one bar.
///
/// It holds no state and keeps only an HWND and function pointers ("Lifetime" at the top of the
/// module). It is newly created on every `WM_GETOBJECT` and released when the client lets go of
/// it.
#[implement(IAccessible, Agile = false)]
struct BarAccessible {
    hwnd: HWND,
    access: BarAccess,
}

// SAFETY: windows-rs 0.101 requires `#[implement]` types to be `Send + Sync`. Both fields are
// fixed at construction: an `HWND` is an opaque handle value (it is only `!Send` because it wraps
// a raw pointer), and `BarAccess` is a set of plain `fn` pointers. Those functions, however, reach
// the bar's state through `GWLP_USERDATA` and borrow `RefCell`s written for the UI thread alone.
// So these impls rely on every MSAA call arriving on the UI thread, which the object being
// non-agile provides (see "Threads" at the top of the module; measured in #3361).
unsafe impl Send for BarAccessible {}
// SAFETY: See `Send` above.
unsafe impl Sync for BarAccessible {}

impl BarAccessible {
    /// Takes the current contents. `E_FAIL` if the bar is already gone.
    fn snapshot(&self) -> windows::core::Result<BarSnapshot> {
        (self.access.snapshot)(self.hwnd).ok_or_else(|| windows::core::Error::from(E_FAIL))
    }
}

/// Takes the item at display order `index` out of the snapshot. Out of range gives
/// `E_INVALIDARG`.
///
/// The `BarAccessible_Impl` that `#[implement]` generates only shows the body type through Deref
/// and does not carry over associated functions, so this is a free function rather than an
/// inherent method.
fn item_at(snapshot: &BarSnapshot, index: usize) -> windows::core::Result<&BarItem> {
    snapshot
        .items
        .get(index)
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

// `IAccessible` inherits `IDispatch`, so an implementation is required. MSAA clients hit the
// vtable of `IAccessible` directly and do not use late binding (`Invoke`), so here `E_NOTIMPL` is
// returned by convention (a declaration that it has no type information).
impl IDispatch_Impl for BarAccessible_Impl {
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

impl IAccessible_Impl for BarAccessible_Impl {
    /// The parent is the window object (`OBJID_WINDOW`). The standard implementation is returned
    /// as it is.
    fn accParent(&self) -> windows::core::Result<IDispatch> {
        unsafe {
            let mut ptr = std::ptr::null_mut();
            windows::Win32::UI::Accessibility::CreateStdAccessibleObject(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::OBJID_WINDOW.0,
                &IDispatch::IID,
                &mut ptr,
            )?;
            // The requested IID comes back as it is. The contract is that null does not come on
            // success, but `from_raw` has undefined behavior when given null, so reject it just in
            // case.
            if ptr.is_null() {
                return Err(windows::core::Error::from(E_FAIL));
            }
            Ok(IDispatch::from_raw(ptr))
        }
    }

    fn accChildCount(&self) -> windows::core::Result<i32> {
        Ok(self.snapshot()?.items.len() as i32)
    }

    /// All items are "simple elements" (child ids that have no `IDispatch` of their own), so
    /// `S_FALSE` is returned by convention. The client handles an item as a pair of the parent +
    /// the child id.
    fn get_accChild(&self, _varchild: &VARIANT) -> windows::core::Result<IDispatch> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// The container is the window text (the i18n name attached in #802), and an item is
    /// [`BarItem::name`].
    fn get_accName(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        match target_from(varchild)? {
            Target::Container => Ok(BSTR::from(window_text(self.hwnd))),
            Target::Item(index) => {
                let snapshot = self.snapshot()?;
                Ok(BSTR::from(item_at(&snapshot, index)?.name.as_str()))
            }
        }
    }

    /// It has no value (the name is everything).
    fn get_accValue(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    /// It has no supplementary description. The name alone is enough for the items of a bar.
    fn get_accDescription(&self, _varchild: &VARIANT) -> windows::core::Result<BSTR> {
        Err(windows::core::Error::from(S_FALSE))
    }

    fn get_accRole(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = target_from(varchild)?;
        let snapshot = self.snapshot()?;
        Ok(variant_i4(match target {
            Target::Container => snapshot.role as i32,
            Target::Item(index) => item_at(&snapshot, index)?.role as i32,
        }))
    }

    fn get_accState(&self, varchild: &VARIANT) -> windows::core::Result<VARIANT> {
        let target = target_from(varchild)?;
        let snapshot = self.snapshot()?;
        Ok(variant_i4(match target {
            Target::Container => container_state(
                snapshot.extra_state,
                snapshot.bar_focused(self.hwnd),
                is_visible(self.hwnd),
            ) as i32,
            Target::Item(index) => item_at(&snapshot, index)?.state as i32,
        }))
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

    /// The item that has the keyboard focus. "Not applicable" if the bar itself has no focus.
    fn accFocus(&self) -> windows::core::Result<VARIANT> {
        let snapshot = self.snapshot()?;
        // The authority of the focus uses the same thing as the item state (the `bar_focused` of
        // `item_state`). If this were fixed to `has_focus`, in a `WS_EX_NOACTIVATE` popup menu
        // (#853) only the item would claim FOCUSED and `accFocus` would be empty
        // (`BarSnapshot::focus_authority`).
        if !snapshot.bar_focused(self.hwnd) {
            return Ok(variant_empty());
        }
        Ok(focused_index(&snapshot).map_or_else(variant_empty, |i| variant_i4(child_id_of(i))))
    }

    /// The selected item. The items of a bar are single-select, so it can only be `VT_I4` or
    /// `VT_EMPTY`.
    fn accSelection(&self) -> windows::core::Result<VARIANT> {
        let snapshot = self.snapshot()?;
        Ok(selected_index(&snapshot).map_or_else(variant_empty, |i| variant_i4(child_id_of(i))))
    }

    /// The default action of an item ("Press", "Go", etc.). The container has none.
    fn get_accDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<BSTR> {
        let Target::Item(index) = target_from(varchild)? else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        let snapshot = self.snapshot()?;
        item_at(&snapshot, index)?
            .action
            .as_deref()
            .map(BSTR::from)
            .ok_or_else(|| windows::core::Error::from(S_FALSE))
    }

    /// A selection operation from assistive technology.
    ///
    /// `TAKESELECTION` on a selectable item (a tab or a drive) means the same as the default
    /// action, so it is routed there. For a button that has no concept of selection, it is
    /// rejected (if it were treated as "pressed", a client that walks the selection in order to
    /// read aloud would execute the command).
    fn accSelect(&self, flagsselect: i32, varchild: &VARIANT) -> windows::core::Result<()> {
        let Target::Item(index) = target_from(varchild)? else {
            return Err(windows::core::Error::from(E_INVALIDARG));
        };
        let request = resolve_select(flagsselect as u32)
            .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
        match request {
            SelectRequest::Focus => {
                // Move the selection position first, then hand over the focus. In the reverse
                // order, the notification after `WM_SETFOCUS` points at the original item, and
                // then it would have to be sent again to the specified item.
                if let Some(focus_item) = self.access.focus_item
                    && !focus_item(self.hwnd, index)
                {
                    return Err(windows::core::Error::from(E_INVALIDARG));
                }
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                }
                Ok(())
            }
            SelectRequest::Take => {
                let selectable = {
                    let snapshot = self.snapshot()?;
                    item_at(&snapshot, index)?.state & STATE_SYSTEM_SELECTABLE != 0
                };
                if !selectable {
                    return Err(windows::core::Error::from(E_INVALIDARG));
                }
                // Release the snapshot before executing. The execution is sent synchronously to the
                // parent, and the parent reads this bar back.
                if (self.access.invoke)(self.hwnd, index) {
                    Ok(())
                } else {
                    Err(windows::core::Error::from(E_FAIL))
                }
            }
        }
    }

    /// The position in screen coordinates. The container is the client rectangle, and an item is
    /// [`BarItem::rect`].
    ///
    /// An item that is not on the screen has no rectangle, so the client rectangle of the bar is
    /// returned (the convention when asked "where is it" with `OFFSCREEN` set. If an empty
    /// rectangle were returned, some clients would treat it as placed at the top left of the
    /// screen).
    fn accLocation(
        &self,
        pxleft: *mut i32,
        pytop: *mut i32,
        pcxwidth: *mut i32,
        pcyheight: *mut i32,
        varchild: &VARIANT,
    ) -> windows::core::Result<()> {
        let target = target_from(varchild)?;
        let mut client = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut client)? };
        let rect = match target {
            Target::Container => client,
            Target::Item(index) => {
                let snapshot = self.snapshot()?;
                item_at(&snapshot, index)?.rect.unwrap_or(client)
            }
        };
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut top_left);
            pxleft.write(top_left.x);
            pytop.write(top_left.y);
            pcxwidth.write(rect.right - rect.left);
            pcyheight.write(rect.bottom - rect.top);
        }
        Ok(())
    }

    /// Spatial and logical navigation. The items are treated as a one-dimensional sequence.
    fn accNavigate(&self, navdir: i32, varstart: &VARIANT) -> windows::core::Result<VARIANT> {
        let start = target_from(varstart)?;
        let count = self.snapshot()?.items.len();
        let dir = navdir as u32;
        let next = match (start, dir) {
            (Target::Container, NAVDIR_FIRSTCHILD) if count > 0 => Some(0),
            (Target::Container, NAVDIR_LASTCHILD) if count > 0 => Some(count - 1),
            (Target::Item(i), NAVDIR_NEXT | NAVDIR_DOWN | NAVDIR_RIGHT) if i + 1 < count => {
                Some(i + 1)
            }
            (Target::Item(i), NAVDIR_PREVIOUS | NAVDIR_UP | NAVDIR_LEFT) if i > 0 => Some(i - 1),
            _ => None,
        };
        // When there is no destination, return `VT_EMPTY` with S_OK (the client reads it as
        // "there is nothing further").
        Ok(next.map_or_else(variant_empty, |i| variant_i4(child_id_of(i))))
    }

    /// A hit test in screen coordinates. The child id if it is over an item, the bar itself if it
    /// is in the margin inside the bar, and "not applicable" if it is outside.
    fn accHitTest(&self, xleft: i32, ytop: i32) -> windows::core::Result<VARIANT> {
        let mut point = POINT { x: xleft, y: ytop };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut point);
            let mut rc = RECT::default();
            GetClientRect(self.hwnd, &mut rc)?;
            if !PtInRect(&rc, point).as_bool() {
                return Ok(variant_empty());
            }
        }
        let snapshot = self.snapshot()?;
        let hit = snapshot.items.iter().position(|item| {
            item.rect
                .is_some_and(|r| unsafe { PtInRect(&r, point).as_bool() })
        });
        Ok(hit.map_or_else(
            || variant_i4(CHILDID_SELF as i32),
            |i| variant_i4(child_id_of(i)),
        ))
    }

    /// Executes the default action.
    fn accDoDefaultAction(&self, varchild: &VARIANT) -> windows::core::Result<()> {
        let Target::Item(index) = target_from(varchild)? else {
            return Err(windows::core::Error::from(S_FALSE));
        };
        // An item that has no action (a disabled button) is not executed.
        let has_action = {
            let snapshot = self.snapshot()?;
            item_at(&snapshot, index)?.action.is_some()
        };
        if !has_action {
            return Err(windows::core::Error::from(S_FALSE));
        }
        // Release the snapshot before executing (the execution is sent synchronously to the
        // parent, and the parent reads this bar back).
        if (self.access.invoke)(self.hwnd, index) {
            Ok(())
        } else {
            Err(windows::core::Error::from(E_FAIL))
        }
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

/// The item in the snapshot that has `FOCUSED` set.
fn focused_index(snapshot: &BarSnapshot) -> Option<usize> {
    snapshot
        .items
        .iter()
        .position(|i| i.state & STATE_SYSTEM_FOCUSED != 0)
}

/// The item in the snapshot that has `SELECTED` set.
fn selected_index(snapshot: &BarSnapshot) -> Option<usize> {
    snapshot
        .items
        .iter()
        .position(|i| i.state & STATE_SYSTEM_SELECTED != 0)
}

/// The accessible name of the bar. Reads the i18n name that #802 attached with
/// `SetWindowTextW`.
fn window_text(hwnd: HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

// ============================================================
// Entry points from the bar
// ============================================================

/// The response to `WM_GETOBJECT` (`OBJID_CLIENT`). An object id other than the client is
/// rejected by the caller.
pub(crate) fn on_get_object(hwnd: HWND, wparam: WPARAM, access: BarAccess) -> LRESULT {
    let accessible: IAccessible = BarAccessible { hwnd, access }.into();
    unsafe { LresultFromObject(&IAccessible::IID, wparam, &accessible) }
}

/// Compares the current signature with the previous value, finds the events that should be sent,
/// and updates the previous value.
///
/// The emission is done separately by [`emit`]. It is split into 2 steps so that **nothing is
/// sent while the state of the bar is borrowed** (a WinEvent hook can run synchronously
/// in-process, so if the client reads the bar back inside it, the borrows conflict).
pub(crate) fn events_for(current: BarSignature, last: &mut BarSignature) -> PendingEvents {
    let events = current.events_since(last);
    *last = current;
    events
}

/// Sends the events that [`events_for`] found. Call it from a place that is not borrowing the
/// state of the bar.
pub(crate) fn emit(hwnd: HWND, events: PendingEvents) {
    let client = OBJID_CLIENT.0;
    unsafe {
        if events.reorder {
            NotifyWinEvent(EVENT_OBJECT_REORDER, hwnd, client, CHILDID_SELF as i32);
        }
        // It is the **child items** whose state changed, so send per child id rather than to
        // `CHILDID_SELF`. If it were sent pointing at the container, what the client re-reads is
        // also the container (the availability of items is not included in `get_accState`), and
        // a screen reader that has already cached the state of the children keeps the old
        // "can be pressed / cannot be pressed".
        if let Some(count) = events.state_change {
            for index in 0..count {
                NotifyWinEvent(EVENT_OBJECT_STATECHANGE, hwnd, client, child_id_of(index));
            }
        }
        if let Some(child) = events.selection {
            NotifyWinEvent(EVENT_OBJECT_SELECTION, hwnd, client, child);
        }
        if let Some(child) = events.focus {
            NotifyWinEvent(EVENT_OBJECT_FOCUS, hwnd, client, child);
        }
    }
}

/// Whether the `lparam` of `WM_GETOBJECT` is a query for the client object.
///
/// The window frame (`OBJID_WINDOW`) and the caret are left to the default standard objects.
pub(crate) fn is_client_object(lparam: LPARAM) -> bool {
    lparam.0 as i32 == OBJID_CLIENT.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bar provider must not be agile (#3361, "Threads" at the top of the module): as an agile
    /// object it was called on an RPC worker thread by out-of-process MSAA clients.
    #[test]
    fn bar_accessible_is_not_agile() {
        use windows::Win32::System::Com::IAgileObject;
        use windows::core::Interface;

        let accessible: IAccessible = BarAccessible {
            hwnd: HWND::default(),
            access: BarAccess {
                snapshot: |_| None,
                invoke: |_, _| false,
                focus_item: None,
            },
        }
        .into();
        assert!(accessible.cast::<IAgileObject>().is_err());
    }

    /// A snapshot for testing that has no items.
    fn snapshot(focus_authority: Option<bool>) -> BarSnapshot {
        BarSnapshot {
            role: 0,
            extra_state: 0,
            focus_authority,
            items: Vec::new(),
        }
    }

    #[test]
    fn focus_authority_overrides_the_win32_focus() {
        // A `WS_EX_NOACTIVATE` popup menu (#853) does not take the Win32 focus. If `bar_focused`
        // went to look at `GetFocus()` here, only the items would claim FOCUSED, and `accFocus`
        // and the container state would be permanently non-focused (= assistive technology could
        // not re-query the current item). This pins down that **the HWND is not looked at when
        // there is a specification**.
        //
        // It is called from a thread that has no focus, so `GetFocus()` returns NULL. The `None`
        // side is the plain route that compares against that NULL, so here only the two cases
        // with a specification are checked.
        let stale = HWND(usize::MAX as *mut std::ffi::c_void);
        assert!(snapshot(Some(true)).bar_focused(stale));
        assert!(!snapshot(Some(false)).bar_focused(stale));
    }

    #[test]
    fn child_id_and_target_round_trip() {
        for index in [0usize, 1, 7, 41] {
            let id = child_id_of(index);
            assert_eq!(target_of(id), Some(Target::Item(index)), "child id {id}");
        }
    }

    #[test]
    fn child_id_zero_is_the_container_and_negatives_are_rejected() {
        assert_eq!(target_of(0), Some(Target::Container));
        assert_eq!(target_of(-1), None);
        assert_eq!(target_of(i32::MIN), None);
    }

    /// The default material (visible, the bar has the focus, on the screen, executable).
    fn base_input() -> ItemStateInput {
        ItemStateInput {
            focusable: true,
            bar_focused: true,
            available: true,
            on_screen: true,
            bar_visible: true,
            ..Default::default()
        }
    }

    #[test]
    fn focused_item_is_not_focused_while_the_bar_is_inactive() {
        let active = item_state(ItemStateInput {
            focused: true,
            ..base_input()
        });
        assert_ne!(active & STATE_SYSTEM_FOCUSED, 0);
        // If the bar is inactive, FOCUSED is not set even for the focused item.
        let inactive = item_state(ItemStateInput {
            focused: true,
            bar_focused: false,
            ..base_input()
        });
        assert_eq!(inactive & STATE_SYSTEM_FOCUSED, 0);
    }

    #[test]
    fn disabled_items_report_unavailable() {
        let disabled = item_state(ItemStateInput {
            available: false,
            ..base_input()
        });
        assert_ne!(disabled & STATE_SYSTEM_UNAVAILABLE.0, 0);
        assert_eq!(item_state(base_input()) & STATE_SYSTEM_UNAVAILABLE.0, 0);
    }

    #[test]
    fn offscreen_and_invisible_are_distinct() {
        // A button dropped for lack of width, or the contents of a closed drop-down = OFFSCREEN
        // only ("it can be reached by operating").
        let dropped = item_state(ItemStateInput {
            on_screen: false,
            ..base_input()
        });
        assert_ne!(dropped & STATE_SYSTEM_OFFSCREEN.0, 0);
        assert_eq!(dropped & STATE_SYSTEM_INVISIBLE.0, 0);
        // The whole bar hidden = INVISIBLE only (OFFSCREEN is not stacked on top).
        let hidden_bar = item_state(ItemStateInput {
            on_screen: false,
            bar_visible: false,
            ..base_input()
        });
        assert_ne!(hidden_bar & STATE_SYSTEM_INVISIBLE.0, 0);
        assert_eq!(hidden_bar & STATE_SYSTEM_OFFSCREEN.0, 0);
    }

    #[test]
    fn only_selectable_items_advertise_selection() {
        let button = item_state(base_input());
        assert_eq!(button & STATE_SYSTEM_SELECTABLE, 0);
        let tab = item_state(ItemStateInput {
            selectable: true,
            selected: true,
            ..base_input()
        });
        assert_ne!(tab & STATE_SYSTEM_SELECTABLE, 0);
        assert_ne!(tab & STATE_SYSTEM_SELECTED, 0);
    }

    #[test]
    fn container_reports_focus_and_visibility_on_top_of_the_bar_specific_bits() {
        let extra = windows::Win32::UI::Accessibility::STATE_SYSTEM_HASPOPUP;
        let focused = container_state(extra, true, true);
        assert_ne!(focused & extra, 0, "the bar-specific bit remains");
        assert_ne!(focused & STATE_SYSTEM_FOCUSED, 0);
        assert_ne!(focused & STATE_SYSTEM_FOCUSABLE.0, 0);
        assert_eq!(focused & STATE_SYSTEM_INVISIBLE.0, 0);

        let hidden = container_state(0, false, false);
        assert_eq!(hidden & STATE_SYSTEM_FOCUSED, 0);
        assert_ne!(hidden & STATE_SYSTEM_INVISIBLE.0, 0);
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
    fn digest_sees_order_not_just_count() {
        let a = digest(["切り取り", "コピー", "貼り付け"].into_iter());
        let same = digest(["切り取り", "コピー", "貼り付け"].into_iter());
        let reordered = digest(["コピー", "切り取り", "貼り付け"].into_iter());
        let renamed = digest(["切り取り", "コピー", "削除"].into_iter());
        assert_eq!(a, same);
        // Even with the same count, the version changes if the order changes (a count comparison
        // would miss it).
        assert_ne!(a, reordered);
        assert_ne!(a, renamed);
    }

    #[test]
    fn digest_distinguishes_empty_values_from_absence() {
        // Even when items with an empty name are added, the version changes because the count is
        // mixed in.
        assert_ne!(digest(["", ""].into_iter()), digest([""].into_iter()));
        assert_ne!(digest::<&str>([].into_iter()), digest([""].into_iter()));
    }

    #[test]
    fn digest_tracks_which_item_changed_availability() {
        // Availability gives a different version per item. If only the count were counted, a case
        // where the availability is swapped while staying "2 are enabled" would be missed.
        let a = digest([true, false, true].into_iter());
        assert_eq!(a, digest([true, false, true].into_iter()));
        assert_ne!(a, digest([false, true, true].into_iter()));
        assert_ne!(a, digest([true, true, true].into_iter()));
    }

    /// A signature for tests. The availability version stays at its default (a test that wants
    /// to change it overrides it).
    fn sig(
        structure: u64,
        focused: Option<usize>,
        selected: Option<usize>,
        bar_focused: bool,
    ) -> BarSignature {
        BarSignature {
            structure,
            states: 0,
            item_count: 3,
            focused,
            selected,
            bar_focused,
        }
    }

    #[test]
    fn no_change_emits_nothing() {
        let s = sig(100, Some(1), Some(2), true);
        assert_eq!(s.events_since(&s), PendingEvents::default());
    }

    #[test]
    fn moving_the_focused_item_emits_focus_for_that_item() {
        let prev = sig(100, Some(1), None, true);
        let next = sig(100, Some(2), None, true);
        let events = next.events_since(&prev);
        assert_eq!(events.focus, Some(child_id_of(2)));
        assert!(!events.reorder && events.selection.is_none());
    }

    #[test]
    fn gaining_focus_emits_even_when_the_item_did_not_move() {
        // When the focus moves over from another control, the item stays the same and only the
        // focus moves.
        let prev = sig(100, Some(1), None, false);
        let next = sig(100, Some(1), None, true);
        assert_eq!(next.events_since(&prev).focus, Some(child_id_of(1)));
    }

    #[test]
    fn losing_focus_emits_nothing() {
        // The control that receives the focus sends it itself, so the side that lost it stays
        // silent.
        let prev = sig(100, Some(1), None, true);
        let next = sig(100, Some(1), None, false);
        assert_eq!(next.events_since(&prev).focus, None);
    }

    #[test]
    fn selection_is_reported_even_while_the_bar_is_not_focused() {
        // A tab is switched even by an operation in the other pane, and the drive follows
        // navigation. If it were tied to the focus, that change would go silent.
        let prev = sig(100, None, Some(0), false);
        let next = sig(100, None, Some(1), false);
        let events = next.events_since(&prev);
        assert_eq!(events.selection, Some(child_id_of(1)));
        assert_eq!(events.focus, None);
    }

    #[test]
    fn losing_the_selection_points_at_the_container() {
        let prev = sig(100, None, Some(0), false);
        let next = sig(100, None, None, false);
        assert_eq!(
            next.events_since(&prev).selection,
            Some(CHILDID_SELF as i32)
        );
    }

    #[test]
    fn structure_change_maps_to_reorder() {
        let prev = sig(100, Some(0), Some(0), true);
        let next = sig(101, Some(0), Some(0), true);
        let events = next.events_since(&prev);
        assert!(events.reorder);
        assert!(events.state_change.is_none());
        assert!(events.selection.is_none() && events.focus.is_none());
    }

    #[test]
    fn availability_change_maps_to_state_change_not_reorder() {
        // Even when the availability is swapped, neither the names nor the order change. Conveying
        // it with REORDER would carry a different meaning, "the items were rearranged", so it is
        // sent with a dedicated event.
        let prev = sig(100, None, None, false);
        let next = BarSignature { states: 7, ..prev };
        let events = next.events_since(&prev);
        assert!(events.state_change.is_some());
        assert!(!events.reorder);
        assert!(events.selection.is_none() && events.focus.is_none());
    }

    #[test]
    fn state_change_carries_every_item_not_the_container() {
        // It is the child items whose state changed, so the notification targets are child ids
        // 1..=count. If it pointed at the container (`CHILDID_SELF`), what the client re-reads
        // is also the container, and its `get_accState` does not contain the availability of
        // items = the old availability remains in the cache.
        let prev = BarSignature {
            item_count: 5,
            ..sig(100, None, None, false)
        };
        let next = BarSignature { states: 7, ..prev };
        assert_eq!(next.events_since(&prev).state_change, Some(5));
    }

    #[test]
    fn an_empty_bar_has_nothing_to_notify_about() {
        // For a bar with no items at all, there is no destination even if the availability
        // version moves.
        let prev = BarSignature {
            item_count: 0,
            ..sig(100, None, None, false)
        };
        let next = BarSignature { states: 7, ..prev };
        assert_eq!(next.events_since(&prev).state_change, Some(0));
    }

    #[test]
    fn events_for_updates_the_stored_signature() {
        let mut last = BarSignature::default();
        let current = sig(1, Some(0), Some(0), true);
        assert!(events_for(current, &mut last).reorder);
        assert_eq!(last, current);
        // The second time there is no difference, so nothing comes out (calling too often is
        // harmless).
        assert_eq!(events_for(current, &mut last), PendingEvents::default());
    }

    #[test]
    fn select_flags_map_to_one_operation() {
        assert_eq!(
            resolve_select(SELFLAG_TAKESELECTION),
            Some(SelectRequest::Take)
        );
        assert_eq!(
            resolve_select(SELFLAG_TAKEFOCUS),
            Some(SelectRequest::Focus)
        );
        // If selection and focus are requested at the same time, selection takes priority (the
        // focus moves along with the execution).
        assert_eq!(
            resolve_select(SELFLAG_TAKESELECTION | SELFLAG_TAKEFOCUS),
            Some(SelectRequest::Take)
        );
    }

    #[test]
    fn multi_selection_flags_are_rejected_rather_than_rounded() {
        // The items of a bar are single-select. Rounding to something close would give an
        // operation different from the user's intent.
        assert!(resolve_select(SELFLAG_ADDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_REMOVESELECTION).is_none());
        assert!(resolve_select(SELFLAG_EXTENDSELECTION).is_none());
        assert!(resolve_select(SELFLAG_TAKESELECTION | SELFLAG_ADDSELECTION).is_none());
        // SELFLAG_NONE (requests nothing) does not amount to an operation.
        assert!(resolve_select(0).is_none());
    }
}
