//! The provider of the fragment root (the view itself) (#1223).
//!
//! The element that represents the file list / tree itself, and the entry to the tree. Only this
//! one returns the host provider (`UiaHostProviderFromHwnd`), leaving the properties that come
//! from the window and the prefix of the runtime ID to the OS implementation.
//!
//! It exposes 4 patterns.
//!
//! | Pattern | Meaning | Condition |
//! | --- | --- | --- |
//! | Selection | the selection set and whether multiple selection is possible | always |
//! | Grid | the row and column counts and cell lookup | a mode with columns (List) |
//! | Table | column headers and row / column major order | same as above |
//! | Scroll | the vertical scroll position and visible proportion | always |

// `super` ([`uia`]) takes in the parent `item_list_view` wholesale, so with this one line the
// view-side types such as `ViewState` / `state_mut` / `Rect` can be used as they are.
use super::*;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    IGridProvider, IGridProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, IScrollProvider, IScrollProvider_Impl, ISelectionProvider,
    ISelectionProvider_Impl, ITableProvider, ITableProvider_Impl, NavigateDirection,
    ProviderOptions, RowOrColumnMajor, RowOrColumnMajor_RowMajor, ScrollAmount,
    ScrollAmount_NoAmount, UIA_GridPatternId, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
    UIA_ScrollPatternId, UIA_ScrollPatternNoScroll, UIA_SelectionPatternId, UIA_TablePatternId,
    UiaRect,
};
use windows::core::{IUnknown, implement};

/// The UIA fragment root corresponding to one list view.
///
/// It holds no state and keeps only the HWND (see "Lifetime and re-entrancy" at the top of the
/// [`uia`](super) module).
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    ISelectionProvider,
    IGridProvider,
    ITableProvider,
    IScrollProvider,
    Agile = false
)]
pub(super) struct RootProvider {
    hwnd: HWND,
}

// SAFETY: See "Send and Sync" in the `uia` module docs: the only field is an `HWND` fixed at
// construction, an opaque handle value.
unsafe impl Send for RootProvider {}
// SAFETY: See `Send` above.
unsafe impl Sync for RootProvider {}

impl RootProvider {
    pub(super) fn new(hwnd: HWND) -> Self {
        Self { hwnd }
    }
}

impl RootProvider_Impl {
    /// Reads the `ViewState` and applies `f`. If the view no longer exists,
    /// `UIA_E_ELEMENTNOTAVAILABLE`.
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        f(unsafe { live_state(self.hwnd) }?)
    }

    /// Moves the scroll offset to `offset` (rounding it into the valid range is done by
    /// `Layouter`).
    fn scroll_to(&self, offset: i32) -> windows::core::Result<()> {
        self.with_state(|state| {
            state.layouter.set_scroll_offset(offset);
            Ok(())
        })?;
        // Release the borrow, then do the painting and the scroll bar sync (the hover hit-test
        // reads this view back).
        let Some(state) = (unsafe { state_mut(self.hwnd) }) else {
            return Err(element_not_available());
        };
        sync_scroll_pos(self.hwnd, state);
        Ok(())
    }
}

impl IRawElementProviderSimple_Impl for RootProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        let has_columns = self.with_state(|state| Ok(shape_of(state).has_columns()))?;
        match patternid {
            UIA_SelectionPatternId => Ok(self.to_interface::<ISelectionProvider>().into()),
            UIA_ScrollPatternId => Ok(self.to_interface::<IScrollProvider>().into()),
            // Claiming a table in a mode without columns (tree, grid) would make an empty table of
            // rows × 0 columns.
            UIA_GridPatternId if has_columns => Ok(self.to_interface::<IGridProvider>().into()),
            UIA_TablePatternId if has_columns => Ok(self.to_interface::<ITableProvider>().into()),
            _ => Err(no_value()),
        }
    }

    /// The name is the window text (the i18n name set with `SetWindowTextW`, #802).
    ///
    /// The host provider gives the same value even if it is not returned here, but it is returned
    /// here too for clients that query only the name without walking the tree.
    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        self.with_state(|state| {
            Ok(match propertyid {
                UIA_NamePropertyId => {
                    variant_string(&crate::presentation::accessibility::accessible_name(hwnd))
                }
                other => common_property(hwnd, state, Element::Root, other),
            })
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        host_provider(self.hwnd)
    }
}

impl IRawElementProviderFragment_Impl for RootProvider_Impl {
    fn Navigate(
        &self,
        direction: NavigateDirection,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        // `Shape` borrows the view's group row layout, so the walk is also finished inside the
        // borrow.
        let target = self.with_state(|state| {
            model::navigate(&shape_of(state), Element::Root, direction).ok_or_else(no_value)
        })?;
        Ok(fragment_for(self.hwnd, target))
    }

    /// The root has no runtime ID of its own. The host's (HWND) ID is used as is.
    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        let rc = client_bounds(self.hwnd)?;
        Ok(bounding_rect(
            self.hwnd,
            Some(Rect {
                x: rc.left,
                y: rc.top,
                width: rc.right - rc.left,
                height: rc.bottom - rc.top,
            }),
        ))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for RootProvider_Impl {
    /// The deepest element directly under screen coordinates.
    ///
    /// Over a row, it descends to the cell (in a mode with columns). Over the header band, it is
    /// the header item. For a margin that hits none of them, the root itself is returned (the
    /// client reads it as "this is the bare part of the container").
    fn ElementProviderFromPoint(
        &self,
        x: f64,
        y: f64,
    ) -> windows::core::Result<IRawElementProviderFragment> {
        let hwnd = self.hwnd;
        let point = to_client(hwnd, x, y);
        let rc = client_bounds(hwnd)?;
        if point.x < rc.left || point.x >= rc.right || point.y < rc.top || point.y >= rc.bottom {
            return Err(no_value());
        }
        let element = self.with_state(|state| {
            let shape = shape_of(state);
            let column_at = |x: i32| {
                state
                    .layouter
                    .hit_test_column(x)
                    .filter(|c| *c < shape.columns)
            };
            // The header band (outside the row area). It exists only in a mode with columns.
            if shape.has_columns() && point.y < state.metrics.header_height {
                return Ok(match column_at(point.x) {
                    Some(column) => Element::HeaderItem(column),
                    None => Element::Header,
                });
            }
            let Some(row) = state.layouter.hit_test(point.x, point.y) else {
                // Heading rows do not show up in the item hit test (#880), so query them
                // separately. A heading has no children (cells), so it stops here.
                return Ok(state
                    .layouter
                    .hit_test_group_header(point.x, point.y)
                    .map_or(Element::Root, Element::GroupHeader));
            };
            Ok(match column_at(point.x).filter(|_| shape.has_columns()) {
                Some(column) => Element::Cell { row, column },
                None => Element::Row(row),
            })
        })?;
        Ok(fragment_for(hwnd, element))
    }

    /// The descendant that holds the keyboard focus (a row or a group heading, #1292).
    /// If the view does not have the focus, or nothing does, "not applicable".
    fn GetFocus(&self) -> windows::core::Result<IRawElementProviderFragment> {
        if !view_has_focus(self.hwnd) {
            return Err(no_value());
        }
        let target = self
            .with_state(|state| Ok(accessible::focus_target(state)))?
            .ok_or_else(no_value)?;
        let element = match target {
            accessible::Target::Item(index) => Element::Row(index),
            accessible::Target::Header(g) => Element::GroupHeader(g),
            accessible::Target::Container => return Err(no_value()),
        };
        Ok(fragment_for(self.hwnd, element))
    }
}

impl ISelectionProvider_Impl for RootProvider_Impl {
    /// The providers of all selected rows.
    ///
    /// In a folder of tens of thousands of items that is fully selected, this creates that many
    /// elements, but this is a set the client explicitly requested, and if it were thinned out the
    /// client would read it as "that is all of them".
    fn GetSelection(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let hwnd = self.hwnd;
        let selected = self.with_state(|state| Ok(state.selection.selected_indices()))?;
        let providers = selected
            .into_iter()
            .map(|index| simple_for(hwnd, Element::Row(index)))
            .collect::<windows::core::Result<Vec<_>>>()?;
        provider_array(&providers)
    }

    /// The tree always has exactly one selection. The file list (List / Grid) allows multiple
    /// selection ([`ViewMode::selects_multiple`]. A selection request that violates this contract
    /// is refused on the row side by the same mode's decision, #2238).
    fn CanSelectMultiple(&self) -> windows::core::Result<windows_core::BOOL> {
        self.with_state(|state| Ok(state.mode.selects_multiple().into()))
    }

    /// The state of 0 selected items is possible (right after startup, after deselecting
    /// everything).
    fn IsSelectionRequired(&self) -> windows::core::Result<windows_core::BOOL> {
        Ok(false.into())
    }
}

impl IGridProvider_Impl for RootProvider_Impl {
    fn GetItem(&self, row: i32, column: i32) -> windows::core::Result<IRawElementProviderSimple> {
        let hwnd = self.hwnd;
        let element = self.with_state(|state| {
            let shape = shape_of(state);
            let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else {
                return Err(windows::core::Error::from(E_INVALIDARG));
            };
            if row >= shape.count || column >= shape.columns {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            Ok(Element::Cell { row, column })
        })?;
        simple_for(hwnd, element)
    }

    fn RowCount(&self) -> windows::core::Result<i32> {
        self.with_state(|state| Ok(shape_of(state).count as i32))
    }

    fn ColumnCount(&self) -> windows::core::Result<i32> {
        self.with_state(|state| Ok(shape_of(state).columns as i32))
    }
}

impl ITableProvider_Impl for RootProvider_Impl {
    /// There are no row headers (a row's heading is the Name column itself).
    fn GetRowHeaders(&self) -> windows::core::Result<*mut SAFEARRAY> {
        provider_array(&[])
    }

    /// The column header items. If this is empty, assistive technology cannot say which column
    /// "12 KB" is the value of.
    fn GetColumnHeaders(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let hwnd = self.hwnd;
        let columns = self.with_state(|state| Ok(shape_of(state).columns))?;
        let providers = (0..columns)
            .map(|column| simple_for(hwnd, Element::HeaderItem(column)))
            .collect::<windows::core::Result<Vec<_>>>()?;
        provider_array(&providers)
    }

    fn RowOrColumnMajor(&self) -> windows::core::Result<RowOrColumnMajor> {
        Ok(RowOrColumnMajor_RowMajor)
    }
}

impl IScrollProvider_Impl for RootProvider_Impl {
    /// A small step = 1 row, a large step = 1 page. There is no horizontal scrolling, so anything
    /// other than `NoAmount` is invalid.
    fn Scroll(
        &self,
        horizontalamount: ScrollAmount,
        verticalamount: ScrollAmount,
    ) -> windows::core::Result<()> {
        if horizontalamount != ScrollAmount_NoAmount {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        let offset = self.with_state(|state| {
            let delta = model::scroll_delta(
                verticalamount,
                state.metrics.row_height,
                state.rows_viewport_height(),
            )
            .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
            Ok(state.layouter.scroll_offset() + delta)
        })?;
        self.scroll_to(offset)
    }

    fn SetScrollPercent(
        &self,
        horizontalpercent: f64,
        verticalpercent: f64,
    ) -> windows::core::Result<()> {
        if horizontalpercent != UIA_ScrollPatternNoScroll {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        let offset = self.with_state(|state| {
            model::offset_for_percent(verticalpercent, state.layouter.max_scroll_offset())
                .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
        })?;
        self.scroll_to(offset)
    }

    /// There is no horizontal scrolling (columns are truncated at the display width).
    fn HorizontalScrollPercent(&self) -> windows::core::Result<f64> {
        Ok(UIA_ScrollPatternNoScroll)
    }

    fn VerticalScrollPercent(&self) -> windows::core::Result<f64> {
        self.with_state(|state| {
            Ok(model::scroll_percent(
                state.layouter.scroll_offset(),
                state.layouter.max_scroll_offset(),
            ))
        })
    }

    fn HorizontalViewSize(&self) -> windows::core::Result<f64> {
        Ok(100.0)
    }

    fn VerticalViewSize(&self) -> windows::core::Result<f64> {
        self.with_state(|state| {
            Ok(model::view_size_percent(
                state.rows_viewport_height(),
                state.layouter.content_height(),
            ))
        })
    }

    fn HorizontallyScrollable(&self) -> windows::core::Result<windows_core::BOOL> {
        Ok(false.into())
    }

    fn VerticallyScrollable(&self) -> windows::core::Result<windows_core::BOOL> {
        self.with_state(|state| Ok((state.layouter.max_scroll_offset() > 0).into()))
    }
}
