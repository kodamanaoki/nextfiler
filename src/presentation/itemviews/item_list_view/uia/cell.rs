//! The provider of a column cell (one square of the Details view) (#1223).
//!
//! In MSAA, the type, size and modified time were joined into one string and used as the row's
//! description (`accDescription`). UIA exposes each square as an element, so assistive technology
//! can read by pointing at the column, as in "the Size column is 12 KB". For that,
//! [`ITableItemProvider::GetColumnHeaderItems`] returns [`Element::HeaderItem`], and the value and
//! the column name are tied together.
//!
//! A cell has neither focus nor selection. It is an element that only has its value read, so only
//! the Value pattern (read-only) is exposed.

use super::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    IGridItemProvider, IGridItemProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, ITableItemProvider, ITableItemProvider_Impl, IValueProvider,
    IValueProvider_Impl, NavigateDirection, ProviderOptions, UIA_GridItemPatternId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_TableItemPatternId,
    UIA_ValuePatternId, UiaRect,
};
use windows::core::{BSTR, IUnknown, implement};

/// The cell at column `column` of row `row`.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IGridItemProvider,
    ITableItemProvider,
    IValueProvider,
    Agile = false
)]
pub(super) struct CellProvider {
    hwnd: HWND,
    row: usize,
    column: usize,
    generation: Generation,
}

// SAFETY: See "Send and Sync" in the `uia` module docs: every field is fixed at construction, and
// the `HWND` is an opaque handle value.
unsafe impl Send for CellProvider {}
// SAFETY: See `Send` above.
unsafe impl Sync for CellProvider {}

impl CellProvider {
    pub(super) fn new(hwnd: HWND, row: usize, column: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            row,
            column,
            generation,
        }
    }
}

impl CellProvider_Impl {
    /// The [`Element`] that points at this cell.
    fn element(&self) -> Element {
        Element::Cell {
            row: self.row,
            column: self.column,
        }
    }

    /// Reads the `ViewState` and applies `f`.
    ///
    /// When the view no longer exists, and when **the order or the column layout has changed since
    /// creation**, it is `UIA_E_ELEMENTNOTAVAILABLE`. A cell points at itself by both row and
    /// column, so what it points at changes whichever moves (the same convention as a row; see
    /// [`row`](super::row)).
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        with_generation(self.hwnd, self.element(), self.generation, f)
    }

    /// The text actually drawn in this cell.
    ///
    /// For a column whose value is filled by asynchronous resolution (the "Status" column, #1105),
    /// it is looked up from the view-side side table, the same as when drawing. If unresolved, it
    /// is the empty string, so as not to diverge from what is drawn.
    fn text(&self) -> windows::core::Result<String> {
        let row = self.row;
        let column = self.column;
        self.with_state(|state| {
            let spec = state.metrics.columns.get(column).ok_or_else(|| {
                windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG)
            })?;
            let column_id = spec.column;
            let roles = roles_at(state, row)?;
            let stable_id = state.model.as_deref().and_then(|m| m.stable_id(row));
            Ok(
                effective_cell_text(&state.cell_overrides, stable_id, column_id, &roles)
                    .to_string(),
            )
        })
    }
}

impl IRawElementProviderSimple_Impl for CellProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        match patternid {
            UIA_GridItemPatternId => Ok(self.to_interface::<IGridItemProvider>().into()),
            UIA_TableItemPatternId => Ok(self.to_interface::<ITableItemProvider>().into()),
            UIA_ValuePatternId => Ok(self.to_interface::<IValueProvider>().into()),
            _ => Err(no_value()),
        }
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        // The name and the value are the same cell text, so that both clients that read only Name
        // and clients that read Value get the same content.
        if propertyid == UIA_NamePropertyId {
            return Ok(variant_string(&self.text()?));
        }
        let hwnd = self.hwnd;
        let element = self.element();
        self.with_state(|state| Ok(common_property(hwnd, state, element, propertyid)))
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for CellProvider_Impl {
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

    /// A cell cannot receive the focus (`IsKeyboardFocusable` is false too). The row is the unit of
    /// focus.
    fn SetFocus(&self) -> windows::core::Result<()> {
        Err(not_focusable())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

impl IGridItemProvider_Impl for CellProvider_Impl {
    fn Row(&self) -> windows::core::Result<i32> {
        Ok(self.row as i32)
    }

    fn Column(&self) -> windows::core::Result<i32> {
        Ok(self.column as i32)
    }

    /// There is no cell merging.
    fn RowSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }

    fn ColumnSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }

    fn ContainingGrid(&self) -> windows::core::Result<IRawElementProviderSimple> {
        simple_for(self.hwnd, Element::Root)
    }
}

impl ITableItemProvider_Impl for CellProvider_Impl {
    /// There are no row headers (paired with `GetRowHeaders` of [`root`](super::root)).
    fn GetRowHeaderItems(&self) -> windows::core::Result<*mut SAFEARRAY> {
        provider_array(&[])
    }

    /// The header item of the column this cell belongs to. If this is empty, only the value is
    /// read aloud and it is unclear which column it is.
    fn GetColumnHeaderItems(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let header = simple_for(self.hwnd, Element::HeaderItem(self.column))?;
        provider_array(&[header])
    }
}

impl IValueProvider_Impl for CellProvider_Impl {
    /// The file list is display-only. Rewrite requests are not accepted (renaming is the job of
    /// inline rename, #899).
    fn SetValue(&self, _val: &windows::core::PCWSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from(
            windows::Win32::Foundation::E_ACCESSDENIED,
        ))
    }

    fn Value(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(self.text()?))
    }

    fn IsReadOnly(&self) -> windows::core::Result<windows_core::BOOL> {
        Ok(true.into())
    }
}
