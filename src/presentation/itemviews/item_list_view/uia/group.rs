//! The provider of a group heading (#1292).
//!
//! A heading is a child of Root that mixes into the same sequence as the rows, and does **not
//! contain** the rows under it (see "A group heading is a sibling of the rows" at the top of the
//! [`model`](super::model) module). It does not hold a `ViewState`; it holds only the HWND, the
//! group position and the order generation from creation (see "Lazy creation" at the top of the
//! [`uia`](super) module).
//!
//! | Pattern | Meaning |
//! | --- | --- |
//! | ExpandCollapse | collapse / expand |
//! | Invoke | the default operation (= flipping the collapsed state) |
//! | ScrollItem | scroll into view |
//!
//! Collapsing goes through the same [`view_ops::reorder_with_selection`] as a user operation
//! (clicking a heading, the ← key). Copying the practice of dropping the items of a collapsed
//! group from the selection into here would leave only one of the two fixed.
//!
//! SelectionItem is not claimed. A heading does not enter the selection set and does not appear
//! in the root's `GetSelection` either.

use super::*;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, IExpandCollapseProvider, IExpandCollapseProvider_Impl, IInvokeProvider,
    IInvokeProvider_Impl, IRawElementProviderFragment, IRawElementProviderFragment_Impl,
    IRawElementProviderFragmentRoot, IRawElementProviderSimple, IRawElementProviderSimple_Impl,
    IScrollItemProvider, IScrollItemProvider_Impl, NavigateDirection, ProviderOptions,
    UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_NamePropertyId, UIA_PATTERN_ID,
    UIA_PROPERTY_ID, UIA_ScrollItemPatternId, UiaRect,
};
use windows::core::{IUnknown, implement};

/// The UIA provider corresponding to one heading at group position `group`.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IExpandCollapseProvider,
    IInvokeProvider,
    IScrollItemProvider,
    Agile = false
)]
pub(super) struct GroupProvider {
    hwnd: HWND,
    group: usize,
    generation: Generation,
}

// SAFETY: See "Send and Sync" in the `uia` module docs: every field is fixed at construction, and
// the `HWND` is an opaque handle value.
unsafe impl Send for GroupProvider {}
// SAFETY: See `Send` above.
unsafe impl Sync for GroupProvider {}

impl GroupProvider {
    pub(super) fn new(hwnd: HWND, group: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            group,
            generation,
        }
    }
}

impl GroupProvider_Impl {
    /// The [`Element`] that points at this heading.
    fn element(&self) -> Element {
        Element::GroupHeader(self.group)
    }

    /// Reads the `ViewState` and applies `f`. If the view no longer exists, or **this heading is
    /// not in the current tree**, `UIA_E_ELEMENTNOTAVAILABLE`.
    ///
    /// The generation ([`Element::depends_on`](super::model::Element::depends_on)) alone is not
    /// enough. **Turning off the group criterion does not necessarily go through the route that
    /// advances `structure_epoch`**, and a heading does not depend on the column layout either, so
    /// a provider created before the turn-off would pass as is. The model's `group_spans` is
    /// updated separately from the view's geometry, so passing straight through would let the name
    /// of a "heading that is not in the tree" be read, and even ExpandCollapse / Invoke / SetFocus
    /// succeed — collapsing an element that is visible nowhere, or putting the focus on it.
    ///
    /// So it is checked here every time that **the geometry has headings**
    /// (`Layouter::group_layout`; `None` when grouping is turned off. Both the Details view and
    /// the grid have them, #1291) and that **the group actually exists**.
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        let group = self.group;
        with_generation(self.hwnd, self.element(), self.generation, move |state| {
            if state.layouter.group_layout().is_none() {
                return Err(element_not_available());
            }
            if group >= state.model.as_deref().map_or(0, |m| m.group_spans().len()) {
                return Err(element_not_available());
            }
            f(state)
        })
    }

    /// Aligns the collapsed state to `collapsed`. If it is already in that state, nothing is
    /// done.
    fn set_collapsed(&self, collapsed: bool) -> windows::core::Result<()> {
        let group = self.group;
        let changed = self.with_state(|state| Ok(span_of(state, group)?.collapsed != collapsed))?;
        if !changed {
            return Ok(());
        }
        self.toggle()
    }

    /// Flips the collapsed state. The same route as a user operation (top of the module).
    fn toggle(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let group = self.group;
        // The existence check is finished inside the borrow, and the actual change is made after
        // releasing the borrow (`reorder_with_selection` re-takes the `ViewState` by itself).
        self.with_state(|_| Ok(()))?;
        view_ops::reorder_with_selection(hwnd, |model| model.toggle_group_collapsed(group));
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
        Ok(())
    }
}

/// The definition of group `g`. Out of range gives `E_INVALIDARG`.
fn span_of(
    state: &ViewState,
    g: usize,
) -> windows::core::Result<&crate::application::item_model::GroupSpan> {
    state
        .model
        .as_deref()
        .and_then(|m| m.group_spans().get(g))
        .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
}

impl IRawElementProviderSimple_Impl for GroupProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        match patternid {
            UIA_ExpandCollapsePatternId => {
                Ok(self.to_interface::<IExpandCollapseProvider>().into())
            }
            UIA_InvokePatternId => Ok(self.to_interface::<IInvokeProvider>().into()),
            UIA_ScrollItemPatternId => Ok(self.to_interface::<IScrollItemProvider>().into()),
            _ => Err(no_value()),
        }
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        let group = self.group;
        let element = self.element();
        self.with_state(|state| {
            Ok(match propertyid {
                // "label (count)", the same as drawn on screen (`group_header_text`).
                UIA_NamePropertyId => variant_string(&group_header_text(span_of(state, group)?)),
                other => common_property(hwnd, state, element, other),
            })
        })
    }

    /// A heading has no window. Only the root returns a host provider.
    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for GroupProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        let element = self.element();
        // `Shape` borrows the view's group row layout, so the walk is also finished inside the
        // borrow.
        let target = self.with_state(|state| {
            model::navigate(&shape_of(state), element, direction).ok_or_else(no_value)
        })?;
        Ok(fragment_for(self.hwnd, target))
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        i32_array(
            &self
                .element()
                .runtime_id(self.generation)
                .ok_or_else(no_value)?,
        )
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        let hwnd = self.hwnd;
        let element = self.element();
        let rect = self.with_state(|state| Ok(client_rect_of(state, element)))?;
        Ok(bounding_rect(hwnd, rect))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    /// Moves the keyboard focus to this heading. The view itself takes the focus too.
    fn SetFocus(&self) -> windows::core::Result<()> {
        let group = self.group;
        self.with_state(|state| {
            group_focus::set(state, group);
            Ok(())
        })?;
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

impl IExpandCollapseProvider_Impl for GroupProvider_Impl {
    fn Expand(&self) -> windows::core::Result<()> {
        self.set_collapsed(false)
    }

    fn Collapse(&self) -> windows::core::Result<()> {
        self.set_collapsed(true)
    }

    /// A heading is always either expanded or collapsed, and never `LeafNode`.
    fn ExpandCollapseState(&self) -> windows::core::Result<ExpandCollapseState> {
        let group = self.group;
        self.with_state(|state| {
            Ok(model::expand_collapse_state(
                true,
                !span_of(state, group)?.collapsed,
            ))
        })
    }
}

impl IInvokeProvider_Impl for GroupProvider_Impl {
    /// The default operation is flipping the collapsed state (the same as clicking a heading).
    fn Invoke(&self) -> windows::core::Result<()> {
        self.toggle()
    }
}

impl IScrollItemProvider_Impl for GroupProvider_Impl {
    fn ScrollIntoView(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let group = self.group;
        self.with_state(|state| {
            let offset = state
                .layouter
                .offset_to_reveal_header(group)
                .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
            state.layouter.set_scroll_offset(offset);
            Ok(())
        })?;
        // Release the borrow, then do the painting and the scroll bar sync (the hover hit-test
        // reads this view back).
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return Err(element_not_available());
        };
        sync_scroll_pos(hwnd, state);
        Ok(())
    }
}
