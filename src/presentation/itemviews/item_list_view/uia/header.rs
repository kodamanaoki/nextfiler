//! The provider of column headers (the band and each item) (#1223).
//!
//! The header is exposed as an element because `ITableProvider::GetColumnHeaders` /
//! `ITableItemProvider::GetColumnHeaderItems` have a contract to return **the header elements
//! themselves**. If these are empty, then even while claiming the Table pattern, assistive
//! technology cannot give columns names, and "12 KB" is read aloud without saying which column the
//! value belongs to (see the top of the [`cell`](super::cell) module).
//!
//! A column header can switch the sort by a click, but the Invoke pattern is not exposed. Clicking
//! a header is not "press" but "toggle ascending / descending", and its meaning changes with each
//! press, so what will happen cannot be described before pressing.
//!
//! The band ([`HeaderProvider`]) and the item ([`HeaderItemProvider`]) differ only in how the name
//! is decided and are otherwise of the same shape. UIA requires one provider per element, so the
//! types have to be separate, but the contents are gathered into the free functions of this module
//! in one place.
//!
//! Both hold the **column-layout generation** from creation. Switching the visible columns (#836)
//! or adding or removing the "Location" column (#653) makes the same column number point at a
//! different column, so passing straight through would make a stale `HeaderItem(1)` return the
//! name of a different column.

use super::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderFragment, IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, NavigateDirection, ProviderOptions,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UiaRect,
};
use windows::core::{IUnknown, implement};

// ============================================================
// Implementation shared by the band and the item
// ============================================================

/// The UIA properties other than the name. How the name is decided differs per element, so the
/// caller handles it first.
fn property(
    hwnd: HWND,
    element: Element,
    generation: Generation,
    propertyid: UIA_PROPERTY_ID,
) -> windows::core::Result<VARIANT> {
    with_generation(hwnd, element, generation, |state| {
        Ok(common_property(hwnd, state, element, propertyid))
    })
}

/// Walks the tree. If there is no destination, "not applicable".
fn navigate(
    hwnd: HWND,
    element: Element,
    generation: Generation,
    direction: NavigateDirection,
) -> windows::core::Result<IRawElementProviderFragment> {
    let target = with_generation(hwnd, element, generation, |state| {
        model::navigate(&shape_of(state), element, direction).ok_or_else(no_value)
    })?;
    Ok(fragment_for(hwnd, target))
}

/// The rectangle in screen coordinates.
fn bounds(hwnd: HWND, element: Element, generation: Generation) -> windows::core::Result<UiaRect> {
    let rect = with_generation(hwnd, element, generation, |state| {
        Ok(client_rect_of(state, element))
    })?;
    Ok(bounding_rect(hwnd, rect))
}

/// The SAFEARRAY of the runtime ID.
fn runtime_id(element: Element, generation: Generation) -> windows::core::Result<*mut SAFEARRAY> {
    i32_array(&element.runtime_id(generation).ok_or_else(no_value)?)
}

// ============================================================
// The header band
// ============================================================

/// The band of column headers. A container that only bundles the individual headers.
#[implement(IRawElementProviderSimple, IRawElementProviderFragment, Agile = false)]
pub(super) struct HeaderProvider {
    hwnd: HWND,
    generation: Generation,
}

// SAFETY: See "Send and Sync" in the `uia` module docs: every field is fixed at construction, and
// the `HWND` is an opaque handle value.
unsafe impl Send for HeaderProvider {}
// SAFETY: See `Send` above.
unsafe impl Sync for HeaderProvider {}

impl HeaderProvider {
    pub(super) fn new(hwnd: HWND, generation: Generation) -> Self {
        Self { hwnd, generation }
    }
}

impl IRawElementProviderSimple_Impl for HeaderProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    /// The header has no operation patterns (the meaning of a click is at the top of the module).
    fn GetPatternProvider(&self, _patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        Err(no_value())
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        if propertyid == UIA_NamePropertyId {
            return Ok(variant_string(&crate::fl!("acc-name-column-header")));
        }
        property(self.hwnd, Element::Header, self.generation, propertyid)
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for HeaderProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        navigate(self.hwnd, Element::Header, self.generation, direction)
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        runtime_id(Element::Header, self.generation)
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        bounds(self.hwnd, Element::Header, self.generation)
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    /// The header cannot be reached by keyboard (`IsKeyboardFocusable` is false too).
    fn SetFocus(&self) -> windows::core::Result<()> {
        Err(not_focusable())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

// ============================================================
// Header items
// ============================================================

/// One item of the column header ("Name", "Size", and so on).
#[implement(IRawElementProviderSimple, IRawElementProviderFragment, Agile = false)]
pub(super) struct HeaderItemProvider {
    hwnd: HWND,
    column: usize,
    generation: Generation,
}

// SAFETY: See "Send and Sync" in the `uia` module docs: every field is fixed at construction, and
// the `HWND` is an opaque handle value.
unsafe impl Send for HeaderItemProvider {}
// SAFETY: See `Send` above.
unsafe impl Sync for HeaderItemProvider {}

impl HeaderItemProvider {
    pub(super) fn new(hwnd: HWND, column: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            column,
            generation,
        }
    }
}

impl HeaderItemProvider_Impl {
    fn element(&self) -> Element {
        Element::HeaderItem(self.column)
    }

    /// The very header drawn on screen (the i18n label of the column registry, #887).
    fn label(&self) -> windows::core::Result<String> {
        let column = self.column;
        with_generation(self.hwnd, self.element(), self.generation, |state| {
            state
                .headers
                .get(column)
                .cloned()
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))
        })
    }
}

impl IRawElementProviderSimple_Impl for HeaderItemProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, _patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        Err(no_value())
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        if propertyid == UIA_NamePropertyId {
            return Ok(variant_string(&self.label()?));
        }
        property(self.hwnd, self.element(), self.generation, propertyid)
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for HeaderItemProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        navigate(self.hwnd, self.element(), self.generation, direction)
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        runtime_id(self.element(), self.generation)
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        bounds(self.hwnd, self.element(), self.generation)
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        Err(not_focusable())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}
