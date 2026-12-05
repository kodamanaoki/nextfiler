//! The receiver of drops arriving via OLE (#588 / #1730).
//!
//! The `IDropTarget` implementation registered with `RegisterDragDrop`. **Only the receiving
//! surface ([`DropSurface`]) differs; the content is one**, and it is registered for both the item
//! views (list pane / tree) and the tab bar. It copies / moves the local paths handed over as
//! `CF_HDROP`, or the selection of a virtual drag originating from our own instance (#597), to the
//! destination resolved from the surface. The accept/reject decision and the transfer submission
//! are delegated to
//! [`FileOperationController`](crate::presentation::windows::window_state::FileOperationController),
//! and ride on the same gatekeeper (`evaluate_drop`) and merge point (`submit_transfer`) as the
//! internal D&D (#587).
//!
//! Even with the surfaces increased to two, the branching stays at two places (resolving the
//! destination and notifying the highlight) because [`DropDestination`] absorbs how the destination
//! is pointed at. The conventions — the right drag menu (#590), the virtual drag (#597), and the
//! suppression of double deletion by returning `COPY` to the source even for a move — are held by
//! one implementation regardless of the surface.
//!
//! The highlight display is driven by sending the same private messages as the internal D&D
//! (`ILVM_DRAG_OVER` / `ILVM_DRAG_LEAVE` for views, `NFTB_DRAG_OVER` / `NFTB_DRAG_LEAVE` for the
//! band). The cursor during the drag is left to the OLE default (copy / move / forbidden are shown
//! automatically following the returned `DROPEFFECT`), so no cursor control of our own is done.
//! **The same holds while the right drag menu is shown** — OLE restores the effect cursor when
//! `DoDragDrop` returns (= after closing the menu opened inside `Drop`), but fixing the cursor to
//! an arrow in between is the menu's job, not this one's (#1741.
//! `components::menu_builder::show_popup` calls `SetCursor` right before opening). "A menu inherits the cursor shape from just
//! before it opens" is not specific to dragging, so it is written neither per surface nor in the
//! drop route.

use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::specs::{
    DropDestination, DropEffectKind, DropLabel, DropMenuItems, PendingDrop,
};
use crate::presentation::components::{folder_bar, tab_control};
use crate::presentation::itemviews::drop_description;
use crate::presentation::itemviews::item_list_view::{
    send_external_drag_leave, send_external_drag_over,
};
use crate::presentation::windows::window_state::{FileOperationController, WindowState};
use std::cell::RefCell;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDropTargetHelper};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetParent, GetWindowLongPtrW};
use windows::core::{Ref, implement};

/// The surface that receives drops (#1730). Absorbs, between the COM side and the gatekeeper, the
/// difference in "how the destination is pointed at".
#[derive(Clone, Copy)]
pub enum DropSurface {
    /// An item view (list pane / tree, #588). The destination is a point on the view.
    View(HWND),
    /// The tab bar (#1730). The destination is the tab hit-tested by the band, and **only the band
    /// knows the rectangles and the order**.
    TabBar(HWND),
    /// The folder bar (#1431). The destination is the button of a bookmark hit-tested by
    /// the bar.
    FolderBar(HWND),
}

impl DropSurface {
    /// The registration target of `RegisterDragDrop` = the window that is the basis for coordinate
    /// conversion and the drag image.
    fn hwnd(self) -> HWND {
        match self {
            Self::View(h) | Self::TabBar(h) | Self::FolderBar(h) => h,
        }
    }

    /// The destination at client coordinates `client`. `armed` is whether this drag is a file drag.
    ///
    /// **The band is not queried unless armed.** A query to the band also advances the dwell
    /// measurement (#1498), so asking during a text drag from a browser would switch tabs on its
    /// own. The view side does not look at `armed`, because the coordinates are the destination
    /// as they are — looking at it would also stop the auto-scroll at the edge (#590), which should
    /// continue regardless of whether a drop is possible.
    fn resolve_target(self, client: POINT, armed: bool) -> Option<DropDestination> {
        match self {
            Self::View(view) => Some(DropDestination::View {
                view,
                x: client.x,
                y: client.y,
            }),
            Self::TabBar(bar) => armed
                .then(|| tab_control::drop_destination_at(bar, client))
                .flatten(),
            // As with the band, the bar is not queried unless it is a file drag (no hover shown).
            Self::FolderBar(bar) => armed
                .then(|| folder_bar::drop_destination_at(bar, client))
                .flatten(),
        }
    }

    /// Notifies the surface of the drag position (highlight, auto-scroll at the edge).
    ///
    /// The band side is a no-op because the query of [`Self::resolve_target`] doubles as the same
    /// notification (the band's hover is decided not by whether a drop is possible but by "which
    /// tab is being pointed at now", so there is no need to pass `droppable`).
    fn notify_drag_over(self, client: POINT, droppable: bool) {
        match self {
            Self::View(view) => send_external_drag_over(view, client.x, client.y, droppable),
            Self::TabBar(_) | Self::FolderBar(_) => {}
        }
    }

    /// Notifies the surface that the drag left or ended.
    fn notify_drag_leave(self) {
        match self {
            Self::View(view) => send_external_drag_leave(view),
            Self::TabBar(bar) => tab_control::send_drag_leave(bar),
            Self::FolderBar(bar) => folder_bar::send_drag_leave(bar),
        }
    }

    /// Before entering the modal (the right drag menu #590), folds up the **timers** the surface
    /// has.
    ///
    /// The band's 700 ms auto-switch (#1498) fires through the menu's message dispatch, so without
    /// folding it up the tab would switch while the button is held down (the destination is already
    /// resolved so the transfer target does not change, but the display moving is a big surprise).
    /// `NFTB_DRAG_LEAVE` is idempotent, so it does no harm if sent once more at the end of the
    /// drop.
    ///
    /// **The view side does nothing.** What can be folded up there is the drop target highlight,
    /// and that is exactly what shows "where it will land" while the menu is open. It is cleared at
    /// the very end of the drop, as before.
    fn cancel_dwell_before_modal(self) {
        match self {
            // The folder bar has no timer. The emphasis of the button being pointed at, like the
            // view's highlight, shows "where it will land", so it is left during the menu too.
            Self::View(_) | Self::FolderBar(_) => {}
            Self::TabBar(bar) => tab_control::send_drag_leave(bar),
        }
    }
}

/// The `IDropTarget` corresponding to one surface. `RegisterDragDrop` holds it with AddRef and
/// `RevokeDragDrop` releases it. `paths` is the cache of the `CF_HDROP` extracted at `DragEnter`
/// (to avoid re-extracting on every `DragOver`).
#[implement(IDropTarget)]
pub struct ExternalDropTarget {
    /// The surface that receives the drop.
    surface: DropSurface,
    /// The source paths during the drag (from `CF_HDROP`. Empty for a non-file drag).
    paths: RefCell<Vec<PathBuf>>,
    /// The shell helper that draws the OS-standard drag image (translucent thumbnail) (#590).
    /// `None` if creation failed (it works without the image). Through delegation from
    /// `DragEnter`/`Over`/`Leave`/`Drop`, it has the OS draw the image bits that the source side
    /// (Explorer or NextFiler's `IDragSourceHelper`) placed in the `IDataObject`.
    helper: Option<IDropTargetHelper>,
    /// Whether this drag is a right-button drag (#590). Set when `MK_RBUTTON` is seen in the
    /// `grfKeyState` of `DragEnter`/`DragOver`. If it is set at `Drop`, the copy / move / shortcut
    /// menu is shown. Returned to false when `DragLeave`/`Drop` completes.
    right_drag: std::cell::Cell<bool>,
    /// Whether this drag is "a virtual file drag raised by NextFiler itself" (cloud / archive →
    /// external, #597). It has no `CF_HDROP` and no real paths, so on a drop onto an internal pane
    /// the source is merged, as the active pane's selection, into `handle_internal_drop` (the
    /// cross-FS transfer).
    virtual_drag: std::cell::Cell<bool>,
    /// The `IDataObject` during the drag (noted at `DragEnter`, released at `DragLeave` / `Drop`).
    /// `DragOver` does not receive it, so it is held in order to write the drop description
    /// ([`drop_description`]).
    data: RefCell<Option<IDataObject>>,
    /// The destination and effect of the drop description this surface last wrote. `None` means
    /// nothing was written. If the same, it is not rewritten (`DragOver` keeps coming repeatedly
    /// even while the mouse is still, and in a drag from Explorer the data is a cross-process
    /// proxy), and it is removed only if this surface wrote it (descriptions of other surfaces or
    /// of the drag source are not touched).
    described: RefCell<Option<DescribedTarget>>,
    /// The window of the drag image ([`drop_description::drag_window`]). Looked up only once per
    /// drag (`None` = not looked up yet, `Some(None)` = a drag without an image).
    drag_window: std::cell::Cell<Option<Option<HWND>>>,
}

// SAFETY: windows-rs 0.101 requires `#[implement]` types to be `Send + Sync`. OLE calls an
// `IDropTarget` only on the thread that registered it with `RegisterDragDrop` — the UI thread,
// whose STA the registration is marshaled into for drags from other processes and whose
// `DoDragDrop` loop calls it for drags from this process. Construction, registration,
// `RevokeDragDrop` and the final release also happen on the UI thread, so the `Cell` /
// `RefCell` fields and the thread-bound COM pointers (`IDataObject`, `IDropTargetHelper`) stay on
// that one thread. Measured in #3361 with a real mouse drag from Explorer: `DragEnter`,
// `DragOver`, `DragLeave` and `Drop` all arrived on the UI thread even though the object is agile
// (unlike the MSAA objects handed out through `WM_GETOBJECT`, which an agile object let other
// processes call on an RPC worker thread), so it is left agile.
unsafe impl Send for ExternalDropTarget {}
// SAFETY: See `Send` above.
unsafe impl Sync for ExternalDropTarget {}

impl ExternalDropTarget {
    /// The receiver registered for an item view (list pane / tree, #588).
    pub fn new(view: HWND) -> Self {
        Self::for_surface(DropSurface::View(view))
    }

    /// The receiver registered for the tab bar (#1730).
    pub fn for_tab_bar(bar: HWND) -> Self {
        Self::for_surface(DropSurface::TabBar(bar))
    }

    /// The receiver registered for the folder bar (#1431).
    pub fn for_folder_bar(bar: HWND) -> Self {
        Self::for_surface(DropSurface::FolderBar(bar))
    }

    fn for_surface(surface: DropSurface) -> Self {
        // Create it on the UI thread where OleInitialize is done. D&D itself works even on failure.
        let helper =
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
        Self {
            surface,
            paths: RefCell::new(Vec::new()),
            helper,
            right_drag: std::cell::Cell::new(false),
            virtual_drag: std::cell::Cell::new(false),
            data: RefCell::new(None),
            described: RefCell::new(None),
            drag_window: std::cell::Cell::new(None),
        }
    }

    /// Takes out the parent's (main window's) `WindowState` via `GWLP_USERDATA` and hands it to the
    /// closure together with the parent HWND. The same access route as the internal D&D's
    /// `drop_effect_for`. The parent HWND is used as the destination of the transfer completion
    /// message (the `window` of `submit_transfer`).
    fn with_state<R>(&self, f: impl FnOnce(HWND, &mut WindowState) -> R) -> Option<R> {
        unsafe {
            let parent = GetParent(self.surface.hwnd()).ok()?;
            let state = (GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut WindowState).as_mut()?;
            Some(f(parent, state))
        }
    }

    /// Whether this drag is a file drag (#1498). True if it has `CF_HDROP`, or is a virtual drag
    /// (#597) originating from our own instance. **Derived every time, not held** — if a separate
    /// state were kept that is set at `DragEnter` and folded up at `Drop`, the decision after
    /// taking out `paths` would disagree.
    fn armed(&self) -> bool {
        self.virtual_drag.get() || !self.paths.borrow().is_empty()
    }

    /// Writes the effect to `*pdweffect`. The trait methods of `IDropTarget` cannot be made
    /// `unsafe`, so the dereference of the raw pointer is confined to this private helper.
    fn write_effect(&self, pdweffect: *mut DROPEFFECT, effect: DROPEFFECT) {
        unsafe {
            *pdweffect = effect;
        }
    }

    /// Reads the input side of `*pdweffect` = the effects the drag source allows (`dwOKEffects`,
    /// #2447). A null does not come under the OLE convention, so it is treated as `DROPEFFECT_NONE`
    /// (nothing allowed). The dereference is confined here, like `write_effect`.
    fn read_effect(&self, pdweffect: *const DROPEFFECT) -> DROPEFFECT {
        if pdweffect.is_null() {
            return DROPEFFECT_NONE;
        }
        unsafe { *pdweffect }
    }

    /// Confirms an internal drop of a virtual drag (#597) originating from our own instance. Source
    /// = the active pane's selection, destination = `target`. The effect is decided by the modifier
    /// keys for a left drag and by the menu at drop time for a right drag, and merged into
    /// `handle_internal_drop` (the cross-FS transfer). If submitted, returns that effect.
    fn submit_virtual_internal_drop(
        &self,
        target: DropDestination,
        pt: &POINTL,
        right: bool,
        ctrl: bool,
        shift: bool,
        allowed: DROPEFFECT,
    ) -> Option<DropEffectKind> {
        // Even for a right drag, no menu is shown on a tag node (#1770). Rather than showing a menu
        // where choosing any of copy / move / shortcut results in an assignment, fall straight to
        // the same decision as a left drag.
        let right = right && !self.drop_assigns_tag(target);
        let effect: Option<DropEffectKind> = if right {
            let (link_eligible, style) = self
                .with_state(|_p, state| {
                    (
                        FileOperationController::drop_effect_at(state, target, true, true)
                            .is_some(),
                        MenuPopupStyle::from_theme(&state.ui.theme_state.theme),
                    )
                })
                .map_or((false, None), |(allow, style)| (allow, Some(style)));
            let items = drop_menu_items(allowed, link_eligible);
            unsafe { GetParent(self.surface.hwnd()) }
                .ok()
                .and_then(|p| FileOperationController::show_drop_menu(p, pt.x, pt.y, items, style))
        } else {
            // Find the effect from the modifier keys with the same decision as the internal D&D
            // (including accept/reject and the default move/copy), and narrow it by the effects the
            // drag source allows (#2447).
            constrain_effect(allowed, ctrl, shift, |c, s| {
                self.with_state(|_p, state| {
                    FileOperationController::drop_effect_at(state, target, c, s)
                })
                .flatten()
            })
        };
        let effect = effect?;
        self.with_state(|parent, state| {
            let drop = PendingDrop { target, effect };
            FileOperationController::handle_internal_drop(state, parent, drop)
        })
        .and_then(|accepted| accepted.then_some(effect))
    }

    /// Whether a drop onto that destination is a tag assignment (#1770). False if the `WindowState`
    /// is already gone (a drop in the middle of destruction. As before it flows to the menu, and
    /// the gatekeeper below refuses it).
    fn drop_assigns_tag(&self, target: DropDestination) -> bool {
        self.with_state(|_p, state| FileOperationController::drop_assigns_tag(state, target))
            .unwrap_or(false)
    }

    /// Converts a `POINTL` in screen coordinates to the client coordinates of the registered
    /// window.
    fn to_client(&self, pt: &POINTL) -> POINT {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.surface.hwnd(), &mut p);
        }
        p
    }

    /// Finds the actual drop effect from the currently cached paths, the coordinates and the
    /// modifier keys, and updates `*pdweffect` and the highlight. Common to `DragEnter` /
    /// `DragOver`. Returns the effect written (to hand to `IDropTargetHelper`).
    fn update_effect(
        &self,
        key_state: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> (DROPEFFECT, Option<DescribedTarget>) {
        let ctrl = key_state.0 & MK_CONTROL.0 != 0;
        let shift = key_state.0 & MK_SHIFT.0 != 0;
        // A right-button drag has MK_RBUTTON set throughout the drag. Once seen, hold it until
        // Drop.
        if key_state.0 & MK_RBUTTON.0 != 0 {
            self.right_drag.set(true);
        }
        // The effects the drag source allows. Read before overwriting with `write_effect` (#2447).
        let allowed = self.read_effect(pdweffect);
        let client = self.to_client(pt);
        let virtual_drag = self.virtual_drag.get();
        let target = self.surface.resolve_target(client, self.armed());
        let paths = self.paths.borrow();

        // A virtual drag (#597) originating from our own instance has the active pane's selection
        // as its source. It has no physical paths, so `drop_effect_at` (the same active-pane source
        // decision as the internal D&D) is used. Anything else is the external drop decision with
        // the local paths of `CF_HDROP` as the source.
        let effect = target.and_then(|target| {
            constrain_effect(allowed, ctrl, shift, |c, s| {
                self.with_state(|_parent, state| {
                    if virtual_drag {
                        FileOperationController::drop_effect_at(state, target, c, s)
                    } else {
                        FileOperationController::external_drop_effect_at(
                            state, target, c, s, &paths,
                        )
                    }
                })
                .flatten()
            })
        });

        // Notify the target of the drag position every time regardless of whether a drop is
        // possible (to keep the auto-scroll at the edge going even when it is not, #590). The
        // highlight is switched by the possibility flag. Clearing the highlight on leaving /
        // dropping is done by OLE's `DragLeave`/`Drop` through `notify_drag_leave`.
        let (dweffect, droppable) = match effect {
            Some(kind) => (effect_to_dropeffect(kind), true),
            None => (DROPEFFECT_NONE, false),
        };
        self.surface.notify_drag_over(client, droppable);
        drop(paths);
        self.write_effect(pdweffect, dweffect);
        // Look up the destination name only when a drop is possible (no description is shown for a
        // forbidden one, so looking it up is a waste). The classification goes through the same
        // `resolve_drop_target` as the accept/reject decision above (#2745).
        let label = effect.and(target).and_then(|target| {
            self.with_state(|_p, state| FileOperationController::drop_label_at(state, target))
                .flatten()
        });
        let described = description_target(label, effect, self.right_drag.get());
        (dweffect, described)
    }

    /// Writes / removes the drop description (#1431 / #2745) to match `target`. When there is no
    /// target, removes only the description this surface wrote.
    fn update_description(&self, target: Option<DescribedTarget>) {
        let data = self.data.borrow();
        let Some(data) = data.as_ref() else {
            return;
        };
        let step = description_step(self.described.borrow().as_ref(), target);
        match step {
            // **Keep notifying the redraw even after removal** (if anything was written in this
            // drag = after the window of the drag image was looked up). Notifying only once right
            // after removal lets the following `IDropTargetHelper::DragOver` rebuild the display
            // from the shell's noted display (the previous wording), and if the effect stays
            // possible the previous wording remains (confirmed on a real machine: moving from a tag
            // node to an ordinary folder with a right drag left `Add tag "仕事"`. A removal that
            // turns into forbidden disappears along with the mark, so it does not show).
            DescriptionStep::Keep => {
                if self.described.borrow().is_some() || self.drag_window.get().is_some() {
                    self.refresh_drag_image(data);
                }
            }
            DescriptionStep::Set(want) => {
                if drop_description::set(data, &want.label, want.kind) {
                    *self.described.borrow_mut() = Some(want);
                    self.refresh_drag_image(data);
                } else if self.described.borrow_mut().take().is_some() {
                    // Cannot write: do not leave what was written before (the description of a
                    // different destination).
                    drop_description::clear(data);
                    self.refresh_drag_image(data);
                }
            }
            DescriptionStep::Clear => {
                *self.described.borrow_mut() = None;
                drop_description::clear(data);
                self.refresh_drag_image(data);
            }
        }
    }

    /// Notifies the drag image window to redraw. The window is looked up only once per drag and
    /// noted.
    fn refresh_drag_image(&self, data: &IDataObject) {
        let window = match self.drag_window.get() {
            Some(cached) => cached,
            None => {
                let found = drop_description::drag_window(data);
                self.drag_window.set(Some(found));
                found
            }
        };
        if let Some(window) = window {
            drop_description::post_update(window);
        }
    }

    /// The drag left or ended. Removes the description written and releases the noted
    /// `IDataObject`.
    fn end_description(&self) {
        if let Some(data) = self.data.borrow_mut().take()
            && self.described.borrow_mut().take().is_some()
        {
            drop_description::clear(&data);
            self.refresh_drag_image(&data);
        }
        self.drag_window.set(None);
    }
}

/// The destination and effect of the drop description (#1431 / #2745). If these two are the same,
/// the wording is the same.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DescribedTarget {
    label: DropLabel,
    kind: DropEffectKind,
}

/// The target for which a drop description is shown. **Regardless of the surface, when the
/// destination is pointed at as droppable** (#2745. At first it was only the folder bar, #1431).
/// `label` is the destination label (`None` if it cannot be looked up), `effect` is whether a drop
/// is possible (`None` = forbidden). It is not shown for a forbidden one because saying "Move to
/// dstA" while it cannot be dropped would be a lie.
///
/// It is not shown during a right drag either — on release the effect is chosen in the menu, so
/// the "move" or "copy" found from the modifier keys is not decided yet. **Only a tag node shows
/// it**: even for a right drag it assigns directly without showing a menu (`drop_assigns_tag` of
/// `Drop`, #1770), so the wording to show is already decided.
fn description_target(
    label: Option<DropLabel>,
    effect: Option<DropEffectKind>,
    right_drag: bool,
) -> Option<DescribedTarget> {
    let (label, kind) = (label?, effect?);
    (!right_drag || matches!(label, DropLabel::AssignTag(_)))
        .then_some(DescribedTarget { label, kind })
}

/// How to act on the drop description.
#[derive(Debug, PartialEq, Eq)]
enum DescriptionStep {
    /// Leave as it is (the same destination and effect are already written / nothing is written
    /// and there is nothing to write).
    Keep,
    /// Write (the destination or effect changed).
    Set(DescribedTarget),
    /// Remove what we wrote.
    Clear,
}

/// Decides how to act on the drop description from the `last` written and the `want` now.
fn description_step(
    last: Option<&DescribedTarget>,
    want: Option<DescribedTarget>,
) -> DescriptionStep {
    match (last, want) {
        (Some(l), Some(w)) if *l == w => DescriptionStep::Keep,
        (_, Some(w)) => DescriptionStep::Set(w),
        (Some(_), None) => DescriptionStep::Clear,
        (None, None) => DescriptionStep::Keep,
    }
}

/// Converts a `DropEffectKind` into OLE `DROPEFFECT` bits. `Default` has already been made
/// concrete by the caller (it does not come here), but Copy is returned conservatively.
fn effect_to_dropeffect(kind: DropEffectKind) -> DROPEFFECT {
    match kind {
        DropEffectKind::Move => DROPEFFECT_MOVE,
        DropEffectKind::Link => DROPEFFECT_LINK,
        DropEffectKind::Copy | DropEffectKind::Default => DROPEFFECT_COPY,
    }
}

/// Narrows the target's effect by the effects `allowed` by the drag source (OLE's `dwOKEffects`)
/// (#2447).
///
/// OLE's convention is that the effect the target returns is masked by `dwOKEffects`, and if an
/// effect that is not allowed is returned the drag source does not accept it. `effect_for(ctrl,
/// shift)` is the existing decision (the same gatekeeper as the internal D&D) that decides the
/// effect from the modifier keys, including accept/reject and the default (move if on the same
/// volume), and here that result is only narrowed by the permission. Tag assignment (Link) and pin
/// reordering (Move) also go through the same decision, so they fall under the same mask.
///
/// - With a modifier key (`ctrl || shift`) = the user's explicit choice: that effect if allowed,
///   otherwise `None`. **It is not swapped for another effect** (copying when a move was requested
///   with Shift is a big surprise).
/// - Without a modifier = the default: `None` if `effect_for(false, false)` is `None` (impossible
///   as a destination or source). If `Some` and allowed, that. If not allowed (e.g. the default
///   move for a drag source that allows only copy), it falls to the first effect that is `Some` and
///   allowed, in the order copy → move → shortcut. It falls as far as shortcut so that a drag
///   source that allows only link (Explorer creates a shortcut by default) does not end up
///   forbidden. As long as copy or move is allowed, those are taken first.
///
/// The decision of "allowed" is [`permits`] (in addition to the effect's own bit, the bit that
/// conveys acceptance is also required).
fn constrain_effect(
    allowed: DROPEFFECT,
    ctrl: bool,
    shift: bool,
    mut effect_for: impl FnMut(bool, bool) -> Option<DropEffectKind>,
) -> Option<DropEffectKind> {
    let permits = |kind: DropEffectKind| permits(allowed, kind);
    if ctrl || shift {
        return effect_for(ctrl, shift).filter(|&k| permits(k));
    }
    let default = effect_for(false, false)?;
    if permits(default) {
        return Some(default);
    }
    [(true, false), (false, true), (true, true)]
        .into_iter()
        .find_map(|(c, s)| effect_for(c, s).filter(|&k| permits(k)))
}

/// The effect by which `Drop` tells the drag source that it accepted that effect (#588 / #2447).
///
/// **`COPY` even for a move.** This job does copy+delete asynchronously, so returning `MOVE` would
/// make the drag source delete the source, causing a double deletion and a race. Pin reordering
/// (Move) is not a transfer either, so `COPY` (the original folder is not to be deleted).
/// Creating a shortcut and assigning a tag (Link) are `LINK`.
fn ack_effect(kind: DropEffectKind) -> DROPEFFECT {
    match kind {
        DropEffectKind::Link => DROPEFFECT_LINK,
        DropEffectKind::Copy | DropEffectKind::Move | DropEffectKind::Default => DROPEFFECT_COPY,
    }
}

/// Whether that effect may be chosen under the drag source's permission `allowed` (#2447).
///
/// In addition to the effect's own bit, **the bit that conveys acceptance ([`ack_effect`]) must
/// also be allowed.** A move conveys acceptance with `COPY`, so it does not move from a drag source
/// that allows only `MOVE` (or `MOVE|LINK`) — if it moved and then returned `NONE` (= did not
/// accept) or `LINK` (= created a link), the drag source would take it as a failure or a different
/// operation, and a retry or the cleanup of the source would race with the asynchronous job. An
/// effect that cannot be chosen is not chosen by the cursor, the right drag menu, or the
/// submission, so the return of a submitted drop ([`accepted_effect`]) always stays within the
/// permission.
fn permits(allowed: DROPEFFECT, kind: DropEffectKind) -> bool {
    let need = effect_to_dropeffect(kind).0 | ack_effect(kind).0;
    allowed.0 & need == need
}

/// Whether each item of the right drag menu is enabled (#2447). Each item is by [`permits`], and a
/// shortcut additionally only when the destination and source are suitable for creating one
/// (`link_eligible`).
fn drop_menu_items(allowed: DROPEFFECT, link_eligible: bool) -> DropMenuItems {
    DropMenuItems {
        copy: permits(allowed, DropEffectKind::Copy),
        move_: permits(allowed, DropEffectKind::Move),
        link: link_eligible && permits(allowed, DropEffectKind::Link),
    }
}

/// The effect `Drop` returns to the drag source. Conveys the submitted effect `submitted` with
/// [`ack_effect`], and `NONE` if nothing was submitted.
fn accepted_effect(submitted: Option<DropEffectKind>) -> DROPEFFECT {
    submitted.map_or(DROPEFFECT_NONE, ack_effect)
}

impl IDropTarget_Impl for ExternalDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let data: Option<&IDataObject> = pdataobj.ok().ok();
        // A virtual drag (#597) originating from our own instance switches the source to the
        // active pane's selection.
        let is_virtual = data
            .map(crate::presentation::itemviews::virtual_data_object::is_own_virtual_source)
            .unwrap_or(false);
        self.virtual_drag.set(is_virtual);
        let paths = if is_virtual {
            Vec::new()
        } else {
            data.map(|d| unsafe { super::shell_binding::hdrop_paths(d) })
                .unwrap_or_default()
        };
        *self.paths.borrow_mut() = paths;
        *self.data.borrow_mut() = data.cloned();
        *self.described.borrow_mut() = None;
        self.drag_window.set(None);
        let (effect, described) = self.update_effect(grfkeystate, pt, pdweffect);
        if let (Some(helper), Some(data)) = (&self.helper, data) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.DragEnter(self.surface.hwnd(), data, &p, effect);
            }
        }
        // Write the drop description **after** handing the position and effect to the helper. If
        // written first, the following helper call rebuilds the display and does not pick up the
        // description (it is written only on change, so if missed it stays hidden until the next
        // change; confirmed on a real machine).
        self.update_description(described);
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let (effect, described) = self.update_effect(grfkeystate, pt, pdweffect);
        if let Some(helper) = &self.helper {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.DragOver(&p, effect);
            }
        }
        // As with `DragEnter`, write it after the helper.
        self.update_description(described);
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.paths.borrow_mut().clear();
        self.right_drag.set(false);
        self.virtual_drag.set(false);
        self.surface.notify_drag_leave();
        self.end_description();
        if let Some(helper) = &self.helper {
            unsafe {
                let _ = helper.DragLeave();
            }
        }
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        // The effects the drag source allows. Read before overwriting with `write_effect` (#2447).
        let allowed = self.read_effect(pdweffect);
        let client = self.to_client(pt);
        let right = self.right_drag.replace(false);
        // **Resolve the destination before releasing the arming.** After taking out `paths` or
        // folding up `virtual_drag`, `armed()` would be false and the query to the band (= the hit
        // test) would not go through.
        let target = self.surface.resolve_target(client, self.armed());
        let virtual_drag = self.virtual_drag.replace(false);
        // Once the destination is decided, fold up the surface's timers before entering the modal
        // (the right drag menu is below).
        self.surface.cancel_dwell_before_modal();
        // The drop description (#1431) ends its role together with the drag image. Remove it before
        // the right drag menu.
        self.end_description();

        // End the drawing of the drag image first (erase the ghost before the right drag menu is
        // shown).
        if let (Some(helper), Some(data)) = (&self.helper, pdataobj.ok().ok()) {
            let p = POINT { x: pt.x, y: pt.y };
            unsafe {
                let _ = helper.Drop(data, &p, DROPEFFECT_COPY);
            }
        }

        // Internal drop of a virtual drag (#597) originating from our own instance: there are no
        // physical paths, so rather than lazy rendering, merge it into the existing cross-FS
        // transfer (`handle_internal_drop`) with the source = the active pane's selection.
        if virtual_drag {
            let ctrl = grfkeystate.0 & MK_CONTROL.0 != 0;
            let shift = grfkeystate.0 & MK_SHIFT.0 != 0;
            let submitted = target.and_then(|target| {
                self.submit_virtual_internal_drop(target, pt, right, ctrl, shift, allowed)
            });
            let effect = accepted_effect(submitted);
            self.write_effect(pdweffect, effect);
            self.surface.notify_drag_leave();
            return Ok(());
        }

        // Deciding the effect: the menu at drop time for a right drag, the modifier keys for a left
        // drag. The decided effect is translated into the modifier key equivalent (ctrl/shift) and
        // handed to handle_external_drop, and also used for the acceptance return.
        //
        // **If there is no destination, no menu is shown even for a right drag.** In the band,
        // `tab_at` returns `None` for the + button, the chevron and the margin with no tab (the
        // view is always `Some`). If this were passed straight through, the menu would open even
        // when released at a place with the forbidden cursor, and even when an item is chosen the
        // gatekeeper below refuses the transfer = it would show an item that can be pressed but
        // does nothing (PR#1739 review P2).
        let chosen: Option<DropEffectKind> = target.and_then(|target| {
            // On a tag node (#1770) no menu is shown even for a right drag (the reason is the same
            // as in `submit_virtual_internal_drop`). The modifier keys are not looked at for an
            // assignment anyway.
            if !right || self.drop_assigns_tag(target) {
                // Narrow the effect by the permission (#2447). The borrow is only a read of
                // `paths` and closes when leaving this block.
                let paths = self.paths.borrow();
                return constrain_effect(
                    allowed,
                    grfkeystate.0 & MK_CONTROL.0 != 0,
                    grfkeystate.0 & MK_SHIFT.0 != 0,
                    |c, s| {
                        self.with_state(|_p, state| {
                            FileOperationController::external_drop_effect_at(
                                state, target, c, s, &paths,
                            )
                        })
                        .flatten()
                    },
                );
            }
            let (link_eligible, style) = self
                .with_state(|_p, state| {
                    let paths = self.paths.borrow();
                    (
                        FileOperationController::external_drop_effect_at(
                            state, target, true, true, &paths,
                        )
                        .is_some(),
                        MenuPopupStyle::from_theme(&state.ui.theme_state.theme),
                    )
                })
                .map_or((false, None), |(allow, style)| (allow, Some(style)));
            let items = drop_menu_items(allowed, link_eligible);
            unsafe { GetParent(self.surface.hwnd()) }
                .ok()
                .and_then(|p| FileOperationController::show_drop_menu(p, pt.x, pt.y, items, style))
        });

        // Even for a move, this job does copy+delete, so COPY is returned to the source to suppress
        // the deletion on the source app side (preventing the race between the asynchronous
        // transfer and the source deletion, and a double deletion).
        let paths = std::mem::take(&mut *self.paths.borrow_mut());
        // **Call it outside `with_state`** (#1957). When a confirmation before the operation
        // (#1484) is needed, only this route asks synchronously instead of posting — the return
        // value becomes the `DROPEFFECT` returned to the drag source as it is, so returning without
        // waiting for the answer would later execute an operation that was reported as "not
        // accepted". The partitioning of the borrow sections is held by `handle_external_drop`
        // itself (the same form as calling `show_drop_menu` outside the borrow).
        let submitted = match (chosen, target) {
            (Some(kind), Some(target)) if !paths.is_empty() => {
                let (ctrl, shift) = modifiers_for(kind);
                match unsafe { GetParent(self.surface.hwnd()) } {
                    Ok(parent) => unsafe {
                        FileOperationController::handle_external_drop(
                            parent, paths, target, ctrl, shift,
                        )
                    },
                    Err(_) => false,
                }
                .then_some(kind)
            }
            _ => None,
        };

        let effect = accepted_effect(submitted);
        self.write_effect(pdweffect, effect);
        self.surface.notify_drag_leave();
        Ok(())
    }
}

/// Translates the effect chosen in the right drag menu into the modifier key equivalent `(ctrl,
/// shift)` that `handle_external_drop` interprets (copy = Ctrl / move = Shift / shortcut =
/// Ctrl+Shift).
fn modifiers_for(kind: DropEffectKind) -> (bool, bool) {
    match kind {
        DropEffectKind::Copy => (true, false),
        DropEffectKind::Move => (false, true),
        DropEffectKind::Link => (true, true),
        DropEffectKind::Default => (false, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_kind_maps_to_dropeffect_bits() {
        assert_eq!(effect_to_dropeffect(DropEffectKind::Move), DROPEFFECT_MOVE);
        assert_eq!(effect_to_dropeffect(DropEffectKind::Copy), DROPEFFECT_COPY);
        // Default has been made concrete by the caller, but Copy conservatively.
        assert_eq!(
            effect_to_dropeffect(DropEffectKind::Default),
            DROPEFFECT_COPY
        );
    }

    /// The effects that can be chosen are only those allowed up to the bit that conveys
    /// acceptance, and the return of a submitted drop always stays within the permission (#2447 /
    /// PR#2462 review P2). **Fails when**: a move can be chosen from a drag source that allows only
    /// MOVE (or `MOVE|LINK`) = it returns `NONE` or `LINK` after submitting, the return goes
    /// outside the permission, `MOVE` is returned and makes the drag source delete the source, or
    /// the result with everything allowed changes.
    #[test]
    fn permitted_effects_are_acknowledged_within_allowed_effects() {
        use DropEffectKind::{Copy, Link, Move};
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        // For every combination of permissions, the return of a choosable effect is within the
        // permission and is not MOVE.
        for bits in 0..8u32 {
            let allowed = DROPEFFECT(bits & all.0);
            for kind in [Copy, Move, Link] {
                if permits(allowed, kind) {
                    let ack = accepted_effect(Some(kind));
                    assert_ne!(ack, DROPEFFECT_NONE, "allowed={bits} {kind:?}");
                    assert_eq!(ack.0 & !allowed.0, 0, "allowed={bits} {kind:?}");
                    assert_ne!(ack, DROPEFFECT_MOVE, "allowed={bits} {kind:?}");
                }
            }
        }
        // From a drag source that allows only MOVE, nothing is chosen by the cursor, the menu or
        // the submission.
        for (c, s) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(constrain_effect(DROPEFFECT_MOVE, c, s, fake_effect), None);
        }
        assert_eq!(
            drop_menu_items(DROPEFFECT_MOVE, true),
            DropMenuItems {
                copy: false,
                move_: false,
                link: false
            }
        );
        // MOVE|LINK falls to a shortcut, not a move (it does not move and then return LINK).
        let move_link = DROPEFFECT_MOVE | DROPEFFECT_LINK;
        assert_eq!(
            constrain_effect(move_link, false, false, fake_effect),
            Some(Link)
        );
        assert_eq!(constrain_effect(move_link, false, true, fake_effect), None);
        // With everything allowed, as before. The acceptance of a move is also conveyed with COPY.
        assert_eq!(accepted_effect(Some(Move)), DROPEFFECT_COPY);
        assert_eq!(accepted_effect(Some(Link)), DROPEFFECT_LINK);
        assert_eq!(accepted_effect(None), DROPEFFECT_NONE);
        assert!(permits(all, Move) && permits(all, Copy) && permits(all, Link));
    }

    /// The right drag menu grays out items that are not allowed. **Fails when**: [Move] can be
    /// chosen in a COPY|LINK drag, or the shortcut does not look at the destination's eligibility.
    #[test]
    fn drop_menu_items_follow_allowed_effects() {
        let copy_link = DROPEFFECT_COPY | DROPEFFECT_LINK;
        assert_eq!(
            drop_menu_items(copy_link, true),
            DropMenuItems {
                copy: true,
                move_: false,
                link: true
            }
        );
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        assert_eq!(
            drop_menu_items(all, false),
            DropMenuItems {
                copy: true,
                move_: true,
                link: false
            }
        );
    }

    /// The drop description is shown regardless of the surface when the destination is pointed at
    /// **as droppable** (#2745). It is not shown for impossible (forbidden cursor) or when the
    /// destination name cannot be looked up. During a right drag, only a tag node shows it.
    ///
    /// **Fails when**: an implementation shows it even for forbidden, shows "Move" during a right
    /// drag, or does not show it for a tag node in a right drag.
    #[test]
    fn drop_description_follows_the_destination_while_droppable() {
        let into = || Some(DropLabel::Into("dstA".into()));
        let tag = || Some(DropLabel::AssignTag("仕事".into()));
        let mv = Some(DropEffectKind::Move);
        let link = Some(DropEffectKind::Link);
        assert_eq!(
            description_target(into(), mv, false),
            Some(DescribedTarget {
                label: DropLabel::Into("dstA".into()),
                kind: DropEffectKind::Move
            })
        );
        assert_eq!(description_target(into(), None, false), None, "impossible");
        assert_eq!(
            description_target(None, mv, false),
            None,
            "no destination name"
        );
        assert_eq!(
            description_target(into(), mv, true),
            None,
            "a right drag chooses the effect in the menu after release, so nothing is shown"
        );
        assert_eq!(
            description_target(Some(DropLabel::Reorder), mv, true),
            None,
            "reordering is not shown in a right drag either"
        );
        assert_eq!(
            description_target(tag(), link, true),
            Some(DescribedTarget {
                label: DropLabel::AssignTag("仕事".into()),
                kind: DropEffectKind::Link
            }),
            "a tag node assigns without a menu even in a right drag, so it is shown"
        );
        assert_eq!(
            description_target(tag(), None, true),
            None,
            "not shown if impossible"
        );
    }

    /// The drop description is written only on change, and removed only when we wrote it. It fails
    /// if any of these happens: the same thing is rewritten on every `DragOver`, it is removed
    /// without having been written (= erasing the description of another surface or of the drag
    /// source), or it remains after leaving the destination.
    #[test]
    fn drop_description_is_written_only_on_change() {
        let at = |name: &str, kind| {
            Some(DescribedTarget {
                label: DropLabel::Into(name.into()),
                kind,
            })
        };
        let mv = DropEffectKind::Move;
        let cp = DropEffectKind::Copy;
        assert_eq!(
            description_step(None, at("a", mv)),
            DescriptionStep::Set(at("a", mv).unwrap())
        );
        assert_eq!(
            description_step(at("a", mv).as_ref(), at("a", mv)),
            DescriptionStep::Keep,
            "not rewritten if the same"
        );
        assert_eq!(
            description_step(at("a", mv).as_ref(), at("a", cp)),
            DescriptionStep::Set(at("a", cp).unwrap()),
            "the effect changed with Ctrl"
        );
        assert_eq!(
            description_step(at("a", mv).as_ref(), at("b", mv)),
            DescriptionStep::Set(at("b", mv).unwrap()),
            "moved to a different destination"
        );
        let reorder = DescribedTarget {
            label: DropLabel::Reorder,
            kind: mv,
        };
        assert_eq!(
            description_step(at("a", mv).as_ref(), Some(reorder.clone())),
            DescriptionStep::Set(reorder),
            "rewritten if the kind changes even with the same effect"
        );
        assert_eq!(
            description_step(at("a", mv).as_ref(), None),
            DescriptionStep::Clear,
            "removed when leaving the destination"
        );
        assert_eq!(
            description_step(None, None),
            DescriptionStep::Keep,
            "what was not written is not removed (another party's description is not erased)"
        );
    }

    /// A fake of effect_for: default = Move, Ctrl = Copy, Shift = Move, Ctrl+Shift = Link.
    fn fake_effect(ctrl: bool, shift: bool) -> Option<DropEffectKind> {
        Some(match (ctrl, shift) {
            (false, false) | (false, true) => DropEffectKind::Move,
            (true, false) => DropEffectKind::Copy,
            (true, true) => DropEffectKind::Link,
        })
    }

    /// Upholds the rule of narrowing by the effects the drag source allows. It fails if any of
    /// these happens: the default and Shift stay Move in a COPY|LINK drag, an explicit Ctrl/Shift
    /// is swapped for another effect, the result with everything allowed changes from before, or
    /// it falls to another effect although the default is impossible (None).
    #[test]
    fn constrain_effect_masks_by_allowed_effects() {
        use DropEffectKind::{Copy, Link, Move};
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let copy_link = DROPEFFECT_COPY | DROPEFFECT_LINK;
        // (allowed, default, Ctrl, Shift, Ctrl+Shift)
        let table = [
            (all, Some(Move), Some(Copy), Some(Move), Some(Link)),
            (copy_link, Some(Copy), Some(Copy), None, Some(Link)),
            (DROPEFFECT_LINK, Some(Link), None, None, Some(Link)),
            (DROPEFFECT_NONE, None, None, None, None),
        ];
        for (allowed, d, c, s, cs) in table {
            let got = [(false, false), (true, false), (false, true), (true, true)]
                .map(|(ctrl, shift)| constrain_effect(allowed, ctrl, shift, fake_effect));
            assert_eq!(got, [d, c, s, cs], "allowed = {}", allowed.0);
        }

        // With a fake whose default is Copy (a different volume), if MOVE|COPY is allowed it stays
        // Copy, and if COPY is not allowed and only MOVE exists it does not fall to Move either
        // (the acceptance of a move is conveyed with COPY, so it would move and then make a return
        // that is not allowed. PR#2462 review P2).
        let copy_default = |c: bool, s: bool| match (c, s) {
            (false, false) | (true, false) => Some(Copy),
            (false, true) => Some(Move),
            (true, true) => Some(Link),
        };
        assert_eq!(
            constrain_effect(DROPEFFECT_MOVE, false, false, copy_default),
            None
        );

        // If the default is None (impossible as a destination or source), it does not fall even in
        // a form where Ctrl returns Some.
        let default_refused = |c: bool, s: bool| (c || s).then_some(Copy);
        assert_eq!(constrain_effect(all, false, false, default_refused), None);
    }
}
