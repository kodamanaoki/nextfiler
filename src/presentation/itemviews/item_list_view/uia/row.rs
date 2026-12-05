//! The provider of a row (an item of the file list / a node of the tree) (#1223).
//!
//! It does not hold a `ViewState`; it holds only the HWND, the display index and the order
//! generation from creation. Out of tens of thousands, only the rows UIA requested are created,
//! and they disappear as soon as the client lets go (see "Lazy creation" at the top of the
//! [`uia`](super) module).
//!
//! | Pattern | Meaning | Condition |
//! | --- | --- | --- |
//! | SelectionItem | select, add to / remove from the selection | always |
//! | Invoke | open (enter a folder, execute a file) | always |
//! | ScrollItem | scroll into view | always |
//! | ExpandCollapse | expand / collapse | an expandable node of the tree |
//! | Toggle | operation-target check (#480) | anything but `..` in the file list (List / Grid) |
//!
//! Every operation is routed through **the same route as a user operation**. Expanding goes
//! through the same [`input::on_tree_toggle`] as the key operation (when the children are not
//! loaded yet, lazy loading is needed, so `expand_node`, which only changes the visible state,
//! would open with empty contents); executing sends the same `ILVN_ITEM_ACTIVATED` as Enter to
//! the parent; checking goes through [`ItemListController::on_toggle_check`] (touching
//! `SelectionManager` directly would bypass the protection convention for `..`). Selection goes
//! through [`ItemListController::on_accessible_select`], and in the file list the checks are
//! linked as with a click (#2231. Touching it directly would move only the highlight, and a row
//! that is highlighted would not become an operation target).
//!
//! The exposed contract and the operations must not diverge either. In the tree the root returns
//! `CanSelectMultiple = false`, so a request whose result would not fit a single selection
//! (`AddToSelection` while another node is selected) is refused with `UIA_E_INVALIDOPERATION`.
//! The decision is [`ViewMode::accepts_accessible_select`], shared with MSAA `accSelect`
//! (#2238).

use super::*;
use crate::presentation::itemviews::controller::AccessibleSelect;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, ExpandCollapseState_LeafNode, IExpandCollapseProvider,
    IExpandCollapseProvider_Impl, IInvokeProvider, IInvokeProvider_Impl,
    IRawElementProviderFragment, IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, IScrollItemProvider,
    IScrollItemProvider_Impl, ISelectionItemProvider, ISelectionItemProvider_Impl, IToggleProvider,
    IToggleProvider_Impl, NavigateDirection, ProviderOptions, ToggleState, ToggleState_Off,
    ToggleState_On, UIA_E_INVALIDOPERATION, UIA_ExpandCollapsePatternId,
    UIA_FullDescriptionPropertyId, UIA_InvokePatternId, UIA_LevelPropertyId, UIA_NamePropertyId,
    UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_ScrollItemPatternId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UiaRect,
};
use windows::core::{IUnknown, implement};

/// The UIA provider corresponding to one row at display index `index`.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    ISelectionItemProvider,
    IExpandCollapseProvider,
    IInvokeProvider,
    IScrollItemProvider,
    IToggleProvider,
    Agile = false
)]
pub(super) struct RowProvider {
    hwnd: HWND,
    index: usize,
    generation: Generation,
}

// SAFETY: See "Send and Sync" in the `uia` module docs: every field is fixed at construction, and
// the `HWND` is an opaque handle value.
unsafe impl Send for RowProvider {}
// SAFETY: See `Send` above.
unsafe impl Sync for RowProvider {}

impl RowProvider {
    pub(super) fn new(hwnd: HWND, index: usize, generation: Generation) -> Self {
        Self {
            hwnd,
            index,
            generation,
        }
    }
}

impl RowProvider_Impl {
    /// The [`Element`] that points at this row.
    fn element(&self) -> Element {
        Element::Row(self.index)
    }

    /// Reads the `ViewState` and applies `f`.
    ///
    /// When the view no longer exists, and when **the order has changed since creation**, it is
    /// `UIA_E_ELEMENTNOTAVAILABLE`. A client keeps holding this provider across sorts, filters and
    /// swaps, but what a display index points at changes there. Passing straight through would
    /// read and select a different item and **open a different file**, all meant as "the same
    /// element" (#1223 review).
    fn with_state<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        with_generation(self.hwnd, self.element(), self.generation, f)
    }

    /// Checks that the row still exists, then applies `f`.
    ///
    /// Even with the same generation, only the count can shrink (`set_count` advances the
    /// generation so it is actually rejected earlier, but if the range check were removed, a
    /// route would remain that operates `SelectionManager` with an out-of-range index).
    fn with_live_row<R>(
        &self,
        f: impl FnOnce(&mut ViewState) -> windows::core::Result<R>,
    ) -> windows::core::Result<R> {
        let index = self.index;
        self.with_state(|state| {
            if index >= shape_of(state).count {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            f(state)
        })
    }

    /// Routes a selection request from assistive technology to the same
    /// [`ItemListController::on_accessible_select`] as a user's click (#2231). Touching
    /// `SelectionManager` directly would move only the highlight, and the checks (operation
    /// targets) would not be linked. The tree has no checks, so they are not linked. The caller
    /// must have confirmed the row is alive with [`Self::with_live_row`].
    ///
    /// The tree always has exactly one selection (the root's `CanSelectMultiple` is false too), so
    /// a request whose result would not fit a single selection is refused with
    /// `UIA_E_INVALIDOPERATION`. The decision is the same predicate as MSAA `accSelect` (#2238).
    fn apply_select(
        &self,
        state: &mut ViewState,
        req: AccessibleSelect,
    ) -> windows::core::Result<()> {
        let Some(model) = state.model.as_deref() else {
            return Err(element_not_available());
        };
        if !state
            .mode
            .accepts_accessible_select(&state.selection, self.index, req)
        {
            return Err(invalid_operation());
        }
        let link_checks = state.mode != ViewMode::Tree;
        ItemListController::on_accessible_select(
            &mut state.selection,
            model,
            self.index,
            req,
            link_checks,
        );
        Ok(())
    }

    /// Whether this row is a protected row (`..`) that cannot be made a check target.
    ///
    /// The decision uses the same convention of [`ItemListController`] as a user operation. If it
    /// were written separately here, only the assistive technology route would be left stale when
    /// the convention changes.
    fn is_protected_row(&self) -> windows::core::Result<bool> {
        let index = self.index;
        self.with_state(|state| {
            Ok(state.model.as_deref().is_some_and(|model| {
                crate::presentation::itemviews::controller::is_protected(model, index)
            }))
        })
    }

    /// The expand state. Outside the tree, and for nodes that cannot expand, `LeafNode`.
    fn expand_state(&self) -> windows::core::Result<ExpandCollapseState> {
        let index = self.index;
        self.with_state(|state| {
            if state.mode != ViewMode::Tree {
                return Ok(ExpandCollapseState_LeafNode);
            }
            let roles = roles_at(state, index)?;
            Ok(model::expand_collapse_state(
                roles.expandable,
                roles.expanded,
            ))
        })
    }

    /// Aligns the expand state to `expanded`. If it is already in that state, nothing is done.
    ///
    /// The selection is not moved (`select = false`). UIA's Expand / Collapse mean only "open /
    /// close" and involve no navigation. It is treated the same as a click on the toggle glyph.
    fn set_expanded(&self, expanded: bool) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let index = self.index;
        let changed = self.with_live_row(|state| {
            if state.mode != ViewMode::Tree {
                return Err(invalid_operation());
            }
            let roles = roles_at(state, index)?;
            if !roles.expandable {
                return Err(invalid_operation());
            }
            if roles.expanded == expanded {
                return Ok(false);
            }
            input::on_tree_toggle(hwnd, state, index, false);
            Ok(true)
        })?;
        if !changed {
            return Ok(());
        }
        // Release the borrow, then send synchronously to the parent (the parent reads this view
        // back). If expanding finds the children not loaded yet, lazy loading runs here.
        notify_expand_if_pending(hwnd);
        notify_tree_expansion_changed_if_pending(hwnd);
        notify_viewport_changed(hwnd);
        Ok(())
    }

    /// Reflects the selection change and repaints.
    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

/// The HRESULT that says "that operation does not hold for this element".
fn invalid_operation() -> windows::core::Error {
    windows::core::Error::from(windows::core::HRESULT(UIA_E_INVALIDOPERATION as i32))
}

impl IRawElementProviderSimple_Impl for RowProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(PROVIDER_OPTIONS)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> windows::core::Result<IUnknown> {
        match patternid {
            UIA_SelectionItemPatternId => Ok(self.to_interface::<ISelectionItemProvider>().into()),
            UIA_InvokePatternId => Ok(self.to_interface::<IInvokeProvider>().into()),
            UIA_ScrollItemPatternId => Ok(self.to_interface::<IScrollItemProvider>().into()),
            // Claiming it on a node that cannot expand would be misread as "opening it reveals
            // contents".
            UIA_ExpandCollapsePatternId if self.expand_state()? != ExpandCollapseState_LeafNode => {
                Ok(self.to_interface::<IExpandCollapseProvider>().into())
            }
            // The tree has no checkboxes (the operation-target set of the file list, #480). `..`
            // cannot be checked by a user operation either, so assistive technology is not told
            // "it can" either.
            UIA_TogglePatternId
                if self.with_state(|s| Ok(s.mode != ViewMode::Tree))?
                    && !self.is_protected_row()? =>
            {
                Ok(self.to_interface::<IToggleProvider>().into())
            }
            _ => Err(no_value()),
        }
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let hwnd = self.hwnd;
        let index = self.index;
        let element = self.element();
        self.with_state(|state| {
            Ok(match propertyid {
                // What is handed to assistive technology is also **the spelling shown on screen**
                // (#1987). The Name cell (`cell::text` → `effective_cell_text`) already returns
                // the spelled-out form, so leaving the real name here would make the same item
                // claim different strings in the row and in the Name cell.
                UIA_NamePropertyId => {
                    variant_string(&super::super::display_name(&roles_at(state, index)?))
                }
                // In a mode without cells, the same content as MSAA's accDescription is put here
                // (List is not given it because its cells hold the same values,
                // [`model::wants_full_description`]).
                UIA_FullDescriptionPropertyId if model::wants_full_description(state.mode) => {
                    let roles = roles_at(state, index)?;
                    let separator = crate::fl!("acc-detail-separator");
                    variant_string(&accessible::join_details(
                        &[&roles.type_text, &roles.size_text, &roles.modified_text],
                        &separator,
                    ))
                }
                // The tree depth (1-based). Assistive technology reads it aloud as "level 3".
                UIA_LevelPropertyId if state.mode == ViewMode::Tree => {
                    variant_i4(roles_at(state, index)?.level as i32 + 1)
                }
                other => common_property(hwnd, state, element, other),
            })
        })
    }

    /// A row has no window. Only the root returns a host provider.
    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Err(no_value())
    }
}

impl IRawElementProviderFragment_Impl for RowProvider_Impl {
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

    /// Moves the keyboard focus to this row. The view itself takes the focus too.
    fn SetFocus(&self) -> windows::core::Result<()> {
        let index = self.index;
        self.with_live_row(|state| {
            state.selection.set_focus(index);
            Ok(())
        })?;
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
        self.invalidate();
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(fragment_root_for(self.hwnd))
    }
}

impl ISelectionItemProvider_Impl for RowProvider_Impl {
    /// Selects only this row (the others are deselected). Equivalent to an unmodified click, and
    /// does not change the checks.
    fn Select(&self) -> windows::core::Result<()> {
        self.with_live_row(|state| self.apply_select(state, AccessibleSelect::Take))?;
        self.invalidate();
        Ok(())
    }

    /// Adds to the selection while keeping the existing one (equivalent to a Ctrl+click). In the
    /// file list, all highlighted rows are checked (if the row is already selected, nothing is
    /// changed).
    ///
    /// In the tree, if another item is selected, [`Self::apply_select`] refuses with
    /// `UIA_E_INVALIDOPERATION` (if only this row is selected / nothing is selected, the result
    /// matches a single selection so it is accepted).
    fn AddToSelection(&self) -> windows::core::Result<()> {
        self.with_live_row(|state| self.apply_select(state, AccessibleSelect::Add))?;
        self.invalidate();
        Ok(())
    }

    /// Removes from the selection (equivalent to deselecting with a Ctrl+click). In the file list
    /// the check is removed too.
    fn RemoveFromSelection(&self) -> windows::core::Result<()> {
        self.with_live_row(|state| self.apply_select(state, AccessibleSelect::Remove))?;
        self.invalidate();
        Ok(())
    }

    fn IsSelected(&self) -> windows::core::Result<windows_core::BOOL> {
        let index = self.index;
        self.with_state(|state| Ok(state.selection.is_selected(index).into()))
    }

    fn SelectionContainer(&self) -> windows::core::Result<IRawElementProviderSimple> {
        simple_for(self.hwnd, Element::Root)
    }
}

impl IExpandCollapseProvider_Impl for RowProvider_Impl {
    fn Expand(&self) -> windows::core::Result<()> {
        self.set_expanded(true)
    }

    fn Collapse(&self) -> windows::core::Result<()> {
        self.set_expanded(false)
    }

    fn ExpandCollapseState(&self) -> windows::core::Result<ExpandCollapseState> {
        self.expand_state()
    }
}

impl IInvokeProvider_Impl for RowProvider_Impl {
    /// The default operation is "open". After moving the focus, it sends the same activation
    /// notification as Enter to the parent.
    fn Invoke(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let index = self.index;
        self.with_live_row(|state| {
            state.selection.select_single(index);
            Ok(())
        })?;
        // Release the borrow, then send synchronously to the parent (the parent reads this view
        // back).
        notify_activated(hwnd);
        Ok(())
    }
}

impl IScrollItemProvider_Impl for RowProvider_Impl {
    fn ScrollIntoView(&self) -> windows::core::Result<()> {
        let hwnd = self.hwnd;
        let index = self.index;
        self.with_live_row(|state| {
            let offset = state.layouter.offset_to_reveal(index);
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

impl IToggleProvider_Impl for RowProvider_Impl {
    /// Flips the file-operation target set (the checkbox of #480).
    ///
    /// It does not touch `SelectionManager` directly and goes through the same
    /// [`ItemListController::on_toggle_check`] as a user operation. Bypassing the protection
    /// convention for `..` that lives there would let only assistive technology make the parent
    /// folder an operation target, mixing it into the targets of later commands (#1223 review).
    fn Toggle(&self) -> windows::core::Result<()> {
        let index = self.index;
        self.with_live_row(|state| {
            if state.mode == ViewMode::Tree {
                return Err(invalid_operation());
            }
            let Some(model) = state.model.as_deref() else {
                return Err(invalid_operation());
            };
            if crate::presentation::itemviews::controller::is_protected(model, index) {
                return Err(invalid_operation());
            }
            ItemListController::on_toggle_check(&mut state.selection, model, index);
            Ok(())
        })?;
        self.invalidate();
        Ok(())
    }

    fn ToggleState(&self) -> windows::core::Result<ToggleState> {
        let index = self.index;
        self.with_state(|state| {
            Ok(if state.selection.is_checked(index) {
                ToggleState_On
            } else {
                ToggleState_Off
            })
        })
    }
}
