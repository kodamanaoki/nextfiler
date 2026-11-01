//! Inline rename inside the view (#899 list/grid, #1050 tree).
//!
//! The counterpart of Explorer's `F2`. An `EDIT` control is laid over the rectangle of the name
//! cell, and the user edits with the basename (without the extension) selected. On commit,
//! [`ILVN_RENAME_COMMIT`] is sent to the parent, and the parent takes
//! `(display index, new name)` with
//! [`ItemListView::take_pending_rename`](super::ItemListView::take_pending_rename) and feeds it
//! into the existing rename job route (including Undo registration). In tree mode, a **stable node
//! handle** is returned instead of the display index
//! ([`ItemListView::take_pending_rename_node`](super::ItemListView::take_pending_rename_node)).
//! The view side knows nothing at all about the file system.
//!
//! Design points:
//! - The position of the EDIT is derived from the **same rectangle as the drawing** that
//!   [`renderer::name_cell_geometry`] / [`renderer::grid_label_rect`] return. If the formula were
//!   separate from the drawing side, it would be off by 1px.
//! - Finishing (commit/cancel) always goes through a **post** of [`ILVM_INLINE_FINISH`]. It is a
//!   buffer so that the EDIT itself is not `DestroyWindow`ed inside the `WM_KEYDOWN` or
//!   `WM_KILLFOCUS` handler.
//! - No border is given to the EDIT. The non-client border is in the OS default color and does not
//!   follow dark mode, so the view side draws the border as a 1px line in the theme color in
//!   [`renderer::paint`].

use super::*;

use windows::Win32::Graphics::Gdi::{HBRUSH, InvalidateRect};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F2, VK_TAB};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_CENTER, GetWindowTextLengthW, GetWindowTextW, PostMessageW, WM_CHAR,
    WM_NCDESTROY, WM_SETFONT,
};

/// The identifier of the EDIT subclass.
const EDIT_SUBCLASS_ID: usize = 1;
/// The child ID of the EDIT child window. Unrelated to the view's own `WM_NOTIFY`; it is for
/// identification.
const EDIT_CTRL_ID: i32 = 1;
/// The amount by which the EDIT is widened to the left and right of the name cell's rectangle
/// (at 96 DPI). It keeps the left edge of the text from sticking to the border. It is not widened
/// vertically, because the full row height is used.
const EDIT_PAD_X: i32 = 2;
/// The y coordinate to which the EDIT is moved aside when the row being edited has scrolled under
/// the header.
///
/// `ShowWindow(SW_HIDE)` cannot be used. **Hiding the window that has the focus takes the focus
/// away**, which triggers the focus-loss = commit route and the editing ends on its own
/// (confirmed on a real machine). Merely moving the position keeps the focus.
const PARKED_Y: i32 = -30000;

/// The progress state of the inline rename (one is held by [`ViewState`]).
#[derive(Default)]
pub(super) struct InlineEdit {
    /// The EDIT being laid over. `Some` only while editing.
    hwnd: Option<HWND>,
    /// The display index of the edit target.
    index: usize,
    /// The node handle of the edit target (`Some` only in tree mode, #1050).
    ///
    /// In the tree the display index moves with differential updates (#549) and lazy loading, so
    /// handing the commit to the parent by display index could rename another node. The arena
    /// index, which does not change on expand/collapse, is made the commit key.
    node: Option<usize>,
    /// The name when editing started. The reference for not issuing a rename if unchanged.
    original: String,
    /// Whether this is a **list whose rows are edited by real name (the end of the path) rather
    /// than the display name** (Shell list, #2414).
    ///
    /// An unchanged `Tab` continuation ([`reveal_and_begin`]) opens the neighboring row inside the
    /// view without going through the parent, so the override the parent passes does not reach it.
    /// While this flag is set, the neighboring row also starts from the end of the row's path —
    /// without it the neighboring row would open with the display name (the extension dropped),
    /// and pressing Enter as it is would be a rename that drops the extension.
    ///
    /// **It is a property of the list, not whether the real name could be obtained for that row**
    /// (PR#2425 review P2). It is not cleared even when the continuation passes through a row with
    /// no end of path (the drive `C:\` under "This PC") — clearing it would make the real row
    /// returned to from there with `Shift+Tab` start with the display name.
    named_by_path: bool,
    /// Whether the edit target is a directory (so that the `F2` cycling of #1453 treats it as
    /// having no extension).
    is_dir: bool,
    /// The stage of the selection range on pressing `F2` again (#1453). 0 = stem / 1 = extension /
    /// 2 = whole. Right after starting, the stem is selected ([`basename_selection_end`]), so it
    /// starts from 0 and advances by 1 at each press.
    cycle: u8,
    /// The EDIT's background brush (returned from `WM_CTLCOLOREDIT`). Destroyed when editing ends.
    brush: Option<HBRUSH>,
    /// Prevents re-entry of the finishing process. Keeps it from running twice because of the
    /// `WM_KILLFOCUS` that `DestroyWindow` triggers.
    finishing: bool,
    /// The state of continuing to edit while having given up the focus because the app was
    /// deactivated.
    ///
    /// When switching to another app, the EDIT receives `WM_KILLFOCUS` (`wparam` = NULL), but the
    /// editing is not collapsed. On returning, Windows may give the focus back to the **list view
    /// side**, and as it is, key input would be eaten as list commands (`A` = change attributes,
    /// etc.). While this flag is set, `WM_SETFOCUS` is delegated to the EDIT
    /// ([`refocus_if_parked`]).
    focus_parked: bool,
    /// The committed `(display index, node handle, new name)`. The parent takes it with
    /// `take_pending_rename` (list/grid) or `take_pending_rename_node` (tree).
    pending: Option<(usize, Option<usize>, String)>,
    /// The **display index of the neighboring row** to continue editing with `Tab` /
    /// `Shift+Tab` (#1453).
    ///
    /// With a `Tab` that involves a rename, at the moment the committed rename lands,
    /// re-enumeration and the watch diff rebuild the model, and those routes without exception call
    /// [`cancel`]. So the editing of the neighboring row is **not opened here** but handed to the
    /// parent and put onto the existing pending mechanism (#884) that "opens at the end, once the
    /// list has settled". The display index loses its meaning on re-enumeration, so **the parent
    /// resolves it into a name and a real path at the time of the commit** before stacking it. A
    /// `Tab` without a rename does not move the model, so [`finish`] opens it on the spot.
    advance: Option<usize>,
}

// ============================================================
// Queries
// ============================================================

/// Whether an EDIT is laid over (i.e. whether editing is in progress).
pub(super) fn is_editing(state: &ViewState) -> bool {
    state.inline.hwnd.is_some()
}

/// Whether the row at display order `index` is being edited (used by the drawing side to omit the
/// name text).
pub(super) fn is_editing_index(state: &ViewState, index: usize) -> bool {
    is_editing(state) && state.inline.index == index
}

/// The EDIT's background brush (for `WM_CTLCOLOREDIT`).
pub(super) fn brush(state: &ViewState) -> Option<HBRUSH> {
    state.inline.brush
}

/// **The ground of the row** the `EDIT` being edited sits on (#1430). For a row laid with a band
/// by alternating row colors, it is the band's color.
///
/// # Both the brush and the DC's background color use this
///
/// `WM_CTLCOLOREDIT` returns two things: **the brush in the return value** and **the DC's
/// background color** set with `SetBkColor`. The EDIT draws text on an opaque background, so it is
/// the **latter** that paints almost the whole row rectangle, and the brush color remains only
/// slightly at the lower edge of the text. If only one of them is given the band color, it
/// quietly goes wrong in the form "the brush is right but only inside the frame goes back to the
/// ground color" (actually stepped on in the real-machine verification of #1430, where of the
/// EDIT's 3980 pixels only 199 pixels = one scan line's worth were left in the band color).
/// **Make this the single place to take it from.**
pub(super) fn ground(state: &ViewState) -> COLORREF {
    row_ground(
        renderer::view_stripe_color(state.mode, state.alternating_fill),
        state.inline.index,
        state.palette.bg,
    )
}

/// The decision of [`ground`] itself (Win32-independent). `stripe` is the result of
/// [`renderer::view_stripe_color`], and `None` is a view that lays no band.
fn row_ground(stripe: Option<COLORREF>, index: usize, bg: COLORREF) -> COLORREF {
    stripe
        .filter(|_| renderer::row_is_striped(index))
        .unwrap_or(bg)
}

/// Takes out the ownership of the background brush (for releasing in `WM_DESTROY`). If the view
/// is destroyed during editing, [`finish`] is not passed through, so the destroying side takes it
/// here and calls `DeleteObject`.
pub(super) fn take_brush(state: &mut ViewState) -> Option<HBRUSH> {
    state.inline.brush.take()
}

/// The rectangle of the 1px frame that outlines the EDIT being edited (1px outside the EDIT).
/// `None` if not editing.
pub(super) fn frame_rect(state: &ViewState) -> Option<RECT> {
    state.inline.hwnd?;
    let r = edit_rect(state, state.inline.index)?;
    Some(RECT {
        left: r.left - 1,
        top: r.top - 1,
        right: r.right + 1,
        bottom: r.bottom + 1,
    })
}

/// Takes out the committed `(display index, new name)` (it is cleared once taken). A tree commit
/// (keyed by node handle) is not returned here ([`take_pending_node`] handles it).
pub(super) fn take_pending(state: &mut ViewState) -> Option<(usize, String)> {
    match state.inline.pending.take()? {
        (index, None, name) => Some((index, name)),
        // Passing a tree commit by display index could rename another node. Even if mixed up, it
        // is not thrown away but put back.
        other => {
            state.inline.pending = Some(other);
            None
        }
    }
}

/// Takes out the **display index** of the neighboring row to continue editing with `Tab` /
/// `Shift+Tab` (it is cleared once taken, #1453). The parent takes it as a pair with the rename
/// commit, and **resolves it on the spot into a name and a real path** before stacking it as a
/// pending value (across a re-enumeration the display index points at another row).
pub(super) fn take_pending_advance(state: &mut ViewState) -> Option<usize> {
    state.inline.advance.take()
}

/// Takes out the committed `(node handle, new name)` (it is cleared once taken, #1050).
/// A commit from anything but tree mode is not returned here.
pub(super) fn take_pending_node(state: &mut ViewState) -> Option<(usize, String)> {
    match state.inline.pending.take()? {
        (_, Some(node), name) => Some((node, name)),
        other => {
            state.inline.pending = Some(other);
            None
        }
    }
}

// ============================================================
// Start / follow / finish
// ============================================================

/// Starts inline editing on the row at display order `index`. `true` if it could start.
///
/// It does not start when out of range or on `..` (the parent directory) (the caller falls back
/// to the dialog). In tree mode the node handle to be used as the commit key is noted (#1050).
/// **Whether the node may be renamed is not decided here** (the view knows neither the FS nor the
/// section structure). That is the caller's responsibility.
///
/// If `initial` is given, it is used instead of the row's display name for the EDIT's initial
/// text, the basename selection range, and `state.inline.original` (the unchanged check) (#2414).
/// The check for `..` stays on the row's display name. `named_by_path` is "whether this is a list
/// edited by real name" handed over to the continuation ([`InlineEdit::named_by_path`]).
pub(super) fn begin(hwnd: HWND, index: usize, initial: Option<&str>, named_by_path: bool) -> bool {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return false;
    };
    // If already editing, return `true` as "in-place editing is in effect". With `false` (= could
    // not start), the caller would fall back to the dialog, and pressing `F2` twice would open
    // the rename dialog on top of the EDIT being edited (confirmed on a real machine).
    if state.inline.hwnd.is_some() {
        return true;
    }
    let node = if state.mode == ViewMode::Tree {
        // In the tree the node can move before the commit, so a handle is needed. If it cannot be
        // looked up, it does not start.
        let Some(node) = state
            .model
            .as_deref()
            .and_then(|m| m.as_tree())
            .and_then(|t| t.node_at_visible(index))
        else {
            return false;
        };
        Some(node)
    } else {
        None
    };
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return false;
    };
    // `..` points at the parent of the current location itself, so it is not a rename target (the
    // same handling as batch rename).
    if roles.name == ".." {
        return false;
    }
    let Some(rect) = edit_rect(state, index) else {
        return false;
    };

    // Make the name the edit target and select the basename without the extension.
    let edit_name = initial.map_or_else(|| roles.name.clone(), str::to_string);
    let text: Vec<u16> = edit_name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut style = WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL as u32;
    if state.mode == ViewMode::Grid {
        // A grid label is center-aligned, so keep it aligned while editing too.
        style |= ES_CENTER as u32;
    }
    let edit = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            PCWSTR(text.as_ptr()),
            WINDOW_STYLE(style),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            Some(hwnd),
            Some(HMENU(EDIT_CTRL_ID as isize as *mut _)),
            None,
            None,
        )
    };
    let Ok(edit) = edit else {
        return false;
    };

    unsafe {
        SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(state.font.0 as usize)),
            Some(LPARAM(1)),
        );
        let _ = SetWindowSubclass(edit, Some(edit_subclass_proc), EDIT_SUBCLASS_ID, 0);
        // Select the part without the extension (the same as Explorer). A directory or a leading
        // dot selects everything.
        let sel_end = basename_selection_end(&edit_name, roles.is_dir);
        SendMessageW(
            edit,
            EM_SETSEL,
            Some(WPARAM(0)),
            Some(LPARAM(sel_end as isize)),
        );
    }

    state.inline.hwnd = Some(edit);
    state.inline.index = index;
    state.inline.node = node;
    state.inline.is_dir = roles.is_dir;
    state.inline.cycle = 0;
    state.inline.original = edit_name;
    state.inline.named_by_path = named_by_path;
    state.inline.finishing = false;
    // The `EDIT`'s ground is **that row's ground** (#1430). `state.inline.index` was put in above,
    // so `ground` draws from it (the `SetBkColor` of `WM_CTLCOLOREDIT` uses the same place too).
    state.inline.brush = Some(unsafe { CreateSolidBrush(ground(state)) });

    // From here on, only after releasing the borrow of [`ViewState`]. `SetFocus` sends
    // `WM_KILLFOCUS` to the list view **synchronously**, and `state_mut` is re-acquired inside it.
    unsafe {
        let _ = SetFocus(Some(edit));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    true
}

/// Makes the EDIT follow when a row moves through scrolling or resizing. Does nothing if not
/// editing.
///
/// As in Explorer, editing continues even when the row scrolls out. The part that goes below the
/// bottom edge of the viewport is naturally clipped by the parent's client area, but for a row
/// that comes **above the header**, the EDIT would look overlapped on the column header as it is,
/// so it is moved aside to [`PARKED_Y`].
pub(super) fn reposition(hwnd: HWND) {
    // Close the borrow of [`ViewState`] once the position has been computed (window operations
    // are done outside the borrow).
    let Some((edit, rect, parked)) = ({
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        state.inline.hwnd.and_then(|edit| {
            let rect = edit_rect(state, state.inline.index)?;
            Some((edit, rect, rect.top < state.metrics.header_height))
        })
    }) else {
        return;
    };
    unsafe {
        let _ = MoveWindow(
            edit,
            rect.left,
            if parked { PARKED_Y } else { rect.top },
            rect.right - rect.left,
            rect.bottom - rect.top,
            true,
        );
    }
}

/// Finishes editing. With `commit`, the input is committed and the parent is notified; otherwise
/// it is discarded.
///
/// Even when committing, no notification is sent if it is "empty / the same as the original apart
/// from leading and trailing whitespace" (unchanged = the same as canceling).
///
/// `advance` is the continuation request of `Tab` / `Shift+Tab` (#1453). `0` = do not move /
/// positive = the next row / negative = the previous row. If a rename is to be issued, the
/// **name** of the neighboring row is noted in [`InlineEdit::advance`] and left to the parent; if
/// not, the next edit is opened right here.
pub(super) fn finish(hwnd: HWND, commit: bool, advance: i32) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    if state.inline.finishing {
        return;
    }
    let Some(edit) = state.inline.hwnd else {
        return;
    };
    state.inline.finishing = true;
    let typed = if commit {
        Some(window_text(edit))
    } else {
        None
    };
    let index = state.inline.index;
    let node = state.inline.node.take();
    let original = std::mem::take(&mut state.inline.original);
    // Decide the neighboring row **before the model moves**. When a rename lands, re-enumeration
    // changes the display order, and it is no longer "the neighbor at the moment Tab was pressed".
    //
    // In the tree (#1050) it does not move — the visible order is mixed with **pseudo nodes that
    // cannot be renamed**, such as section headings, drives, cloud roots and pins, but the view
    // cannot be written to decide which ones they are (the view knows neither the FS nor the
    // section structure). `Tab` is a commit-and-finish, the same as `Enter`.
    let next = if advance != 0 && state.mode != ViewMode::Tree {
        next_editable(state, index, advance > 0)
    } else {
        None
    };
    state.inline.hwnd = None;
    state.inline.focus_parked = false;
    let brush = state.inline.brush.take();

    unsafe {
        // Return the focus to the view **only when the EDIT still has the focus** (the `Enter` /
        // `Esc` route). When the commit came from focus loss, the user has already chosen another
        // control (another pane, the tree, the address bar), so it must not be taken back from
        // there.
        let had_focus = GetFocus() == edit;
        if had_focus {
            let _ = SetFocus(Some(hwnd));
        }
        let _ = DestroyWindow(edit);
        if let Some(b) = brush {
            let _ = DeleteObject(b.into());
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    // Notify the parent after releasing the borrow (the parent reads this view back with
    // `take_pending_rename`).
    let commit_name = typed.and_then(|t| {
        let trimmed = t.trim();
        (!trimmed.is_empty() && trimmed != original).then(|| trimmed.to_string())
    });
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    state.inline.finishing = false;
    state.inline.advance = None;
    let notify = commit_name.is_some();
    if let Some(name) = commit_name {
        state.inline.pending = Some((index, node, name));
    }
    let start_now = match advance_plan(notify, next) {
        AdvancePlan::None => None,
        AdvancePlan::Now(next_index) => Some(next_index),
        AdvancePlan::Deferred(next_index) => {
            state.inline.advance = Some(next_index);
            None
        }
    };

    // From here on, outside the borrow of [`ViewState`]. `notify_parent` calls the parent
    // synchronously, and the parent reads this view back. `reveal_and_begin` also re-acquires
    // `state_mut`.
    if notify {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_RENAME_COMMIT);
    } else if let Some(next_index) = start_now {
        reveal_and_begin(hwnd, next_index);
    }
}

/// Selects the continuation row, scrolls it into view, and then opens in-place editing (#1453).
///
/// **[`begin`] must not be called directly.**
/// [`Layouter::row_rect`](crate::presentation::itemviews::layouter::Layouter::row_rect) returns
/// coordinates with only the scroll amount subtracted even outside the viewport, so an EDIT —
/// invisible yet holding the focus — would end up outside the screen. Pressing `Tab` from the
/// bottom-most row always does this.
///
/// The same procedure is followed here as the deferred route
/// (`FileOperationController::try_begin_pending_inline_rename`) takes in its 3 steps of "select →
/// `ensure_visible` → start". Moving the cursor is not only for the screen: without it, leaving
/// with `Esc` after advancing with `Tab` would leave the cursor on the first row instead of the
/// row that was edited, and a later `Delete` and the like would hit another row.
fn reveal_and_begin(hwnd: HWND, index: usize) {
    let (scrolled, initial, named_by_path) = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        // If this is a list edited by real name, the neighboring row is also edited by real name
        // (#2414, the doc of `named_by_path`). The flag is handed over regardless of the row.
        let named_by_path = state.inline.named_by_path;
        let initial = continuation_initial(
            named_by_path,
            state
                .model
                .as_deref()
                .and_then(|m| m.item_at(index))
                .map(|item| item.path.as_path()),
        );
        state.selection.select_single(index);
        let offset = state.layouter.offset_to_reveal(index);
        let scrolled = offset != state.layouter.scroll_offset();
        if scrolled {
            state.layouter.set_scroll_offset(offset);
            // Reflect the scroll bar and redraw. The `edit_rect` of `begin` is computed at the
            // position after this.
            sync_scroll_pos(hwnd, state);
        }
        (scrolled, initial, named_by_path)
    };
    // Outside the borrow, tell the parent that the visible range moved (#1116). What
    // `sync_scroll_pos` aligns is only the scroll bar and the redraw, and it sends no
    // notification. Without it, when repeated `Tab` goes past the initial prefetch range, the
    // icons / thumbnails of newly appearing rows are not submitted and stay as provisional
    // display. The deferred route also calls `update_roles_viewport_for_active_tab` explicitly
    // for the same reason.
    if scrolled {
        notify_viewport_changed(hwnd);
    }
    begin(hwnd, index, initial.as_deref(), named_by_path);
}

/// The initial text when an unchanged `Tab` continuation opens the neighboring row (path
/// `row_path`) (#2414).
///
/// `None` (the row's display name as it is) if the previous edit did not start with the real
/// name. If it did, the end of that row's path. A row whose end of path cannot be obtained also
/// falls to `None` — the gatekeeper at commit time (the parent's `commit_inline_rename`) verifies
/// the row, so there is no need to stop the start here.
fn continuation_initial(named_by_path: bool, row_path: Option<&std::path::Path>) -> Option<String> {
    if !named_by_path {
        return None;
    }
    row_path
        .and_then(|path| path.file_name())
        .map(|n| n.to_string_lossy().into_owned())
}

/// How to open the continuation target of `Tab` (#1453). Both are display indexes, but **the
/// period during which that index has meaning** differs: `Now` is used up on the spot, whereas
/// `Deferred` is entrusted after the parent resolves it into a name and a real path at the time
/// of the commit (an index that has crossed a re-enumeration points at another row).
#[derive(Debug, PartialEq, Eq)]
enum AdvancePlan {
    /// Do not move (reached the edge / it was not `Tab` / tree).
    None,
    /// Open the editing of this display index **right here, now**.
    Now(usize),
    /// Entrust this display index to the parent and have it opened after the list has settled.
    Deferred(usize),
}

/// Sorts the continuation of `Tab` into "open right here, now" or "entrust to the parent and
/// wait" (#1453).
///
/// The dividing line is **whether a rename is issued**. If it is, the re-enumeration and the watch
/// diff after completion rebuild the model and those routes across the board call [`cancel`], so
/// an edit opened here vanishes within a few hundred ms. If not (the name is unchanged or only
/// whitespace), the list does not move, so it may be opened on the spot.
fn advance_plan(renaming: bool, next: Option<usize>) -> AdvancePlan {
    match (renaming, next) {
        (_, None) => AdvancePlan::None,
        (false, Some(index)) => AdvancePlan::Now(index),
        (true, Some(index)) => AdvancePlan::Deferred(index),
    }
}

/// The display index of the destination of `Tab` / `Shift+Tab` (#1453). `None` when it cannot
/// move.
fn next_editable(state: &ViewState, index: usize, forward: bool) -> Option<usize> {
    let model = state.model.as_deref()?;
    // `..` is not a rename target ([`begin`] rejects it). It only appears at the head of the
    // display order.
    let first_is_parent = model.data(0).is_some_and(|r| r.name == "..");
    advance_index(model.count(), index, forward, first_is_parent)
}

/// Discards the edit if editing. Call it before an operation that makes the display index lose
/// its meaning, such as swapping the list, sorting, or filtering. It does not commit (it falls to
/// the side that does not cause an unintended rename).
pub(super) fn cancel(hwnd: HWND) {
    finish(hwnd, false, 0);
}

// ============================================================
// Geometry
// ============================================================

/// The height of the grid's `EDIT` (#1624).
///
/// The label area is one line of the font, and the `EDIT` is also single-line, so the same height
/// is enough. However, the row height of the Details view (`ROW_HEIGHT`) is set as the lower
/// bound — with the default font the row height of 19px < 20px, so it looks the same as before,
/// and **the row-height side takes effect only when the user specifies a large font**. Deciding
/// by `ROW_HEIGHT` alone would leave the edit frame short of one line for a font whose line height
/// exceeds it (the same mismatch as with the label frame would appear only during editing). The
/// order of the arguments is aligned with `IconSize::cell_height_px`.
fn grid_edit_height(dpi: u32, label_line_height: i32) -> i32 {
    label_line_height.max(ROW_HEIGHT * dpi as i32 / 96).max(1)
}

/// The rectangle in which to place the EDIT. It is derived from the **same rectangle as the
/// drawing** of the name cell (List/Tree) or the label (Grid).
fn edit_rect(state: &ViewState, index: usize) -> Option<RECT> {
    let pad = (EDIT_PAD_X * state.dpi as i32 / 96).max(1);
    if state.mode == ViewMode::Grid {
        let cell = state.layouter.cell_rect(index)?;
        let label = renderer::grid_label_rect(state, cell);
        let height = grid_edit_height(state.dpi, state.label.line_height());
        return Some(RECT {
            left: label.left - pad,
            top: label.top,
            right: label.right + pad,
            bottom: label.top + height,
        });
    }
    let text = renderer::row_name_cell_geometry(state, index)?.text;
    Some(RECT {
        left: text.left - pad,
        top: text.top,
        right: text.right + pad,
        bottom: text.bottom,
    })
}

/// The length of the name (in UTF-16 units). `EM_SETSEL` counts by UTF-16 offsets.
fn utf16_len(s: &str) -> i32 {
    s.encode_utf16().count() as i32
}

/// The position of the dot that separates the extension (in UTF-16 units). `None` for a name
/// without an extension.
///
/// A directory is treated as having no extension. A name with only a leading dot, such as
/// `.gitignore`, is also regarded as the body, not "just an extension" (the same as Explorer).
fn extension_dot(name: &str, is_dir: bool) -> Option<i32> {
    if is_dir {
        return None;
    }
    match name.rfind('.') {
        // A leading dot (`.gitignore`) is not an extension.
        Some(0) | None => None,
        Some(pos) => Some(utf16_len(&name[..pos])),
    }
}

/// The end of the basename without the extension (in UTF-16 units). Used as the selection end of
/// `EM_SETSEL`. For a name without an extension, everything is selected.
pub(super) fn basename_selection_end(name: &str, is_dir: bool) -> i32 {
    extension_dot(name, is_dir).unwrap_or_else(|| utf16_len(name))
}

/// The cycling of the selection range on pressing `F2` again (#1453). The stage is 0 = stem /
/// 1 = extension / 2 = whole.
///
/// **A name without an extension (a directory, no dot, or only a leading dot) always returns the
/// whole.** It is correct that advancing the stage does not change the selection — there is
/// nothing to choose between.
///
/// The extension stage does **not include** the separating dot. Selecting up to the dot would make
/// the extension's separator itself vanish on retyping, turning `readme.txt` into `readmemd`.
pub(super) fn selection_cycle(name: &str, is_dir: bool, step: u8) -> (i32, i32) {
    let all = (0, utf16_len(name));
    let Some(dot) = extension_dot(name, is_dir) else {
        return all;
    };
    match step % 3 {
        0 => (0, dot),
        1 => (dot + 1, utf16_len(name)),
        _ => all,
    }
}

/// The display index of the destination of `Tab` / `Shift+Tab` (#1453). `None` when it cannot
/// move.
///
/// **It does not wrap at the edges.** If it wrapped, holding `Tab` at the end of the list would go
/// around once and return to a row already retyped, making the same row be edited twice. On
/// reaching an edge, editing ends.
///
/// If `first_is_parent` is true, display index 0 is `..`, a row that [`begin`] refuses to edit,
/// so it is skipped — without skipping, `Shift+Tab` would end in a miss where "editing never
/// starts".
fn advance_index(
    count: usize,
    current: usize,
    forward: bool,
    first_is_parent: bool,
) -> Option<usize> {
    if forward {
        let next = current.checked_add(1)?;
        (next < count).then_some(next)
    } else {
        let next = current.checked_sub(1)?;
        (!first_is_parent || next > 0).then_some(next)
    }
}

/// Reads the window text as a `String`.
fn window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let read = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..read as usize])
    }
}

// ============================================================
// The EDIT subclass
// ============================================================

/// The subclass procedure of the overlaid EDIT.
///
/// `Enter` commits, `Esc` cancels, and focus loss commits (following Explorer). In every case,
/// [`ILVM_INLINE_FINISH`] is posted to the parent and left to it, so that the EDIT itself is not
/// destroyed inside its own message handler. The `WM_CHAR` of `Enter` / `Esc` cannot be handled
/// by a single-line EDIT and sounds a beep (`MessageBeep`), so it is discarded here.
unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _ref_data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN if wparam.0 as u16 == VK_RETURN.0 || wparam.0 as u16 == VK_ESCAPE.0 => {
                let commit = wparam.0 as u16 == VK_RETURN.0;
                post_finish(hwnd, commit, 0);
                LRESULT(0)
            }
            // `Tab` / `Shift+Tab`: commit and continue to editing the next / previous row (#1453).
            WM_KEYDOWN if wparam.0 as u16 == VK_TAB.0 => {
                let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                post_finish(hwnd, true, if shift { -1 } else { 1 });
                LRESULT(0)
            }
            // `F2` pressed again: cycle the selection range stem → extension → whole (#1453). While
            // editing, `F2` reaches here as a pass-through because [`KeyEventFilter`] stops
            // intercepting it.
            WM_KEYDOWN if wparam.0 as u16 == VK_F2.0 => {
                cycle_selection(hwnd);
                LRESULT(0)
            }
            // Swallow the character input of CR / ESC / Tab (suppressing the beep). A single-line
            // EDIT cannot handle any of them and sounds `MessageBeep`.
            WM_CHAR if wparam.0 == 0x0D || wparam.0 == 0x1B || wparam.0 == 0x09 => LRESULT(0),
            // The wheel reaches the **window that has the focus**, so during editing this EDIT
            // receives all of it. A single-line EDIT has no vertical scrolling and nothing
            // happens, so it is passed on to the list and scrolls as before (the list's handling
            // makes the EDIT follow the row with `reposition`).
            WM_MOUSEWHEEL => match GetParent(hwnd) {
                Ok(parent) => SendMessageW(parent, msg, Some(wparam), Some(lparam)),
                Err(_) => LRESULT(0),
            },
            WM_KILLFOCUS => {
                // `wparam` is the window receiving the focus. **When switching to another app
                // (Alt+Tab, etc.) it is NULL**, and committing on that would run a rename just by
                // "glancing at another window and coming back". Commit only when the focus moved
                // to another control inside the app (Explorer also does not close the editing on
                // deactivation).
                //
                // However, **what reached an EDIT that is in the middle of collapsing is
                // discarded** ([`is_active_edit`]).
                match focus_loss(is_active_edit(hwnd), wparam.0 != 0) {
                    FocusLoss::Commit => post_finish(hwnd, true, 0),
                    FocusLoss::Park => park_focus(hwnd),
                    FocusLoss::Ignore => {}
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(edit_subclass_proc), EDIT_SUBCLASS_ID);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// The path an EDIT that received `WM_KILLFOCUS` should take (#899 / #1453).
#[derive(Debug, PartialEq, Eq)]
enum FocusLoss {
    /// Do nothing. What reached an EDIT that had already started collapsing.
    Ignore,
    /// Commit and finish. The focus moved to another control inside the app (another pane, the
    /// tree, the address bar).
    Commit,
    /// Give up only the focus and continue editing. The app was deactivated (`wparam` = NULL).
    Park,
}

/// The dispatch of `WM_KILLFOCUS` (#899 / #1453).
///
/// `active` is "whether that EDIT is still the view's EDIT being edited". **Rejecting an EDIT in
/// the middle of collapsing is the crux**, and without it the `Tab` continuation breaks:
/// [`finish`] returns the focus to the view with `SetFocus`, but the old EDIT has not been
/// destroyed yet and its subclass is still alive, so it receives `WM_KILLFOCUS` (`wparam` = the
/// view, not NULL) and **queues one more commit request**. `finish` opens the next row's editing
/// right after that, so the one stuck request **closes the new EDIT that has just been opened**
/// (confirmed on a real machine: it vanished about 7ms after opening. `state.inline.hwnd` has
/// been swapped to the new handle, so the re-entry guard of `finishing` does not work either). The
/// `Tab` that involves a rename was fine because the opening is on the deferred route 112ms
/// later, by which time the stuck request had finished being processed.
fn focus_loss(active: bool, to_window: bool) -> FocusLoss {
    match (active, to_window) {
        (false, _) => FocusLoss::Ignore,
        (true, true) => FocusLoss::Commit,
        (true, false) => FocusLoss::Park,
    }
}

/// Whether this EDIT is still the view's "EDIT being edited". [`finish`] drops
/// `state.inline.hwnd` when it starts collapsing, so if it is no longer there, the notification
/// is known to have arrived in the middle of the cleanup.
fn is_active_edit(edit: HWND) -> bool {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return false;
    };
    unsafe { state_mut(parent) }.is_some_and(|s| s.inline.hwnd == Some(edit))
}

/// Records in the parent view that the focus was given up because the app was deactivated.
///
/// A marker for pulling the focus back to the EDIT on return ([`refocus_if_parked`]).
fn park_focus(edit: HWND) {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return;
    };
    if let Some(state) = unsafe { state_mut(parent) }
        && state.inline.hwnd == Some(edit)
    {
        state.inline.focus_parked = true;
    }
}

/// When the list view gains the focus, if it is a case of "the focus was returned to the list on
/// returning to the app", delegates to the EDIT. Returns `true` if delegated (the caller does no
/// further focus processing).
///
/// The EDIT was not destroyed, so just returning the focus restores **the caret position and the
/// selection range as they were**. When the user clicks the list, this flag is not set (the
/// destination goes into the `wparam` of the EDIT's `WM_KILLFOCUS`, so it proceeds to the commit
/// side), so it does not hinder committing by a click.
pub(super) fn refocus_if_parked(hwnd: HWND) -> bool {
    let edit = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        if !state.inline.focus_parked {
            return false;
        }
        state.inline.focus_parked = false;
        state.inline.hwnd
    };
    match edit {
        Some(edit) => {
            unsafe {
                let _ = SetFocus(Some(edit));
            }
            true
        }
        None => false,
    }
}

/// Posts a finish request to the parent view. The actual destruction is done in the view's
/// `ILVM_INLINE_FINISH` handling. `advance` is the continuation request of `Tab` (`0` = do not
/// move / positive = the next row / negative = the previous row, #1453).
fn post_finish(edit: HWND, commit: bool, advance: i32) {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return;
    };
    unsafe {
        let _ = PostMessageW(
            Some(parent),
            ILVM_INLINE_FINISH,
            WPARAM(commit as usize),
            LPARAM(advance as isize),
        );
    }
}

/// Advances the selection range by one stage on pressing `F2` again (#1453).
///
/// The range is computed from **the current text of the EDIT**. Computing it from the name at
/// the start would make an `F2` after retyping select a different place. Only whether it is a
/// directory does not change with keystrokes, so the value from the start is used.
fn cycle_selection(edit: HWND) {
    let Ok(parent) = (unsafe { GetParent(edit) }) else {
        return;
    };
    let Some(state) = (unsafe { state_mut(parent) }) else {
        return;
    };
    if state.inline.hwnd != Some(edit) {
        return;
    }
    state.inline.cycle = (state.inline.cycle + 1) % 3;
    let (start, end) = selection_cycle(&window_text(edit), state.inline.is_dir, state.inline.cycle);
    unsafe {
        SendMessageW(
            edit,
            EM_SETSEL,
            Some(WPARAM(start as usize)),
            Some(LPARAM(end as isize)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AdvancePlan, COLORREF, FocusLoss, ROW_HEIGHT, advance_index, advance_plan,
        basename_selection_end, continuation_initial, focus_loss, grid_edit_height, row_ground,
        selection_cycle,
    };

    /// An unchanged `Tab` continuation (the route that opens the neighboring row inside the view)
    /// starts the neighboring row from the end of the path too if the previous edit started with
    /// the real name (#2414). An implementation that ignores the flag would open the neighboring
    /// row of a Shell list with the display name (the extension dropped), and falling to the side
    /// that ignores it would overwrite even the rows of an ordinary list.
    #[test]
    fn a_tab_continuation_keeps_naming_rows_by_their_path() {
        let row = std::path::Path::new(r"C:\Users\u\Desktop\report.txt");
        assert_eq!(
            continuation_initial(true, Some(row)).as_deref(),
            Some("report.txt")
        );
        assert_eq!(continuation_initial(false, Some(row)), None);
        assert_eq!(continuation_initial(true, None), None);
        // A root row (`C:\`) has no end of path, so it can only be opened with the display name,
        // but the flag is handed over by `reveal_and_begin` regardless of the row (PR#2425 review
        // P2). The row after that starts with the real name again.
        let root = std::path::Path::new(r"C:\");
        assert_eq!(continuation_initial(true, Some(root)), None);
    }

    /// #1430: the edit box's ground is **that row's ground**. For a band row, the band's color;
    /// otherwise, the view's ground.
    ///
    /// This value is used by **both** the brush that `WM_CTLCOLOREDIT` returns and the DC's
    /// background color put into `SetBkColor` there. On a real machine the latter paints almost the
    /// whole row rectangle, so if only one of them goes back to the ground color, it goes wrong in
    /// the form "only the inside of the edit box shows white in a band row" (confirmed by
    /// measurement). Since the place to take it from is made single, if this is right, both are
    /// right.
    #[test]
    fn the_edit_box_sits_on_the_ground_of_its_own_row() {
        const BG: COLORREF = COLORREF(0x00F9_F9F9);
        const STRIPE: COLORREF = COLORREF(0x00F0_F0F0);

        // A view that lays bands: odd rows are bands, even rows are the ground.
        assert_eq!(row_ground(Some(STRIPE), 1, BG), STRIPE);
        assert_eq!(row_ground(Some(STRIPE), 3, BG), STRIPE);
        assert_eq!(row_ground(Some(STRIPE), 0, BG), BG);
        assert_eq!(row_ground(Some(STRIPE), 2, BG), BG);

        // A view that lays no bands (setting off, grid, tree) has the ground on every row.
        for index in 0..4 {
            assert_eq!(row_ground(None, index, BG), BG, "index={index}");
        }
    }

    /// The grid `EDIT` height follows the label's line height (#1624).
    ///
    /// With the default font the Details row height (`ROW_HEIGHT`) side takes effect and it looks
    /// the same as before, and **the line height takes effect only when the user specifies a large
    /// font**. A mutation that drops the line-height term fails on the "large font" rows (it
    /// cannot be noticed by looking at the default font alone).
    #[test]
    fn the_grid_edit_box_follows_the_label_line_height() {
        // (DPI, label line height, expected, description)
        let cases: &[(u32, i32, i32, &str)] = &[
            (
                96,
                19,
                ROW_HEIGHT,
                "the default font (line height 19 < 20) gives line height 20 as before",
            ),
            (96, 33, 33, "with a large font the line height takes effect"),
            (
                144,
                28,
                30,
                "the 144 DPI default font (28 < 30) gives the scaled line height",
            ),
            (144, 40, 40, "a large font takes effect at 144 DPI too"),
            (96, 0, ROW_HEIGHT, "no collapse if line height unmeasured"),
        ];
        for (dpi, line_height, expected, why) in cases {
            assert_eq!(
                grid_edit_height(*dpi, *line_height),
                *expected,
                "dpi={dpi} line height={line_height}: {why}"
            );
        }
    }

    /// The selection range of the basename without the extension (#899). As in Explorer, a name
    /// without an extension, a directory, and a name with only a leading dot are fully selected.
    #[test]
    fn basename_selection_excludes_extension() {
        // (name, is a directory, expected selection end, description)
        let cases: &[(&str, bool, i32, &str)] = &[
            ("readme.txt", false, 6, "up to just before the extension"),
            ("archive.tar.gz", false, 11, "basename: up to last dot"),
            ("Makefile", false, 8, "no extension: all selected"),
            (".gitignore", false, 10, "a leading dot is not an extension"),
            ("src", true, 3, "a directory is fully selected"),
            (
                "node_modules.bak",
                true,
                16,
                "a directory is fully selected even with a dot",
            ),
            ("", false, 0, "an empty name gives an empty selection"),
            ("日本語の名前.txt", false, 6, "counted in UTF-16 units"),
        ];
        for (name, is_dir, expected, why) in cases {
            assert_eq!(
                basename_selection_end(name, *is_dir),
                *expected,
                "{name:?} (dir={is_dir}): {why}"
            );
        }
    }

    /// The selection cycling of pressing `F2` again (#1453). It goes around once: stem →
    /// extension → whole → stem, and **a name without an extension is the whole at every stage**
    /// (there is nothing to choose between).
    ///
    /// It also measures that the extension stage does not include the separating dot. Including it
    /// would make the separator itself vanish on retyping, turning `readme.txt` into `readmemd`.
    #[test]
    fn f2_cycles_the_selection_between_stem_extension_and_whole_name() {
        /// (name, is a directory, stage, expected selection, description)
        type Case = (&'static str, bool, u8, (i32, i32), &'static str);
        let cases: &[Case] = &[
            ("readme.txt", false, 0, (0, 6), "stage 0: stem, as at start"),
            (
                "readme.txt",
                false,
                1,
                (7, 10),
                "stage 1 is the extension. The dot is not included",
            ),
            ("readme.txt", false, 2, (0, 10), "stage 2 is the whole"),
            ("readme.txt", false, 3, (0, 6), "stage 3: back to the stem"),
            (
                "archive.tar.gz",
                false,
                1,
                (12, 14),
                "the extension is only what follows the last dot",
            ),
            ("Makefile", false, 1, (0, 8), "whole if no extension"),
            ("Makefile", false, 2, (0, 8), "stays whole as stages go on"),
            (
                ".gitignore",
                false,
                1,
                (0, 10),
                "a leading dot is not an extension, so the whole",
            ),
            ("src", true, 1, (0, 3), "a directory is the whole"),
            (
                "node_modules.bak",
                true,
                1,
                (0, 16),
                "a directory is the whole even with a dot",
            ),
            (
                "日本語の名前.txt",
                false,
                1,
                (7, 10),
                "counted in UTF-16 units (the offsets of EM_SETSEL)",
            ),
        ];
        for (name, is_dir, step, expected, why) in cases {
            assert_eq!(
                selection_cycle(name, *is_dir, *step),
                *expected,
                "{name:?} (dir={is_dir}) stage={step}: {why}"
            );
        }
    }

    /// The destination of `Tab` / `Shift+Tab` (#1453). **It does not wrap at the edges**, and `..`
    /// is skipped.
    ///
    /// Wrapping would, when held at the end of the list, go around once and return to a row
    /// already retyped. `..` is a row that [`super::begin`] refuses to edit, so moving there would
    /// end in a miss where "editing never starts".
    #[test]
    fn tab_moves_to_the_neighbouring_row_without_wrapping() {
        /// (row count, current row, forward, whether the head is `..`, expected, description)
        type Case = (usize, usize, bool, bool, Option<usize>, &'static str);
        let cases: &[Case] = &[
            (3, 0, true, false, Some(1), "Tab goes to the next row"),
            (
                3,
                2,
                true,
                false,
                None,
                "does not advance past the end (no wrapping)",
            ),
            (3, 2, false, false, Some(1), "Shift+Tab: previous row"),
            (3, 0, false, false, None, "does not go back before the head"),
            (
                3,
                1,
                false,
                true,
                None,
                "if the head is `..`, Shift+Tab is a dead end (`..` cannot be renamed)",
            ),
            (
                3,
                2,
                false,
                true,
                Some(1),
                "going back to a row that is not `..` is not hindered",
            ),
            (1, 0, true, false, None, "no move with only 1 row"),
            (0, 0, true, false, None, "does not move in an empty list"),
        ];
        for (count, current, forward, first_is_parent, expected, why) in cases {
            assert_eq!(
                advance_index(*count, *current, *forward, *first_is_parent),
                *expected,
                "count={count} current={current} forward={forward} parent={first_is_parent}: {why}"
            );
        }
    }

    /// The dispatch of the continuation target into "open now" or "entrust to the parent"
    /// (#1453).
    ///
    /// It is decided by **whether a rename is issued** alone. If it is, the re-enumeration after
    /// completion rebuilds the model and collapses the inline editing, so an edit opened here does
    /// not remain. A mutation that swaps the two arms fails on both rows.
    #[test]
    fn tab_defers_the_next_edit_only_when_a_rename_is_submitted() {
        assert_eq!(
            advance_plan(false, Some(4)),
            AdvancePlan::Now(4),
            "if no rename is issued the list does not move, so the next row is opened on the spot"
        );
        assert_eq!(
            advance_plan(true, Some(4)),
            AdvancePlan::Deferred(4),
            "if a rename is issued, it is entrusted to the parent to wait for the list to settle (the parent resolves it into a name and a path)"
        );
        assert_eq!(
            advance_plan(true, None),
            AdvancePlan::None,
            "if there is no destination (edge, tree), it does not continue"
        );
        assert_eq!(advance_plan(false, None), AdvancePlan::None);
    }

    /// A `WM_KILLFOCUS` that reached an EDIT in the middle of collapsing is discarded (#1453).
    ///
    /// Without it, the `Tab` continuation breaks: with the `SetFocus` of `finish` (returning it to
    /// the view), the old EDIT queues one more commit request, and that stuck request closes **the
    /// next EDIT opened right after**. On a real machine it vanished about 7ms after opening. A
    /// mutation that does not look at `active` (= always decides by `to_window` alone) fails on
    /// the 1st row.
    #[test]
    fn a_kill_focus_on_an_already_finishing_edit_is_ignored() {
        // (whether it is the EDIT still being edited, whether there is a focus destination,
        // expected, description)
        let cases: &[(bool, bool, FocusLoss, &str)] = &[
            (
                false,
                true,
                FocusLoss::Ignore,
                "what reached an EDIT that started collapsing is discarded (the next edit is not closed)",
            ),
            (false, false, FocusLoss::Ignore, "the same on deactivation"),
            (
                true,
                true,
                FocusLoss::Commit,
                "commit when the focus moved to another control inside the app",
            ),
            (
                true,
                false,
                FocusLoss::Park,
                "editing continues if the app merely switched to another app",
            ),
        ];
        for (active, to_window, expected, why) in cases {
            assert_eq!(
                focus_loss(*active, *to_window),
                *expected,
                "active={active} to_window={to_window}: {why}"
            );
        }
    }
}
